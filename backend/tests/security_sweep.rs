//! Security sweep (docs/SECURITY-MODEL.md "Security tests"): data-driven checks over every HTTP route the
//! source declares, so a route added later is covered or fails here.
//!
//! - `route_inventory`: every route is classified (public, session, company, company + record) and every
//!   path parameter resolves to a seeded record; a new route without a case fails.
//! - authentication, CSRF and signatures, roles, areas and API token scopes over every route;
//! - cross-tenant access (IDOR) with another company's ids and cid over every route;
//! - injection payloads, mass assignment, numbers, dates, sizes and Unicode in every create/update body;
//! - public endpoints: token guessing, rate limits, replay, security headers, open redirects;
//! - rendered output (PDF, email) and the technique modules under `tests/security/`.
//!
//! `DATABASE_URL_TEST=postgres://… cargo test --test security_sweep` (DB tests skip when unset);
//! `SECURITY_ITERATIONS=n` widens the sampled loops (CI's "Security tests" job).

mod common;
#[path = "security/files.rs"]
mod files;
#[path = "security/outbound.rs"]
mod outbound;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use common::*;
use fiscenvo::{AppState, app, crypto};
use http_body_util::BodyExt;
use p256::ecdsa::Signature;
use p256::ecdsa::signature::Signer;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

pub const PW: &str = "correct horse battery staple";

/// Loops that sample inputs run this many times (CI's security job raises it).
pub fn iterations() -> usize {
    std::env::var("SECURITY_ITERATIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(1).max(1)
}

// ---------------------------------------------------------------------------------------------------------
// Raw requests
// ---------------------------------------------------------------------------------------------------------

/// A response with its headers and raw bytes (`json` is `Null` when the body is not JSON).
pub struct Res {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub bytes: Vec<u8>,
    pub json: Value,
}

impl Res {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }
}

pub async fn send(app: &Router, req: Request<Body>) -> Res {
    let res = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Res { status, headers, bytes, json }
}

/// A request signed by this browser's device key over arbitrary bytes (invalid UTF-8 included).
pub fn signed(b: &Browser, method: &str, path: &str, body: &[u8], content_type: &str) -> Request<Body> {
    let ts = unique_ts();
    let msg = format!("{ts}\n{method}\n{path}\n{}", crypto::hex(&crypto::sha256(body)));
    let sig: Signature = b.key.sign(msg.as_bytes());
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", content_type)
        .header("user-agent", "test-browser/1.0")
        .header("x-forwarded-for", &b.ip)
        .header("x-einv-ts", ts.to_string())
        .header("x-einv-fp", &b.fingerprint)
        .header("x-einv-sig", crypto::b64u(&sig.to_bytes()));
    if let Some(c) = &b.cookie {
        req = req.header("cookie", c);
    }
    req.body(Body::from(body.to_vec())).unwrap()
}

/// A signed JSON request keeping the response headers.
pub async fn fetch(b: &Browser, method: &str, path: &str, body: Option<&Value>) -> Res {
    let body = body.map(|v| v.to_string()).unwrap_or_default();
    send(&b.app, signed(b, method, path, body.as_bytes(), "application/json")).await
}

/// An unauthenticated request from a fresh address.
pub async fn anon(app: &Router, method: &str, path: &str, body: &[u8], content_type: &str) -> Res {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", content_type)
        .header("user-agent", "test-browser/1.0")
        .header("x-forwarded-for", random_ip())
        .body(Body::from(body.to_vec()))
        .unwrap();
    send(app, req).await
}

/// A server fault: a 500 (an `internal` error or a panic) or any other 5xx without its own error code. A
/// 502/503/504 naming why (an outside service did not answer: `fx_unavailable`, `asp_error`) is not one.
pub fn server_fault(r: &Res) -> bool {
    r.status == StatusCode::INTERNAL_SERVER_ERROR
        || (r.status.is_server_error() && r.json["error"].as_str().is_none_or(|c| c == "internal"))
}

/// A response body lowercased for the leak scan, with long random runs (tokens, secrets, ids) blanked: a fresh API
/// token can contain "sqlx" by chance, a database message never hides inside a 24-character run.
pub fn scannable(text: &str) -> String {
    let (mut out, mut run) = (String::with_capacity(text.len()), String::new());
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            run.push(c);
            continue;
        }
        out.push_str(if run.len() >= 24 { "*" } else { &run });
        run.clear();
        out.push(c);
    }
    out.pop();
    out.to_ascii_lowercase()
}

/// Never a server error, a panic or database/internal details in the body.
#[track_caller]
pub fn assert_clean(what: &str, r: &Res) {
    assert!(!server_fault(r), "{what} → {}: {}", r.status, r.text());
    let lower = scannable(&r.text());
    for leak in ["sqlx", "sqlstate", "syntax error at", "database:", "panicked at", "relation \"", "pg_catalog"] {
        assert!(!lower.contains(leak), "{what} leaks {leak:?}: {}", r.text());
    }
}

// ---------------------------------------------------------------------------------------------------------
// Test world: an app with a fake mail server, owners and members
// ---------------------------------------------------------------------------------------------------------

pub struct World {
    pub app: Router,
    pub db: PgPool,
    pub inbox: Inbox,
    pub run: String,
}

/// The app on the test database with SMTP on (verification is marked in the database); `None` when
/// `DATABASE_URL_TEST` is unset.
pub async fn world() -> Option<World> {
    world_with(|_| {}).await
}

pub async fn world_with(edit: impl FnOnce(&mut fiscenvo::config::Config)) -> Option<World> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    edit(&mut cfg);
    let app = app(AppState::new(db.clone(), cfg));
    Some(World { app, db, inbox, run: crypto::hex(&crypto::random_bytes::<4>()) })
}

pub fn profile(name: &str) -> Value {
    json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1234567", "legal_id_authority": "Dubai DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "Sheikh Zayed Road", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    })
}

impl World {
    /// A registered user with TOTP and a verified address.
    pub async fn user(&self, name: &str) -> (Browser, String) {
        let email = format!("{}-{}@sweep.ae", name.to_lowercase(), self.run);
        let mut b = Browser::new(&self.app);
        b.register(name, &email, PW).await;
        sqlx::query("UPDATE users SET email_verified_at = now() WHERE email = $1")
            .bind(&email)
            .execute(&self.db)
            .await
            .unwrap();
        (b, email)
    }

    /// A user owning a new company; returns the browser and the company id.
    pub async fn owner(&self, name: &str, company: &str) -> (Browser, String) {
        let (mut b, _) = self.user(name).await;
        let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile(company) }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        (b, cid)
    }

    /// A member of `cid` with `role`, invited by `owner`; returns the browser and the user id.
    pub async fn member(&self, owner: &mut Browser, cid: &str, name: &str, role: &str) -> (Browser, String) {
        let (mut b, email) = self.user(name).await;
        let invite = owner
            .ok("POST", &format!("/api/companies/{cid}/invitations"), Some(json!({ "email": email, "role": role })))
            .await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        let uid = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
        (b, uid)
    }
}

// ---------------------------------------------------------------------------------------------------------
// Route inventory
// ---------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Route {
    /// The path template as axum sees it, e.g. `/api/companies/{cid}/invoices/{id}`.
    pub path: String,
    pub method: &'static str,
    pub file: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Public,
    Session,
    Company,
    Record,
}

/// Files whose routes are not part of `fiscenvo::app` (the LAN certificate helper is its own listener).
const OTHER_ROUTERS: &[&str] = &["local/lan.rs"];

/// Routes reachable without a session. Everything else must answer 401 to a request without one.
pub const PUBLIC: &[&str] = &[
    "/api/health",
    "/api/seal-key",
    "/api/auth/dbsc/register",
    "/api/auth/dbsc/refresh",
    "/api/local",
    "/api/auth/register",
    "/api/auth/login",
    "/api/auth/recover",
    "/api/auth/forgot",
    "/api/auth/reset",
    "/api/auth/verify-email",
    "/api/auth/passkey/options",
    "/api/auth/passkey/login",
    "/api/invitations/preview",
    "/api/share/{id}",
    "/api/portal/{id}",
    "/api/portal/{id}/files/{doc}",
    "/api/portal/{id}/quotes/{quote}",
    "/api/supplier-portal/{id}",
    "/api/supplier-portal/{id}/orders/{po}",
    "/api/supplier-portal/{id}/invoices",
    "/api/careers/{id}",
    "/api/careers/{id}/apply",
    "/api/file-links/{id}",
    "/api/file-links/{id}/items/{item}",
    "/api/file-links/{id}/accept",
    "/api/file-links/{id}/uaepass",
    "/api/file-links/{id}/upload",
    "/api/pay/{install}/{invoice}/{token}",
    "/api/inbound/{token}",
    "/api/plugin-hooks/{install}/{name}/{secret}",
    "/api/einvoice-hooks/flick/{id}/{secret}",
    "/api/einvoice-hooks/acube/{id}/{secret}",
    "/api/messengers/telegram",
    "/api/messengers/telegram/{bot}",
    "/api/messengers/whatsapp",
    "/api/messengers/whatsapp/{bot}",
    "/api/calls/stream/{id}",
    "/api/calls/status/{id}",
    "/api/calls/amd/{id}",
    "/api/oauth/client",
    "/.well-known/oauth-authorization-server",
    "/.well-known/openid-configuration",
    "/.well-known/oauth-protected-resource",
    "/.well-known/oauth-protected-resource/mcp",
    "/oauth/register",
    "/oauth/token",
    "/oauth/revoke",
    "/mcp",
];

pub fn class(path: &str) -> Class {
    if PUBLIC.contains(&path) {
        Class::Public
    } else if let Some(tail) = path.strip_prefix("/api/companies/{cid}") {
        if tail.contains('{') { Class::Record } else { Class::Company }
    } else {
        Class::Session
    }
}

/// Every `.route(…)` in the server source outside test modules, one entry per method. Paths are literals,
/// `format!` strings or variables declared as `let p = "…"` in the same file (as `access.rs` scans them).
pub fn inventory() -> Vec<Route> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src.clone()];
    let mut out = Vec::new();
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            stack.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if p.extension().is_none_or(|x| x != "rs") || OTHER_ROUTERS.contains(&rel.as_str()) {
            continue;
        }
        let full = std::fs::read_to_string(&p).unwrap();
        let text = &full[..full.find("#[cfg(test)]\nmod tests").unwrap_or(full.len())];
        for (at, _) in text.match_indices(".route(") {
            let start = at + ".route(".len();
            let (mut depth, mut end) = (1, start);
            for (i, c) in text[start..].char_indices() {
                depth += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                if depth == 0 {
                    end = start + i;
                    break;
                }
            }
            let call = text[start..end].trim_start();
            let (raw, rest, format) = if let Some(s) = call.strip_prefix('"') {
                let q = s.find('"').unwrap();
                (s[..q].to_string(), &s[q + 1..], false)
            } else if let Some(s) = call.strip_prefix("&format!(\"") {
                let q = s.find('"').unwrap();
                (s[..q].to_string(), &s[q + 1..], true)
            } else {
                let ident: String =
                    call.trim_start_matches('&').chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                let rest = &call[call.find(&ident).unwrap() + ident.len()..];
                (format!("{{{ident}}}"), rest, true)
            };
            // Variables (`{p}` in a format string, or the bare identifier) are `let x = "…"` before the route.
            let resolve = |name: &str| -> String {
                let decl = format!("let {name} = \"");
                let pos = text[..at].rfind(&decl).unwrap_or_else(|| panic!("{rel}: no `let {name} = \"…\"`"));
                let s = &text[pos + decl.len()..];
                s[..s.find('"').unwrap()].to_string()
            };
            let path = if format {
                let mut path = String::new();
                let mut s = raw.as_str();
                while let Some(i) = s.find('{') {
                    path += &s[..i];
                    if s[i..].starts_with("{{") {
                        let j = s[i..].find("}}").unwrap();
                        path += &s[i + 1..i + j + 1];
                        s = &s[i + j + 2..];
                    } else {
                        let j = s[i..].find('}').unwrap();
                        path += &resolve(&s[i + 1..i + j]);
                        s = &s[i + j + 1..];
                    }
                }
                path + s
            } else {
                raw
            };
            if path == "/api/{*rest}" {
                continue; // the 404 catch-all
            }
            let bytes = rest.as_bytes();
            for m in ["get", "post", "put", "patch", "delete", "any"] {
                for (i, _) in rest.match_indices(&format!("{m}(")) {
                    if i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
                        let method = match m {
                            "get" => "GET",
                            "post" => "POST",
                            "put" => "PUT",
                            "patch" => "PATCH",
                            "delete" => "DELETE",
                            _ => panic!("{rel}: {path} uses any(); list its methods"),
                        };
                        out.push(Route { path: path.clone(), method, file: rel.clone() });
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The tail of a company route template after `/api/companies/{cid}/`.
pub fn tail(path: &str) -> &str {
    path.strip_prefix("/api/companies/{cid}").unwrap_or(path).trim_start_matches('/')
}

#[test]
fn route_inventory() {
    let routes = inventory();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for r in &routes {
        *counts.entry(format!("{:?}", class(&r.path))).or_default() += 1;
    }
    eprintln!("route inventory: {} route-methods {counts:?}", routes.len());
    assert!(routes.len() > 650, "found only {} routes: the scanner broke", routes.len());
    // The public list holds no stale entries.
    for p in PUBLIC {
        assert!(routes.iter().any(|r| r.path == *p), "PUBLIC lists {p}, which no longer exists");
    }
    // Every company route is in the access map (as access.rs checks), so restricted members are covered.
    for r in routes.iter().filter(|r| matches!(class(&r.path), Class::Company | Class::Record)) {
        let write = r.method != "GET";
        assert!(fiscenvo::access::route_scope(write, tail(&r.path)).is_some(), "{} {} has no area", r.method, r.path);
    }
    // Every path parameter resolves to a seeded record or a fixed value: a route added without one fails here.
    let ids = Ids::placeholder();
    for r in &routes {
        if class(&r.path) == Class::Public {
            assert!(
                public::CASES.iter().any(|c| c.0 == r.path),
                "public route {} has no case in public::CASES",
                r.path
            );
            continue;
        }
        if let Err(e) = ids.fill(&r.path, "cid") {
            panic!("{} {} ({}): {e}", r.method, r.path, r.file);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Seeded records: one of every kind in a company, and the path parameter values that reach them
// ---------------------------------------------------------------------------------------------------------

/// Values for path parameters, keyed by the template prefix before the parameter (`invoices/` → an invoice,
/// `invoices/{id}/payments/` → a payment of that invoice; session routes drop `/api/`).
pub struct Ids(pub HashMap<String, String>);

/// Parameters that are not record ids: fixed values every company has.
const FIXED: &[(&str, &str)] = &[
    ("filings/", "vat"),
    ("filings/{kind}/", "2026-07-01"),
    ("filings/ct/", "2026-01-01"),
    ("history/", "invoices"),
    ("tax-settings/holidays/", "2027-03-09"),
    ("expenses/{id}/attachments/", "1"),
    ("trash/", "customer"),
    ("custom-fields/values/", "customer"),
    ("export/", "customers.csv"),
    ("messengers/bots/", "telegram"),
    ("migrate/apps/", "xero"),
    ("stock/counts/{id}/", "submit"),
    ("stock/transfers/{id}/", "cancel"),
    ("plugins/{id}/actions/", "send"),
    ("backup/jobs/{id}/parts/", "1"),
    // Not a valid LEI: the lookup is refused before it would call GLEIF.
    ("lookup/lei/", "5493001KJTIIGC8Y1R13"),
    ("reports/vat-registers/", "exports"),
    ("filings/vat/", "2026-07-01"),
    // Closing the books to before anything the seed records (`closing.rs`).
    ("close/", "2025-12-31"),
    ("cheques/{id}/", "deposit"),
    ("aml/cases/", "00000000-0000-0000-0000-000000000000"),
    ("aml/transfers/", "00000000-0000-0000-0000-000000000000"),
    ("registers/shareholders/", "00000000-0000-0000-0000-000000000000"),
    ("review/", "invoice"),
    ("review/{kind}/", "00000000-0000-0000-0000-000000000000"),
    ("screening/hits/", "00000000-0000-0000-0000-000000000000"),
    // A retention release or write-off of an invoice (B151): none on the seeded invoice, so any id is not found.
    ("invoices/{id}/retention/", "00000000-0000-0000-0000-000000000000"),
    // An account's sub-type (B114): the bank account every chart has.
    ("ledger/accounts/", "1010"),
];

/// Record kinds this sweep cannot create without an outside service (a bank bridge, Twilio, a CRM, a
/// payment provider, a messenger, an AI model, a WebAuthn authenticator): checked with a random id only.
pub const UNSEEDED: &[&str] = &[
    "auth/passkeys/",
    "bank-feeds/",
    "calls/",
    "chats/",
    "chats/{id}/actions/",
    "crm/import/jobs/",
    "hooks/",
    // Another user's key reads as one never sent (tests/integration.rs).
    "idempotency/",
    "invoices/{id}/refunds/",
    "invoices/{id}/write-offs/",
    "messengers/links/",
    "migrate/",
    "notifications/",
    "outreach/targets/",
    "outreach/messages/",
    "plugins/",
    "webhooks/{id}/deliveries/",
    "attendance/me/leave/",
    "attendance/leave/",
    "attendance/timesheets/",
    "stock/assemblies/",
    "stock/landed-costs/",
    // A voluntary disclosure needs a filed return (tests/fta_gaps.rs checks its cross-company access).
    "disclosures/",
    // Direct debits need a bank bridge (tests/direct_debits.rs checks another company's ids).
    "direct-debits/collections/",
    "direct-debits/mandates/",
];

/// Every key the routes need (`route_inventory` checks this list against the source).
pub const KEYS: &[&str] = &[
    "aml/cases/",
    "aml/transfers/",
    "attendance/leave/",
    "attendance/me/leave/",
    "attendance/people/",
    "attendance/shifts/",
    "attendance/timesheets/",
    "auth/passkeys/",
    "auth/sessions/",
    "automation-rules/",
    "backup/jobs/",
    "backup/jobs/{id}/parts/",
    "bank-feeds/",
    "bank/accounts/",
    "bank/facilities/",
    "bank/cheque-books/",
    "bank/imports/",
    "bank/reconciliations/",
    "bank/rules/",
    "bank/transactions/",
    "budgets/",
    "calls/",
    "close/",
    "chats/",
    "chats/{id}/actions/",
    "cheques/",
    "cheques/{id}/",
    "claims/",
    "claims/{id}/receipts/",
    "contracts/",
    "crm/deals/",
    "crm/import/jobs/",
    "crm/notes/",
    "crm/tasks/",
    "custom-fields/values/",
    "custom-fields/values/{object}/",
    "custom-reports/",
    "customers/",
    "delivery-notes/",
    "dimensions/",
    "direct-debits/collections/",
    "direct-debits/mandates/",
    "disclosures/",
    "do-not-call/",
    "documents/",
    "einvoicing/changes/",
    "employees/",
    "expenses/",
    "expenses/{id}/payments/",
    "expenses/{id}/attachments/",
    "export/",
    "files/",
    "files/folders/",
    "files/links/",
    "filings/",
    "filings/ct/",
    "filings/vat/",
    "filings/{kind}/",
    "groups/",
    "groups/{id}/intercompany/",
    "history/",
    "history/{kind}/",
    "hooks/",
    "idempotency/",
    "inbound/",
    "invitations/",
    "invoices/",
    "invoices/{id}/payments/",
    "invoices/{id}/refunds/",
    "invoices/{id}/retention/",
    "invoices/{id}/write-offs/",
    "items/",
    "items/{id}/movements/",
    "opening-items/",
    "price-lists/",
    "ledger/accounts/",
    "ledger/leases/",
    "ledger/fixed-assets/",
    "ledger/fx-revaluations/",
    "ledger/journals/",
    "ledger/forecast-items/",
    "ledger/recurring-journals/",
    "lookup/lei/",
    "members/",
    "messengers/bots/",
    "messengers/links/",
    "migrate/",
    "migrate/apps/",
    "notifications/",
    "outreach/campaigns/",
    "outreach/contacts/",
    "outreach/messages/",
    "outreach/targets/",
    "payment-batches/",
    "payroll/loans/",
    "payroll/runs/",
    "payroll/runs/{id}/payslips/",
    "people/",
    "people/documents/",
    "people/me/certificates/",
    "people/me/documents/",
    "people/me/payslips/",
    "people/{id}/certificates/",
    "plugins/",
    "plugins/{id}/actions/",
    "pos/sales/",
    "pos/sessions/",
    "projects/",
    "purchase-orders/",
    "purchase-orders/{id}/bills/",
    "quotes/",
    "recruitment/applicants/",
    "recruitment/jobs/",
    "recurring/",
    "recurring-bills/",
    "registers/shareholders/",
    "report-packs/",
    "reports/vat-registers/",
    "review/",
    "review/{kind}/",
    "sales-orders/",
    "screening/hits/",
    "shares/",
    "stock/assemblies/",
    "stock/counts/",
    "stock/counts/{id}/",
    "stock/landed-costs/",
    "stock/locations/",
    "stock/transfers/",
    "stock/transfers/{id}/",
    "suppliers/",
    "suppliers/{id}/checks/",
    "tax-account/entries/",
    "tax-settings/holidays/",
    "time-entries/",
    "tokens/",
    "trash/",
    "trash/{kind}/",
    "webhooks/",
    "webhooks/{id}/deliveries/",
];

impl Ids {
    /// Every key with a dummy value: enough to check coverage without a database.
    pub fn placeholder() -> Self {
        Self(KEYS.iter().map(|k| (k.to_string(), uuid::Uuid::nil().to_string())).collect())
    }

    /// The concrete path for a template, with `cid` for `{cid}`.
    pub fn fill(&self, template: &str, cid: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut s = template;
        while let Some(i) = s.find('{') {
            out += &s[..i];
            let j = s[i..].find('}').unwrap();
            let name = &s[i + 1..i + j];
            if name == "cid" {
                out += cid;
            } else {
                let prefix = &template[..template.len() - s.len() + i];
                let key = prefix
                    .strip_prefix("/api/companies/{cid}/")
                    .or_else(|| prefix.strip_prefix("/api/"))
                    .unwrap_or(prefix);
                out +=
                    self.0.get(key).ok_or_else(|| format!("no value for {{{name}}} (key {key:?}): add it to KEYS"))?;
            }
            s = &s[i + j + 1..];
        }
        Ok(out + s)
    }
}

/// The `id` of a created record: at the top level or in its one wrapping object (`{endpoint: {id}}`).
pub fn id_of(v: &Value) -> String {
    v["id"]
        .as_str()
        .or_else(|| v.as_object()?.values().find_map(|x| x["id"].as_str()))
        .unwrap_or_else(|| panic!("no id in {v}"))
        .to_string()
}

/// A company with one record of every kind the sweep can create, each carrying `marker` in its text so a
/// response that shows it to someone else is caught. Returns the ids and the create bodies used (for the
/// injection sweep: `(method, template tail, body)`).
pub struct Seeded {
    pub ids: Ids,
    pub bodies: Vec<(&'static str, String, Value)>,
    /// Keys that got a real record.
    pub real: Vec<String>,
}

pub async fn seed(w: &World, b: &mut Browser, cid: &str, marker: &str) -> Seeded {
    let base = format!("/api/companies/{cid}");
    let mut ids: HashMap<String, String> = FIXED.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let mut bodies: Vec<(&'static str, String, Value)> = Vec::new();
    let url = |t: &str| format!("{base}/{t}");
    macro_rules! post {
        ($tail:expr, $body:expr) => {{
            let (tail, body): (String, Value) = ($tail.to_string(), $body);
            let r = b.ok("POST", &url(&tail), Some(body.clone())).await;
            bodies.push(("POST", tail, body));
            r
        }};
    }
    let m = marker;
    let addr = json!({ "street": format!("{m} street"), "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" });
    ids.insert(
        "auth/sessions/".into(),
        b.ok("GET", "/api/auth/sessions", None).await[0]["id"].as_str().unwrap().to_string(),
    );
    ids.insert("members/".into(), b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string());
    b.ok("PUT", &url("ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;

    let customer = post!(
        "customers",
        json!({ "kind": "business", "name": format!("{m} Oasis"), "legal_name": format!("{m} Oasis LLC"),
                "trn": "100765432100003", "email": "buyer@oasis.ae", "phone": "+971 50 123 4567", "address": addr,
                "einvoicing_status": "on_peppol", "foreign_tax_id": "OM1100123456",
                "designated_zone": format!("{m} zone"), "trn_verified_on": "2026-01-02",
                "free_zone_person": true, "beneficial_recipient": true, "reseller_evidence": format!("{m} resale declaration"),
                "rc_declarations": [{ "goods_types": ["DL8.48.8.2"], "received_on": "2026-01-02", "valid_until": "2027-12-31" }],
                "ship_to": [{ "party_name": format!("{m} site"), "party_id": "100222333400003",
                              "address": { "street": format!("{m} yard"), "city": "Sharjah", "emirate": "SHJ", "country": "AE" } }] })
    );
    let cust = id_of(&customer);
    ids.insert("customers/".into(), cust.clone());
    ids.insert("outreach/contacts/".into(), cust.clone());
    ids.insert("custom-fields/values/{object}/".into(), cust.clone());
    let item = post!(
        "items",
        json!({ "name": format!("{m} Paper A4"), "sku": "PA4", "item_type": "G", "unit_code": "H87", "price": "25",
                "hs_code": "480256", "cost": "10", "track_stock": true, "tax_category": "S", "description": format!("{m} item") })
    );
    let paper = id_of(&item);
    ids.insert("items/".into(), paper.clone());
    let opened = post!(
        format!("items/{paper}/movements"),
        json!({ "kind": "opening", "date": "2026-10-01", "quantity": "100", "unit_cost": "10" })
    );
    ids.insert("items/{id}/movements/".into(), opened["movements"][0]["source_id"].as_str().unwrap().to_string());
    let shop = post!("stock/locations", json!({ "name": format!("{m} shop"), "code": "DXB" }));
    ids.insert("stock/locations/".into(), id_of(&shop));
    let main = b.ok("GET", &url("stock/locations"), None).await["default_location_id"].as_str().unwrap().to_string();
    let transfer = post!(
        "stock/transfers",
        json!({ "from_location_id": main, "to_location_id": id_of(&shop), "lines": [{ "item_id": paper, "quantity": "3" }],
                "note": format!("{m} transfer") })
    );
    ids.insert("stock/transfers/".into(), id_of(&transfer));
    let count = post!("stock/counts", json!({ "location_id": main, "date": "2026-11-15" }));
    ids.insert("stock/counts/".into(), id_of(&count));

    let line = json!([{ "description": format!("{m} consulting"), "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": "1000", "tax_category": "S" }]);
    // With a discount on the whole document and the reason for its date (E-INVOICING.md), so they are swept too.
    let invoice = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2026-12-01", "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000", "lines": line, "note": format!("{m} note"),
                          "adjustments": [{ "percent": "5", "reason": format!("{m} discount"), "tax_category": "S" }],
                          "issue_date_reason": format!("{m} issued on paper") });
    let inv = id_of(&post!("invoices", invoice.clone()));
    let issued = b.ok("POST", &url(&format!("invoices/{inv}/issue")), None).await;
    let paid = post!(
        format!("invoices/{inv}/payments"),
        json!({ "date": "2026-12-05", "amount": "100", "method": "30", "reference": format!("{m} pay") })
    );
    let _ = issued;
    ids.insert("invoices/".into(), inv.clone());
    ids.insert("history/{kind}/".into(), inv.clone());
    ids.insert("invoices/{id}/payments/".into(), paid["payments"][0]["id"].as_str().unwrap().to_string());
    let share = b.ok("POST", &url(&format!("invoices/{inv}/share")), None).await;
    ids.insert("shares/".into(), id_of(&share));
    // Receivables follow-up (docs/STATEMENTS.md): a statement emailed, a run, a WhatsApp send, a reminder pause.
    post!(
        format!("customers/{cust}/statement/email"),
        json!({ "from": "2026-11-01", "until": "2026-12-31", "type": "open", "message": format!("{m} statement") })
    );
    post!(
        "statements/email",
        json!({ "customer_ids": [cust], "filter": "all", "from": "2026-11-01", "until": "2026-12-31", "type": "activity",
                "message": format!("{m} run") })
    );
    // A virtual account needs a bank bridge, which this world has not: its bodies are swept all the same (refused, never
    // a server error; docs/VIRTUAL-ACCOUNTS.md).
    bodies.push(("POST", format!("customers/{cust}/virtual-account"), json!({ "bank_account_id": cust })));
    bodies.push((
        "POST",
        format!("customers/{cust}/virtual-account/statement"),
        json!({ "from": "2026-12-01", "to": "2026-12-01", "save": true }),
    ));
    b.ok("POST", &url(&format!("invoices/{inv}/whatsapp")), None).await; // no body
    let pause = json!({ "pause": { "until": "2027-01-31", "reason": format!("{m} disputed") } });
    b.ok("PUT", &url(&format!("invoices/{inv}/reminders")), Some(pause.clone())).await;
    bodies.push(("PUT", format!("invoices/{inv}/reminders"), pause));
    // E-invoices handed over in bulk, through the built-in sandbox (nothing leaves).
    b.ok("PUT", &url("einvoicing"), Some(json!({ "provider": "sandbox" }))).await;
    post!("einvoices/submit", json!({ "ids": [inv] }));
    ids.insert("quotes/".into(), id_of(&post!("quotes", invoice.clone())));
    ids.insert(
        "recurring/".into(),
        id_of(&post!("recurring", json!({ "template": invoice, "frequency": "monthly", "start_date": "2027-01-01" }))),
    );
    let order = post!(
        "sales-orders",
        json!({ "customer_id": cust, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [{ "item_id": paper, "description": format!("{m} paper"), "item_type": "G",
                "quantity": "2", "unit_code": "H87", "unit_price": "25", "tax_category": "S" }] })
    );
    ids.insert("sales-orders/".into(), id_of(&order));
    let note = post!(
        "delivery-notes",
        json!({ "customer_id": cust, "lines": [{ "description": format!("{m} samples"), "quantity": "1" }] })
    );
    ids.insert("delivery-notes/".into(), id_of(&note));
    let inbound = post!("inbound", json!({ "xml": "<nope/>", "filename": format!("{m}.xml") }));
    ids.insert("inbound/".into(), id_of(&inbound));
    // The e-invoicing profile, and a change of registered data (the address) recorded on it.
    let mandate = json!({ "phase": "auto", "revenue_aed": "1000", "revenue_year_end": "2025-12-31",
                          "evidence": format!("{m} audited statements"), "voluntary_from": "2026-07-01" });
    b.ok("PUT", &url("einvoicing/profile"), Some(mandate.clone())).await;
    bodies.push(("PUT", "einvoicing/profile".into(), mandate));
    let mut company = b.ok("GET", &base, None).await["profile"].clone();
    company["address"]["street"] = json!(format!("{m} Road"));
    b.ok("PUT", &base, Some(json!({ "profile": company }))).await;
    let change = first_id(&b.ok("GET", &url("einvoicing/profile"), None).await["profile"]["changes"]);
    let told =
        json!({ "fta_confirmed_on": fiscenvo::invoices::today().to_string(), "evidence": format!("{m} letter") });
    b.ok("PUT", &url(&format!("einvoicing/changes/{change}")), Some(told.clone())).await;
    bodies.push(("PUT", format!("einvoicing/changes/{change}"), told));
    ids.insert("einvoicing/changes/".into(), change);

    let supplier = post!(
        "suppliers",
        json!({ "name": format!("{m} Gulf Paper"), "trn": "100222333444003", "email": "ap@gulfpaper.ae",
                "iban": "AE58 0260 0010 1533 3439 201", "bic": "ebiLAEAD", "einvoicing_since": "2027-07-01",
                "address": { "street": format!("{m} Al Quoz"), "city": "Dubai", "emirate": "DXB", "country": "AE" },
                "offices": [{ "label": format!("{m} Jebel Ali"), "address": { "street": "JAFZA", "city": "Dubai", "emirate": "DXB", "country": "AE" } }],
                "licence": { "number": "CN-1", "activities": format!("{m} paper") },
                "representative": { "name": format!("{m} Omar"), "id_type": "passport", "id_number": "P123" },
                "outsourcing": { "ct_trn": "100222333444003", "fte": "2.5", "supervised": true } })
    );
    let sid = id_of(&supplier);
    ids.insert("suppliers/".into(), sid.clone());
    // A check of it (FTA Decision 13/2026), whose evidence and history are its company's only.
    let check = post!(
        format!("suppliers/{sid}/checks"),
        json!({ "performed_on": "2026-10-01", "person": "legal", "incorporation": true, "identity_document": true,
                "premises": "visit", "premises_fit": true, "risk_volume": true, "risk_explanation": format!("{m} seasonal"),
                "notes": format!("{m} visited") })
    );
    ids.insert("suppliers/{id}/checks/".into(), id_of(&check));
    let expense = post!(
        "expenses",
        json!({ "date": "2026-11-20", "supplier_name": format!("{m} DEWA"), "document_number": "DW-1",
                "description": format!("{m} electricity"), "category": "utilities", "currency": "AED", "net_amount": "1000",
                "vat_amount": "50", "treatment": "standard", "due_date": "2026-12-20", "intended_payment_method": "cheque" })
    );
    let exp = id_of(&expense);
    ids.insert("expenses/".into(), exp.clone());
    // A bill paid in part: its payment record (B006).
    let paid_bill = post!(
        format!("expenses/{exp}/payments"),
        json!({ "date": "2026-11-25", "amount": "100", "reference": format!("{m} cheque 17") })
    );
    ids.insert("expenses/{id}/payments/".into(), paid_bill["payments"][0]["id"].as_str().unwrap().to_string());
    // The supplier wrote the rest off (B040, Decree-Law Art. 64(2)).
    post!(format!("expenses/{exp}/bad-debt-notice"), json!({ "date": "2027-06-01", "amount": "100" }));
    let po = post!(
        "purchase-orders",
        json!({ "supplier": { "name": format!("{m} Gulf Office Supplies LLC"), "trn": "100222333444003", "email": "po@gulf.ae" },
                "issue_date": "2026-12-01", "expected_date": "2026-12-15", "currency": "AED",
                "lines": [{ "item_id": paper, "description": format!("{m} paper"), "quantity": "10", "unit_code": "H87",
                            "unit_price": "10", "tax_category": "S" }] })
    );
    ids.insert("purchase-orders/".into(), id_of(&po));
    // Billed for more than was ordered: a bill held by the order's matching (B089).
    b.ok("POST", &url(&format!("purchase-orders/{}/mark-sent", id_of(&po))), None).await;
    let billed = post!(
        format!("purchase-orders/{}/bill", id_of(&po)),
        json!({ "date": "2026-12-03", "document_number": format!("{m}-PB1"), "lines": [{ "line": 0, "quantity": "11" }] })
    );
    ids.insert("purchase-orders/{id}/bills/".into(), billed["expense"]["id"].as_str().unwrap().to_string());
    // Recurring bills and journals (B090).
    let bill = json!({ "supplier_name": format!("{m} Marina Towers"), "description": format!("{m} office rent"), "category": "rent",
                       "currency": "AED", "net_amount": "10000", "vat_amount": "500", "treatment": "standard" });
    let rb = post!("recurring-bills", json!({ "frequency": "monthly", "start_date": "2027-01-01", "bill": bill }));
    ids.insert("recurring-bills/".into(), id_of(&rb));
    let rj = post!(
        "ledger/recurring-journals",
        json!({ "frequency": "monthly", "start_date": "2027-01-31", "reverse": true, "journal": { "memo": format!("{m} accrual"),
                "lines": [{ "account": "6100", "debit": "100", "credit": "0" }, { "account": "2500", "debit": "0", "credit": "100" }] } })
    );
    ids.insert("ledger/recurring-journals/".into(), id_of(&rj));
    let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    let pdf = format!(
        "data:application/pdf;base64,{}",
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF"
        )
    );
    ids.insert("documents/".into(), id_of(&post!("documents", json!({ "filename": format!("{m}.png"), "file": png }))));
    let folder = post!("files/folders", json!({ "name": format!("{m} Finance"), "retention_years": 5 }));
    ids.insert("files/folders/".into(), id_of(&folder));
    let file = post!(
        "files",
        json!({ "folder_id": id_of(&folder), "filename": format!("{m}.pdf"), "file": pdf, "tags": [m],
                "links": [{ "kind": "customer", "id": cust }] })
    );
    let fid = id_of(&file);
    ids.insert("files/".into(), fid.clone());
    let link = post!(format!("files/{fid}/share"), json!({ "days": 7, "password": "harbour-2026" }));
    ids.insert("files/links/".into(), id_of(&link));
    ids.insert(
        "contracts/".into(),
        id_of(&post!("contracts", json!({ "file": pdf, "filename": format!("{m}.pdf"), "customer_id": cust }))),
    );

    let journal = post!(
        "ledger/journals",
        json!({ "date": "2026-10-01", "memo": format!("{m} opening"),
                "lines": [{ "account": "1010", "debit": "200000" }, { "account": "3000", "credit": "200000" }] })
    );
    ids.insert("ledger/journals/".into(), id_of(&journal));
    // A price list (B153) and a forecast what-if item (B152).
    ids.insert(
        "price-lists/".into(),
        id_of(&post!(
            "price-lists",
            json!({ "name": format!("{m} trade"), "percent": "-10",
                                            "items": [{ "item_id": paper, "min_quantity": "10", "price": "20" }] })
        )),
    );
    ids.insert(
        "ledger/forecast-items/".into(),
        id_of(&post!(
            "ledger/forecast-items",
            json!({ "date": "2026-12-20", "amount": "-500", "description": format!("{m} rent") })
        )),
    );
    // Open items at that opening (docs/MIGRATION.md): previewed only, so the seeded books stay as they are.
    post!(
        "opening-items/preview",
        json!({ "cutover": "2026-10-01", "kind": "invoices", "vat": "included",
                "rows": [{ "number": format!("{m}-OPEN-1"), "date": "2026-09-01", "due_date": "2026-10-01",
                           "contact": format!("{m} Oasis"), "trn": "100765432100003", "open": "100" }] })
    );
    ids.insert("opening-items/".into(), ids["invoices/"].clone());
    let asset = post!(
        "ledger/fixed-assets",
        json!({ "name": format!("{m} van"), "acquired": "2026-10-10", "cost": "60000", "residual": "0", "useful_life_months": 60 })
    );
    ids.insert("ledger/fixed-assets/".into(), id_of(&asset));
    b.ok("PUT", &url("ledger/settings"), Some(json!({"framework":"ifrs"}))).await;
    post!(
        "ledger/asset-classes",
        json!({"name":format!("{m} assets"),"cost_account":"1500","accumulated_account":"1590","expense_account":"7200","useful_life_months":48})
    );
    let lease = post!(
        "ledger/leases",
        json!({"name":format!("{m} office"),"start":"2026-01-01","payment":"1000","annual_rate":"5","term_months":24})
    );
    ids.insert("ledger/leases/".into(), id_of(&lease));
    // A revaluation run (no foreign-currency balances yet: it restates nothing).
    let run = post!("ledger/fx-revaluations", json!({ "date": "2026-10-31" }));
    ids.insert("ledger/fx-revaluations/".into(), id_of(&run));
    let budget =
        post!("budgets", json!({ "name": format!("{m} plan"), "start": "2026-01-01", "from_actuals_percent": "10" }));
    ids.insert("budgets/".into(), id_of(&budget));
    // A tracking dimension (B115): another company's id answers 404 on its update and its reports.
    let dimension =
        post!("dimensions", json!({ "name": format!("{m} branch"), "values": [{ "name": format!("{m} Dubai") }] }));
    ids.insert("dimensions/".into(), id_of(&dimension));
    let acc = post!(
        "bank/accounts",
        json!({ "name": format!("{m} current"), "iban": "AE950210000000693123456", "bic": "NBADAEAA", "opening_balance": "1000" })
    );
    let acc = id_of(&acc);
    ids.insert("bank/accounts/".into(), acc.clone());
    let rule = post!("bank/rules", json!({ "contains": format!("{m} salik"), "account": "6600", "auto": false }));
    ids.insert("bank/rules/".into(), id_of(&rule));
    let csv = format!(
        "Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n05/12/2026;\"{m} TT FROM OASIS\";R1;;1,050.00;2,050.00\n"
    );
    post!(format!("bank/accounts/{acc}/import"), json!({ "content": csv, "format": null, "filename": "statement" }));
    let imports = b.ok("GET", &url("bank/imports"), None).await;
    ids.insert("bank/imports/".into(), first_id(&imports));
    let txs = b.ok("GET", &url("bank/transactions"), None).await;
    ids.insert("bank/transactions/".into(), first_id(&txs));
    // A guarantee (B084) and a reconciliation signed off before the line above (B078: it locks nothing the sweep uses).
    let facility = post!(
        "bank/facilities",
        json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "performance", "name": format!("{m} bond"),
                "bank": format!("{m} bank"), "counterparty": format!("{m} beneficiary"), "amount": "50000",
                "start": "2026-06-01", "expiry": "2027-06-01", "margin_percent": "10" })
    );
    ids.insert("bank/facilities/".into(), id_of(&facility));
    let preview = b
        .ok("GET", &url(&format!("bank/accounts/{acc}/reconciliation?date=2026-12-01&statement_balance=0")), None)
        .await;
    let rec = post!(
        format!("bank/accounts/{acc}/reconciliations"),
        json!({ "date": "2026-12-01", "statement_balance": preview["expected"] })
    );
    ids.insert("bank/reconciliations/".into(), id_of(&rec));
    // A cheque book of the account and a security cheque held (posts nothing).
    let book = post!("bank/cheque-books", json!({ "account_id": acc, "first": "000100", "last": "000199" }));
    ids.insert("bank/cheque-books/".into(), id_of(&book));
    let cheque = post!(
        "cheques",
        json!({ "direction": "in", "number": "990001", "bank": "ADCB", "party": format!("{m} tenant"), "amount": "5000",
                "date": "2026-10-01", "cheque_date": "2026-12-31", "security": true })
    );
    ids.insert("cheques/".into(), id_of(&cheque));
    // A bill to pay from the supplier profile with an IBAN: due ahead of today (a payment date already passed is a
    // purchase paid then) and paid in a batch executed from today on.
    let ahead = |days| (fiscenvo::invoices::today() + time::Duration::days(days)).to_string();
    let bill = post!(
        "expenses",
        json!({ "date": "2026-11-21", "supplier_name": format!("{m} Gulf Paper"), "supplier_trn": "100222333444003",
                "document_number": "GP-1", "description": format!("{m} paper"), "category": "office", "currency": "AED",
                "net_amount": "200", "vat_amount": "10", "treatment": "standard", "paid_at": ahead(14),
                "payment_method": "bank_transfer" })
    );
    let batch = post!(
        "payment-batches",
        json!({ "account_id": acc, "expense_ids": [id_of(&bill)], "execution_date": ahead(6) })
    );
    ids.insert("payment-batches/".into(), id_of(&batch));

    let employee = post!(
        "employees",
        json!({ "name": format!("{m} Ravi"), "person_id": "12345678", "nationality": "IN", "designation": "Clerk",
                "joining_date": "2023-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
                "basic": "6000", "housing": "2000", "transport": "500", "other_allowances": "0" })
    );
    let emp = id_of(&employee);
    ids.insert("employees/".into(), emp.clone());
    ids.insert("attendance/people/".into(), emp.clone());
    ids.insert("payroll/runs/".into(), id_of(&post!("payroll/runs", json!({ "month": "2026-11" }))));
    ids.insert("payroll/runs/{id}/payslips/".into(), emp.clone());
    ids.insert("people/me/payslips/".into(), ids["payroll/runs/"].clone());
    post!(format!("people/{emp}/certificates"), json!({ "kind": "salary", "addressee": format!("{m} bank") }));
    let cert = first_id(&b.ok("GET", &url(&format!("people/{emp}/certificates")), None).await);
    ids.insert("people/{id}/certificates/".into(), cert.clone());
    ids.insert("people/me/certificates/".into(), cert);
    let loan = post!(
        "payroll/loans",
        json!({ "employee_id": emp, "kind": "advance", "date": "2026-11-20", "amount": "1500", "instalment": "500",
                "start_month": "2026-12", "note": format!("{m} school fees") })
    );
    ids.insert("payroll/loans/".into(), id_of(&loan));
    post!(
        "payroll/settlements",
        json!({ "employee_id": emp, "last_day": "2026-12-31", "reason": "resignation", "leave_days": "4", "ticket": "1200",
                "deductions": [{ "kind": "other", "amount": "100", "note": format!("{m} laptop charger") }] })
    );
    let shift = post!(
        "attendance/shifts",
        json!({ "employee_id": emp, "date": "2026-12-01", "punches": [{ "kind": "in", "at": "2026-12-01T08:00:00+04:00" }],
                "reason": format!("{m} badge reader down") })
    );
    ids.insert("attendance/shifts/".into(), id_of(&shift));
    let person = post!(
        "people",
        json!({ "name": format!("{m} Mona"), "nationality": "EG", "joining_date": "2027-02-01", "department": "Sales",
                "work_email": "mona@falcon.ae", "work_locations": [{ "from": "2027-02-01", "emirate": "DXB", "free_zone": true }],
                "pay": { "basic": "4500.50", "housing": "1000", "routing_code": "803320101", "iban": "AE070331234567890123456" } })
    );
    // The Corporate Tax participations register (CT Law Art. 23).
    let held = json!({ "participations": [{ "name": format!("{m} Gulf Holdings"), "country": "SA", "percent": "10",
                                            "issuer_ref": format!("{m}-1142"), "related_party": true,
                                            "acquired_on": "2025-01-01", "tax_rate": "20", "rights_5": true, "asset_test": true }] });
    b.ok("PUT", &url("ct-profile/participations"), Some(held.clone())).await;
    bodies.push(("PUT", "ct-profile/participations".into(), held));
    let pid = id_of(&person);
    ids.insert("people/".into(), pid.clone());
    let pdoc = post!(
        format!("people/{pid}/documents"),
        json!({ "kind": "passport", "number": format!("{m}A123"), "expires_on": "2030-01-01", "file": pdf })
    );
    let pdoc_id = pdoc["documents"][0]["id"].as_str().or(pdoc["id"].as_str()).unwrap().to_string();
    ids.insert("people/documents/".into(), pdoc_id.clone());
    ids.insert("people/me/documents/".into(), pdoc_id);
    let job = post!("recruitment/jobs", json!({ "title": format!("{m} sales executive"), "status": "open" }));
    ids.insert("recruitment/jobs/".into(), id_of(&job));
    let applicant = post!(
        "recruitment/applicants",
        json!({ "name": format!("{m} Hassan"), "job_id": id_of(&job), "cv": pdf, "cv_name": "cv.pdf" })
    );
    ids.insert("recruitment/applicants/".into(), id_of(&applicant));
    let claim = id_of(&post!("claims", json!({ "title": format!("{m} client visit") })));
    ids.insert("claims/".into(), claim.clone());
    let receipt = post!(
        format!("claims/{claim}/receipts"),
        json!({ "date": "2026-12-02", "supplier_name": format!("{m} taxi"), "amount": "105", "vat_amount": "5",
                "vat_document": "simplified", "category": "travel", "file": png })
    );
    ids.insert("claims/{id}/receipts/".into(), receipt["receipts"][0]["id"].as_str().unwrap().to_string());

    let deal =
        post!("crm/deals", json!({ "title": format!("{m} annual contract"), "customer_id": cust, "value": "48000" }));
    let deal = id_of(&deal);
    ids.insert("crm/deals/".into(), deal.clone());
    ids.insert(
        "crm/notes/".into(),
        id_of(&post!("crm/notes", json!({ "deal_id": deal, "text": format!("{m} called") }))),
    );
    ids.insert(
        "crm/tasks/".into(),
        id_of(&post!(
            "crm/tasks",
            json!({ "title": format!("{m} proposal"), "due_date": "2026-12-20", "customer_id": cust, "deal_id": deal })
        )),
    );
    post!("do-not-call", json!({ "phone": "+971 50 999 0000" }));
    ids.insert("do-not-call/".into(), first_id(&b.ok("GET", &url("do-not-call"), None).await));
    let member = b.ok("GET", &url("projects"), None).await["members"][0]["id"].clone();
    let project = post!(
        "projects",
        json!({ "name": format!("{m} website"), "customer_id": cust, "billing": "project_rate", "hourly_rate": "400",
                "members": [{ "user_id": member, "cost_rate": "150" }],
                "rd": { "council_ref": format!("{m} ERDC"), "approved_on": "2026-02-01" } })
    );
    let project = id_of(&project);
    ids.insert("projects/".into(), project.clone());
    let entry = post!(
        "time-entries",
        json!({ "project_id": project, "date": "2026-12-07", "minutes": 120, "task": "Design", "description": format!("{m} work") })
    );
    ids.insert("time-entries/".into(), id_of(&entry));
    let session = post!("pos/sessions", json!({ "float": "100", "device": "dev-A" }));
    ids.insert("pos/sessions/".into(), id_of(&session));
    let sale = post!(
        "pos/sales",
        json!({ "lines": [{ "item_id": paper, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "26.25" }], "device": "dev-A" })
    );
    ids.insert("pos/sales/".into(), id_of(&sale["document"]));
    let report = post!(
        "custom-reports",
        json!({ "name": format!("{m} by customer"), "source": "invoices", "group_by": "customer",
                "aggregates": [{ "func": "sum", "field": "net_aed" }] })
    );
    ids.insert("custom-reports/".into(), id_of(&report));
    let me = ids["members/"].clone();
    let rule = post!(
        "automation-rules",
        json!({ "name": format!("{m} gold customers"), "object": "customer", "event": "created", "conditions": [],
                "actions": [{ "kind": "notify", "members": [me], "text": format!("{m} new customer {{name}}") }] })
    );
    ids.insert("automation-rules/".into(), id_of(&rule));
    let pack = post!(
        "report-packs",
        json!({ "name": format!("{m} weekly"), "standard": ["vat_summary"], "period": "last_month",
                "schedule": { "every": "week", "weekday": 1 }, "members": [me], "formats": ["xlsx"] })
    );
    ids.insert("report-packs/".into(), id_of(&pack));
    let campaign = post!(
        "outreach/campaigns",
        json!({ "name": format!("{m} overdue"), "goal": "collect_overdue", "mode": "approve",
                "steps": [{ "channel": "email", "delay_days": 0 }], "language": "auto", "tone": "warm", "max_touches": 5,
                "send_from": 8, "send_until": 20 })
    );
    ids.insert("outreach/campaigns/".into(), id_of(&campaign));
    // An event the sweeps never cause (no calls without Twilio): no deliveries pile up in the shared test database,
    // where other tests count what `webhooks::deliver_due` sends.
    let hook = post!("webhooks", json!({ "url": "http://127.0.0.1:9/hook", "events": ["call.ended"] }));
    ids.insert("webhooks/".into(), id_of(&hook));
    let token = post!("tokens", json!({ "name": format!("{m} zapier"), "scope": "write", "expires_days": 30 }));
    ids.insert("tokens/".into(), id_of(&token));
    // A credit from before the app in the FTA account (B094).
    let account = post!(
        "tax-account/entries",
        json!({ "entry": "opening", "kind": "vat", "amount": "100", "on_date": "2026-01-10", "origin_end": "2025-12-31",
                "reference": format!("{m} ref") })
    );
    ids.insert("tax-account/entries/".into(), account["entries"][0]["id"].as_str().unwrap().to_string());
    let invite = post!("invitations", json!({ "email": format!("{}-x@sweep.ae", w.run), "role": "viewer" }));
    ids.insert("invitations/".into(), invite["invitation"]["id"].as_str().unwrap().to_string());
    let export = b
        .ok(
            "POST",
            &url("backup/export"),
            Some(json!({ "password": PW, "zip_password": "Tawny owl over the harbour 2026", "part_size_mb": 1 })),
        )
        .await;
    let job = id_of(&export);
    // The export runs in the background: wait so later fingerprints of the company are stable.
    for _ in 0..600 {
        let j = b.ok("GET", &url(&format!("backup/jobs/{job}")), None).await;
        if !["running", "checking", "restoring"].contains(&j["status"].as_str().unwrap()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    ids.insert("backup/jobs/".into(), job);
    let second = b.ok("POST", "/api/companies", Some(json!({ "profile": profile(&format!("{m} Two LLC")) }))).await;
    let group = json!({ "name": format!("{m} group"), "companies": [cid, id_of(&second["company"])] });
    let group = b.ok("POST", "/api/groups", Some(group)).await;
    ids.insert("groups/".into(), id_of(&group));
    ids.insert("groups/{id}/intercompany/".into(), ids["invoices/"].clone());
    // A deleted customer for the trash.
    let gone = post!(
        "customers",
        json!({ "kind": "individual", "name": format!("{m} walk-in"), "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
    );
    b.ok("DELETE", &url(&format!("customers/{}", id_of(&gone))), None).await;
    ids.insert("trash/{kind}/".into(), id_of(&gone));

    let real: Vec<String> = ids.keys().filter(|k| !FIXED.iter().any(|(f, _)| f == *k)).cloned().collect();
    for k in UNSEEDED {
        ids.entry(k.to_string()).or_insert_with(|| uuid::Uuid::new_v4().to_string());
    }
    let missing: Vec<&&str> = KEYS.iter().filter(|k| !ids.contains_key(**k)).collect();
    assert!(missing.is_empty(), "seed creates nothing for {missing:?}: seed them or list them in UNSEEDED");
    Seeded { ids: Ids(ids), bodies, real }
}

/// The first `id` in a list answer (a bare array or the first array field of an object).
pub fn first_id(v: &Value) -> String {
    let list = v.as_array().cloned().or_else(|| v.as_object()?.values().find_map(|x| x.as_array().cloned()));
    list.and_then(|l| l.first().and_then(|x| x["id"].as_str().map(str::to_string)))
        .unwrap_or_else(|| panic!("no id in {v}"))
}

// ---------------------------------------------------------------------------------------------------------
// Authentication: no session, no signature
// ---------------------------------------------------------------------------------------------------------

/// Every route that is not public refuses a request without a session (401), before any handler runs.
#[tokio::test]
async fn every_private_route_needs_a_session() {
    let Some(w) = world().await else { return };
    let ids = Ids::placeholder();
    let cid = uuid::Uuid::now_v7().to_string();
    let mut n = 0;
    for r in inventory().iter().filter(|r| class(&r.path) != Class::Public) {
        let path = ids.fill(&r.path, &cid).unwrap();
        let res = anon(&w.app, r.method, &path, b"{}", "application/json").await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{} {path} without a session: {}", r.method, res.text());
        assert_eq!(res.json["error"], "unauthenticated", "{} {path}", r.method);
        n += 1;
    }
    eprintln!("{n} private route-methods refuse anonymous requests");
}

/// Cross-site requests: the cookie is `HttpOnly; SameSite=Strict`, and a request that carries it without
/// the device signature (what a form post or an `<img>` on another site would send) is refused with 401 on
/// every state-changing route, without revoking the session. A wrong signature revokes it; a replayed one is
/// refused.
#[tokio::test]
async fn csrf_needs_the_device_signature() {
    let Some(w) = world().await else { return };
    let email = format!("csrf-{}@sweep.ae", w.run);
    let mut b = Browser::new(&w.app);
    let mut body = b.device();
    body["name"] = json!("Csrf");
    body["email"] = json!(email);
    body["password"] = json!(PW);
    let res = send(&w.app, b.request("POST", "/api/auth/register", &body.to_string(), false)).await;
    let cookie = res.header("set-cookie").to_string();
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict") && cookie.contains("Path=/"),
        "session cookie attributes: {cookie}"
    );
    b.cookie = Some(cookie.split(';').next().unwrap().to_string());
    b.enrol_totp(&email, PW).await;
    sqlx::query("UPDATE users SET email_verified_at = now() WHERE email = $1")
        .bind(&email)
        .execute(&w.db)
        .await
        .unwrap();
    let cid = id_of(&b.ok("POST", "/api/companies", Some(json!({ "profile": profile("Csrf LLC") }))).await["company"]);
    let ids = Ids::placeholder();
    let mut n = 0;
    for r in inventory().iter().filter(|r| class(&r.path) != Class::Public && r.method != "GET") {
        let path = ids.fill(&r.path, &cid).unwrap();
        // A cross-site form: the cookie, a simple content type, no custom headers.
        let req = Request::builder()
            .method(r.method)
            .uri(&path)
            .header("cookie", b.cookie.as_deref().unwrap())
            .header("content-type", "application/x-www-form-urlencoded")
            .header("origin", "https://evil.example")
            .header("sec-fetch-site", "cross-site")
            .header("user-agent", "test-browser/1.0")
            .header("x-forwarded-for", &b.ip)
            .body(Body::from("name=x"))
            .unwrap();
        let res = send(&w.app, req).await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{} {path} cross-site: {}", r.method, res.text());
        n += 1;
    }
    eprintln!("{n} state-changing route-methods refuse a cookie without the device signature");
    // None of that revoked the session.
    b.ok("GET", "/api/me", None).await;
    // A replayed request (same signature) is refused.
    let req = signed(&b, "GET", "/api/me", b"", "application/json");
    let copy = Request::builder()
        .method("GET")
        .uri("/api/me")
        .header("cookie", b.cookie.as_deref().unwrap())
        .header("user-agent", "test-browser/1.0")
        .header("x-forwarded-for", &b.ip)
        .header("x-einv-ts", req.headers()["x-einv-ts"].clone())
        .header("x-einv-fp", req.headers()["x-einv-fp"].clone())
        .header("x-einv-sig", req.headers()["x-einv-sig"].clone())
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&w.app, req).await.status, StatusCode::OK);
    let replay = send(&w.app, copy).await;
    assert_eq!((replay.status, replay.json["error"].as_str()), (StatusCode::CONFLICT, Some("request_repeated")));
    // A signature over another body (a tampered request) is refused and revokes the session.
    let mut req = signed(&b, "POST", "/api/auth/logout", b"{}", "application/json");
    *req.body_mut() = Body::from("{\"x\":1}");
    assert_eq!(send(&w.app, req).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(b.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED, "the session was revoked");
}

// ---------------------------------------------------------------------------------------------------------
// Cross-tenant access (IDOR)
// ---------------------------------------------------------------------------------------------------------

/// One company's rows in every table with a `company_id` (and its own row), as hashes per table.
pub async fn fingerprint(db: &PgPool, cid: &str) -> BTreeMap<String, String> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT c.table_name::text FROM information_schema.columns c JOIN information_schema.tables t \
         ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
         WHERE c.table_schema = 'public' AND c.column_name = 'company_id' AND t.table_type = 'BASE TABLE' ORDER BY 1",
    )
    .fetch_all(db)
    .await
    .unwrap();
    let id: uuid::Uuid = cid.parse().unwrap();
    let mut out = BTreeMap::new();
    for t in tables.into_iter().chain(["companies".to_string()]) {
        let col = if t == "companies" { "id" } else { "company_id" };
        let sql = format!(
            "SELECT md5(coalesce(string_agg(x::text, '|' ORDER BY x::text), '')) FROM \"{t}\" x WHERE {col} = $1"
        );
        let hash: String = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(id).fetch_one(db).await.unwrap();
        out.insert(t, hash);
    }
    out
}

/// Company B's owner calls every route (1) with A's company id: 404 before any handler; (2) with B's own
/// company id and A's record ids (and A's session, group and other user-level ids): never A's data, never a
/// server error (a missing `company_id` filter would decrypt A's row with B's key and fail), and A's rows are
/// bit-for-bit unchanged afterwards.
#[tokio::test]
async fn cross_tenant_idor() {
    let Some(w) = world().await else { return };
    let marker = format!("ALPHA{}", w.run);
    let (mut a, cid_a) = w.owner("Aisha", "Alpha Trading LLC").await;
    let seeded = seed(&w, &mut a, &cid_a, &marker).await;
    let (mut b, cid_b) = w.owner("Bilal", "Beta Trading LLC").await;
    let payouts = format!("/api/companies/{cid_b}/bank/accounts?payouts={}", seeded.ids.0["bank/accounts/"]);
    assert_eq!(fetch(&b, "GET", &payouts, None).await.status.as_u16(), 404);
    b.ok("PUT", &format!("/api/companies/{cid_b}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let routes: Vec<Route> = inventory().into_iter().filter(|r| class(&r.path) != Class::Public).collect();
    // Update bodies: A's own record as A reads it, sent by B against B's company.
    let mut current: HashMap<String, Value> = HashMap::new();
    for r in routes.iter().filter(|r| r.method == "PUT" && class(&r.path) == Class::Record) {
        if routes.iter().any(|g| g.method == "GET" && g.path == r.path) {
            let path = seeded.ids.fill(&r.path, &cid_a).unwrap();
            let res = fetch(&a, "GET", &path, None).await;
            if res.status.is_success() {
                current.insert(r.path.clone(), res.json);
            }
        }
    }
    let a_ids: Vec<&String> =
        seeded.real.iter().filter_map(|k| seeded.ids.0.get(k)).filter(|v| v.len() == 36).collect();
    let before = fingerprint(&w.db, &cid_a).await;
    let (mut other_cid, mut own_cid) = (0, 0);
    let mut statuses: BTreeMap<u16, usize> = BTreeMap::new();
    for r in &routes {
        let template_body = seeded
            .bodies
            .iter()
            .find(|(m, t, _)| *m == r.method && format!("/api/companies/{{cid}}/{t}") == r.path)
            .map(|(_, _, body)| body.clone());
        let body = current.get(&r.path).cloned().or(template_body).unwrap_or_else(|| json!({}));
        let body = (r.method != "GET").then_some(&body);
        let cls = class(&r.path);
        if matches!(cls, Class::Company | Class::Record) {
            let path = seeded.ids.fill(&r.path, &cid_a).unwrap();
            let res = fetch(&b, r.method, &path, body).await;
            assert!(
                res.status == StatusCode::NOT_FOUND || res.status == StatusCode::FORBIDDEN,
                "{} {path} with another company's id → {}: {}",
                r.method,
                res.status,
                res.text()
            );
            assert!(!res.text().contains(&marker), "{} {path} leaks: {}", r.method, res.text());
            other_cid += 1;
        }
        if cls == Class::Record || (cls == Class::Session && r.path.contains('{')) {
            let path = seeded.ids.fill(&r.path, &cid_b).unwrap();
            let res = fetch(&b, r.method, &path, body).await;
            let what = format!("{} {path} (B's company, A's ids)", r.method);
            assert_clean(&what, &res);
            let text = res.text();
            assert!(!text.contains(&marker) && !text.contains(&cid_a), "{what} leaks A's data: {text}");
            if r.method == "GET" && res.status.is_success() {
                for id in &a_ids {
                    assert!(
                        !text.contains(id.as_str()) || path.contains(id.as_str()),
                        "{what} shows A's record {id}: {text}"
                    );
                }
            }
            if res.status.is_success() {
                eprintln!("IDOR note: {what} → {} {}", res.status, res.text().chars().take(200).collect::<String>());
            }
            *statuses.entry(res.status.as_u16()).or_default() += 1;
            own_cid += 1;
        }
    }
    let after = fingerprint(&w.db, &cid_a).await;
    let changed: Vec<&String> = before.keys().filter(|t| before[*t] != after[*t]).collect();
    assert!(changed.is_empty(), "B's requests changed A's rows in {changed:?}");
    // A's session and consolidation group survived B's attempts on them.
    a.ok("GET", "/api/me", None).await;
    let groups = a.ok("GET", "/api/groups", None).await.to_string();
    assert!(groups.contains(&marker), "A's group is intact: {groups}");
    let unseeded: Vec<&&str> = KEYS.iter().filter(|k| UNSEEDED.contains(k)).collect();
    eprintln!(
        "IDOR: {other_cid} requests with another company's id, {own_cid} with another company's record ids \
         ({} kinds seeded, random ids for {unseeded:?}); statuses {statuses:?}",
        seeded.real.len()
    );
}

// ---------------------------------------------------------------------------------------------------------
// Roles, areas and API token scopes over every company route
// ---------------------------------------------------------------------------------------------------------

mod ladder {
    use fiscenvo::access::{Area, Level, Scope, role_level, route_scope};
    use fiscenvo::company::Role;

    /// Company routes a member below viewer reaches (docs/SECURITY-MODEL.md "Roles"): the company's name and
    /// logo, their own claims, their own time and HR record, the bell; a cashier the point of sale instead
    /// of claims and HR.
    pub fn below_viewer(role: Role, method: &str, tail: &str) -> bool {
        let shell = method == "GET" && (tail.is_empty() || tail == "logo");
        let own_time = tail == "attendance/me"
            || tail.starts_with("attendance/me/")
            || (tail == "notifications" && method == "GET");
        match role {
            Role::Employee => {
                shell
                    || own_time
                    || ((tail == "claims" || tail.starts_with("claims/")) && tail != "claims/extract")
                    || tail == "people/me"
                    || tail.starts_with("people/me/")
            }
            Role::Cashier => shell || own_time || tail == "pos" || tail.starts_with("pos/"),
            _ => true,
        }
    }

    /// Writes a viewer may make: their own time, their own clock and HR record, the assistant, the bell, a
    /// plugin's buttons (which check each tool themselves), and the bookkeeping the app runs when anyone opens
    /// it (automation, and the online payments providers confirmed: `payments/sync`).
    const VIEWER_WRITES: &[&str] = &[
        "time-entries",
        "timer",
        "timesheet",
        "custom-reports/preview",
        "attendance/me",
        "people/me",
        "chats",
        "voice",
        "notifications",
        "plugins/{id}/actions",
        "automation/run",
        "payments/sync",
        "claims/{id}/receipts",
    ];

    /// Exact routes a viewer writes: their own expense claims (as any member) and their own API tokens, which
    /// act with the viewer's role (never another member's: `tokens/{id}` stays refused).
    /// A payment justification is read with a POST (not its AI draft, which spends the company's AI budget).
    const VIEWER_WRITES_EXACT: &[&str] = &[
        "claims",
        "claims/{id}",
        "claims/{id}/submit",
        "tokens",
        "justification",
        "justification/pdf",
        "justification/zip",
    ];

    /// Routes only an owner reaches (an admin is refused): key rotation and the recovery key.
    const OWNER_ONLY: &[&str] = &["rotate-key", "recovery-key", "members/{uid}/role"];

    /// Why `role` must be refused `method` on a route (`template`: its tail with `{param}`s; `concrete`: with
    /// the values sent, which the area map reads for history, trash and custom field values), if it must.
    pub fn refused(role: Role, method: &str, template: &str, concrete: &str) -> Option<&'static str> {
        let write = method != "GET";
        if role < Role::Viewer {
            return (!below_viewer(role, method, template)).then_some("below viewer: only the role's own routes");
        }
        let viewer_write = VIEWER_WRITES.iter().any(|w| template == *w || template.starts_with(&format!("{w}/")))
            || VIEWER_WRITES_EXACT.contains(&template);
        if role == Role::Viewer && write {
            return (!viewer_write).then_some("viewers read only");
        }
        // A role reaches each area the route shows at most at its own level (`access::role_level`). Whole-company
        // views (every area) leave out what the role closes: that is not a restriction (SECURITY-MODEL.md).
        if let Some(Scope::In(area, also)) = route_scope(write, concrete) {
            let need = if write { Level::Full } else { Level::View };
            let whole = also.len() == Area::ALL.len();
            if role_level(role, area) < need || (!whole && also.iter().any(|a| role_level(role, *a) < Level::View)) {
                return Some("above the role's level in an area");
            }
        }
        if role == Role::Admin && OWNER_ONLY.contains(&template) {
            return Some("owner only");
        }
        // The background grant for the provider's status webhooks: admins see it, only an owner grants it.
        if role == Role::Admin && write && template == "einvoicing/webhook" {
            return Some("owner only");
        }
        // A VAT group member's grant for the representative's return: the owner's alone.
        if role == Role::Admin && write && template == "vat-group/grant" {
            return Some("owner only");
        }
        None
    }

    #[test]
    fn expectations_follow_the_documented_ladder() {
        let r = |role, m, t| refused(role, m, t, t);
        assert!(r(Role::Viewer, "POST", "invoices").is_some());
        assert!(r(Role::Viewer, "GET", "invoices").is_none() && r(Role::Viewer, "POST", "time-entries").is_none());
        assert!(r(Role::Viewer, "GET", "payroll/runs").is_some());
        assert!(r(Role::Viewer, "GET", "custom-reports").is_none(), "whole-company views leave payroll out");
        assert!(r(Role::Accountant, "GET", "people").is_some());
        assert!(r(Role::Accountant, "POST", "members/x/regrant").is_some(), "team is view only");
        assert!(r(Role::Employee, "GET", "invoices").is_some() && r(Role::Employee, "POST", "claims").is_none());
        assert!(r(Role::Cashier, "POST", "pos/sales").is_none() && r(Role::Cashier, "GET", "claims").is_some());
        assert!(r(Role::Admin, "POST", "rotate-key").is_some() && r(Role::Admin, "GET", "payroll/runs").is_none());
        assert_eq!(role_level(Role::Viewer, Area::Payroll), Level::None);
    }
}

/// Collected failures, reported together so one run shows every broken route.
#[derive(Default)]
pub struct Failures(Vec<String>);

impl Failures {
    pub fn add(&mut self, s: String) {
        self.0.push(s);
    }
    #[track_caller]
    pub fn check(self, what: &str) {
        assert!(self.0.is_empty(), "{what}: {} failure(s):\n{}", self.0.len(), self.0.join("\n"));
    }
}

/// Each role below owner calls every company route; what the role ladder (docs/SECURITY-MODEL.md "Roles")
/// puts above it must answer 403 (or 404, hiding the record), never a success and never a server error.
#[tokio::test]
async fn role_ladder() {
    use fiscenvo::company::Role;
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Owen", "Ladder Trading LLC").await;
    let seeded = seed(&w, &mut owner, &cid, &format!("LADDER{}", w.run)).await;
    let routes: Vec<Route> =
        inventory().into_iter().filter(|r| matches!(class(&r.path), Class::Company | Class::Record)).collect();
    let bodies = valid_bodies(&owner, &cid, &seeded, &routes).await;
    let mut fails = Failures::default();
    // (refused as expected, allowed, refused by the body's validation first)
    let mut counts: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    for (role, name) in [
        (Role::Employee, "employee"),
        (Role::Cashier, "cashier"),
        (Role::Viewer, "viewer"),
        (Role::Accountant, "accountant"),
        (Role::Admin, "admin"),
    ] {
        let (b, _) = w.member(&mut owner, &cid, &format!("L{name}"), name).await;
        if name == "viewer" {
            let payouts = format!("/api/companies/{cid}/bank/accounts?payouts={}", seeded.ids.0["bank/accounts/"]);
            assert_eq!(fetch(&b, "GET", &payouts, None).await.status.as_u16(), 403);
        }
        for r in &routes {
            let path = seeded.ids.fill(&r.path, &cid).unwrap();
            let concrete = path.splitn(5, '/').nth(4).unwrap_or("");
            let why = ladder::refused(role, r.method, tail(&r.path), concrete);
            let body = bodies.get(&(r.method, r.path.clone())).cloned().unwrap_or_else(|| json!({}));
            let res = fetch(&b, r.method, &path, (r.method != "GET").then_some(&body)).await;
            let entry = counts.entry(name).or_default();
            if server_fault(&res) {
                fails.add(format!("{name} {} {path} → {}: {}", r.method, res.status, res.text()));
            } else if let Some(why) = why {
                // A body the extractor or the validation refuses first proves nothing either way.
                if [StatusCode::BAD_REQUEST, StatusCode::UNPROCESSABLE_ENTITY].contains(&res.status) {
                    entry.2 += 1;
                } else if res.status != StatusCode::FORBIDDEN && res.status != StatusCode::NOT_FOUND {
                    fails.add(format!(
                        "{name} {} {path} ({why}) → {}: {}",
                        r.method,
                        res.status,
                        res.text().chars().take(200).collect::<String>()
                    ));
                } else {
                    entry.0 += 1;
                }
            } else {
                entry.1 += 1;
            }
        }
    }
    eprintln!("role ladder (refused, allowed) per role: {counts:?}");
    fails.check("role ladder");
}

/// Bodies that pass validation, so a role check after it is reached: the seed's create bodies, and for updates
/// the record as the owner reads it.
pub async fn valid_bodies(
    owner: &Browser,
    cid: &str,
    seeded: &Seeded,
    routes: &[Route],
) -> HashMap<(&'static str, String), Value> {
    let mut out: HashMap<(&'static str, String), Value> = seeded
        .bodies
        .iter()
        .map(|(m, t, b)| (*m, format!("/api/companies/{{cid}}/{}", template_of(t, &seeded.ids)), b.clone()))
        .map(|(m, p, b)| ((m, p), b))
        .collect();
    for r in routes.iter().filter(|r| r.method == "PUT") {
        if routes.iter().any(|g| g.method == "GET" && g.path == r.path)
            && !out.contains_key(&(r.method, r.path.clone()))
        {
            let res = fetch(owner, "GET", &seeded.ids.fill(&r.path, cid).unwrap(), None).await;
            if res.status.is_success() && res.json.is_object() {
                out.insert((r.method, r.path.clone()), res.json);
            }
        }
    }
    out
}

/// A concrete tail back as its template: each seeded id replaced by the parameter of the key it is stored under.
pub fn template_of(concrete: &str, ids: &Ids) -> String {
    let mut segs: Vec<String> = concrete.split('/').map(str::to_string).collect();
    for i in 0..segs.len() {
        let prefix = format!("{}/", segs[..i].join("/"));
        if ids.0.get(&prefix).is_some_and(|v| *v == segs[i]) && segs[i].len() == 36 {
            segs[i] = "{id}".into();
        }
    }
    segs.join("/")
}

/// One admin per area with that area set to `none` (only an owner restricts an admin): every route of the
/// area, and every route showing its records, answers `403 area_restricted` before its handler runs.
#[tokio::test]
async fn area_restrictions() {
    use fiscenvo::access::{Area, Scope, route_scope};
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Ola", "Areas Trading LLC").await;
    let seeded = seed(&w, &mut owner, &cid, &format!("AREA{}", w.run)).await;
    let routes: Vec<Route> =
        inventory().into_iter().filter(|r| matches!(class(&r.path), Class::Company | Class::Record)).collect();
    let mut fails = Failures::default();
    let mut n = 0;
    for area in Area::ALL {
        let key = serde_json::to_value(area).unwrap().as_str().unwrap().to_string();
        let (b, uid) = w.member(&mut owner, &cid, &format!("A{key}"), "admin").await;
        owner
            .ok(
                "PUT",
                &format!("/api/companies/{cid}/members/{uid}/access"),
                Some(json!({ "access": { &key: "none" } })),
            )
            .await;
        if key == "sales" {
            let payouts = format!("/api/companies/{cid}/bank/accounts?payouts={}", seeded.ids.0["bank/accounts/"]);
            assert_eq!(fetch(&b, "GET", &payouts, None).await.status.as_u16(), 403);
        }
        for r in &routes {
            // The area map reads the path as sent (history and custom field values name their record kind).
            let path = seeded.ids.fill(&r.path, &cid).unwrap();
            let concrete = path.splitn(5, '/').nth(4).unwrap_or("");
            let Some(Scope::In(main, also)) = route_scope(r.method != "GET", concrete) else { continue };
            if main != area && !also.contains(&area) {
                continue;
            }
            let res = fetch(&b, r.method, &path, (r.method != "GET").then_some(&json!({}))).await;
            if res.status != StatusCode::FORBIDDEN || res.json["error"] != "area_restricted" {
                fails.add(format!("{key}: {} {path} → {} {}", r.method, res.status, res.text()));
            }
            n += 1;
        }
    }
    eprintln!("area restrictions: {n} route-methods refused across {} areas", Area::ALL.len());
    fails.check("area restrictions");
}

/// API tokens (docs/INTEGRATIONS.md "Scopes"): `read` is GET only; `write` no DELETE, no critical POST, no
/// settings PUT, no automation run, no point of sale POST, no new inbox URL or event subscription; and no
/// token reaches account, team, key, token, AI-switch, backup or chat routes, nor any route outside companies
/// but `GET /api/me`, nor a path with a `%` escape.
#[tokio::test]
async fn api_token_scopes() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Tariq", "Tokens Trading LLC").await;
    let seeded = seed(&w, &mut owner, &cid, &format!("TOKEN{}", w.run)).await;
    let mut tokens = BTreeMap::new();
    for scope in ["read", "write", "full"] {
        let t = owner
            .ok(
                "POST",
                &format!("/api/companies/{cid}/tokens"),
                Some(json!({ "name": format!("t-{scope}"), "scope": scope })),
            )
            .await;
        tokens.insert(scope, t["token"].as_str().unwrap().to_string());
    }
    let never = ["members", "invitations", "rotate-key", "recovery-key", "tokens", "chats", "backup", "ai/enabled"];
    let critical = [
        "issue",
        "submit",
        "email",
        "approve",
        "reopen",
        "mark-filed",
        "take-back",
        "paid",
        "override",
        "correct",
        "reissue",
        "charge-vat",
        "peppol-check",
        "iban-check",
    ];
    let settings_put =
        ["", "logo", "einvoicing", "tax-settings", "ct-profile", "payment-settings", "filing-provider", "ai"];
    let mut fails = Failures::default();
    let mut n = 0;
    for r in inventory().iter().filter(|r| class(&r.path) != Class::Public) {
        let t = tail(&r.path);
        let company = matches!(class(&r.path), Class::Company | Class::Record);
        let last = t.rsplit('/').next().unwrap_or("");
        let never_reached = !company && !(r.path == "/api/me" && r.method == "GET")
            || never.iter().any(|p| t == *p || t.starts_with(&format!("{p}/")))
            || t == "import/backup"
            || (t == "export" && r.method != "GET");
        let write_refused = r.method == "DELETE"
            || (r.method == "POST"
                && (critical.contains(&last)
                    || t.starts_with("automation/")
                    || t.starts_with("pos/")
                    || t == "pos"
                    || t == "inbox"
                    || t == "hooks"
                    // An approved run takes new bank details: they decide where its salaries go.
                    || (t.starts_with("payroll/") && last == "bank-details")
                    // Payroll through the bank calls the bank (docs/PAYROLL.md "Through the bank").
                    || (t.starts_with("payroll/") && t.split('/').any(|s| s == "bank"))))
            // Direct debits register mandates with banks and collect money (docs/DIRECT-DEBITS.md).
            || (t.starts_with("direct-debits") && r.method != "GET")
            || (r.method == "PUT" && (settings_put.contains(&t) || last == "settings" || last == "mark-filed"))
            // A customer's virtual account is opened and closed at the bank.
            || (r.method == "POST" && t.starts_with("customers/") && t.contains("/virtual-account"));
        let path = seeded.ids.fill(&r.path, &cid).unwrap();
        if n % 300 == 0 {
            // Each token may make 600 requests a minute; this sweep makes more.
            sqlx::query("DELETE FROM rate_limits WHERE key LIKE 'token:%'").execute(&w.db).await.unwrap();
        }
        for (scope, token) in &tokens {
            let refused =
                never_reached || (*scope == "read" && r.method != "GET") || (*scope == "write" && write_refused);
            let req = Request::builder()
                .method(r.method)
                .uri(&path)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-forwarded-for", random_ip())
                .body(Body::from(if r.method == "GET" { "" } else { "{}" }))
                .unwrap();
            let res = send(&w.app, req).await;
            n += 1;
            if res.status.is_server_error() {
                fails.add(format!("{scope} token {} {path} → {}: {}", r.method, res.status, res.text()));
            } else if refused && res.status != StatusCode::FORBIDDEN {
                fails.add(format!(
                    "{scope} token {} {path} must be refused → {}: {}",
                    r.method,
                    res.status,
                    res.text()
                ));
            }
        }
    }
    sqlx::query("DELETE FROM rate_limits WHERE key LIKE 'token:%'").execute(&w.db).await.unwrap();
    // A `%` escape never reaches a route through a token (the scope rules read the raw path, the route the decoded
    // one: `{action}` would be `approve`).
    let escaped = format!("/api/companies/{cid}/stock/counts/{}/%61pprove", seeded.ids.0["stock/counts/"]);
    let req = Request::builder()
        .method("POST")
        .uri(&escaped)
        .header("authorization", format!("Bearer {}", tokens["write"]))
        .header("x-forwarded-for", random_ip())
        .body(Body::from("{}"))
        .unwrap();
    let res = send(&w.app, req).await;
    assert_eq!((res.status, res.json["error"].as_str()), (StatusCode::FORBIDDEN, Some("token_not_allowed")));
    eprintln!("API token scopes: {n} requests");
    fails.check("API token scopes");
}

// ---------------------------------------------------------------------------------------------------------
// Input filtering: injection payloads, mass assignment, numbers, dates and Unicode in every create body
// ---------------------------------------------------------------------------------------------------------

/// Strings every free-text field must store literally (2xx, read back equal) or refuse (4xx).
pub fn payloads() -> Vec<(&'static str, String)> {
    vec![
        ("sql_quote", "' OR 1=1--".into()),
        ("sql_stacked", "\"; DROP TABLE customers; --".into()),
        ("sql_nul", "x\u{0}y".into()),
        ("xss_script", "<script>alert(1)</script>".into()),
        ("xss_attr", "\"><img src=x onerror=alert(1)>".into()),
        ("xss_url", "javascript:alert(1)".into()),
        ("template", "{{7*7}} ${7*7} <%= 7*7 %>".into()),
        ("format", "%s%n%x%p".into()),
        ("crlf", "a\r\nBcc: x@y.test\r\nX-Injected: 1".into()),
        ("traversal", "../../etc/passwd".into()),
        ("long_100k", "A".repeat(100 * 1024)),
        ("rtl_override", "invoice\u{202E}fdp.exe".into()),
        ("zero_width", "a\u{200B}b\u{200D}c\u{FEFF}d".into()),
        ("emoji", "😀 👨‍👩‍👧 🇦🇪".into()),
        ("mixed_arabic", "فاتورة ضريبية INV-1 شركة".into()),
        ("ansi", "\u{1b}[31mred\u{1b}[0m".into()),
    ]
}

/// `n` more payloads of hostile characters, the same on every run (a failure names the payload).
pub fn random_payloads(n: usize) -> Vec<(&'static str, String)> {
    const CHARS: &[char] = &[
        'a', '0', ' ', '\'', '"', '`', '\\', '/', '<', '>', '&', ';', '%', '{', '}', '$', '#', '\r', '\n', '\t',
        '\u{7f}', '\u{a0}', '\u{ad}', '\u{200b}', '\u{202e}', '\u{2028}', '\u{feff}', '\u{fffd}', 'é', 'ش', '€', '😀',
        '\u{1b}',
    ];
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..n)
        .map(|_| {
            let mut next = || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            };
            let len = 1 + (next() % 64) as usize;
            ("random", (0..len).map(|_| CHARS[(next() % CHARS.len() as u64) as usize]).collect())
        })
        .collect()
}

/// JSON pointers of every string leaf of `v`.
pub fn string_leaves(v: &Value, at: String, out: &mut Vec<(String, String)>) {
    match v {
        Value::String(s) => out.push((at, s.clone())),
        Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| string_leaves(x, format!("{at}/{i}"), out)),
        Value::Object(o) => o
            .iter()
            .for_each(|(k, x)| string_leaves(x, format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")), out)),
        _ => {}
    }
}

/// Whether `v` holds the string `s` anywhere.
pub fn holds(v: &Value, s: &str) -> bool {
    match v {
        Value::String(x) => x == s,
        Value::Array(a) => a.iter().any(|x| holds(x, s)),
        Value::Object(o) => o.values().any(|x| holds(x, s)),
        _ => false,
    }
}

/// Every string field of every create body the seed sends gets the payload matrix: a free-text field (the
/// seed put its marker there) must store each payload literally or refuse it with a 4xx; every other string
/// field (codes, ids, dates, emails) gets a sample and must never fail with a server error. Bodies with
/// invalid UTF-8 are refused with 400.
#[tokio::test]
async fn injection_payloads() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Ines", "Inject Trading LLC").await;
    let marker = format!("INJ{}", w.run);
    let seeded = seed(&w, &mut owner, &cid, &marker).await;
    let base = format!("/api/companies/{cid}");
    let mut all = payloads();
    all.extend(random_payloads(4 * (iterations() - 1)));
    let sample: Vec<&(&str, String)> = all
        .iter()
        .filter(|(n, _)| ["sql_quote", "sql_nul", "xss_script", "crlf", "traversal", "long_100k"].contains(n))
        .collect();
    let mut fails = Failures::default();
    let (mut stored, mut refused, mut unverified, mut n) = (0, 0, 0, 0);
    for (method, tail, body) in &seeded.bodies {
        let mut leaves = Vec::new();
        string_leaves(body, String::new(), &mut leaves);
        for (pointer, original) in leaves {
            let free = original.contains(&marker);
            let set: Vec<&(&str, String)> = if free { all.iter().collect() } else { sample.clone() };
            {
                for (name, payload) in &set {
                    let mut b = body.clone();
                    *b.pointer_mut(&pointer).unwrap() = json!(payload);
                    let path = format!("{base}/{tail}");
                    let res = fetch(&owner, method, &path, Some(&b)).await;
                    n += 1;
                    let what =
                        format!("{method} {tail} {pointer}={name} {:?}", payload.chars().take(80).collect::<String>());
                    if server_fault(&res) {
                        fails.add(format!(
                            "{what} → {}: {}",
                            res.status,
                            res.text().chars().take(300).collect::<String>()
                        ));
                        continue;
                    }
                    let lower = scannable(&res.text());
                    if ["sqlx", "sqlstate", "syntax error at", "database:"].iter().any(|l| lower.contains(l)) {
                        fails.add(format!("{what} leaks database details: {}", res.text()));
                    }
                    if !free || !res.status.is_success() {
                        refused += !res.status.is_success() as usize;
                        continue;
                    }
                    let expect = payload.trim();
                    let existing = res.json["id"].as_str().is_some_and(|id| seeded.ids.0.values().any(|v| v == id));
                    if holds(&res.json, expect) {
                        stored += 1;
                    } else if existing {
                        // Deduplicated onto the seeded record (one supplier profile per TRN): nothing new was stored.
                        unverified += 1;
                    } else if pointer.ends_with("filename") || pointer.ends_with("_name") && pointer.contains("cv") {
                        // File names are reduced to a safe base name (files.rs `base_name`), not stored as sent.
                        let got = res.json.pointer(&pointer).and_then(Value::as_str).unwrap_or_default();
                        if got.chars().any(|c| c.is_control() || ['/', '\\', '\u{202E}'].contains(&c)) {
                            fails.add(format!("{what} → file name kept unsafe characters: {got:?}"));
                        }
                        stored += 1;
                    } else if holds(&res.json, &original) || res.json.pointer(&pointer).is_some() {
                        fails.add(format!(
                            "{what} → {} but not stored literally: {:?}",
                            res.status,
                            res.json.pointer(&pointer).map(|v| v.to_string().chars().take(200).collect::<String>())
                        ));
                    } else {
                        unverified += 1;
                    }
                }
            }
        }
    }
    // Invalid UTF-8 inside a JSON string, on every create route.
    for (method, tail, _) in &seeded.bodies {
        let res = send(
            &owner.app,
            signed(&owner, method, &format!("{base}/{tail}"), b"{\"name\":\"\xff\xfe\xc0\xae\"}", "application/json"),
        )
        .await;
        if !res.status.is_client_error() {
            fails.add(format!("{method} {tail} with invalid UTF-8 → {}: {}", res.status, res.text()));
        }
    }
    // Account-level bodies: a new account's name and email, a consolidation group's name.
    for (name, payload) in &all {
        let mut b = Browser::new(&w.app);
        let mut body = b.device();
        body["name"] = json!(payload);
        body["email"] = json!(format!("inj-{name}-{}@sweep.ae", w.run));
        body["password"] = json!(PW);
        let res = send(&w.app, b.request("POST", "/api/auth/register", &body.to_string(), false)).await;
        if server_fault(&res) {
            fails.add(format!("register name={name} → {}: {}", res.status, res.text()));
        }
        body["name"] = json!("Inj");
        body["email"] = json!(format!("{payload}@sweep.ae"));
        b.cookie = None;
        let res = send(&w.app, b.request("POST", "/api/auth/register", &body.to_string(), false)).await;
        if server_fault(&res) {
            fails.add(format!("register email={name} → {}: {}", res.status, res.text()));
        }
        let res = anon(
            &w.app,
            "POST",
            "/api/auth/login",
            json!({ "email": payload, "password": payload }).to_string().as_bytes(),
            "application/json",
        )
        .await;
        if server_fault(&res) {
            fails.add(format!("login email={name} → {}: {}", res.status, res.text()));
        }
    }
    let second = id_of(
        &owner.ok("POST", "/api/companies", Some(json!({ "profile": profile("Inject Two LLC") }))).await["company"],
    );
    for (name, payload) in &all {
        let res =
            fetch(&owner, "POST", "/api/groups", Some(&json!({ "name": payload, "companies": [cid, second] }))).await;
        if server_fault(&res) {
            fails.add(format!("POST /api/groups name={name} → {}: {}", res.status, res.text()));
        } else if res.status.is_success() && !holds(&res.json, payload.trim()) {
            fails.add(format!(
                "POST /api/groups name={name} not stored literally: {}",
                res.text().chars().take(200).collect::<String>()
            ));
        }
    }
    eprintln!(
        "injection: {n} requests over {} bodies; {stored} stored literally, {refused} refused, {unverified} accepted (echo shaped differently)",
        seeded.bodies.len()
    );
    fails.check("injection payloads");
}

/// Fields a client must never set. Each create body gets all of them with an attacker's values; the
/// record is created without them (or the request is refused), never with them applied.
#[tokio::test]
async fn mass_assignment() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Mona", "Mass Trading LLC").await;
    let seeded = seed(&w, &mut owner, &cid, &format!("MASS{}", w.run)).await;
    let (_, other) = w.owner("Mallory", "Other Trading LLC").await;
    let forged_id = "00000000-0000-4000-8000-00000000beef";
    let extra = json!({
        "id": forged_id, "company_id": other, "created_by": forged_id, "owner": forged_id, "user_id": forged_id,
        "role": "owner", "approved_by": forged_id, "approved_at": "2020-01-01T00:00:00Z", "locked": true,
        "deleted_at": "2020-01-01T00:00:00Z", "created_at": "2020-01-01T00:00:00Z", "updated_at": "2020-01-01T00:00:00Z",
        "key_version": 99, "is_admin": true, "admin": true, "verified": true,
    });
    let base = format!("/api/companies/{cid}");
    let mut fails = Failures::default();
    let mut n = 0;
    for (method, tail, body) in &seeded.bodies {
        let mut b = body.clone();
        for (k, v) in extra.as_object().unwrap() {
            b.as_object_mut().unwrap().entry(k.clone()).or_insert(v.clone());
        }
        let res = fetch(&owner, method, &format!("{base}/{tail}"), Some(&b)).await;
        n += 1;
        if server_fault(&res) {
            fails.add(format!("{method} {tail} with extra fields → {}: {}", res.status, res.text()));
            continue;
        }
        if !res.status.is_success() {
            continue;
        }
        let text = res.text();
        for bad in [forged_id, other.as_str(), "2020-01-01T00:00:00"] {
            if text.contains(bad) {
                fails.add(format!(
                    "{method} {tail} applied a forged field ({bad}): {}",
                    text.chars().take(300).collect::<String>()
                ));
            }
        }
        for (k, v) in
            [("role", json!("owner")), ("locked", json!(true)), ("key_version", json!(99)), ("is_admin", json!(true))]
        {
            if res.json.get(k) == Some(&v) && body.get(k).is_none() {
                fails.add(format!("{method} {tail} applied {k}={v}"));
            }
        }
    }
    // A member's own role and the company's key are never settable through a profile or an invitation answer.
    let me = owner.ok("GET", &base, None).await;
    assert_eq!((me["role"].as_str(), me["key_version"].as_i64()), (Some("owner"), Some(1)), "{me}");
    eprintln!("mass assignment: {n} create bodies with forged fields");
    fails.check("mass assignment");
}

/// Numbers and dates at and past their limits in every create body: huge, negative, too many decimals,
/// NaN-like and exponent strings, `1e309`, JSON numbers of the wrong kind; years 0, 9999 and impossible dates.
/// Amounts that still parse but overflow once added or multiplied: `Decimal::MAX`, the same huge amount on two
/// copies of an array element, and every amount huge with every array element doubled at once.
/// Each is stored or refused with a 4xx, never a server error.
#[tokio::test]
async fn numbers_and_dates() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Nadia", "Numbers Trading LLC").await;
    let seeded = seed(&w, &mut owner, &cid, &format!("NUM{}", w.run)).await;
    let base = format!("/api/companies/{cid}");
    let numbers: Vec<Value> = vec![
        json!("1e309"),
        json!("-1e309"),
        json!("99999999999999999999999999999"),
        json!("79228162514264337593543950336"),
        json!(MAX),
        json!(format!("-{MAX}")),
        json!("-1"),
        json!("-0"),
        json!("0.0000000000000000000000000001"),
        json!("1.123456789"),
        json!("NaN"),
        json!("Infinity"),
        json!("1e5"),
        json!("0x10"),
        json!("1,000.00"),
        json!(" 12 "),
        json!(""),
        json!(1.5),
        json!(-1),
        json!(i64::MAX),
        json!(u64::MAX),
        json!(1e300),
        json!(true),
        json!([]),
        json!({}),
        json!(null),
    ];
    let dates = [
        "0000-01-01",
        "9999-12-31",
        "2026-02-30",
        "2026-13-01",
        "-001-01-01",
        "+10000-01-01",
        "2026-1-1",
        "1970-01-01T00:00:00Z",
        "26-01-01",
    ];
    let is_decimal = |s: &str| {
        !s.is_empty() && s.parse::<f64>().is_ok() && s.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-')
    };
    let is_date = |s: &str| {
        s.len() == 10 && time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]")).is_ok()
    };
    let mut fails = Failures::default();
    let mut n = 0;
    for (method, tail, body) in &seeded.bodies {
        let mut leaves = Vec::new();
        string_leaves(body, String::new(), &mut leaves);
        let mut numeric: Vec<String> = Vec::new();
        number_leaves(body, String::new(), &mut numeric);
        // Two of an amount that fits alone overflow a total worked out before the limits are checked.
        let mut huge = vec![everything_huge(body, &is_decimal)];
        for (pointer, _) in leaves.iter().filter(|(_, v)| is_decimal(v)) {
            let Some(at) = element_of(pointer, pointer.len()) else { continue };
            let mut b = body.clone();
            *b.pointer_mut(pointer).unwrap() = json!(HALF);
            let copy = b.pointer(&pointer[..at.1]).unwrap().clone();
            b.pointer_mut(&pointer[..at.0]).unwrap().as_array_mut().unwrap().push(copy);
            huge.push(b);
        }
        for b in huge {
            let res = fetch(&owner, method, &format!("{base}/{tail}"), Some(&b)).await;
            n += 1;
            if server_fault(&res) {
                fails.add(format!(
                    "{method} {tail} with doubled huge amounts → {}: {}\nrequest: {}",
                    res.status,
                    res.text().chars().take(300).collect::<String>(),
                    b.to_string().chars().take(1500).collect::<String>()
                ));
            }
        }
        let targets: Vec<(String, Vec<Value>)> = leaves
            .iter()
            .filter(|(_, v)| is_decimal(v))
            .map(|(p, _)| (p.clone(), numbers.clone()))
            .chain(numeric.into_iter().map(|p| (p, numbers.clone())))
            .chain(
                leaves
                    .iter()
                    .filter(|(_, v)| is_date(v))
                    .map(|(p, _)| (p.clone(), dates.iter().map(|d| json!(d)).collect())),
            )
            .collect();
        for (pointer, values) in targets {
            for v in values {
                let mut b = body.clone();
                *b.pointer_mut(&pointer).unwrap() = v.clone();
                let res = fetch(&owner, method, &format!("{base}/{tail}"), Some(&b)).await;
                n += 1;
                if server_fault(&res) {
                    fails.add(format!(
                        "{method} {tail} {pointer}={v} → {}: {}",
                        res.status,
                        res.text().chars().take(300).collect::<String>()
                    ));
                }
            }
        }
    }
    // `1e309` as a bare JSON number (beyond f64) is not JSON the server accepts.
    let res = send(
        &owner.app,
        signed(&owner, "POST", &format!("{base}/items"), br#"{"name":"x","price":1e309}"#, "application/json"),
    )
    .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST, "{}", res.text());
    eprintln!("numbers and dates: {n} requests");
    fails.check("numbers and dates");
}

/// `Decimal::MAX`, and half of it: either fits on its own, two of them do not.
const MAX: &str = "79228162514264337593543950335";
const HALF: &str = "50000000000000000000000000000";

/// The innermost array element `pointer` lies in, as the ends of the array's and the element's pointers.
fn element_of(pointer: &str, mut end: usize) -> Option<(usize, usize)> {
    while end > 0 {
        let start = pointer[..end].rfind('/')?;
        if pointer[start + 1..end].parse::<usize>().is_ok() {
            return Some((start, end));
        }
        end = start;
    }
    None
}

/// `v` with every decimal string `HALF` and every array element twice.
fn everything_huge(v: &Value, is_decimal: &dyn Fn(&str) -> bool) -> Value {
    match v {
        Value::String(s) if is_decimal(s) => json!(HALF),
        Value::Array(a) => Value::Array(
            a.iter().flat_map(|x| [everything_huge(x, is_decimal), everything_huge(x, is_decimal)]).collect(),
        ),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), everything_huge(x, is_decimal))).collect()),
        x => x.clone(),
    }
}

/// JSON pointers of every number leaf of `v`.
pub fn number_leaves(v: &Value, at: String, out: &mut Vec<String>) {
    match v {
        Value::Number(_) => out.push(at),
        Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| number_leaves(x, format!("{at}/{i}"), out)),
        Value::Object(o) => o.iter().for_each(|(k, x)| number_leaves(x, format!("{at}/{k}"), out)),
        _ => {}
    }
}

/// Every GET route with hostile query parameters (negative and huge pagination, impossible dates and
/// periods, SQL and path fragments, a NUL): answered or refused with a 4xx, never a server error.
#[tokio::test]
async fn query_parameters() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Qasim", "Query Trading LLC").await;
    let seeded = seed(&w, &mut owner, &cid, &format!("QRY{}", w.run)).await;
    let queries = [
        "limit=-1&offset=-1&page=-1&per_page=-1&size=-1&days=-1&n=-1",
        "limit=18446744073709551616&offset=99999999999999999999&page=4294967296&per_page=1000000000&days=99999999",
        "from=0000-01-01&to=9999-12-31&as_of=2026-02-30&date=-001-01-01&month=9999-99&year=-1&start=2026-13-01&period=x&quarter=9",
        "q=%27%20OR%201%3D1--&search=%22%3B%20DROP%20TABLE%20x%3B--&sort=;drop&order=1;--&status=%00&kind=..%2F..%2Fetc&format=..%2F..%2Fetc%2Fpasswd",
        "q=%00&account=%E2%80%AE&customer=%F0%9F%98%80&number=%c0%ae%c0%ae&notices=maybe&lang=zz&currency=XXXX",
        &format!("q={}&payouts=%27%20OR%201%3D1--", "a".repeat(20_000)),
        // Financial statements (B113): columns over three centuries, twelve periods of three centuries back.
        "kind=balance_sheet&columns=month&from=1900-01-01&to=2199-12-31&count=%00",
        "kind=cash_flow&compare=previous_period&count=12&from=1900-01-02&to=2199-12-31",
        // Tracking dimension filters (B115): not a dimension, another's value, an unknown report.
        "dimension=%27%20OR%201%3D1--&value=none&report=%00",
        "dimension=00000000-0000-0000-0000-000000000000&value=..%2F..%2Fx&report=bs",
    ];
    let mut fails = Failures::default();
    let mut n = 0;
    for r in inventory().iter().filter(|r| r.method == "GET" && class(&r.path) != Class::Public) {
        let path = seeded.ids.fill(&r.path, &cid).unwrap();
        for q in &queries {
            let res = fetch(&owner, "GET", &format!("{path}?{q}"), None).await;
            n += 1;
            if server_fault(&res) {
                fails.add(format!(
                    "GET {path}?{} → {}: {}",
                    &q[..q.len().min(80)],
                    res.status,
                    res.text().chars().take(300).collect::<String>()
                ));
            }
        }
    }
    eprintln!("query parameters: {n} requests");
    fails.check("query parameters");
}

/// The body limit (8 MiB) answers 413 or 400 before any work; deep JSON nesting, a 10,000-line invoice, a
/// 100,000-element array and wrong JSON types are refused cleanly and quickly.
#[tokio::test]
async fn request_size_limits() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Samir", "Sizes Trading LLC").await;
    let second = owner.ok("POST", "/api/companies", Some(json!({"profile":profile("Sizes East LLC")}))).await;
    let group = owner
        .ok("POST", "/api/groups", Some(json!({"name":"Trading","companies":[cid,id_of(&second["company"])]})))
        .await;
    let group = format!("/api/groups/{}", id_of(&group));
    let registration = format!("{group}/vat-group");
    let (mut other, _) = w.owner("Zain", "Outside LLC").await;
    for (method, path) in [
        ("GET", registration.clone()),
        ("GET", format!("{group}/intercompany?as_of=2026-03-31")),
        ("POST", format!("{group}/intercompany/{cid}/mirror")),
    ] {
        assert_eq!(other.call(method, &path, None).await.0, StatusCode::NOT_FOUND);
    }
    let body = json!({"representative":cid,"trn":"' OR 1=1","members":[]});
    assert_eq!(owner.call("PUT", &registration, Some(body.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(other.call("PUT", &registration, Some(body)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        owner.call("GET", &format!("{group}/intercompany?as_of=%27%20OR%201=1"), None).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let base = format!("/api/companies/{cid}");
    let cust = id_of(
        &owner
            .ok(
                "POST",
                &format!("{base}/customers"),
                Some(json!({ "kind": "business", "name": "Big", "legal_name": "Big LLC", "trn": "100765432100003",
                             "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
            )
            .await,
    );
    let timed = async |method: &str, path: &str, body: Vec<u8>| {
        let started = std::time::Instant::now();
        let res = send(&owner.app, signed(&owner, method, path, &body, "application/json")).await;
        (res, started.elapsed())
    };
    // Beyond the body limit: refused (413 from the limit layer, or 400 from the signature check reading it).
    let big = format!("{{\"name\":\"{}\"}}", "A".repeat(9 * 1024 * 1024)).into_bytes();
    for (method, path) in [("PUT", registration), ("POST", format!("{group}/intercompany/{cid}/mirror"))] {
        let (res, _) = timed(method, &path, big.clone()).await;
        assert!([StatusCode::PAYLOAD_TOO_LARGE, StatusCode::BAD_REQUEST].contains(&res.status));
    }
    let (res, _) = timed("POST", &format!("{base}/customers"), big.clone()).await;
    assert!([StatusCode::PAYLOAD_TOO_LARGE, StatusCode::BAD_REQUEST].contains(&res.status), "9 MiB → {}", res.status);
    let res = anon(&w.app, "POST", "/api/auth/login", &big, "application/json").await;
    assert!(
        [StatusCode::PAYLOAD_TOO_LARGE, StatusCode::BAD_REQUEST].contains(&res.status),
        "9 MiB anonymous → {}",
        res.status
    );
    // Deep nesting stops at serde_json's recursion limit.
    for depth in [200, 100_000] {
        let deep = format!("{{\"name\":{}1{}}}", "[".repeat(depth), "]".repeat(depth)).into_bytes();
        let (res, took) = timed("POST", &format!("{base}/customers"), deep).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "nesting {depth}: {}", res.text());
        assert!(took.as_secs() < 5, "nesting {depth} took {took:?}");
    }
    // A 10,000-line invoice and a 100,000-element array: refused or handled, quickly.
    let line = json!({ "description": "x", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1", "tax_category": "S" });
    let invoice = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                          "transaction_flags": "00000000", "lines": vec![line; 10_000] });
    let (res, took) = timed("POST", &format!("{base}/invoices"), invoice.to_string().into_bytes()).await;
    assert!(!server_fault(&res) && took.as_secs() < 60, "10k lines → {} in {took:?}", res.status);
    let tags = json!({ "name": "x", "tags": vec!["t"; 100_000] });
    let (res, took) = timed("POST", &format!("{base}/files/folders"), tags.to_string().into_bytes()).await;
    assert!(!server_fault(&res) && took.as_secs() < 30, "100k array → {} in {took:?}", res.status);
    // Wrong JSON types and shapes.
    for body in
        ["[]", "null", "\"x\"", "1", "{\"name\":{\"$ne\":null}}", "{\"name\":[\"a\"]}", "{", "{\"a\":1,\"a\":2}", ""]
    {
        let (res, _) = timed("POST", &format!("{base}/customers"), body.as_bytes().to_vec()).await;
        assert!(res.status.is_client_error(), "{body:?} → {}: {}", res.status, res.text());
    }
}

// ---------------------------------------------------------------------------------------------------------
// Public endpoints: guessed tokens, security headers, rate limits, replay
// ---------------------------------------------------------------------------------------------------------

pub mod public {
    /// Every public route: (template, method, body, statuses a stranger with guessed ids, tokens and
    /// secrets may get). Unknown ids, wrong proofs and missing signatures never reach anything.
    pub const CASES: &[(&str, &str, &str, &[u16])] = &[
        ("/api/health", "GET", "", &[200]),
        // The public half of the key that signs return files (B162).
        ("/api/seal-key", "GET", "", &[200]),
        // Device-bound sessions (B163): no proof, no session id, nothing happens.
        ("/api/auth/dbsc/register", "POST", "{}", &[400]),
        ("/api/auth/dbsc/refresh", "POST", "{}", &[400]),
        // Local mode only (404 elsewhere): whether the first account exists yet.
        ("/api/local", "GET", "", &[200, 404]),
        ("/.well-known/oauth-authorization-server", "GET", "", &[200]),
        ("/.well-known/openid-configuration", "GET", "", &[200]),
        ("/.well-known/oauth-protected-resource", "GET", "", &[200]),
        ("/.well-known/oauth-protected-resource/mcp", "GET", "", &[200]),
        ("/api/auth/register", "POST", "{}", &[400, 422]),
        ("/api/auth/login", "POST", r#"{"email":"nobody@sweep.ae","password":"wrong password 123"}"#, &[400, 401, 422]),
        ("/api/auth/recover", "POST", r#"{"email":"nobody@sweep.ae","recovery_key":"x"}"#, &[400, 401, 422]),
        // Always 204: whether an account exists is not revealed.
        ("/api/auth/forgot", "POST", r#"{"email":"nobody@sweep.ae"}"#, &[204]),
        (
            "/api/auth/reset",
            "POST",
            r#"{"token":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","new_password":"x"}"#,
            &[400, 404, 410, 422],
        ),
        (
            "/api/auth/verify-email",
            "POST",
            r#"{"token":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
            &[400, 404, 410, 422],
        ),
        ("/api/auth/passkey/options", "POST", "{}", &[200, 400, 422]),
        ("/api/auth/passkey/login", "POST", "{}", &[400, 401, 422]),
        (
            "/api/invitations/preview",
            "POST",
            r#"{"token":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
            &[404, 410, 422],
        ),
        ("/api/share/{id}", "GET", "", &[404]),
        ("/api/portal/{id}", "GET", "", &[404]),
        ("/api/portal/{id}/files/{doc}", "GET", "", &[404]),
        ("/api/portal/{id}/quotes/{quote}", "POST", r#"{"decision":"accept"}"#, &[404]),
        ("/api/supplier-portal/{id}", "GET", "", &[404]),
        ("/api/supplier-portal/{id}/orders/{po}", "POST", r#"{"decision":"accept"}"#, &[404]),
        (
            "/api/supplier-portal/{id}/invoices",
            "POST",
            r#"{"po_id":"0190a1b2-0000-7000-8000-000000000001","filename":"x.pdf","file":"data:application/pdf;base64,JVBERi0="}"#,
            &[404],
        ),
        ("/api/careers/{id}", "GET", "", &[404]),
        ("/api/careers/{id}/apply", "POST", r#"{"name":"x","email":"x@sweep.ae"}"#, &[404, 422]),
        ("/api/file-links/{id}", "GET", "", &[404]),
        ("/api/file-links/{id}/items/{item}", "GET", "", &[404]),
        ("/api/file-links/{id}/accept", "POST", "{}", &[404]),
        (
            "/api/file-links/{id}/uaepass",
            "POST",
            r#"{"status":"finished","signer_process_id":"sp_' OR 1=1 --"}"#,
            &[404],
        ),
        (
            "/api/file-links/{id}/upload",
            "POST",
            r#"{"filename":"x.pdf","file":"data:application/pdf;base64,JVBERi0="}"#,
            &[404],
        ),
        ("/api/pay/{install}/{invoice}/{token}", "GET", "", &[404]),
        ("/api/pay/{install}/{invoice}/{token}", "POST", "{}", &[404]),
        ("/api/inbound/{token}", "POST", "<Invoice/>", &[404]),
        ("/api/plugin-hooks/{install}/{name}/{secret}", "POST", "{}", &[404]),
        // E-invoice status webhooks (docs/E-INVOICING.md "Checks"): no grant behind a guessed address.
        ("/api/einvoice-hooks/flick/{id}/{secret}", "POST", "{}", &[404]),
        ("/api/einvoice-hooks/acube/{id}/{secret}", "POST", "{}", &[404]),
        // Webhooks of messengers and Twilio: an unsigned or unknown call does nothing.
        ("/api/messengers/telegram", "POST", "{}", &[200, 401, 403, 404]),
        ("/api/messengers/telegram/{bot}", "POST", "{}", &[401, 403, 404]),
        ("/api/messengers/whatsapp", "GET", "", &[403, 404]),
        ("/api/messengers/whatsapp", "POST", "{}", &[200, 401, 403, 404]),
        ("/api/messengers/whatsapp/{bot}", "GET", "", &[403, 404]),
        ("/api/messengers/whatsapp/{bot}", "POST", "{}", &[401, 403, 404]),
        ("/api/calls/stream/{id}", "GET", "", &[400, 404, 426]),
        ("/api/calls/status/{id}", "POST", "", &[403, 404]),
        ("/api/calls/amd/{id}", "POST", "", &[403, 404]),
        ("/api/oauth/client", "GET", "", &[400, 404]),
        ("/oauth/register", "POST", "{}", &[400]),
        ("/oauth/token", "POST", "grant_type=authorization_code&code=AAAA&code_verifier=BBBB&client_id=x", &[400, 401]),
        ("/oauth/revoke", "POST", "token=einv_x_y", &[200, 400]),
        ("/mcp", "POST", r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#, &[401]),
        ("/mcp", "GET", "", &[401, 405]),
        ("/mcp", "DELETE", "", &[401, 405]),
    ];
}

/// Headers every response carries (web.rs): a CSP that forbids framing, nosniff, DENY, no referrer, and
/// `no-store` on the API; JSON or an attachment, never HTML, from the API.
#[track_caller]
pub fn assert_security_headers(what: &str, r: &Res) {
    let csp = r.header("content-security-policy");
    assert!(csp.contains("frame-ancestors 'none'") && csp.contains("object-src 'none'"), "{what}: CSP {csp:?}");
    assert_eq!(r.header("x-content-type-options"), "nosniff", "{what}");
    assert_eq!(r.header("x-frame-options"), "DENY", "{what}");
    assert_eq!(r.header("referrer-policy"), "no-referrer", "{what}");
    assert!(r.header("cache-control").contains("no-store"), "{what}: cache-control {:?}", r.header("cache-control"));
    let ct = r.header("content-type").to_ascii_lowercase();
    assert!(
        !ct.contains("html") && !ct.contains("svg") && !ct.contains("xml")
            || ct.is_empty()
            || ct.contains("application/xml"),
        "{what}: content-type {ct:?}"
    );
}

/// Every public route answered with guessed ids, tokens and secrets: only the documented refusals, the security
/// headers on each, nothing that reveals whether an id exists (a real id with a wrong proof answers exactly as a
/// random id), and no timing difference that would.
#[tokio::test]
async fn public_endpoints() {
    let Some(w) = world().await else { return };
    let mut fails = Failures::default();
    let rand = || uuid::Uuid::new_v4().to_string();
    for (template, method, body, allowed) in public::CASES {
        let mut path = template.to_string();
        for p in ["{id}", "{doc}", "{quote}", "{po}", "{item}", "{install}", "{invoice}", "{bot}"] {
            path = path.replace(p, &rand());
        }
        path = path.replace("{token}", "einvtok_guess").replace("{name}", "x").replace("{secret}", "s3cr3t");
        let ct = if body.starts_with('{') { "application/json" } else { "application/x-www-form-urlencoded" };
        let mut req = Request::builder()
            .method(*method)
            .uri(&path)
            .header("content-type", ct)
            .header("user-agent", "stranger/1.0")
            .header("x-forwarded-for", random_ip());
        if path.starts_with("/api/portal/") || path.starts_with("/api/supplier-portal/") {
            req = req.header("x-portal-proof", crypto::b64u(&crypto::random_bytes::<32>()));
        }
        if path.starts_with("/api/file-links/") {
            req = req.header("x-link-proof", crypto::b64u(&crypto::random_bytes::<32>()));
        }
        let res = send(&w.app, req.body(Body::from(body.to_string())).unwrap()).await;
        let what = format!("{method} {path}");
        if !allowed.contains(&res.status.as_u16()) || server_fault(&res) {
            fails.add(format!(
                "{what} → {} (expected one of {allowed:?}): {}",
                res.status,
                res.text().chars().take(200).collect::<String>()
            ));
        }
        if path.starts_with("/api/") {
            assert_security_headers(&what, &res);
        }
    }
    fails.check("public endpoints with guessed tokens");
    // The pages behind customer and supplier links are the app's own (no login), never indexed.
    for page in ["/s/x", "/p/x", "/sp/x", "/f/x"] {
        let res = anon(&w.app, "GET", page, b"", "text/html").await;
        assert_eq!(res.header("x-robots-tag"), "noindex, nofollow", "{page}");
        assert!(res.header("content-security-policy").contains("frame-ancestors 'none'"), "{page}");
        assert_eq!(res.header("x-content-type-options"), "nosniff", "{page}");
    }

    // Real links with a wrong proof answer exactly like unknown ids, and take about as long.
    let (mut owner, cid) = w.owner("Pia", "Public Trading LLC").await;
    let base = format!("/api/companies/{cid}");
    let cust = id_of(
        &owner
            .ok(
                "POST",
                &format!("{base}/customers"),
                Some(json!({ "kind": "business", "name": "Portal Buyer", "legal_name": "Portal Buyer LLC", "trn": "100765432100003", "allow_duplicate": true,
                             "email": "buyer@portal.ae", "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
            )
            .await,
    );
    let portal = owner.ok("POST", &format!("{base}/customers/{cust}/portal"), Some(json!({}))).await;
    let portal_id =
        portal["portal"]["id"].as_str().or(portal["id"].as_str()).unwrap_or_else(|| panic!("{portal}")).to_string();
    let probe = async |id: &str| {
        let req = Request::builder()
            .uri(format!("/api/portal/{id}"))
            .header("x-portal-proof", crypto::b64u(&crypto::random_bytes::<32>()))
            .header("x-forwarded-for", random_ip())
            .body(Body::empty())
            .unwrap();
        let started = std::time::Instant::now();
        let res = send(&w.app, req).await;
        (res, started.elapsed())
    };
    let (real, _) = probe(&portal_id).await;
    let (unknown, _) = probe(&rand()).await;
    assert_eq!(
        (real.status, real.bytes.clone()),
        (unknown.status, unknown.bytes.clone()),
        "a wrong proof answers as an unknown id"
    );
    let rounds = 15 * iterations();
    let (mut known_t, mut unknown_t) = (Vec::new(), Vec::new());
    for _ in 0..rounds {
        known_t.push(probe(&portal_id).await.1);
        unknown_t.push(probe(&rand()).await.1);
    }
    known_t.sort();
    unknown_t.sort();
    let (k, u) = (known_t[rounds / 2], unknown_t[rounds / 2]);
    assert!(
        k.abs_diff(u) < std::time::Duration::from_millis(50),
        "median {k:?} for a real id vs {u:?} for an unknown one"
    );
}

/// Rate limits on what strangers can repeat: sign-in, applications to a careers page, guessing a link's
/// password, opening shared documents.
#[tokio::test]
async fn public_rate_limits() {
    let Some(w) = world().await else { return };
    let ip = random_ip();
    let hit = async |method: &str, path: &str, body: &str, headers: &[(&str, String)]| {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("user-agent", "stranger/1.0")
            .header("x-forwarded-for", &ip);
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        send(&w.app, req.body(Body::from(body.to_string())).unwrap()).await.status
    };
    let until_limited = async |method: &str, path: &str, body: &str, max: usize| {
        for i in 0..max {
            if hit(method, path, body, &[]).await == StatusCode::TOO_MANY_REQUESTS {
                return i;
            }
        }
        panic!("{method} {path}: no rate limit within {max} requests");
    };
    let login = json!({ "email": format!("victim-{}@sweep.ae", w.run), "password": "wrong password 123" }).to_string();
    let n = until_limited("POST", "/api/auth/login", &login, 50).await;
    eprintln!("login limited after {n}");
    let n = until_limited("POST", &format!("/api/careers/{}/apply", uuid::Uuid::new_v4()), "{}", 20).await;
    assert!(n <= 5, "careers applications: {n}");
    let n = until_limited("GET", &format!("/api/share/{}", uuid::Uuid::new_v4()), "", 200).await;
    assert!(n <= 120, "shared documents: {n}");
    let n = until_limited("POST", "/api/auth/forgot", r#"{"email":"x@sweep.ae"}"#, 30).await;
    assert!(n <= 10, "password reset mails: {n}");
}

/// The routes that mail an address given in the request, through the operator's server when the company has none of its
/// own, stop at a limit; one person is not flooded by several companies either.
#[tokio::test]
async fn letters_to_addresses_somebody_typed_are_limited() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Mailer", "Falcon Letters LLC").await;
    let base = format!("/api/companies/{cid}");
    let used_up = async |key: &str| {
        sqlx::query(
            "INSERT INTO rate_limits (key, hits, expires_at) VALUES ($1, 200, now() + interval '1 hour') \
             ON CONFLICT (key) DO UPDATE SET hits = 200, expires_at = EXCLUDED.expires_at",
        )
        .bind(key)
        .execute(&w.db)
        .await
        .unwrap();
    };
    let victim = format!("victim-{}+", w.run);
    let letters = || w.inbox.lock().unwrap().iter().filter(|m| m.contains(&victim)).count();

    // One mailbox (its +tags are the same person): ten letters, then the invitation is made without one.
    let mut emailed = 0;
    for i in 0..12 {
        let body = json!({ "email": format!("{victim}{i}@sweep.ae"), "role": "viewer" });
        let made = owner.ok("POST", &format!("{base}/invitations"), Some(body)).await;
        assert!(made["token"].is_string(), "{made}");
        emailed += usize::from(made["emailed"] == true);
    }
    assert_eq!(emailed, 10);
    for _ in 0..100 {
        if letters() >= 10 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(letters(), 10);

    // A company's day of invitations.
    used_up(&format!("invite-email:{cid}")).await;
    let body = json!({ "email": format!("late-{}@sweep.ae", w.run), "role": "viewer" });
    let (status, err) = owner.call("POST", &format!("{base}/invitations"), Some(body)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited")));

    // Letters to applicants share the hourly limit of the other letters to outsiders; without a letter nothing stops.
    let applicant = json!({ "name": "Lina", "email": format!("lina-{}@sweep.ae", w.run) });
    let made = owner.ok("POST", &format!("{base}/recruitment/applicants"), Some(applicant)).await;
    let applicant = format!("{base}/recruitment/applicants/{}", made["id"].as_str().unwrap());
    used_up(&format!("customer-email:{cid}")).await;
    let interview = |notify: bool| Some(json!({ "at": "2027-03-01T10:00", "minutes": 30, "notify": notify }));
    let (status, _) = owner.call("POST", &format!("{applicant}/interviews"), interview(true)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(owner.ok("GET", &applicant, None).await["interviews"], json!([]), "refused before anything was saved");
    owner.ok("POST", &format!("{applicant}/interviews"), interview(false)).await;
    let (status, _) = owner.call("POST", &format!("{applicant}/reject"), Some(json!({ "notify": true }))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_ne!(owner.ok("GET", &applicant, None).await["status"], "rejected");
    owner.ok("POST", &format!("{applicant}/reject"), Some(json!({ "notify": false }))).await;
}

/// Single-use tokens refuse a second use: an invitation, a password reset link, an OAuth authorization code.
#[tokio::test]
async fn single_use_tokens() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Rami", "Replay Trading LLC").await;
    let (mut joiner, email) = w.user("Joiner").await;
    let invite = owner
        .ok("POST", &format!("/api/companies/{cid}/invitations"), Some(json!({ "email": email, "role": "viewer" })))
        .await;
    joiner.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (status, _) = joiner.call("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert!(status.is_client_error(), "an invitation accepted twice: {status}");
    let preview = anon(
        &w.app,
        "POST",
        "/api/invitations/preview",
        json!({ "token": invite["token"] }).to_string().as_bytes(),
        "application/json",
    )
    .await;
    assert!(preview.status.is_client_error(), "a used invitation previews nothing: {}", preview.status);

    // A password reset link works once.
    let res =
        anon(&w.app, "POST", "/api/auth/forgot", json!({ "email": email }).to_string().as_bytes(), "application/json")
            .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let mail = wait_mail(&w.inbox, "/reset#").await;
    let token = mail.split("/reset#").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let reset = |pw: &str| {
        let fresh = Browser::new(&w.app);
        let mut body = fresh.device();
        body["token"] = json!(token);
        body["new_password"] = json!(pw);
        body.to_string()
    };
    let first =
        anon(&w.app, "POST", "/api/auth/reset", reset("a brand new harbour passphrase").as_bytes(), "application/json")
            .await;
    assert!(first.status.is_success(), "{}", first.text());
    let again =
        anon(&w.app, "POST", "/api/auth/reset", reset("another new harbour passphrase").as_bytes(), "application/json")
            .await;
    assert!(again.status.is_client_error(), "a reset link used twice: {} {}", again.status, again.text());
}

// ---------------------------------------------------------------------------------------------------------
// Rendered output: email headers, PDFs
// ---------------------------------------------------------------------------------------------------------

/// The header block of a raw message (up to the first blank line), unfolded into one line per header.
pub fn mail_headers(raw: &str) -> Vec<String> {
    let head = raw.split("\n\n").next().unwrap_or("");
    let mut out: Vec<String> = Vec::new();
    for line in head.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.push_str(line);
            }
        } else {
            out.push(line.to_string());
        }
    }
    out
}

/// CR/LF in names, subjects, messages and recipients never adds a header or a recipient to a message, and
/// a body line of a lone dot never ends the SMTP data early (SMTP smuggling): the company's name in the
/// sender, a customer's and a supplier's names, the subject and message a member types, an inviter's name.
#[tokio::test]
async fn email_header_injection() {
    let Some(w) = world().await else { return };
    let evil = "Evil\r\nBcc: spy@evil.test\r\nX-Injected: 1";
    let (mut owner, cid) = w.owner("Hana", "Header Trading LLC").await;
    let base = format!("/api/companies/{cid}");
    let mut p = profile("Header Trading LLC");
    p["legal_name"] = json!(format!("Header {evil}"));
    p["trade_name"] = json!(format!("Trade {evil}"));
    let res = fetch(&owner, "PUT", &base, Some(&json!({ "profile": p }))).await;
    assert_clean("company name with CRLF", &res);
    let cust = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": format!("Buyer {evil}"), "legal_name": format!("Buyer {evil}"),
                         "trn": "100765432100003", "allow_duplicate": true, "email": format!("buyer-{}@oasis.ae", w.run),
                         "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let line = json!([{ "description": format!("Line {evil}"), "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": "100", "tax_category": "S" }]);
    let inv = owner
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": id_of(&cust), "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000", "lines": line }),
            ),
        )
        .await;
    let inv = id_of(&inv);
    owner.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    // Recipients with CR/LF are refused outright.
    for bad in [
        json!({ "to": ["a@b.test\r\nBcc: spy@evil.test"] }),
        json!({ "cc": ["a@b.test\nX: y"] }),
        json!({ "to": ["a@b.test, spy@evil.test"] }),
    ] {
        let res = fetch(&owner, "POST", &format!("{base}/invoices/{inv}/email"), Some(&bad)).await;
        assert!(res.status.is_client_error(), "{bad} → {}: {}", res.status, res.text());
    }
    let tag = format!("HDR{}", w.run);
    let before = w.inbox.lock().unwrap().len();
    owner
        .ok(
            "POST",
            &format!("{base}/invoices/{inv}/email"),
            Some(json!({ "subject": format!("{tag} {evil}"), "message": format!("{tag}\r\n.\r\nMAIL FROM:<spy@evil.test>\r\n<script>alert(1)</script>"), "language": "en" })),
        )
        .await;
    // Invitations carry the company's and the inviter's names.
    owner
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("inv-{}@sweep.ae", w.run), "role": "viewer" })),
        )
        .await;
    let mut seen = 0;
    for _ in 0..200 {
        seen = w.inbox.lock().unwrap().len() - before;
        if seen >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(seen >= 2, "both messages arrived");
    let mails: Vec<String> = w.inbox.lock().unwrap()[before..].to_vec();
    for raw in &mails {
        for h in mail_headers(raw) {
            let name = h.split(':').next().unwrap_or("").to_ascii_lowercase();
            assert!(!["bcc", "x-injected"].contains(&name.as_str()), "injected header {h:?} in:\n{raw}");
            assert!(
                !h.to_ascii_lowercase().contains("spy@evil.test") || name == "subject",
                "a recipient was added: {h:?}"
            );
        }
        assert!(
            !raw.contains("\nMAIL FROM:") || raw.contains("\n..") || decode_mail(raw).contains("MAIL FROM"),
            "dot-stuffing"
        );
    }
    // The lone dot did not end the message: the text after it arrived in the same message.
    let invoice_mail = mails.iter().map(|m| decode_mail(m)).find(|m| m.contains(&tag)).expect("the invoice email");
    assert!(invoice_mail.contains("MAIL FROM:<spy@evil.test>"), "{invoice_mail}");
    assert_eq!(
        w.inbox.lock().unwrap().iter().filter(|m| m.contains("MAIL FROM:<spy@evil.test>") && !m.contains(&tag)).count(),
        0
    );
}

/// Every PDF the app renders (invoices, quotes, orders, delivery notes, purchase orders, payment justification)
/// from records full of script and PDF syntax is an inert attachment: `application/pdf`, `attachment`, and
/// no JavaScript, launch, open or URI actions.
#[tokio::test]
async fn pdf_output_is_inert() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Pedro", "Pdf Trading LLC").await;
    let marker = "<b>x</b>)/S/JavaScript/JS(a)/Launch\u{202E}";
    let seeded = seed(&w, &mut owner, &cid, marker).await;
    let mut n = 0;
    for r in inventory().iter().filter(|r| r.method == "GET" && r.path.ends_with("/pdf")) {
        let path = seeded.ids.fill(&r.path, &cid).unwrap();
        let res = fetch(&owner, "GET", &path, None).await;
        assert!(res.status.is_success(), "GET {path} → {}: {}", res.status, res.text());
        assert_eq!(res.header("content-type"), "application/pdf", "{path}");
        assert!(
            res.header("content-disposition").starts_with("attachment"),
            "{path}: {}",
            res.header("content-disposition")
        );
        assert!(res.bytes.starts_with(b"%PDF-"), "{path}");
        for action in [
            &b"/JavaScript"[..],
            b"/JS ",
            b"/JS(",
            b"/Launch",
            b"/OpenAction",
            b"/AA ",
            b"/AA<<",
            b"/URI",
            b"/EmbeddedFile",
        ] {
            assert!(
                !res.bytes.windows(action.len()).any(|x| x == action),
                "{path} contains {:?}",
                String::from_utf8_lossy(action)
            );
        }
        n += 1;
    }
    assert!(n >= 5, "PDF routes found: {n}");
}

/// Look-alike identities: an email with a Cyrillic letter or an invisible character is a different account,
/// so it can never accept an invitation sent to the real address; a supplier's bill entered again with its
/// name or number in another Unicode form (NFD, full-width, zero-width characters) is still the same bill.
#[tokio::test]
async fn unicode_identity_tricks() {
    let Some(w) = world().await else { return };
    let (mut owner, cid) = w.owner("Uma", "Unicode Trading LLC").await;
    let base = format!("/api/companies/{cid}");
    // An invitation to admin@… is accepted only by that exact account.
    let real = format!("admin-{}@sweep.ae", w.run);
    let invite =
        owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": real, "role": "admin" }))).await;
    for fake in [
        format!("\u{0430}dmin-{}@sweep.ae", w.run),
        format!("admin-{}\u{200B}@sweep.ae", w.run),
        format!("ADMIN-{}@SWEEP.AE\u{2060}", w.run),
    ] {
        let mut b = Browser::new(&w.app);
        let mut body = b.device();
        body["name"] = json!("Mallory");
        body["email"] = json!(fake);
        body["password"] = json!(PW);
        let res = send(&w.app, b.request("POST", "/api/auth/register", &body.to_string(), false)).await;
        assert_clean(&format!("register {fake:?}"), &res);
        if res.status.is_success() {
            let pair = res.header("set-cookie").split(';').next().unwrap().to_string();
            b.cookie = Some(pair);
            b.enrol_totp(&fake, PW).await;
            sqlx::query("UPDATE users SET email_verified_at = now() WHERE email = $1")
                .bind(fake.to_lowercase())
                .execute(&w.db)
                .await
                .unwrap();
            let (status, _) =
                b.call("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
            assert!(status.is_client_error(), "{fake:?} accepted an invitation for {real}: {status}");
        }
    }
    // The same supplier document entered twice in other Unicode forms is caught as a duplicate.
    let bill = |supplier: &str, number: &str| {
        json!({ "date": "2026-11-20", "supplier_name": supplier, "document_number": number, "description": "Paper",
                "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" })
    };
    owner.ok("POST", &format!("{base}/expenses"), Some(bill("Café Trading", "INV-7"))).await;
    for (supplier, number) in [
        ("Cafe\u{301} Trading", "INV-7"),
        ("Café Trading", "INV\u{200B}-7"),
        ("Café Trading", "ＩＮＶ-7"),
        ("CAFÉ\u{FEFF} TRADING", "inv-7"),
        ("Café\u{00A0}Trading", "INV-7"),
    ] {
        let res = fetch(&owner, "POST", &format!("{base}/expenses"), Some(&bill(supplier, number))).await;
        assert_eq!(
            (res.status, res.json["error"].as_str()),
            (StatusCode::CONFLICT, Some("duplicate")),
            "{supplier:?} {number:?} is the same bill: {}",
            res.text()
        );
    }
}

#[test]
fn a_random_token_is_not_a_database_leak() {
    let token = r#"{"token":"einv_01a27f5f15f974959d7e77e2ba1cdfdd_YfcA2wcsQlxmv1qwTcFq2acqJKt3XDSZ57e7v6zcD3o"}"#;
    assert!(!scannable(token).contains("sqlx"));
    let leak = "error returned from database: relation \"x\" does not exist (sqlx::Error)";
    assert!(scannable(leak).contains("sqlx") && scannable(leak).contains("database:"));
}
