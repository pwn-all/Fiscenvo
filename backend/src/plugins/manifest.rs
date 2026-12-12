//! Plugin packages: the permission catalogue, the manifest and its validation, and the signed package
//! (Ed25519 over SHA-256(manifest bytes) ‖ SHA-256(wasm)).

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::crypto;
use crate::error::{AppError, AppResult};
use crate::validate::is_currency;

/// Exact manifest bytes and module size a package may have (the request body limit is 8 MiB).
pub const MAX_MANIFEST: usize = 64 * 1024;
pub const MAX_WASM: usize = 5 * 1024 * 1024;

/// One grantable permission (docs/PLUGINS.md "Permissions"). `net:<host>` is checked separately.
pub struct Perm {
    pub id: &'static str,
    pub group: &'static str,
    pub risk: &'static str,
}

const fn p(id: &'static str, group: &'static str, risk: &'static str) -> Perm {
    Perm { id, group, risk }
}

pub const CATALOG: &[Perm] = &[
    p("customers.read", "customers", "medium"),
    p("customers.write", "customers", "medium"),
    p("sales.read", "sales", "medium"),
    p("sales.write", "sales", "medium"),
    p("sales.issue", "sales", "critical"),
    p("purchases.read", "purchases", "medium"),
    p("purchases.write", "purchases", "medium"),
    p("payments.read", "money", "high"),
    p("payments.record", "money", "critical"),
    p("payments.provider", "money", "critical"),
    p("payments.refund", "money", "critical"),
    p("pos.terminal", "money", "critical"),
    p("bank.read", "bank", "high"),
    p("bank.reconcile", "bank", "high"),
    p("ledger.read", "accounting", "medium"),
    p("ledger.write", "accounting", "high"),
    p("tax.read", "tax", "high"),
    p("tax.file", "tax", "critical"),
    p("payroll.read", "payroll", "critical"),
    p("payroll.write", "payroll", "high"),
    p("files.read", "files", "high"),
    p("files.write", "files", "medium"),
    p("crm.read", "crm", "medium"),
    p("crm.write", "crm", "medium"),
    p("email.send", "messages", "high"),
    p("ai.use", "ai", "high"),
    p("ai.tools", "ai", "high"),
    p("events.receive", "automation", "medium"),
    p("jobs.background", "automation", "high"),
    p("webhooks.receive", "automation", "high"),
    p("export.bulk", "data", "high"),
    p("ui.extend", "interface", "low"),
    p("secrets.store", "secrets", "medium"),
];

/// Permissions that let a plugin run while nobody is signed in: they need the background grant.
pub const BACKGROUND: [&str; 3] = ["jobs.background", "events.receive", "webhooks.receive"];
/// Where an action button can sit.
pub const CONTEXTS: [&str; 6] = ["invoice", "customer", "expense", "bank_line", "filing", "dashboard"];
pub const SETTING_TYPES: [&str; 5] = ["string", "secret", "number", "boolean", "select"];

/// Host suffixes a manifest may ask for as `net:*.<suffix>`. Each customer of these platforms has its
/// own subdomain (a Shopify shop is `<shop>.myshopify.com`), so the installer names the exact host at
/// consent and only that host is granted (docs/PLUGINS.md "Installing"). List a suffix only when every
/// subdomain of it belongs to one customer of one platform. Adyen's live APIs are on
/// `<prefix>-checkout-live.adyenpayments.com` (and `-pal-live`), Checkout.com's on `<prefix>.api.checkout.com`
/// and `<prefix>.api.sandbox.checkout.com` (the first 8 characters of the client id): each one DNS label.
pub const HOST_TEMPLATES: [&str; 4] =
    ["myshopify.com", "adyenpayments.com", "api.checkout.com", "api.sandbox.checkout.com"];

/// The site template: one exact public host of the installer's choosing, for a service that lives on the
/// customer's own domain (a WooCommerce store). A manifest asking it asks for no other site, so the one
/// site named at install is all the plugin can call.
pub const ANY_SITE: &str = "net:*";

/// The suffix of a host template (`net:*.myshopify.com` → `myshopify.com`) on [`HOST_TEMPLATES`], or `""`
/// for [`ANY_SITE`].
pub fn template(id: &str) -> Option<&'static str> {
    if id == ANY_SITE {
        return Some("");
    }
    let suffix = id.strip_prefix("net:*.")?;
    HOST_TEMPLATES.iter().copied().find(|s| *s == suffix)
}

/// Whether granting `grant` is consent to the requested `perm`: the same id or, for a host template,
/// the exact host the installer named (`net:<one DNS label>.<suffix>`, any exact public host for
/// [`ANY_SITE`]). A template is never granted.
pub fn grants(perm: &str, grant: &str) -> bool {
    match template(perm) {
        None => perm == grant,
        Some("") => grant.strip_prefix("net:").is_some_and(valid_host),
        Some(suffix) => grant
            .strip_prefix("net:")
            .and_then(|h| h.strip_suffix(suffix))
            .and_then(|l| l.strip_suffix('.'))
            .is_some_and(is_label),
    }
}

/// Whether `perm` (as the manifest asks it) is among the `granted` ones.
pub fn held(perm: &str, granted: &[String]) -> bool {
    granted.iter().any(|g| grants(perm, g))
}

/// `(group, risk)` of a permission id, or `None` when it is not grantable.
pub fn info(id: &str) -> Option<(&'static str, &'static str)> {
    if let Some(host) = id.strip_prefix("net:") {
        return (valid_host(host) || template(id).is_some()).then_some(("internet", "high"));
    }
    CATALOG.iter().find(|p| p.id == id).map(|p| (p.group, p.risk))
}

pub fn is_critical(id: &str) -> bool {
    info(id).is_some_and(|(_, risk)| risk == "critical")
}

/// One DNS label: 1 to 63 lowercase letters, digits and hyphens, no hyphen at either end.
fn is_label(l: &str) -> bool {
    (1..=63).contains(&l.len())
        && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !l.starts_with('-')
        && !l.ends_with('-')
}

/// An exact public host name: lowercase labels, a dot, no wildcard, port, IP address or local name.
pub fn valid_host(h: &str) -> bool {
    let labels: Vec<&str> = h.split('.').collect();
    let tld = labels.last().copied().unwrap_or_default();
    let local = ["localhost", "local", "internal", "intranet", "lan", "home", "corp", "arpa"].contains(&tld);
    h.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| is_label(l))
        // An all-numeric top-level label is an IPv4 address in disguise.
        && !tld.bytes().all(|b| b.is_ascii_digit())
        && !local
}

pub fn catalog_json() -> Value {
    json!(
        CATALOG
            .iter()
            .map(|p| json!({ "id": p.id, "group": p.group, "risk": p.risk, "critical": p.risk == "critical" }))
            .collect::<Vec<_>>()
    )
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Text {
    pub en: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ar: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Publisher {
    pub name: String,
    /// Ed25519 public key, standard base64.
    pub key: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PermissionReq {
    pub id: String,
    pub required: bool,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Setting {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: Text,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PaymentProvides {
    pub currencies: Vec<String>,
    /// Its sessions are short-lived: the invoice keeps a stable Fiscenvo pay link, and each click on it
    /// asks `payment_create` for a fresh session for what is due then (needs `jobs.background`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub on_demand: bool,
}

/// Card terminals at the till (`backend/src/plugins/terminal.rs`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TerminalProvides {
    pub currencies: Vec<String>,
    /// It implements `terminal_refund`.
    pub refunds: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Provides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment: Option<PaymentProvides>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filing: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalProvides>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Action {
    pub id: String,
    pub context: String,
    pub label: Text,
    /// Asks the member to confirm before it runs (it records payments, issues, files…).
    pub critical: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Schedule {
    pub id: String,
    pub every_minutes: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AiTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Widget {
    pub id: String,
    pub title: Text,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub publisher: Publisher,
    pub description: Text,
    pub permissions: Vec<PermissionReq>,
    pub settings: Vec<Setting>,
    pub provides: Provides,
    pub actions: Vec<Action>,
    pub events: Vec<String>,
    pub schedules: Vec<Schedule>,
    pub webhooks: Vec<String>,
    pub ai_tools: Vec<AiTool>,
    pub widgets: Vec<Widget>,
}

impl Manifest {
    pub fn requested(&self) -> Vec<String> {
        self.permissions.iter().map(|p| p.id.clone()).collect()
    }
    pub fn required(&self) -> impl Iterator<Item = &str> {
        self.permissions.iter().filter(|p| p.required).map(|p| p.id.as_str())
    }
    pub fn asks(&self, id: &str) -> bool {
        self.permissions.iter().any(|p| p.id == id)
    }
    /// Whether granting `grant` gives one of the permissions it asks (see [`grants`]).
    pub fn covers(&self, grant: &str) -> bool {
        self.permissions.iter().any(|p| grants(&p.id, grant))
    }
    /// The hosts it may call (`net:` permissions; `*.<suffix>` for a host template, `*` for the site template).
    pub fn hosts(&self) -> Vec<String> {
        self.permissions.iter().filter_map(|p| p.id.strip_prefix("net:").map(str::to_string)).collect()
    }
}

/// `MAJOR.MINOR.PATCH`, optionally `-prerelease` and `+build` (semver.org).
pub fn is_semver(v: &str) -> bool {
    let (rest, build) = v.split_once('+').map_or((v, None), |(a, b)| (a, Some(b)));
    let (core, pre) = rest.split_once('-').map_or((rest, None), |(a, b)| (a, Some(b)));
    let num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    let ident = |s: &str| {
        !s.is_empty()
            && s.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    };
    let parts: Vec<&str> = core.split('.').collect();
    v.len() <= 64
        && parts.len() == 3
        && parts.iter().all(|p| num(p))
        && pre.is_none_or(ident)
        && build.is_none_or(ident)
}

/// Precedence of two versions [`is_semver`] accepts (semver.org §11): build metadata is ignored, a
/// pre-release comes before its release. Numbers compare by length first, so any number of digits works.
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::{Equal, Greater, Less};
    // Ok (numeric) sorts before Err (alphanumeric), as the spec orders pre-release identifiers.
    fn ids(s: &str) -> Vec<Result<(usize, &str), &str>> {
        s.split('.').map(|p| if p.bytes().all(|b| b.is_ascii_digit()) { Ok((p.len(), p)) } else { Err(p) }).collect()
    }
    fn parts(v: &str) -> (&str, Option<&str>) {
        let v = v.split('+').next().unwrap_or_default();
        v.split_once('-').map_or((v, None), |(core, pre)| (core, Some(pre)))
    }
    let ((ca, pa), (cb, pb)) = (parts(a), parts(b));
    ids(ca).cmp(&ids(cb)).then_with(|| match (pa, pb) {
        (None, None) => Equal,
        (None, Some(_)) => Greater,
        (Some(_), None) => Less,
        (Some(x), Some(y)) => ids(x).cmp(&ids(y)),
    })
}

/// Reverse-domain id: `ae.example.telr`.
fn is_plugin_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    id.len() <= 100
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.as_bytes()[0].is_ascii_lowercase()
                && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Keys, action and tool names: `snake_case`, up to 40 characters.
fn is_name(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn text_ok(t: &Text, max: usize) -> bool {
    let n = t.en.trim().chars().count();
    n > 0 && n <= max && t.ar.as_ref().is_none_or(|a| a.chars().count() <= max)
}

fn unique<'a>(items: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = std::collections::HashSet::new();
    items.into_iter().all(|i| seen.insert(i))
}

/// Field errors as `manifest.<path>`; the extension points need their permission in the list.
pub fn validate(m: &Manifest) -> Vec<(String, &'static str)> {
    let mut e: Vec<(String, &'static str)> = Vec::new();
    let mut add = |f: String, c: &'static str| e.push((format!("manifest.{f}"), c));
    if !is_plugin_id(&m.id) {
        add("id".into(), "invalid");
    }
    if !(1..=80).contains(&m.name.trim().chars().count()) {
        add("name".into(), "invalid");
    }
    if !is_semver(&m.version) {
        add("version".into(), "invalid");
    }
    if !(1..=120).contains(&m.publisher.name.trim().chars().count()) {
        add("publisher.name".into(), "invalid");
    }
    if !text_ok(&m.description, 1000) {
        add("description".into(), "invalid");
    }
    if m.permissions.len() > 60 || !unique(m.permissions.iter().map(|p| p.id.as_str())) {
        add("permissions".into(), "invalid");
    }
    for (i, p) in m.permissions.iter().enumerate() {
        if info(&p.id).is_none() {
            add(format!("permissions.{i}.id"), "invalid");
        }
        if p.reason.chars().count() > 300 {
            add(format!("permissions.{i}.reason"), "too_long");
        }
    }
    if m.asks(ANY_SITE) && m.hosts().len() > 1 {
        add("permissions".into(), "invalid"); // the site named at install is its only one
    }
    let needs = |perm: &str| m.asks(perm);
    if m.settings.len() > 30 || !unique(m.settings.iter().map(|s| s.key.as_str())) {
        add("settings".into(), "invalid");
    }
    for (i, s) in m.settings.iter().enumerate() {
        let options_ok = if s.kind == "select" {
            (1..=50).contains(&s.options.len()) && s.options.iter().all(|o| (1..=100).contains(&o.chars().count()))
        } else {
            s.options.is_empty()
        };
        if !is_name(&s.key) || !SETTING_TYPES.contains(&s.kind.as_str()) || !text_ok(&s.label, 100) || !options_ok {
            add(format!("settings.{i}"), "invalid");
        }
        if s.kind == "secret" && !needs("secrets.store") {
            add(format!("settings.{i}"), "permission_missing");
        }
    }
    let currencies_ok = |c: &[String]| !c.is_empty() && c.len() <= 50 && c.iter().all(|c| is_currency(c));
    if let Some(pay) = &m.provides.payment {
        if !currencies_ok(&pay.currencies) {
            add("provides.payment.currencies".into(), "invalid");
        }
        if !needs("payments.provider") {
            add("provides.payment".into(), "permission_missing");
        }
        // The customer's click comes while nobody is signed in: it runs on the background grant.
        if pay.on_demand && !needs("jobs.background") {
            add("provides.payment.on_demand".into(), "permission_missing");
        }
    }
    if let Some(t) = &m.provides.terminal {
        if !currencies_ok(&t.currencies) {
            add("provides.terminal.currencies".into(), "invalid");
        }
        if !needs("pos.terminal") {
            add("provides.terminal".into(), "permission_missing");
        }
    }
    if m.provides.filing.is_some() && !needs("tax.file") {
        add("provides.filing".into(), "permission_missing");
    }
    if m.actions.len() > 20 || !unique(m.actions.iter().map(|a| a.id.as_str())) {
        add("actions".into(), "invalid");
    }
    for (i, a) in m.actions.iter().enumerate() {
        if !is_name(&a.id) || !CONTEXTS.contains(&a.context.as_str()) || !text_ok(&a.label, 60) {
            add(format!("actions.{i}"), "invalid");
        }
    }
    if (!m.actions.is_empty() || !m.widgets.is_empty()) && !needs("ui.extend") {
        add("actions".into(), "permission_missing");
    }
    if !m.events.iter().all(|ev| crate::webhooks::EVENTS.contains(&ev.as_str()))
        || !unique(m.events.iter().map(String::as_str))
    {
        add("events".into(), "invalid");
    }
    if !m.events.is_empty() && !needs("events.receive") {
        add("events".into(), "permission_missing");
    }
    if m.schedules.len() > 10 || !unique(m.schedules.iter().map(|s| s.id.as_str())) {
        add("schedules".into(), "invalid");
    }
    for (i, s) in m.schedules.iter().enumerate() {
        // Five minutes to a week.
        if !is_name(&s.id) || !(5..=10_080).contains(&s.every_minutes) {
            add(format!("schedules.{i}"), "invalid");
        }
    }
    if !m.schedules.is_empty() && !needs("jobs.background") {
        add("schedules".into(), "permission_missing");
    }
    if m.webhooks.len() > 10 || !m.webhooks.iter().all(|w| is_name(w)) || !unique(m.webhooks.iter().map(String::as_str))
    {
        add("webhooks".into(), "invalid");
    }
    if !m.webhooks.is_empty() && !needs("webhooks.receive") {
        add("webhooks".into(), "permission_missing");
    }
    if m.ai_tools.len() > 20 || !unique(m.ai_tools.iter().map(|t| t.name.as_str())) {
        add("ai_tools".into(), "invalid");
    }
    for (i, t) in m.ai_tools.iter().enumerate() {
        let desc = t.description.chars().count();
        let schema_ok =
            t.input_schema.get("type") == Some(&json!("object")) && t.input_schema.to_string().len() <= 8192;
        if !is_name(&t.name) || !(1..=500).contains(&desc) || !schema_ok {
            add(format!("ai_tools.{i}"), "invalid");
        }
    }
    if !m.ai_tools.is_empty() && !needs("ai.tools") {
        add("ai_tools".into(), "permission_missing");
    }
    if m.widgets.len() > 10 || !unique(m.widgets.iter().map(|w| w.id.as_str())) {
        add("widgets".into(), "invalid");
    }
    for (i, w) in m.widgets.iter().enumerate() {
        if !is_name(&w.id) || !text_ok(&w.title, 60) {
            add(format!("widgets.{i}"), "invalid");
        }
    }
    e
}

/// Permission pairs worth a warning at install: data that can leave through an allowed site, money or
/// filings moved while nobody is signed in.
pub fn combos(perms: &[String]) -> Vec<Value> {
    let has = |id: &str| perms.iter().any(|p| p == id);
    let hosts: Vec<&String> = perms.iter().filter(|p| p.starts_with("net:")).collect();
    let mut out = Vec::new();
    if !hosts.is_empty() {
        for (code, perm) in [
            ("payroll_internet", "payroll.read"),
            ("bank_internet", "bank.read"),
            ("files_internet", "files.read"),
            ("tax_internet", "tax.read"),
            ("bulk_internet", "export.bulk"),
        ] {
            if has(perm) {
                let mut involved = vec![perm.to_string()];
                involved.extend(hosts.iter().map(|h| h.to_string()));
                out.push(json!({ "code": code, "permissions": involved }));
            }
        }
    }
    let critical: Vec<&String> = perms.iter().filter(|p| is_critical(p)).collect();
    if has("jobs.background") && !critical.is_empty() {
        let mut involved = vec!["jobs.background".to_string()];
        involved.extend(critical.iter().map(|c| c.to_string()));
        out.push(json!({ "code": "critical_unattended", "permissions": involved }));
    }
    out
}

// ---------------------------------------------------------------------------
// Signed package
// ---------------------------------------------------------------------------

/// A package as uploaded (`.fpk` files are this JSON).
#[derive(Deserialize, Serialize, Default, Clone)]
#[serde(default)]
pub struct PackageIn {
    pub manifest: String,
    pub wasm: String,
    pub signature: String,
}

pub struct Package {
    pub manifest_bytes: Vec<u8>,
    pub wasm: Vec<u8>,
    pub signature: Vec<u8>,
    pub manifest: Manifest,
    pub key: [u8; 32],
    /// Hex SHA-256 of the signed message: identifies the package (revocation, storage).
    pub hash: String,
}

/// What the publisher signs: SHA-256(manifest bytes) ‖ SHA-256(wasm).
pub fn signed_message(manifest: &[u8], wasm: &[u8]) -> [u8; 64] {
    let mut msg = [0u8; 64];
    msg[..32].copy_from_slice(&crypto::sha256(manifest));
    msg[32..].copy_from_slice(&crypto::sha256(wasm));
    msg
}

pub fn package_hash(manifest: &[u8], wasm: &[u8]) -> String {
    crypto::hex(&crypto::sha256(&signed_message(manifest, wasm)))
}

pub fn decode_key(b64: &str) -> Option<[u8; 32]> {
    B64.decode(b64.trim()).ok()?.try_into().ok()
}

pub fn encode_key(key: &[u8]) -> String {
    B64.encode(key)
}

fn bad(code: &'static str) -> AppError {
    AppError::field("package", code)
}

/// Decodes, checks sizes, parses and validates the manifest and verifies the signature with the key
/// the manifest names. Whether that key is trusted is the caller's question.
pub fn open(p: &PackageIn) -> AppResult<Package> {
    let manifest_bytes = B64.decode(p.manifest.trim()).map_err(|_| bad("invalid"))?;
    let wasm = B64.decode(p.wasm.trim()).map_err(|_| bad("invalid"))?;
    let signature = B64.decode(p.signature.trim()).map_err(|_| bad("invalid"))?;
    if manifest_bytes.len() > MAX_MANIFEST || wasm.len() > MAX_WASM {
        return Err(bad("too_large"));
    }
    if !wasm.starts_with(b"\0asm") {
        return Err(bad("not_wasm"));
    }
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes).map_err(|_| bad("manifest_invalid"))?;
    let key = decode_key(&manifest.publisher.key).ok_or_else(|| {
        AppError::Validation(vec![("package".into(), "manifest_invalid"), ("manifest.publisher.key".into(), "invalid")])
    })?;
    let verifying = ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| bad("bad_signature"))?;
    let sig = ed25519_dalek::Signature::from_slice(&signature).map_err(|_| bad("bad_signature"))?;
    verifying.verify_strict(&signed_message(&manifest_bytes, &wasm), &sig).map_err(|_| bad("bad_signature"))?;
    let errors = validate(&manifest);
    if !errors.is_empty() {
        // `package` for the upload form, then each problem of the manifest.
        return Err(AppError::Validation([("package".into(), "manifest_invalid")].into_iter().chain(errors).collect()));
    }
    let hash = package_hash(&manifest_bytes, &wasm);
    Ok(Package { manifest_bytes, wasm, signature, manifest, key, hash })
}

/// Signs a package (the `fiscenvo-plugin` CLI and tests).
pub fn sign(manifest: &[u8], wasm: &[u8], secret: &[u8; 32]) -> PackageIn {
    use ed25519_dalek::Signer;
    let key = ed25519_dalek::SigningKey::from_bytes(secret);
    let sig = key.sign(&signed_message(manifest, wasm));
    PackageIn { manifest: B64.encode(manifest), wasm: B64.encode(wasm), signature: B64.encode(sig.to_bytes()) }
}

/// The public key of a signing secret, base64.
pub fn public_key(secret: &[u8; 32]) -> String {
    B64.encode(ed25519_dalek::SigningKey::from_bytes(secret).verifying_key().to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(key: &str) -> Value {
        json!({
            "id": "ae.example.telr", "name": "Telr", "version": "1.0.0",
            "publisher": { "name": "Example LLC", "key": key },
            "description": { "en": "Payments" },
            "permissions": [
                { "id": "payments.provider", "required": true, "reason": "links" },
                { "id": "net:secure.telr.com", "required": true, "reason": "API" },
                { "id": "payroll.read" }, { "id": "jobs.background" }
            ],
            "provides": { "payment": { "currencies": ["AED"] } }
        })
    }

    #[test]
    fn hosts_are_exact_public_names() {
        for ok in ["secure.telr.com", "api.example.ae", "a-b.example.co.uk"] {
            assert!(valid_host(ok), "{ok}");
        }
        for bad in [
            "*.telr.com",
            "telr",
            "127.0.0.1",
            "10.0.0.1",
            "[::1]",
            "localhost",
            "api.localhost",
            "metadata.google.internal",
            "Secure.Telr.com",
            "telr.com:8443",
            "telr.com.",
            "-x.telr.com",
            "a..b",
        ] {
            assert!(!valid_host(bad), "{bad}");
        }
        assert_eq!(info("net:secure.telr.com"), Some(("internet", "high")));
        assert_eq!(info("net:*"), Some(("internet", "high")), "the site template");
        assert_eq!(info("net:**"), None);
        assert_eq!(info("net:*.*"), None);
        assert_eq!(info("net:*.myshopify.com"), Some(("internet", "high")));
        assert_eq!(info("net:*.evil.com"), None);
        assert_eq!(info("net:*.shop.myshopify.com"), None);
        assert!(is_critical("payments.record") && !is_critical("sales.read"));
    }

    #[test]
    fn a_host_template_is_granted_as_one_named_host() {
        let t = "net:*.myshopify.com";
        assert!(grants(t, "net:my-store.myshopify.com") && grants(t, "net:a1.myshopify.com"));
        for bad in [
            t,
            "net:myshopify.com",
            "net:a.b.myshopify.com",
            "net:-x.myshopify.com",
            "net:My-Store.myshopify.com",
            "net:my_store.myshopify.com",
            "net:evilmyshopify.com",
            "net:my-store.myshopify.com.evil.com",
            "my-store.myshopify.com",
        ] {
            assert!(!grants(t, bad), "{bad}");
        }
        assert!(grants("net:secure.telr.com", "net:secure.telr.com") && !grants("net:a.telr.com", "net:b.telr.com"));
        assert!(held(t, &["ui.extend".into(), "net:x.myshopify.com".into()]) && !held(t, &[t.into()]));
        // Adyen's live prefix and Checkout.com's per-merchant hosts, one label each, live and sandbox apart.
        let (adyen, live, sandbox) =
            ("net:*.adyenpayments.com", "net:*.api.checkout.com", "net:*.api.sandbox.checkout.com");
        assert!(grants(adyen, "net:1797a841fbb37ca7-adyendemo-checkout-live.adyenpayments.com"));
        assert!(
            grants(live, "net:vkuhvk4v.api.checkout.com") && grants(sandbox, "net:vkuhvk4v.api.sandbox.checkout.com")
        );
        for (perm, bad) in [
            (adyen, "net:a.b.adyenpayments.com"),
            (live, "net:vkuhvk4v.api.sandbox.checkout.com"),
            (live, "net:api.checkout.com"),
            (live, "net:x.access.checkout.com"),
            (sandbox, "net:vkuhvk4v.api.checkout.com"),
        ] {
            assert!(!grants(perm, bad), "{perm} {bad}");
        }
        assert_eq!(info("net:*.checkout.com"), None, "only the API hosts");
    }

    #[test]
    fn the_site_template_is_granted_as_one_exact_public_host() {
        let t = ANY_SITE;
        assert!(grants(t, "net:shop.example.com") && grants(t, "net:a-b.example.co.uk"));
        for bad in [
            t,
            "net:*.example.com",
            "net:example",
            "net:127.0.0.1",
            "net:10.0.0.1",
            "net:[::1]",
            "net:localhost",
            "net:shop.local",
            "net:metadata.google.internal",
            "net:Shop.example.com",
            "net:shop.example.com:8443",
            "net:shop.example.com.",
            "net:shop.example.com/wp-json",
            "shop.example.com",
        ] {
            assert!(!grants(t, bad), "{bad}");
        }
        assert!(held(t, &["net:shop.example.com".into()]) && !held(t, &[t.into()]));
        // Asked alone: the site named at install is the only one it can call.
        let mut m: Manifest = serde_json::from_value(manifest("k")).unwrap();
        m.permissions.push(PermissionReq { id: t.into(), ..Default::default() });
        let fields: Vec<String> = validate(&m).into_iter().map(|(f, c)| format!("{f}:{c}")).collect();
        assert_eq!(fields, ["manifest.permissions:invalid"]);
        m.permissions.retain(|p| p.id != "net:secure.telr.com");
        assert!(validate(&m).is_empty(), "{:?}", validate(&m));
    }

    #[test]
    fn versions_and_ids() {
        for v in ["1.0.0", "0.1.12", "2.0.0-beta.1", "1.2.3+build.5"] {
            assert!(is_semver(v), "{v}");
        }
        for v in ["1.0", "01.0.0", "1.0.0-", "v1.0.0", "1.0.0-be ta"] {
            assert!(!is_semver(v), "{v}");
        }
        let ordered = ["0.9.9", "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta.2", "1.0.0-beta.11"];
        let ordered = [&ordered[..], &["1.0.0-rc.1", "1.0.0", "1.0.1", "1.2.0", "1.10.0", "10.0.0"]].concat();
        for pair in ordered.windows(2) {
            assert_eq!(version_cmp(pair[0], pair[1]), std::cmp::Ordering::Less, "{pair:?}");
            assert_eq!(version_cmp(pair[1], pair[0]), std::cmp::Ordering::Greater, "{pair:?}");
        }
        assert_eq!(version_cmp("1.2.3+build.5", "1.2.3"), std::cmp::Ordering::Equal);
        assert!(is_plugin_id("ae.example.telr") && is_plugin_id("com.acme"));
        assert!(!is_plugin_id("telr") && !is_plugin_id("Ae.example") && !is_plugin_id("ae..x"));
    }

    #[test]
    fn signature_covers_manifest_and_module() {
        let secret = [9u8; 32];
        let bytes = serde_json::to_vec(&manifest(&public_key(&secret))).unwrap();
        let wasm = b"\0asm\x01\0\0\0".to_vec();
        let pkg = sign(&bytes, &wasm, &secret);
        let opened = open(&pkg).unwrap();
        assert_eq!(opened.hash, package_hash(&bytes, &wasm));
        assert_eq!(combos(&opened.manifest.requested())[0]["code"], "payroll_internet");
        assert_eq!(combos(&opened.manifest.requested())[1]["code"], "critical_unattended");
        // Another module under the same signature, or a manifest signed by someone else, is refused.
        let mut swapped = pkg.clone();
        swapped.wasm = B64.encode(b"\0asm\x01\0\0\0\x00");
        assert!(matches!(open(&swapped), Err(AppError::Validation(f)) if f[0].1 == "bad_signature"));
        let forged = sign(&bytes, &wasm, &[8u8; 32]);
        assert!(matches!(open(&forged), Err(AppError::Validation(f)) if f[0].1 == "bad_signature"));
    }

    #[test]
    fn extension_points_need_their_permission() {
        let mut m: Manifest = serde_json::from_value(manifest("k")).unwrap();
        assert!(validate(&m).is_empty());
        m.events = vec!["invoice.issued".into()];
        m.schedules = vec![Schedule { id: "poll".into(), every_minutes: 1 }];
        m.permissions.push(PermissionReq { id: "net:*.evil.com".into(), ..Default::default() });
        let fields: Vec<String> = validate(&m).into_iter().map(|(f, c)| format!("{f}:{c}")).collect();
        assert!(fields.contains(&"manifest.events:permission_missing".into()), "{fields:?}");
        assert!(fields.contains(&"manifest.schedules.0:invalid".into()), "{fields:?}");
        assert!(fields.contains(&"manifest.permissions.4.id:invalid".into()), "{fields:?}");
        m.provides.terminal = Some(TerminalProvides { currencies: vec!["aed".into()], refunds: true });
        let fields: Vec<String> = validate(&m).into_iter().map(|(f, c)| format!("{f}:{c}")).collect();
        assert!(fields.contains(&"manifest.provides.terminal.currencies:invalid".into()), "{fields:?}");
        assert!(fields.contains(&"manifest.provides.terminal:permission_missing".into()), "{fields:?}");
        assert!(is_critical("pos.terminal"));
        let mut m: Manifest = serde_json::from_value(manifest("k")).unwrap();
        m.permissions.retain(|p| p.id != "jobs.background");
        m.provides.payment.as_mut().unwrap().on_demand = true;
        let fields: Vec<String> = validate(&m).into_iter().map(|(f, c)| format!("{f}:{c}")).collect();
        assert_eq!(fields, ["manifest.provides.payment.on_demand:permission_missing"]);
    }
}
