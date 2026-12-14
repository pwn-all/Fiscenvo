//! Connectors to Accredited Service Providers (ASPs, "corner 2" of the UAE 5-corner model).
//!
//! * `sandbox`: built-in simulator that accepts any document that passed the pre-issue check.
//! * `http`: a small vendor-neutral protocol (see docs/E-INVOICING.md), meant to sit in front of an
//!   ASP's own API or be implemented by the ASP directly.
//! * `acube`, `flick`: native adapters for two accredited ASPs whose UAE APIs are public and take our
//!   PINT AE XML as is (docs/E-INVOICING.md "Connecting an ASP").
//!
//! The endpoint URL is configured by company admins, so outgoing requests refuse non-public
//! addresses (SSRF protection), ignore redirects and time out.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::AspSettings;
use crate::error::{AppError, AppResult};
use crate::invoices::EInvoiceState;
use crate::{AppState, rfc3339};

pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xC0) == 64) // carrier-grade NAT 100.64.0.0/10
                || o[0] >= 224)
        }
        IpAddr::V6(v6) => {
            // Global unicast only (NAT64 64:ff9b::/96 and the like reach IPv4 hosts), minus 2001::/23 (Teredo…),
            // documentation (2001:db8::/32, 3fff::/20) and 6to4 (2002::/16).
            let [s0, s1, ..] = v6.segments();
            (s0 & 0xe000) == 0x2000
                && !((s0 == 0x2001 && s1 < 0x200)
                    || (s0 == 0x2001 && s1 == 0xdb8)
                    || s0 == 0x2002
                    || (s0 == 0x3fff && s1 < 0x1000))
        }
    }
}

/// DNS resolver that only returns public addresses, so a hostname cannot point the server at
/// internal services (including via DNS rebinding, since the filtered result is what gets dialled).
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| is_public(a.ip())).collect();
            if addrs.is_empty() {
                return Err("refusing to connect to a non-public address".into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

pub fn client(allow_insecure: bool) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Fiscenvo/", env!("CARGO_PKG_VERSION")))
        .min_tls_version(reqwest::tls::Version::TLS_1_2);
    let builder = if allow_insecure { builder } else { builder.https_only(true).dns_resolver(Arc::new(PublicOnly)) };
    builder.build().expect("HTTP client")
}

fn asp_error(message: impl Into<String>) -> AppError {
    AppError::new(StatusCode::FAILED_DEPENDENCY, "asp_error", message)
}

fn endpoint(st: &AppState, s: &AspSettings, path: &str) -> AppResult<reqwest::Url> {
    checked_url(st, s.endpoint_url.as_deref(), path)
}

/// Builds `{base}{path}` and refuses anything but public https endpoints (unless ALLOW_INSECURE_ASP).
pub fn checked_url(st: &AppState, base: Option<&str>, path: &str) -> AppResult<reqwest::Url> {
    let base = base.ok_or_else(|| asp_error("Endpoint URL is not configured"))?;
    let url =
        reqwest::Url::parse(&format!("{}{path}", base.trim_end_matches('/'))).map_err(|e| asp_error(e.to_string()))?;
    // IP literals bypass the resolver, so check them here.
    let literal = match url.host() {
        Some(url::Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
        _ => None,
    };
    if !st.cfg.allow_insecure_asp && (url.scheme() != "https" || literal.is_some_and(|ip| !is_public(ip))) {
        return Err(asp_error("Endpoint must be a public https URL"));
    }
    st.cfg.residency_check(url.host_str().unwrap_or_default())?;
    Ok(url)
}

/// Maps the bridge protocol response `{ "id", "status", "message" }` to our state. Only a 4xx
/// (rejected) or a 2xx JSON object with a reference is recorded; anything else (5xx, a redirect, an
/// HTML error page, no `id`) is an `asp_error` and nothing changes, so a retry is safe.
async fn read_state(res: reqwest::Response, fallback_ref: Option<&str>) -> AppResult<EInvoiceState> {
    let code = res.status();
    let body = crate::json_capped(res, 1024 * 1024).await;
    let message = body["message"].as_str().map(str::to_string);
    let blank = |r: &&str| !r.trim().is_empty();
    let asp_ref = body["id"].as_str().filter(blank).or(fallback_ref.filter(blank)).map(|r| r.trim().to_string());
    if !code.is_client_error() && (!code.is_success() || !body.is_object() || asp_ref.is_none()) {
        return Err(asp_error(
            message.unwrap_or_else(|| format!("Provider returned an unusable response (HTTP {code})")),
        ));
    }
    let status = if code.is_client_error() {
        "rejected"
    } else {
        match body["status"].as_str() {
            Some("accepted" | "delivered") => "accepted",
            Some("rejected") => "rejected",
            Some("failed") => "failed",
            _ => "submitted",
        }
    };
    Ok(EInvoiceState { status: status.into(), asp_ref, message, updated_at: Some(rfc3339(OffsetDateTime::now_utc())) })
}

pub async fn submit(st: &AppState, s: &AspSettings, xml: &str, uuid: Uuid) -> AppResult<EInvoiceState> {
    match s.provider.as_str() {
        "sandbox" => Ok(EInvoiceState {
            status: "accepted".into(),
            asp_ref: Some(format!("SANDBOX-{uuid}")),
            message: Some("Sandbox: validated locally, nothing was transmitted".into()),
            updated_at: Some(rfc3339(OffsetDateTime::now_utc())),
        }),
        "acube" => acube::submit(st, s, xml).await,
        "flick" => flick::submit(st, s, xml).await,
        "http" => {
            let mut req = st
                .asp_http
                .post(endpoint(st, s, "/documents")?)
                .header(reqwest::header::CONTENT_TYPE, "application/xml")
                .header("Idempotency-Key", uuid.to_string()) // retries never create duplicates
                .body(xml.to_string());
            if let Some(key) = &s.api_key {
                req = req.bearer_auth(key);
            }
            read_state(req.send().await.map_err(|e| asp_error(format!("Provider unreachable: {e}")))?, None).await
        }
        _ => Err(AppError::conflict("conflict", "No e-invoicing provider is configured (Settings → E-invoicing)")),
    }
}

pub async fn status(st: &AppState, s: &AspSettings, asp_ref: &str) -> AppResult<EInvoiceState> {
    match s.provider.as_str() {
        "sandbox" => Ok(EInvoiceState {
            status: "accepted".into(),
            asp_ref: Some(asp_ref.into()),
            message: Some("Sandbox: validated locally, nothing was transmitted".into()),
            updated_at: Some(rfc3339(OffsetDateTime::now_utc())),
        }),
        "acube" => acube::status(st, s, asp_ref).await,
        "flick" => flick::status(st, s, asp_ref).await,
        "http" => {
            let path =
                format!("/documents/{}", url::form_urlencoded::byte_serialize(asp_ref.as_bytes()).collect::<String>());
            let mut req = st.asp_http.get(endpoint(st, s, &path)?);
            if let Some(key) = &s.api_key {
                req = req.bearer_auth(key);
            }
            read_state(req.send().await.map_err(|e| asp_error(format!("Provider unreachable: {e}")))?, Some(asp_ref))
                .await
        }
        _ => Err(AppError::conflict("conflict", "No e-invoicing provider is configured")),
    }
}

/// Settings → E-invoicing "Test": signs in with the saved credentials and reads the account; sends nothing.
pub async fn check(st: &AppState, s: &AspSettings) -> AppResult<()> {
    match s.provider.as_str() {
        "sandbox" => Ok(()),
        "acube" => acube::check(st, s).await,
        "flick" => flick::check(st, s).await,
        _ => Err(AppError::conflict("conflict", "This provider has no connection test")),
    }
}

/// Whether `participant` (`scheme:value`) can receive over Peppol, as the company's ASP reads it from the network
/// (SML, then SMP): Flick's lookup, or the bridge protocol's `GET /participants/{participant}` answering
/// `{ "is_registered": true|false }` (docs/E-INVOICING.md "Buyers not on Peppol"). The participant goes to the ASP
/// only, which already receives every e-invoice.
pub async fn lookup(st: &AppState, s: &AspSettings, participant: &str) -> AppResult<bool> {
    match s.provider.as_str() {
        "flick" => flick::lookup(st, s, participant).await,
        "http" => {
            let mut url = endpoint(st, s, "/participants")?;
            url.path_segments_mut().map_err(|_| asp_error("Endpoint URL is not usable"))?.push(participant);
            let mut req = st.asp_http.get(url);
            if let Some(key) = &s.api_key {
                req = req.bearer_auth(key);
            }
            let res = req.send().await.map_err(offline)?;
            let code = res.status();
            let body = crate::json_capped(res, 64 * 1024).await;
            match body["is_registered"].as_bool() {
                Some(registered) if code.is_success() => Ok(registered),
                _ => Err(asp_error(format!("Provider gave no participant answer (HTTP {code})"))),
            }
        }
        _ => Err(AppError::conflict(
            "no_lookup",
            "This e-invoicing provider cannot look participants up: set the customer's e-invoicing status by hand",
        )),
    }
}

// ---------------------------------------------------------------------------
// Native adapters
// ---------------------------------------------------------------------------

fn offline(e: reqwest::Error) -> AppError {
    asp_error(format!("Provider unreachable: {e}"))
}

fn state(status: &str, asp_ref: Option<&str>, message: String) -> EInvoiceState {
    EInvoiceState {
        status: status.into(),
        asp_ref: asp_ref.map(str::to_string),
        message: Some(message),
        updated_at: Some(rfc3339(OffsetDateTime::now_utc())),
    }
}

fn nonblank(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// The text of the first element whose tag starts with `open`.
fn text<'a>(xml: &'a str, open: &str) -> Option<&'a str> {
    let rest = &xml[xml.find(open)? + open.len()..];
    let rest = &rest[rest.find('>')? + 1..];
    rest.get(..rest.find('<')?)
}

/// The document number (IBT-001) and the issuer's TIN, read back from the XML pint_ae.rs writes: the issuer
/// is the seller, or the buyer on a self-billed document (types 389 and 261).
// shortcut: compares the XML-escaped number; a number with & < > " ' never matches (the document is sent
// again), upgrade if numbering ever allows those characters.
fn issuer(xml: &str) -> Option<(&str, &str)> {
    let self_billed = matches!(text(xml, "TypeCode"), Some("389" | "261"));
    let party = if self_billed { "<cac:AccountingCustomerParty>" } else { "<cac:AccountingSupplierParty>" };
    Some((text(xml, "<cbc:ID")?, text(&xml[xml.find(party)?..], "<cbc:EndpointID")?))
}

/// A-Cube's UAE platform: <https://docs.acubeapi.com/documentation/gov-ae/>, OpenAPI
/// <https://docs.acubeapi.com/openapi/gov-ae-api.json>. Two fixed hosts; `endpoint_url` says which.
pub const ACUBE_PRODUCTION: &str = "https://ae.api.acubeapi.com";
pub const ACUBE_SANDBOX: &str = "https://ae-sandbox.api.acubeapi.com";
pub const ACUBE_HOSTS: [&str; 2] = [ACUBE_PRODUCTION, ACUBE_SANDBOX];

/// The sign-in host both environments share; a local test double (ALLOW_INSECURE_ASP) serves its own.
pub fn acube_login(base: &str) -> &str {
    if ACUBE_HOSTS.contains(&base) { "https://common.api.acubeapi.com" } else { base }
}

mod acube {
    use super::*;

    /// A 24-hour JWT for the account's email and password (docs: /documentation/common/authentication).
    // shortcut: signs in on every call while A-Cube asks for one sign-in a day; cache the token per company
    // if submissions are ever automated.
    async fn token(st: &AppState, s: &AspSettings) -> AppResult<String> {
        let base = s.endpoint_url.as_deref().unwrap_or_default();
        let env = if base == ACUBE_PRODUCTION { "production" } else { "sandbox" };
        let login = json!({ "email": s.account, "password": s.api_key, "environment": env });
        let res = st
            .asp_http
            .post(checked_url(st, Some(acube_login(base)), "/login")?)
            .json(&login)
            .send()
            .await
            .map_err(offline)?;
        let code = res.status();
        let body = crate::json_capped(res, 64 * 1024).await;
        match nonblank(&body["token"]) {
            Some(t) if code.is_success() => Ok(t.to_string()),
            _ if code == StatusCode::UNAUTHORIZED => {
                Err(asp_error("A-Cube refused the email or password (Settings → E-invoicing)"))
            }
            _ => Err(asp_error(format!("A-Cube sign-in failed (HTTP {code})"))),
        }
    }

    /// A GET on the API host: `None` on 404.
    async fn read(st: &AppState, s: &AspSettings, token: &str, path: &str) -> AppResult<Option<Value>> {
        let url = checked_url(st, s.endpoint_url.as_deref(), path)?;
        let res =
            st.asp_http.get(url).bearer_auth(token).header(ACCEPT, "application/json").send().await.map_err(offline)?;
        let code = res.status();
        if code == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = crate::json_capped(res, 4 * 1024 * 1024).await;
        if !code.is_success() || body.is_null() {
            return Err(asp_error(format!("A-Cube: {} (HTTP {code})", problem(&body))));
        }
        Ok(Some(body))
    }

    /// A collection: a plain array, or JSON-LD `member` should A-Cube ignore our `Accept`.
    fn items(v: &Value) -> &[Value] {
        v.as_array().or_else(|| v["member"].as_array()).map(Vec::as_slice).unwrap_or_default()
    }

    pub async fn submit(st: &AppState, s: &AspSettings, xml: &str) -> AppResult<EInvoiceState> {
        let token = token(st, s).await?;
        let (path, number_field) = if xml.contains("<CreditNote ") {
            ("/credit-notes", "creditNoteNumber")
        } else {
            ("/invoices", "invoiceNumber")
        };
        // A-Cube takes no idempotency key: a document an earlier attempt filed (its answer lost) is found among
        // the issuer's latest outgoing documents, newest first, and is not sent twice.
        let (number, tin) = issuer(xml).ok_or_else(|| asp_error("The XML has no document number or issuer TIN"))?;
        let tin = url::form_urlencoded::byte_serialize(tin.as_bytes()).collect::<String>();
        let list = format!("{path}?direction=outgoing&itemsPerPage=100&tin={tin}");
        if let Some(found) = read(st, s, &token, &list)
            .await?
            .as_ref()
            .and_then(|l| items(l).iter().find(|d| d[number_field].as_str() == Some(number)).map(parse))
        {
            return found;
        }
        let res = st
            .asp_http
            .post(checked_url(st, s.endpoint_url.as_deref(), path)?)
            .bearer_auth(&token)
            .header(CONTENT_TYPE, "application/xml")
            .header(ACCEPT, "application/json")
            .body(xml.to_string())
            .send()
            .await
            .map_err(offline)?;
        let code = res.status();
        let body = crate::json_capped(res, 1024 * 1024).await;
        // A-Cube's XML schema and PINT AE Schematron checks refused it: fix and send again.
        if code == StatusCode::BAD_REQUEST || code == StatusCode::UNPROCESSABLE_ENTITY {
            return Ok(state("rejected", None, format!("A-Cube: {}", problem(&body))));
        }
        if !code.is_success() {
            return Err(asp_error(format!("A-Cube: {} (HTTP {code})", problem(&body))));
        }
        parse(&body)
    }

    pub async fn status(st: &AppState, s: &AspSettings, asp_ref: &str) -> AppResult<EInvoiceState> {
        let token = token(st, s).await?;
        let id = url::form_urlencoded::byte_serialize(asp_ref.trim().as_bytes()).collect::<String>();
        // The reference does not say what it is: an invoice first, then a credit note.
        for path in ["/invoices", "/credit-notes"] {
            if let Some(d) = read(st, s, &token, &format!("{path}/{id}")).await? {
                return parse(&d);
            }
        }
        Err(asp_error("A-Cube does not know this document"))
    }

    pub async fn check(st: &AppState, s: &AspSettings) -> AppResult<()> {
        let token = token(st, s).await?;
        match read(st, s, &token, "/legal-entities").await? {
            Some(l) if !items(&l).is_empty() => Ok(()),
            _ => Err(asp_error("This A-Cube account has no legal entity yet: onboard the company in A-Cube first")),
        }
    }

    /// The lifecycle (docs: /documentation/gov-ae/documents/lifecycle): `accepted` and `rejected`, the buyer's
    /// ASP's answer, are final; A-Cube retries everything else itself, failed hand-overs included.
    pub(super) fn parse(d: &Value) -> AppResult<EInvoiceState> {
        let id = nonblank(&d["uuid"]).ok_or_else(|| asp_error("A-Cube answered without a document id"))?;
        let status = nonblank(&d["status"]).unwrap_or("unknown");
        let ours = match status {
            "accepted" => "accepted",
            "rejected" => "rejected",
            _ => "submitted",
        };
        Ok(state(ours, Some(id), format!("A-Cube: {}", status.replace('_', " "))))
    }

    /// An RFC 7807 problem (`detail`, `title`) or its constraint violations (`violations[].message`).
    pub(super) fn problem(b: &Value) -> String {
        let violations: Vec<&str> =
            b["violations"].as_array().into_iter().flatten().filter_map(|v| v["message"].as_str()).take(5).collect();
        if !violations.is_empty() {
            return violations.join("; ");
        }
        nonblank(&b["detail"]).or(nonblank(&b["title"])).unwrap_or("unexpected answer").to_string()
    }
}

/// Flick's UAE API: <https://developer.flick.network/api-references/regional/uae/reference>, OpenAPI
/// <https://developer.flick.network/openapi-files/regional/uae-api-references.yaml>. The base URL is the one
/// Flick assigns to the customer; every call acts for the participant in `account`.
mod flick {
    use super::*;

    fn url(st: &AppState, s: &AspSettings, tail: &str) -> AppResult<reqwest::Url> {
        let pid = s.account.as_deref().and_then(|a| Uuid::parse_str(a).ok());
        let pid = pid.ok_or_else(|| asp_error("The Flick participant id is not configured"))?;
        checked_url(st, s.endpoint_url.as_deref(), &format!("/v1/participants/{pid}{tail}"))
    }

    async fn call(req: reqwest::RequestBuilder, s: &AspSettings) -> AppResult<(StatusCode, Value)> {
        let mut key = HeaderValue::from_str(s.api_key.as_deref().unwrap_or_default())
            .map_err(|_| asp_error("The Flick API key is not valid"))?;
        key.set_sensitive(true);
        let res =
            req.header("X-Flick-Auth-Key", key).header(ACCEPT, "application/json").send().await.map_err(offline)?;
        let code = res.status();
        Ok((code, crate::json_capped(res, 1024 * 1024).await))
    }

    /// The envelope's `message`, or that of the bare `{ error, message }` a 401 or 403 carries.
    fn fail(code: StatusCode, b: &Value) -> AppError {
        asp_error(format!("Flick: {} (HTTP {code})", nonblank(&b["message"]).unwrap_or("unexpected answer")))
    }

    pub async fn submit(st: &AppState, s: &AspSettings, xml: &str) -> AppResult<EInvoiceState> {
        // `no_error`: a number already filed (an earlier attempt whose answer was lost) answers 200 with that
        // document instead of 409, so a retry never files twice.
        let req = st
            .asp_http
            .post(url(st, s, "/documents/native?no_error=true")?)
            .header(CONTENT_TYPE, "application/xml")
            .body(xml.to_string());
        let (code, b) = call(req, s).await?;
        // Unreadable, not issued by this participant, or refused by the UBL schema or the PINT AE Schematron.
        if code == StatusCode::BAD_REQUEST && b["status"] == "bad_request" {
            let issues: Vec<String> = b["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| i["severity"] != "warning")
                .filter_map(|i| {
                    let m = i["message"].as_str()?;
                    Some(nonblank(&i["code"]).map_or_else(|| m.to_string(), |c| format!("{c}: {m}")))
                })
                .take(5)
                .collect();
            let why = if issues.is_empty() {
                nonblank(&b["message"]).unwrap_or("refused").to_string()
            } else {
                issues.join("; ")
            };
            return Ok(state("rejected", None, format!("Flick: {why}")));
        }
        match nonblank(&b["data"]["document_id"]) {
            Some(id) if code.is_success() => Ok(parse(&b["data"], id)),
            _ => Err(fail(code, &b)),
        }
    }

    pub async fn status(st: &AppState, s: &AspSettings, asp_ref: &str) -> AppResult<EInvoiceState> {
        // Flick answers anything but its own UUIDs with a 500 HTML page.
        let id = Uuid::parse_str(asp_ref.trim()).map_err(|_| asp_error("Not a Flick document id"))?;
        let (code, b) = call(st.asp_http.get(url(st, s, &format!("/documents/{id}"))?), s).await?;
        // A 2xx without a status (a proxy's HTML page, a cut-off body) says nothing: the stored state stays.
        match nonblank(&b["data"]["status"]) {
            Some(_) if code.is_success() => Ok(parse(&b["data"], &id.to_string())),
            _ => Err(fail(code, &b)),
        }
    }

    pub async fn check(st: &AppState, s: &AspSettings) -> AppResult<()> {
        let (code, b) = call(st.asp_http.get(url(st, s, "")?), s).await?;
        if code.is_success() { Ok(()) } else { Err(fail(code, &b)) }
    }

    /// `GET /v1/peppol/lookup/{scheme:value}`: `data.is_registered`, false being an answer, not an error.
    pub async fn lookup(st: &AppState, s: &AspSettings, participant: &str) -> AppResult<bool> {
        let mut url = checked_url(st, s.endpoint_url.as_deref(), "/v1/peppol/lookup")?;
        url.path_segments_mut().map_err(|_| asp_error("Endpoint URL is not usable"))?.push(participant);
        let (code, b) = call(st.asp_http.get(url), s).await?;
        match b["data"]["is_registered"].as_bool() {
            Some(registered) if code.is_success() => Ok(registered),
            _ => Err(fail(code, &b)),
        }
    }

    /// `status` folds the FTA-reporting and Peppol-delivery tracks: `completed` is done; `failed` is final only
    /// once a track has settled without success, otherwise Flick is still retrying.
    pub(super) fn parse(d: &Value, id: &str) -> EInvoiceState {
        let status = nonblank(&d["status"]).unwrap_or("unknown");
        let settled_failure = ["reporting", "exchange"].iter().any(|t| d[t]["settled"] == true && d[t]["ok"] == false);
        let ours = match status {
            "completed" => "accepted",
            "failed" if settled_failure => "failed",
            _ => "submitted",
        };
        let errors: Vec<&str> =
            d["errors"].as_array().into_iter().flatten().filter_map(|e| e["message"].as_str()).take(3).collect();
        let message = match (errors.is_empty(), d["is_duplicate"] == true) {
            (false, _) => errors.join("; "),
            (true, true) => format!("already filed with this number ({status})"),
            (true, false) => status.to_string(),
        };
        state(ours, Some(id), format!("Flick: {message}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ip_filter() {
        for ip in [
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::a00:1",
            "::a9fe:a9fe",
            "2001::a9fe:a9fe",
            "2001:db8::1",
            "2002:a9fe:a9fe::1",
            "3fff::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} must be blocked");
        }
        for ip in ["1.1.1.1", "94.200.1.1", "2a00:1450:4001::200e"] {
            assert!(is_public(ip.parse().unwrap()), "{ip} must be allowed");
        }
    }

    #[test]
    fn issuer_is_read_back_from_our_xml() {
        // Every scenario the PINT AE samples cover, the self-billed one (we are the buyer) included.
        for (name, xml) in crate::pint_ae::tests::samples() {
            let number = format!("T-{name}");
            assert_eq!(issuer(&xml), Some((number.as_str(), "1001234567")), "{name}");
        }
        assert_eq!(issuer("<Invoice><cbc:ID>1</cbc:ID></Invoice>"), None);
    }

    #[test]
    fn acube_answers_map_to_our_states() {
        let ours = |status: &str| acube::parse(&json!({ "uuid": "a-1", "status": status })).unwrap().status;
        let got = ["accepted", "rejected", "processed", "delivered", "sending_failed", "delivery_failed"].map(ours);
        assert_eq!(got, ["accepted", "rejected", "submitted", "submitted", "submitted", "submitted"]);
        assert!(acube::parse(&json!({ "status": "processed" })).is_err(), "no id: nothing is recorded");
        let violations = json!({ "status": 422, "detail": "invalid", "violations": [
            { "propertyPath": "", "message": "[ibr-159-ae] exchange rate missing" },
            { "propertyPath": "", "message": "[ibr-128-ae] emirate" }
        ] });
        assert_eq!(acube::problem(&violations), "[ibr-159-ae] exchange rate missing; [ibr-128-ae] emirate");
        assert_eq!(
            acube::problem(&json!({ "title": "Not Found", "detail": "Legal entity not found" })),
            "Legal entity not found"
        );
        assert_eq!(acube::problem(&Value::Null), "unexpected answer");
        assert_eq!(acube_login(ACUBE_SANDBOX), "https://common.api.acubeapi.com");
        assert_eq!(acube_login("http://127.0.0.1:1"), "http://127.0.0.1:1", "a test double signs in itself");
    }

    #[test]
    fn flick_answers_map_to_our_states() {
        let ours = |d: Value| flick::parse(&d, "01a0").status;
        assert_eq!(ours(json!({ "status": "processing" })), "submitted");
        assert_eq!(ours(json!({ "status": "completed" })), "accepted");
        assert_eq!(ours(json!({ "status": "failed", "exchange": { "settled": false, "ok": null } })), "submitted");
        assert_eq!(ours(json!({ "status": "failed", "reporting": { "settled": true, "ok": false } })), "failed");
        let dup = flick::parse(&json!({ "status": "processing", "is_duplicate": true }), "01a0");
        assert_eq!(dup.message.as_deref(), Some("Flick: already filed with this number (processing)"));
        let refused = json!({ "status": "failed", "errors": [{ "message": "The recipient's access point rejected the transmission." }] });
        let failed = flick::parse(&refused, "01a0");
        assert_eq!(failed.message.as_deref(), Some("Flick: The recipient's access point rejected the transmission."));
        assert_eq!(failed.asp_ref.as_deref(), Some("01a0"));
    }
}
