//! UAE PASS signatures (docs/COMPLIANCE.md "UAE PASS signatures"; Decree-Law 46/2021 Art. 18(3): only a qualified
//! signature equals a handwritten one), the eSign flow of the UAE PASS signature integration guide (docs.uaepass.ae):
//!
//! 1. The company stores its own UAE PASS client (staging or production; the secret write-only).
//! 2. A member asks someone to sign a PDF with UAE PASS (`files/links.rs` `sign`): with an access token of that client
//!    (`client_credentials`) the server creates a signer process with the PDF, for a qualified PAdES signature, and
//!    puts its signing address on the link's page; the link's data keeps the process (sealed).
//! 3. The signer opens the link, is sent to UAE PASS, signs there (UAE PASS identifies them; SOP1 accounts cannot
//!    sign) and comes back to the link's page with `status` and `signer_process_id` (`links::public_uaepass`).
//! 4. A member's next visit fetches the signed PDF from UAE PASS (`fetch_signed`), keeps it as the file's newest
//!    version only if it is the document sent with a signature added (`signs`), and deletes the process once that
//!    version is stored (`delete_process`).
//!
//! Every call goes through `AppState::outbound` (residency allow-list), only to UAE PASS's two hosts (plain http on
//! this machine only with `ALLOW_INSECURE_ASP`, a test double), and the addresses UAE PASS returns must be on its own
//! host.

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Creds {
    base_url: String,
    client_id: String,
    client_secret: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CredsIn {
    base_url: String,
    client_id: String,
    client_secret: Option<String>,
}

/// UAE PASS's staging or production host; plain http on this machine only with the development switch (a test
/// double): otherwise any admin could have the server post the client's secret to a service on this machine.
fn check_url(url: &str, insecure: bool) -> bool {
    url == STAGING
        || url == PRODUCTION
        || (insecure
            && reqwest::Url::parse(url)
                .is_ok_and(|u| u.scheme() == "http" && crate::config::is_local(u.host_str().unwrap_or(""))))
}

async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Creds>> {
    let row: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM uaepass_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    row.map(|d| open_doc(&ctx.dek, "uaepass_settings", ctx.id, &d)).transpose()
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CredsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let base = req.base_url.trim().trim_end_matches('/').to_string();
    let client_id = req.client_id.trim().to_string();
    let mut e = Errors::default();
    if !check_url(&base, st.cfg.allow_insecure_asp) {
        e.add("base_url", "invalid");
    }
    if client_id.is_empty() || client_id.len() > 200 {
        e.add("client_id", "invalid");
    }
    // The write-only secret stays only with the environment and client it was given for (like the e-invoicing
    // provider's key with its URL).
    let kept = load(&st, &ctx).await?.filter(|c| c.base_url == base && c.client_id == client_id);
    let secret = req.client_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let secret = secret.or(kept.map(|c| c.client_secret).filter(|s| !s.is_empty()));
    if secret.is_none() {
        e.add("client_secret", "required");
    }
    e.finish()?;
    let creds = Creds { base_url: base, client_id, client_secret: secret.unwrap_or_default() };
    // Under the company lock: a key rotation meanwhile refuses this write instead of it sealing with the old key.
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO uaepass_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "uaepass_settings", ctx.id, &creds))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "uaepass.settings", json!({})).await;
    Ok(Json(json!({ "base_url": creds.base_url, "client_id": creds.client_id, "secret": true })))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let c = load(&st, &ctx).await?;
    Ok(Json(match c {
        Some(c) => json!({ "base_url": c.base_url, "client_id": c.client_id, "secret": !c.client_secret.is_empty() }),
        None => json!({ "base_url": Value::Null, "client_id": Value::Null, "secret": false }),
    }))
}

/// The staging and production hosts (docs.uaepass.ae "Endpoints"); plain http only for this machine (tests).
pub const STAGING: &str = "https://stg-id.uaepass.ae";
pub const PRODUCTION: &str = "https://id.uaepass.ae";
const SCOPE: &str = "urn:safelayer:eidas:sign:process:document";

fn environment(base: &str) -> &'static str {
    if base == PRODUCTION { "production" } else { "staging" }
}

/// A signer process UAE PASS created for a signature link (sealed in the link's data): its id and the address of the
/// document to fetch once signed.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Process {
    pub id: String,
    pub document_url: String,
}

/// An access token of the company's UAE PASS client (`client_credentials`, the signing scope; valid 10 minutes).
async fn token(st: &AppState, c: &Creds) -> AppResult<String> {
    // Saved before plain http needed the development switch: the secret is not sent there.
    if !check_url(&c.base_url, st.cfg.allow_insecure_asp) {
        return Err(AppError::conflict("not_configured", "Set the UAE PASS credentials first"));
    }
    let url = format!("{}/trustedx-authserver/oauth/main-as/token", c.base_url);
    let form = format!(
        "grant_type=client_credentials&scope={}",
        url::form_urlencoded::byte_serialize(SCOPE.as_bytes()).collect::<String>()
    );
    let res = st
        .outbound(reqwest::Method::POST, &url)?
        .basic_auth(&c.client_id, Some(&c.client_secret))
        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .map_err(|_| unavailable())?;
    let (code, page) = (res.status(), crate::web_page(&res));
    let body = crate::json_capped(res, 64 * 1024).await;
    match body["access_token"].as_str().filter(|t| code.is_success() && !t.is_empty() && t.len() < 4096) {
        Some(t) => Ok(t.to_string()),
        None if [400, 401].contains(&code.as_u16()) && !page => Err(AppError::conflict(
            "uaepass_refused",
            "UAE PASS refused the client id or secret (Settings → Compliance)",
        )),
        None => Err(unavailable()),
    }
}

fn unavailable() -> AppError {
    AppError::new(StatusCode::FAILED_DEPENDENCY, "uaepass_unavailable", "UAE PASS did not answer; try again")
}

/// An address UAE PASS gave: on its own host (the signer's browser is sent there, and the server fetches from it).
fn same_host(base: &str, url: &str) -> bool {
    let (Ok(b), Ok(u)) = (reqwest::Url::parse(base), reqwest::Url::parse(url)) else { return false };
    b.scheme() == u.scheme() && b.host_str() == u.host_str() && b.port_or_known_default() == u.port_or_known_default()
}

/// The signer process of a link (docs.uaepass.ae "Creating the document signature process"): the PDF and a qualified
/// PAdES signature on its last page; the signer comes back to the link's page (`finish_callback_url`). Returns the
/// process, sealed into the link, and the address to send the signer to, put on the link's page.
pub(crate) async fn start(st: &AppState, ctx: &CompanyCtx, link: Uuid, pdf: &[u8]) -> AppResult<(Process, String)> {
    let c = load(st, ctx)
        .await?
        .ok_or_else(|| AppError::conflict("not_configured", "Set the UAE PASS credentials first"))?;
    let token = token(st, &c).await?;
    let process = json!({
        "process_type": "urn:safelayer:eidas:processes:document:sign:esigp",
        "labels": [["digitalid", "server", "qualified"]],
        "signer": {
            "signature_policy_id": "urn:safelayer:eidas:policies:sign:document:pdf",
            "parameters": {
                "type": "pades-baseline",
                "signature_field": {
                    "name": "Sign1",
                    "location": { "page": { "number": "last" }, "rectangle": { "x": 100, "y": 110, "height": 150, "width": 400 } },
                    "appearance": { "signature_details": { "details": [
                        { "type": "subject", "title": "Signer Name: " }, { "type": "date", "title": "Signature Date: " }] } }
                }
            }
        },
        "ui_locales": ["en_US"],
        "finish_callback_url": format!("{}/f/{link}", st.cfg.public_url.trim_end_matches('/')),
        "views": { "document_agreement": { "skip_server_id": "true" } },
        "timestamp": { "provider_id": "urn:uae:tws:generation:policy:digitalid" }
    });
    let (content_type, body) = crate::voice::multipart(
        &[("process", process.to_string())],
        ("document", "document.pdf", pdf),
        "application/pdf",
    );
    let url = format!("{}/trustedx-resources/esignsp/v2/signer_processes", c.base_url);
    let res = st
        .outbound(reqwest::Method::POST, &url)?
        .bearer_auth(&token)
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .body(body)
        .send()
        .await
        .map_err(|_| unavailable())?;
    let (code, page) = (res.status(), crate::web_page(&res));
    let v = crate::json_capped(res, 256 * 1024).await;
    let id = v["id"].as_str().filter(|i| {
        !i.is_empty() && i.len() <= 100 && i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    });
    let sign_url = v["tasks"]["pending"][0]["url"].as_str().filter(|u| same_host(&c.base_url, u));
    let document_url = v["documents"][0]["url"].as_str().filter(|u| same_host(&c.base_url, u));
    match (code.is_success(), id, sign_url, document_url) {
        (true, Some(id), Some(sign), Some(doc)) => {
            Ok((Process { id: id.to_string(), document_url: doc.to_string() }, sign.to_string()))
        }
        _ if code.is_client_error() && !page => {
            Err(AppError::conflict("uaepass_refused", format!("UAE PASS refused the document (HTTP {code})")))
        }
        _ => Err(unavailable()),
    }
}

/// SHA-256 of a signer process id, as `file_links.uaepass_process` keeps it.
pub(crate) fn process_hash(id: &str) -> Vec<u8> {
    crate::crypto::sha256(id.as_bytes()).to_vec()
}

/// The signed PDF of a finished process, fetched with the company's client: `Ok(None)` when UAE PASS no longer has it
/// (deleted or expired: the link opens for signing again). The process stays until its signed version is stored.
pub(crate) async fn fetch_signed(st: &AppState, ctx: &CompanyCtx, p: &Process) -> AppResult<Option<Vec<u8>>> {
    let c = load(st, ctx)
        .await?
        .ok_or_else(|| AppError::conflict("not_configured", "Set the UAE PASS credentials first"))?;
    if !same_host(&c.base_url, &p.document_url) {
        return Ok(None); // another environment since: that process is not this client's
    }
    let token = token(st, &c).await?;
    let res = st
        .outbound(reqwest::Method::GET, &format!("{}/content", p.document_url))?
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|_| unavailable())?;
    match res.status() {
        // A gateway's page, whatever its status, is not UAE PASS saying the document is gone, nor the document.
        _ if crate::web_page(&res) => return Err(unavailable()),
        StatusCode::NOT_FOUND | StatusCode::GONE => return Ok(None),
        c if !c.is_success() => return Err(unavailable()),
        _ => {}
    }
    crate::body_capped(res, crate::files::FILE_MAX + 2 * 1024 * 1024).await.ok_or_else(unavailable).map(Some)
}

/// Deletes a process at UAE PASS once its signed version is committed (`links::uaepass_copy`), never before: a store
/// that fails fetches it again at the next visit, and a document that is not the signed one leaves the process for
/// the signer to finish.
pub(crate) async fn delete_process(st: &AppState, ctx: &CompanyCtx, p: &Process) {
    let Ok(Some(c)) = load(st, ctx).await else { return };
    let Ok(token) = token(st, &c).await else { return };
    let url = format!("{}/trustedx-resources/esignsp/v2/signer_processes/{}", c.base_url, p.id);
    if let Ok(req) = st.outbound(reqwest::Method::DELETE, &url) {
        let _ = req.bearer_auth(&token).send().await; // shortcut: a process left behind expires at UAE PASS
    }
}

/// What the signature UAE PASS added says: the name on the signing certificate and the time of UAE PASS's signature
/// timestamp (PAdES puts no signing time among the signed attributes), when present.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Signed {
    pub name: Option<String>,
    pub timestamp: Option<String>,
}

/// A signed PDF is the document sent with UAE PASS's signature added. A PAdES signature is an incremental update: the
/// file starts with every byte of the original, and a signature added after it (ETSI.CAdES.detached; later revisions,
/// such as UAE PASS's document timestamp and validation data, may follow) covers the file from its start through the
/// original, its CMS holding the digest of exactly those bytes (`messageDigest` over the ByteRange, RFC 5652 §11.2;
/// ISO 32000-1 §12.8.1). Neither the signature value nor the certificate chain is checked: the file comes from UAE
/// PASS itself, over TLS, with the company's client.
pub(crate) fn signs(original: &[u8], signed: &[u8]) -> Option<Signed> {
    if !(signed.len() > original.len() && signed.starts_with(original) && original.starts_with(b"%PDF")) {
        return None;
    }
    (original.len()..signed.len())
        .filter(|&i| signed[i..].starts_with(b"/ByteRange"))
        .take(16) // UAE PASS adds two (its signature, its document timestamp): each one tried hashes the file
        .find_map(|i| signature(original.len(), signed, i + b"/ByteRange".len()))
}

const SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
const SIGNATURE_TIMESTAMP: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x10, 0x02, 0x0e];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];

/// The signature whose `/ByteRange` array starts at `at`, when it is a detached CMS signature covering the file from
/// its start through the original and around its own `/Contents`, and its digest is of those bytes.
fn signature(original: usize, pdf: &[u8], at: usize) -> Option<Signed> {
    let mut rest = pdf.get(at..)?.trim_ascii_start().strip_prefix(b"[")?;
    let mut range = [0usize; 4];
    for n in &mut range {
        rest = rest.trim_ascii_start();
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        *n = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
        rest = &rest[digits..];
    }
    let [start, b, c, len] = range;
    let end = c.checked_add(len)?;
    if start != 0
        || b <= original
        || c <= b.saturating_add(1)
        || end > pdf.len()
        || pdf[b] != b'<'
        || pdf[c - 1] != b'>'
    {
        return None;
    }
    let cms = data_encoding::HEXLOWER_PERMISSIVE.decode(&pdf[b + 1..c - 1]).ok()?;
    let (encapsulated, certificates, signer) = signed_data(&cms)?;
    if encapsulated.is_some() {
        return None; // a document timestamp (ETSI.RFC3161) signs its own token, not the document
    }
    let (mut sid, mut algorithm, mut attributes, mut unsigned) = (None, None, None, None);
    for (i, (tag, v)) in items(signer).enumerate() {
        match (i, tag) {
            (1, 0x30) => sid = Some(v),
            (2, 0x30) => algorithm = items(v).next(),
            (_, 0xa0) => attributes = Some(v),
            (_, 0xa1) => unsigned = Some(v),
            _ => {}
        }
    }
    let (0x04, sent, _) = der(attribute(attributes?, MESSAGE_DIGEST)?)? else { return None };
    let (0x06, algorithm) = algorithm? else { return None };
    if digest(algorithm, &pdf[..b], &pdf[c..end])? != sent {
        return None;
    }
    Some(Signed {
        name: sid.and_then(|sid| common_name(certificates, sid)),
        timestamp: unsigned.and_then(|u| attribute(u, SIGNATURE_TIMESTAMP)).and_then(generated_at),
    })
}

/// One DER element (X.690 §8.1, tags below 31): its tag, its contents and what follows it.
fn der(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let len = if first < 0x80 {
        usize::from(first)
    } else {
        let n = usize::from(first & 0x7f);
        let bytes = rest.get(..n).filter(|_| (1..=4).contains(&n))?;
        rest = &rest[n..];
        bytes.iter().fold(0, |l, &x| (l << 8) | usize::from(x))
    };
    Some((tag, rest.get(..len)?, rest.get(len..)?))
}

/// The elements in a constructed element's contents, as (tag, contents).
fn items(mut b: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (tag, v, rest) = der(b)?;
        b = rest;
        Some((tag, v))
    })
}

type SignedData<'a> = (Option<&'a [u8]>, &'a [u8], &'a [u8]);

/// A CMS ContentInfo of SignedData (RFC 5652 §5): its encapsulated content (`None` when detached), its certificates
/// and its first SignerInfo.
fn signed_data(b: &[u8]) -> Option<SignedData<'_>> {
    let (0x30, info, _) = der(b)? else { return None };
    let mut info = items(info);
    let (0xa0, sd) = info.next().filter(|o| *o == (0x06, SIGNED_DATA)).and(info.next())? else { return None };
    let (0x30, sd, _) = der(sd)? else { return None };
    let (mut content, mut certificates, mut signer) = (None, &[][..], None);
    for (i, (tag, v)) in items(sd).enumerate() {
        match (i, tag) {
            (2, 0x30) => content = items(v).nth(1).filter(|e| e.0 == 0xa0).and_then(|(_, e)| der(e)).map(|(_, c, _)| c),
            (_, 0xa0) => certificates = v,
            (i, 0x31) if i > 2 => signer = items(v).next().map(|(_, s)| s),
            _ => {}
        }
    }
    Some((content, certificates, signer?))
}

/// The first value (a whole DER element) of attribute `oid` among a SignerInfo's attributes.
fn attribute<'a>(attributes: &'a [u8], oid: &[u8]) -> Option<&'a [u8]> {
    items(attributes).find_map(|(_, a)| {
        let mut a = items(a);
        a.next().filter(|o| *o == (0x06, oid)).and(a.next()).map(|(_, values)| values)
    })
}

fn digest(algorithm: &[u8], a: &[u8], b: &[u8]) -> Option<Vec<u8>> {
    fn of<D: sha2::Digest>(a: &[u8], b: &[u8]) -> Vec<u8> {
        D::new().chain_update(a).chain_update(b).finalize().to_vec()
    }
    match algorithm {
        SHA256 => Some(of::<sha2::Sha256>(a, b)),
        SHA384 => Some(of::<sha2::Sha384>(a, b)),
        SHA512 => Some(of::<sha2::Sha512>(a, b)),
        _ => None,
    }
}

/// The common name of the certificate the signer identifies (`IssuerAndSerialNumber`): one line, at most 200
/// characters. Only the name: the certificate's other attributes (an ID number among them) are not kept.
fn common_name(certificates: &[u8], sid: &[u8]) -> Option<String> {
    let mut sid = items(sid);
    let (issuer, serial) = (sid.next()?, sid.next()?);
    let subject = items(certificates).find_map(|(_, certificate)| {
        let (0x30, tbs) = items(certificate).next()? else { return None };
        // serialNumber, signature, issuer, validity, subject (after the optional [0] version)
        let f: Vec<_> = items(tbs).filter(|e| e.0 != 0xa0).take(5).collect();
        (f.len() == 5 && f[0] == serial && f[2] == issuer).then_some(f[4].1)
    })?;
    let (tag, value) = items(subject).flat_map(|(_, rdn)| items(rdn)).find_map(|(_, pair)| {
        let mut pair = items(pair);
        pair.next().filter(|o| *o == (0x06, COMMON_NAME)).and(pair.next())
    })?;
    let name = std::str::from_utf8(value).ok().filter(|_| matches!(tag, 0x0c | 0x13 | 0x16))?.trim();
    (!name.is_empty() && name.chars().count() <= 200 && !name.chars().any(char::is_control)).then(|| name.to_string())
}

/// The time of a signature timestamp token (RFC 3161 §2.4.2 `genTime`), as RFC 3339 in UTC.
fn generated_at(token: &[u8]) -> Option<String> {
    let (Some(info), _, _) = signed_data(token)? else { return None };
    let (0x30, info, _) = der(info)? else { return None };
    let (_, t) = items(info).find(|e| e.0 == 0x18)?;
    let t = std::str::from_utf8(t).ok().filter(|t| t.ends_with('Z'))?;
    let d = t.get(..14).filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    let at = format!("{}-{}-{}T{}:{}:{}Z", &d[..4], &d[4..6], &d[6..8], &d[8..10], &d[10..12], &d[12..14]);
    time::OffsetDateTime::parse(&at, &time::format_description::well_known::Rfc3339).ok().map(|_| at)
}

/// The evidence a UAE PASS signed version carries (sealed with the file): a qualified signature (Decree-Law 46/2021
/// Art. 18(3)) made in UAE PASS, which identified the signer; the signer's identity is in the PDF's signature, of
/// which the name on the certificate and UAE PASS's timestamp are kept.
pub(crate) fn evidence(base_url: &str, p: &Process, original: &[u8], signed: &[u8], s: &Signed) -> Value {
    json!({
        "method": "uaepass", "level": "qualified", "environment": environment(base_url), "process_id": p.id,
        "sha256": crate::crypto::hex(&crate::crypto::sha256(original)),
        "signed_sha256": crate::crypto::hex(&crate::crypto::sha256(signed)),
        "certificate_name": s.name, "timestamp": s.timestamp,
        "kind": "qualified electronic signature through UAE PASS (Federal Decree-Law No. 46 of 2021, Art. 18)",
    })
}

/// The base URL of the company's client (its environment for the evidence), when set.
pub(crate) async fn base_url(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<String>> {
    Ok(load(st, ctx).await?.map(|c| c.base_url))
}

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "uaepass_settings.data",
    aad: "uaepass_settings",
    select: "SELECT company_id AS id, data FROM uaepass_settings WHERE company_id = $1",
    update: "UPDATE uaepass_settings SET data = $2 WHERE company_id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/uaepass/settings", get(get_settings).put(put_settings))
}

/// Whether this company has stored UAE PASS credentials (the onboarding step).
pub async fn configured(st: &AppState, company: Uuid) -> AppResult<bool> {
    let yes: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM uaepass_settings WHERE company_id = $1)")
        .bind(company)
        .fetch_one(&st.db)
        .await?;
    Ok(yes)
}

#[cfg(test)]
#[path = "../tests/common/pades.rs"]
pub(crate) mod pades;

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &[u8] = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n";

    /// The document sent with a signature added: kept with the name on the certificate and the timestamp's time, also
    /// when later revisions follow; a covered byte changed, a bare signature dictionary, or another document: refused.
    #[test]
    fn a_signature_added_to_the_document_sent() {
        let signed = pades::pades(ORIGINAL, "Khalid Nasser", "20261214093000Z");
        let found = Signed { name: Some("Khalid Nasser".into()), timestamp: Some("2026-12-14T09:30:00Z".into()) };
        assert_eq!(signs(ORIGINAL, &signed), Some(found));
        let mut later = signed.clone();
        later.extend(b"5 0 obj\n<< /Type /DSS /Certs [] >>\nendobj\n%%EOF\n");
        assert!(signs(ORIGINAL, &later).is_some(), "validation data after it");

        let at = |needle: &[u8]| signed.windows(needle.len()).position(|w| w == needle).unwrap();
        for (i, what) in [(at(b"/Filter"), "the signature dictionary"), (signed.len() - 3, "after the Contents")] {
            let mut changed = signed.clone();
            changed[i] ^= 0x20;
            assert_eq!(signs(ORIGINAL, &changed), None, "{what}");
        }
        let mut bare = ORIGINAL.to_vec();
        bare.extend(b"4 0 obj\n<< /Type /Sig /ByteRange [0 10 20 5] >>\nendobj\n");
        assert_eq!(signs(ORIGINAL, &bare), None);
        let other = pades::pades(b"%PDF-1.4\n% another\n", "Khalid Nasser", "20261214093000Z");
        assert_eq!(signs(ORIGINAL, &other), None);
        assert_eq!(signs(ORIGINAL, ORIGINAL), None, "unsigned");
    }
}
