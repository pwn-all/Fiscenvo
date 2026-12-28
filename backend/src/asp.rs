//! Connectors to Accredited Service Providers (ASPs, "corner 2" of the UAE 5-corner model).
//!
//! * `sandbox`: built-in simulator that accepts any document that passed the pre-issue check.
//! * `http`: a small vendor-neutral protocol (see docs/E-INVOICING.md), meant to sit in front of an
//!   ASP's own API or be implemented by the ASP directly.
//! * `acube`, `flick`: native adapters for two accredited ASPs whose UAE APIs are public and take our
//!   PINT AE XML as is (docs/E-INVOICING.md "Connecting an ASP").
//!
//! An answer carries the document's status and, where the provider tells them apart, its Peppol delivery to the
//! buyer (corner 4) and its reporting to the FTA (corner 5). The endpoint URL is configured by company admins,
//! so outgoing requests refuse non-public addresses (SSRF protection), ignore redirects and time out.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::AspSettings;
use crate::error::{AppError, AppResult};
use crate::invoices::{EInvoiceState, Track};
use crate::{AppState, rfc3339};

/// Where a provider sends documents: `live` (an ASP's production service), `test` (an ASP's own test service)
/// or `sandbox` (the built-in simulator, nothing leaves). Only a transmission through an accredited provider
/// counts (MD 243/2025 Art. 6(5), (7)), so only a live one makes a document sent.
pub fn environment(s: &AspSettings) -> &'static str {
    // As a URL parser reads the host: in capitals, with its default port or a path, the test host is the test host.
    let origin = |u: &str| reqwest::Url::parse(u).ok().map(|u| u.origin());
    let at = |host: &str| s.endpoint_url.as_deref().and_then(origin).is_some_and(|o| Some(o) == origin(host));
    match s.provider.as_str() {
        "sandbox" => "sandbox",
        "acube" if at(ACUBE_SANDBOX) => "test",
        "flick" if at(FLICK_SANDBOX) => "test",
        _ => "live",
    }
}

/// A track's state when the provider names it: `status` one of `allowed`, anything else unknown (`None`).
fn track(status: Option<&str>, allowed: &[&str], reference: Option<&str>) -> Option<Track> {
    let status = status.map(str::trim).filter(|s| allowed.contains(s))?;
    Some(Track { status: status.into(), reference: reference.map(str::to_string), ..Default::default() })
}

/// Our words for the two tracks (docs/E-INVOICING.md "Delivery and reporting").
const EXCHANGE: [&str; 5] = ["pending", "delivered", "accepted", "rejected", "not_required"];
const REPORTING: [&str; 4] = ["pending", "reported", "failed", "not_required"];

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
                || (o[0], o[1], o[2]) == (192, 0, 0) // IETF protocol assignments, some clouds' inner services
                || (o[0], o[1], o[2]) == (192, 88, 99) // the former 6to4 relays
                || (o[0] == 198 && (o[1] & 0xFE) == 18) // benchmark networks 198.18.0.0/15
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
    let url = endpoint_url(base, path, st.cfg.allow_insecure_asp)?;
    st.cfg.residency_check(url.host_str().unwrap_or_default())?;
    Ok(url)
}

/// An endpoint URL paths are added to: no user name or password, query or fragment, which would swallow the path or
/// show in messages (Settings → E-invoicing refuses them as well).
pub fn plain_endpoint(base: &str) -> bool {
    reqwest::Url::parse(base).is_ok_and(|u| {
        u.username().is_empty() && u.password().is_none() && u.query().is_none() && u.fragment().is_none()
    })
}

/// [`checked_url`] but the residency check; `insecure`: any address and scheme (a local test double).
fn endpoint_url(base: Option<&str>, path: &str, insecure: bool) -> AppResult<reqwest::Url> {
    let base = base.ok_or_else(|| asp_error("Endpoint URL is not configured"))?;
    if !plain_endpoint(base) {
        return Err(asp_error("The endpoint URL must be a plain address, without a user name, a query or a fragment"));
    }
    let url =
        reqwest::Url::parse(&format!("{}{path}", base.trim_end_matches('/'))).map_err(|e| asp_error(e.to_string()))?;
    // IP literals bypass the resolver, so check them here.
    let literal = match url.host() {
        Some(url::Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
        _ => None,
    };
    if !insecure && (url.scheme() != "https" || literal.is_some_and(|ip| !is_public(ip))) {
        return Err(asp_error("Endpoint must be a public https URL"));
    }
    Ok(url)
}

/// A provider's document reference as one segment of a path: percent-encoded, and never `.` or `..`, which would
/// take the request to another path of the provider's host.
pub(crate) fn segment(r: &str) -> AppResult<String> {
    let r = r.trim();
    if matches!(r, "" | "." | "..") {
        return Err(asp_error("The provider's document reference is not usable"));
    }
    // Form encoding writes a space as `+`, a plus sign in a path (it writes `+` itself as `%2B`).
    Ok(url::form_urlencoded::byte_serialize(r.as_bytes()).collect::<String>().replace('+', "%20"))
}

/// A provider's references belong to one service and account. Key rotation leaves them intact.
pub(crate) fn feed(s: &AspSettings) -> String {
    let identity = json!([s.provider, s.endpoint_url, s.account]).to_string();
    format!("feed:{}:", crate::crypto::hex(&crate::crypto::sha256(identity.as_bytes())))
}

/// Maps the bridge protocol response `{ "id", "status", "message" }` (and the optional `exchange_status`,
/// `reporting_status`, `reporting_reference`) to our state: the answer to a hand-over, or (`polled`: the reference
/// asked about) to a status check. A hand-over refused with a 4xx is rejected; otherwise only a 2xx JSON object with
/// a reference is recorded, anything else (5xx, a redirect, an HTML error page, no `id`) is an `asp_error` and the
/// document waits in the queue, so a retry is safe. A refused key (401, 403), a timeout (408), a rate limit (429) or
/// a 4xx without a JSON object (a gateway's own page while the bridge is down) says nothing about the document
/// either: refusing it would stop its retries. A status check is answered only by
/// a 2xx naming one of the protocol's statuses: a 4xx there (a wrong route, a reference the bridge no longer keeps)
/// or a reply without one says nothing about the document, whose stored state stays.
fn bridge_answer(code: StatusCode, body: &Value, polled: Option<&str>) -> AppResult<EInvoiceState> {
    let message = body["message"].as_str().map(str::to_string);
    let blank = |r: &&str| !r.trim().is_empty();
    let asp_ref = body["id"].as_str().filter(blank).or(polled.filter(blank)).map(|r| r.trim().to_string());
    let refused = polled.is_none() && refusal(code, body);
    if !refused && (!code.is_success() || !body.is_object() || asp_ref.is_none()) {
        return Err(asp_error(
            message.unwrap_or_else(|| format!("Provider returned an unusable response (HTTP {code})")),
        ));
    }
    let status = match body["status"].as_str() {
        _ if refused => "rejected",
        Some("accepted" | "delivered") => "accepted",
        Some("rejected") => "rejected",
        Some("failed") => "failed",
        Some("submitted") => "submitted",
        _ if polled.is_none() => "submitted",
        _ => return Err(asp_error("Provider gave no status for the document")),
    };
    let mut out = state(status, asp_ref.as_deref(), String::new());
    out.message = message;
    out.exchange = track(body["exchange_status"].as_str(), &EXCHANGE, None);
    out.reporting = track(body["reporting_status"].as_str(), &REPORTING, nonblank(&body["reporting_reference"]));
    Ok(out)
}

/// Whether an answer is the provider's own refusal of what was sent, and not of the key, the pace or the way there.
pub(crate) fn refusal(code: StatusCode, body: &Value) -> bool {
    code.is_client_error() && ![401, 403, 408, 429].contains(&code.as_u16()) && body.is_object()
}

/// Every mapping of a provider's JSON answer to our state, for the fuzzer (fuzz.rs).
#[cfg(test)]
pub(crate) fn answers(v: &Value) -> Vec<EInvoiceState> {
    let codes = [StatusCode::OK, StatusCode::UNPROCESSABLE_ENTITY];
    let bridge = codes.into_iter().flat_map(|c| [None, Some("B-1")].map(|polled| bridge_answer(c, v, polled)));
    bridge.chain([acube::parse(v)]).filter_map(Result::ok).chain([flick::parse(v, "01a0")]).collect()
}

/// Hands the XML to the provider. The answer is the document's state; an error (`424 asp_error`) means the
/// provider said nothing about it, so the same XML can be sent again (`retry`: an earlier hand-over went
/// unanswered).
pub async fn submit(st: &AppState, s: &AspSettings, xml: &str, uuid: Uuid, retry: bool) -> AppResult<EInvoiceState> {
    match s.provider.as_str() {
        "sandbox" => Ok(state(
            "accepted",
            Some(&format!("SANDBOX-{uuid}")),
            "Sandbox: validated locally, nothing was transmitted".into(),
        )),
        "acube" => acube::submit(st, s, xml, retry).await,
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
            let res = req.send().await.map_err(offline)?;
            let code = res.status();
            let body = crate::json_capped(res, 1024 * 1024).await;
            // The bridge names the document it holds under that reference when it is another version (`uuid`):
            // it still has the number with the version sent before, and took nothing new.
            if let Some(held) = nonblank(&body["uuid"]).filter(|u| !u.eq_ignore_ascii_case(&uuid.to_string())) {
                let held: String = held.chars().filter(|c| c.is_ascii_hexdigit() || *c == '-').take(36).collect();
                return Ok(state("rejected", None, format!("{EARLIER} (UUID {held})")));
            }
            bridge_answer(code, &body, None)
        }
        _ => Err(AppError::conflict("conflict", "No e-invoicing provider is configured (Settings → E-invoicing)")),
    }
}

/// What a correction the provider answered with the version sent before records (`einvoices::earlier_version`, and
/// the bridge's `uuid`): refused, and nothing archived as sent.
pub const EARLIER: &str = "The provider still holds this number with the version sent before and did not take the \
                           corrected one: credit and re-issue the invoice";

/// An answer about a document other than the one asked about says nothing about it: the stored state stays.
fn another() -> AppError {
    asp_error("The provider returned a different document or version")
}

/// The provider's news about a document it took, and (`tdd`: asked for) the Tax Data Document it reported to
/// the FTA, where the provider serves one (A-Cube). `moved`: a bridge at another address than the one that took it: only
/// an answer naming the document's own UUID is about it, as another service may use the same reference.
pub async fn status(
    st: &AppState,
    s: &AspSettings,
    asp_ref: &str,
    uuid: Option<Uuid>,
    tdd: bool,
    moved: bool,
) -> AppResult<(EInvoiceState, Option<String>)> {
    match s.provider.as_str() {
        "sandbox" => {
            Ok((state("accepted", Some(asp_ref), "Sandbox: validated locally, nothing was transmitted".into()), None))
        }
        "acube" => acube::status(st, s, asp_ref, tdd).await,
        "flick" => Ok((flick::status(st, s, asp_ref).await?, None)),
        "http" => {
            let mut req = st.asp_http.get(endpoint(st, s, &format!("/documents/{}", segment(asp_ref)?))?);
            if let Some(key) = &s.api_key {
                req = req.bearer_auth(key);
            }
            let res = req.send().await.map_err(offline)?;
            let code = res.status();
            let body = crate::json_capped(res, 1024 * 1024).await;
            // A bridge may omit either identifier or serialize it as null/blank.
            let malformed = |v: &Value| !v.is_null() && !v.is_string();
            if code.is_success()
                && (malformed(&body["id"])
                    || malformed(&body["uuid"])
                    || nonblank(&body["id"]).is_some_and(|id| id != asp_ref)
                    || nonblank(&body["uuid"]).is_some_and(|u| uuid.is_none() || u.parse().ok() != uuid))
            {
                return Err(another());
            }
            if moved && code.is_success() && nonblank(&body["uuid"]).is_none() {
                return Err(asp_error(
                    "The provider's address changed, and the answer from the new one does not name this document's UUID",
                ));
            }
            Ok((bridge_answer(code, &body, Some(asp_ref))?, None))
        }
        _ => Err(AppError::conflict("conflict", "No e-invoicing provider is configured")),
    }
}

/// A received e-invoice the provider holds (corner 3): its reference there, the XML (or why it is recorded as not brought
/// in rather than hold every later one up), and when the provider got it.
pub struct Incoming {
    /// Blank when the provider named no usable reference: such a document can only be counted.
    pub asp_ref: String,
    pub xml: Result<String, NotBrought>,
    pub received_at: Option<OffsetDateTime>,
}

/// Why a document the provider lists is not brought in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NotBrought {
    /// Too large, or not text: for good.
    TooLarge,
    /// Without its XML so far, or the provider answered this HTTP status for it: asked for again.
    Missing(Option<u16>),
    /// Still so when the feed moved on past it (`resume`): no longer asked for.
    Left,
}

/// What one fetch read of a provider's received documents.
pub struct Inbox {
    pub docs: Vec<Incoming>,
    /// Where the next one goes on.
    pub next: Option<String>,
    /// It read to the end of the provider's list: what the list no longer names is not to be had there any more.
    pub complete: bool,
}

/// Pages of a provider's received documents, and new documents, one fetch reads at most (the rest comes next time).
const INBOX_PAGES: u32 = 10;
const INBOX_DOCS: usize = 100;
/// A received document's XML, at most, also as an upload (`inbound`): room for the 5 MB of files an e-invoice may
/// embed (`invoices::ATTACHMENTS_MAX`, base64 in the XML), as ours do.
pub const INBOX_XML_MAX: usize = 10 * 1024 * 1024;
/// The XML one fetch holds at most, and a bridge's page of received documents (the rest comes next time).
const INBOX_BYTES: usize = 64 * 1024 * 1024;

/// Whether a fetch holds all it takes at once: `INBOX_DOCS` documents or `INBOX_BYTES` of XML.
/// Documents still without XML count for nothing: they are listed again on every fetch.
fn full(out: &[Incoming]) -> bool {
    out.iter().filter(|x| !matches!(x.xml, Err(NotBrought::Missing(_)))).count() >= INBOX_DOCS
        || out.iter().map(|x| x.xml.as_ref().map_or(0, String::len)).sum::<usize>() >= INBOX_BYTES
}

/// A received document's XML as the provider serves it: too large above `INBOX_XML_MAX` or when not UTF-8. A failure of
/// this document alone (another status, a web page in its place) holds up no other; only a session that ended, too many
/// requests or a reading that broke off is an error, and everything is read again next time.
async fn inbox_xml(mut res: reqwest::Response) -> AppResult<Result<String, NotBrought>> {
    match res.status() {
        StatusCode::NOT_FOUND => return Ok(Err(NotBrought::Missing(None))), // not ready yet
        code @ (StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS) => {
            return Err(asp_error(format!("No XML of a received document (HTTP {code})")));
        }
        code if !code.is_success() => return Ok(Err(NotBrought::Missing(Some(code.as_u16())))),
        _ => {}
    }
    if crate::web_page(&res) {
        return Ok(Err(NotBrought::Missing(None)));
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(offline)? {
        body.extend_from_slice(&chunk);
        if body.len() > INBOX_XML_MAX {
            return Ok(Err(NotBrought::TooLarge));
        }
    }
    Ok(match String::from_utf8(body) {
        Ok(xml) if xml.trim().is_empty() => Err(NotBrought::Missing(None)),
        Ok(xml) => Ok(xml),
        Err(_) => Err(NotBrought::TooLarge),
    })
}

/// The e-invoices the provider received for the company (docs/E-INVOICING.md "Receiving"), from `cursor` on, with
/// the position to read from next time: the list and page for A-Cube, or the cursor of Flick's incoming event
/// feed or the bridge's `GET /inbox`. `tin`: the company's (A-Cube lists by
/// legal entity). A stored cursor the provider no longer knows is `424 asp_cursor`: read again from the start.
pub async fn incoming(
    st: &AppState,
    s: &AspSettings,
    tin: Option<&str>,
    cursor: Option<&str>,
    known: &HashSet<String>,
) -> AppResult<Inbox> {
    match s.provider.as_str() {
        "acube" => acube::incoming(st, s, tin, cursor, known).await,
        "flick" => flick::incoming(st, s, cursor, known).await,
        "http" => bridge_incoming(st, s, cursor, known).await,
        _ => Ok(Inbox { docs: Vec::new(), next: cursor.map(str::to_string), complete: false }),
    }
}

/// The bridge protocol's `GET /inbox?after=<cursor>`: `{ "documents": [{ "id", "xml", "received_at"? }], "next" }`,
/// oldest first; an empty list means up to date. A page with a document that lacks its XML or a usable reference gives
/// the others, and the ones after it are read on; the position stays before it, so it is asked for again. Once
/// `INBOX_PAGES` pages from its own on are read the position moves on: it can hold up nothing.
async fn bridge_incoming(
    st: &AppState,
    s: &AspSettings,
    cursor: Option<&str>,
    known: &HashSet<String>,
) -> AppResult<Inbox> {
    let start = cursor;
    let (mut out, mut cursor) = (Vec::<Incoming>::new(), start.map(str::to_string));
    let mut again: Option<Option<String>> = None;
    for _ in 0..INBOX_PAGES {
        let mut url = endpoint(st, s, "/inbox")?;
        if let Some(c) = &cursor {
            url.query_pairs_mut().append_pair("after", c);
        }
        let mut req = st.asp_http.get(url);
        if let Some(key) = &s.api_key {
            req = req.bearer_auth(key);
        }
        let page: AppResult<Value> = async {
            let res = req.send().await.map_err(offline)?;
            let code = res.status();
            let body = crate::json_capped(res, INBOX_BYTES).await;
            if !code.is_success() || !body["documents"].is_array() {
                return Err(asp_error(format!("Provider gave no list of received documents (HTTP {code})")));
            }
            Ok(body)
        }
        .await;
        let body = match page {
            Ok(body) => body,
            // What was read before a later page failed is kept; the failure is told once there is nothing else to tell.
            Err(e) if !out.iter().any(|x| x.xml.is_ok()) => return Err(e),
            Err(_) => return Ok(Inbox { docs: out, next: again.unwrap_or(cursor), complete: false }),
        };
        let docs = body["documents"].as_array().map_or(&[][..], Vec::as_slice);
        for d in docs {
            let id = reference(&d["id"]).unwrap_or_default();
            if known.contains(id) || (!id.is_empty() && out.iter().any(|x| x.asp_ref == id)) {
                continue;
            }
            // Its bytes as given: they tell the document from others (`InboundDoc::identity`).
            let xml = match d["xml"].as_str().filter(|x| !x.trim().is_empty() && !id.is_empty()) {
                None => Err(NotBrought::Missing(None)),
                Some(x) if x.len() > INBOX_XML_MAX => Err(NotBrought::TooLarge),
                Some(x) => Ok(x.to_string()),
            };
            if matches!(xml, Err(NotBrought::Missing(_))) {
                again.get_or_insert_with(|| cursor.clone());
            }
            out.push(Incoming { asp_ref: id.into(), xml, received_at: time(&d["received_at"]) });
        }
        let next = reference(&body["next"]).map(str::to_string);
        let complete = docs.is_empty() || next.is_none() || next == cursor;
        if complete || full(&out) {
            return Ok(Inbox { docs: out, next: again.unwrap_or(next.or(cursor)), complete });
        }
        cursor = next;
    }
    let next = resume(start, again, cursor, &mut out);
    Ok(Inbox { docs: out, next, complete: false })
}

/// Where the next fetch starts once this one read all its pages, up to `at`: before the first incomplete document
/// (`again`), whose pages are counted from there, or past them when this fetch started there: nothing asks for those
/// again (`NotBrought::Left`).
fn resume(
    start: Option<&str>,
    again: Option<Option<String>>,
    at: Option<String>,
    out: &mut [Incoming],
) -> Option<String> {
    if let Some(before) = again.filter(|a| a.as_deref() != start) {
        return before;
    }
    for x in out.iter_mut().filter(|x| matches!(x.xml, Err(NotBrought::Missing(_)))) {
        x.xml = Err(NotBrought::Left);
    }
    at
}

fn time(v: &Value) -> Option<OffsetDateTime> {
    v.as_str().and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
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

/// The company's registration at its provider where the provider's API shows it (A-Cube's legal entity:
/// `acube::legal_entity`), and what differs from the company profile: the provider's copy of the registered data
/// (from EmaraTax) is what a change of registered data must reach (MD 243/2025 Art. 5(3)). `None`: the provider
/// shows none.
pub async fn registration(
    st: &AppState,
    s: &AspSettings,
    p: &crate::company::CompanyProfile,
) -> AppResult<Option<Value>> {
    if s.provider != "acube" {
        return Ok(None);
    }
    let tin = p.tin.as_deref().ok_or_else(|| asp_error("The company has no TIN, by which A-Cube knows it"))?;
    let Some(e) = acube::legal_entity(st, s, tin).await? else {
        return Ok(Some(json!({ "found": false })));
    };
    Ok(Some(registration_json(&e, p)))
}

pub(crate) fn registration_json(e: &Value, p: &crate::company::CompanyProfile) -> Value {
    let caps: Vec<&str> = e["enabledCapabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| nonblank(&c["key"]))
        .take(50)
        .collect();
    let mut differs = Vec::new();
    if nonblank(&e["nameEn"]).is_some_and(|n| !n.trim().eq_ignore_ascii_case(p.legal_name.trim())) {
        differs.push("legal_name");
    }
    // A VAT TRN A-Cube lacks differs too: the registration has not reached it yet.
    let trn = p.trn.as_deref().filter(|_| p.vat_registered);
    if nonblank(&e["vatTrn"]) != trn {
        differs.push("trn");
    }
    let cut = |v: &Value| nonblank(v).map(|s| s.chars().take(200).collect::<String>());
    json!({
        "found": true, "id": cut(&e["uuid"]), "status": cut(&e["status"]), "enabled": e["isEnabled"].as_bool(),
        "name_en": cut(&e["nameEn"]), "vat_trn": cut(&e["vatTrn"]), "capabilities": caps,
        "smp_sync_at": cut(&e["smpSyncAt"]), "registry_sync_at": cut(&e["registrySyncAt"]), "differs": differs,
    })
}

/// Publishes the company's Peppol capabilities again at its provider (A-Cube only; `409 not_supported` otherwise).
pub async fn republish(st: &AppState, s: &AspSettings, p: &crate::company::CompanyProfile) -> AppResult<()> {
    if s.provider != "acube" {
        return Err(AppError::conflict("not_supported", "Only A-Cube publishes capabilities on request"));
    }
    let tin = p.tin.as_deref().ok_or_else(|| asp_error("The company has no TIN, by which A-Cube knows it"))?;
    let e = acube::legal_entity(st, s, tin)
        .await?
        .ok_or_else(|| asp_error("A-Cube has no legal entity of this company: onboard it in A-Cube first"))?;
    acube::republish(st, s, nonblank(&e["uuid"]).unwrap_or_default()).await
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
    asp_error(format!("Provider unreachable ({})", failure(&e)))
}

/// What kept a request from its answer, without the error's own text: that names the whole URL, kept in the
/// attempts every reader of the document sees.
pub(crate) fn failure(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "no connection"
    } else {
        "the request failed"
    }
}

fn state(status: &str, asp_ref: Option<&str>, message: String) -> EInvoiceState {
    EInvoiceState {
        status: status.into(),
        asp_ref: asp_ref.map(str::to_string),
        message: Some(message),
        updated_at: Some(rfc3339(OffsetDateTime::now_utc())),
        ..Default::default()
    }
}

fn nonblank(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// A received document's reference or a feed position as stored (`inbound_invoices.asp_ref`, indexed, and
/// `companies.einvoice_inbound_cursor`): at most 1 KB, a longer one is ignored.
fn reference(v: &Value) -> Option<&str> {
    nonblank(v).filter(|s| s.len() <= 1024)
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

    /// Signed-in sessions by endpoint, account and password (hashed), so a changed secret never reuses one.
    type Sessions = Mutex<HashMap<[u8; 32], (String, Instant)>>;
    static SESSIONS: LazyLock<Sessions> = LazyLock::new(Default::default);
    /// A-Cube's JWT lives 24 hours; it is reused for 23, so it never expires in flight.
    const SESSION: Duration = Duration::from_secs(23 * 3600);
    /// Pages of the outgoing list read to find a document an earlier attempt filed: 5,000 documents.
    const PAGES: u32 = 50;

    fn session_key(s: &AspSettings) -> [u8; 32] {
        let id = [s.endpoint_url.as_deref(), s.account.as_deref(), s.api_key.as_deref()].map(Option::unwrap_or_default);
        crate::crypto::sha256(id.join("\n").as_bytes())
    }

    /// A-Cube ended the session the cached token belonged to: signed in again once (`with_session`).
    fn expired() -> AppError {
        AppError::new(StatusCode::FAILED_DEPENDENCY, "asp_session", "A-Cube ended the session; try again")
    }

    /// A 24-hour JWT for the account's email and password (docs: /documentation/common/authentication),
    /// signed in for at most once a day: the automation run checks documents often.
    async fn token(st: &AppState, s: &AspSettings) -> AppResult<String> {
        let key = session_key(s);
        let cached = SESSIONS.lock().expect("sessions").get(&key).filter(|(_, at)| at.elapsed() < SESSION).cloned();
        if let Some((t, _)) = cached {
            return Ok(t);
        }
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
            Some(t) if code.is_success() => {
                let mut all = SESSIONS.lock().expect("sessions");
                all.retain(|_, (_, at)| at.elapsed() < SESSION);
                all.insert(key, (t.to_string(), Instant::now()));
                Ok(t.to_string())
            }
            _ if code == StatusCode::UNAUTHORIZED => {
                Err(asp_error("A-Cube refused the email or password (Settings → E-invoicing)"))
            }
            _ => Err(asp_error(format!("A-Cube sign-in failed (HTTP {code})"))),
        }
    }

    /// Runs `call` with the cached session, and once more with a new one if A-Cube ended it (HTTP 401).
    async fn with_session<T, F, Fut>(st: &AppState, s: &AspSettings, call: F) -> AppResult<T>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        match call(token(st, s).await?).await {
            Err(AppError::Api { code: "asp_session", .. }) => {
                SESSIONS.lock().expect("sessions").remove(&session_key(s));
                // Refused with a new session too: A-Cube said nothing about the document, which waits in the queue.
                call(token(st, s).await?).await.map_err(|e| match e {
                    AppError::Api { code: "asp_session", message, .. } => asp_error(message),
                    e => e,
                })
            }
            other => other,
        }
    }

    /// A listed document's day (`invoiceDate`, a credit note's `creditNoteDate`), `""` when it has none.
    pub(super) fn day(d: &Value) -> &str {
        nonblank(&d["invoiceDate"]).or(nonblank(&d["creditNoteDate"])).and_then(|t| t.get(..10)).unwrap_or_default()
    }

    /// A page sorted newest first as far as its dates tell (A-Cube documents no order): the first strictly later
    /// than the last. A page of one day, or without dates, tells nothing.
    pub(super) fn newest_first(docs: &[Value]) -> bool {
        docs.first().zip(docs.last()).is_some_and(|(a, b)| !day(b).is_empty() && day(a) > day(b))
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
        if code == StatusCode::UNAUTHORIZED {
            return Err(expired());
        }
        let body = crate::json_capped(res, 4 * 1024 * 1024).await;
        if !code.is_success() || body.is_null() {
            return Err(asp_error(format!("A-Cube: {} (HTTP {code})", problem(&body))));
        }
        Ok(Some(body))
    }

    /// A page of a collection: a plain array, or JSON-LD `member` should A-Cube ignore our `Accept`. Anything else
    /// (a 404 too: the lists are always there) is no answer, never an empty page.
    async fn list(st: &AppState, s: &AspSettings, token: &str, path: &str) -> AppResult<Vec<Value>> {
        match read(st, s, token, path).await? {
            Some(Value::Array(all)) => Ok(all),
            Some(mut v) if v["member"].is_array() => Ok(serde_json::from_value(v["member"].take()).unwrap_or_default()),
            _ => Err(asp_error("A-Cube gave no list of documents")),
        }
    }

    pub async fn submit(st: &AppState, s: &AspSettings, xml: &str, retry: bool) -> AppResult<EInvoiceState> {
        with_session(st, s, |token| submit_as(st, s, xml, retry, token)).await
    }

    async fn submit_as(
        st: &AppState,
        s: &AspSettings,
        xml: &str,
        retry: bool,
        token: String,
    ) -> AppResult<EInvoiceState> {
        let (path, number_field) = if xml.contains("<CreditNote ") {
            ("/credit-notes", "creditNoteNumber")
        } else {
            ("/invoices", "invoiceNumber")
        };
        // A-Cube takes no idempotency key: a document an earlier attempt filed (its answer lost) is found in the
        // issuer's outgoing documents, newest first, page by page until the list ends or a whole page predates
        // the document, and is not sent twice. A first hand-over reads the latest page only (as older versions,
        // which logged no unanswered attempt): A-Cube documents no order for the list, and read oldest first
        // every page would be read on every hand-over.
        let (number, tin) = issuer(xml).ok_or_else(|| asp_error("The XML has no document number or issuer TIN"))?;
        let tin = url::form_urlencoded::byte_serialize(tin.as_bytes()).collect::<String>();
        let issued = text(xml, "<cbc:IssueDate").unwrap_or_default();
        for page in 1..=if retry { PAGES } else { 1 } {
            let asked = format!("{path}?direction=outgoing&itemsPerPage=100&page={page}&tin={tin}");
            let docs = list(st, s, &token, &asked).await?;
            // A document the buyer's ASP rejected is final: the number goes again with the corrected document.
            if let Some(d) = docs.iter().find(|d| d[number_field].as_str() == Some(number) && d["status"] != "rejected")
            {
                return taken(d);
            }
            // Only on a page sorted newest first does a page of older documents mean ours is not further down.
            let older = |d: &Value| !day(d).is_empty() && day(d) < issued;
            if docs.len() < 100 || (newest_first(&docs) && docs.iter().all(older)) {
                break;
            }
            if retry && page == PAGES {
                return Err(asp_error(
                    "A-Cube: could not check that this number was not filed already; find it in A-Cube first",
                ));
            }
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
        if code == StatusCode::UNAUTHORIZED {
            return Err(expired()); // nothing was filed: sent again with a new session
        }
        let body = crate::json_capped(res, 1024 * 1024).await;
        // A-Cube's XML schema and PINT AE Schematron checks refused it: correct it and send again.
        if [400, 422].contains(&code.as_u16()) && refusal(code, &body) {
            return Ok(state("rejected", None, format!("A-Cube: {}", problem(&body))));
        }
        if !code.is_success() {
            return Err(asp_error(format!("A-Cube: {} (HTTP {code})", problem(&body))));
        }
        taken(&body)
    }

    /// A document A-Cube took: its report to the FTA runs apart from its status, so it is under way until its Tax Data
    /// Document is there (`status`), also when the buyer's side has accepted it already.
    pub(super) fn taken(d: &Value) -> AppResult<EInvoiceState> {
        let mut out = parse(d)?;
        if out.status != "rejected" {
            out.reporting = track(Some("pending"), &REPORTING, None);
        }
        Ok(out)
    }

    /// The document, and its Tax Data Document once A-Cube has reported it (`tdd`), which also marks it
    /// reported: A-Cube sends no event for tax reporting, which runs apart from the document's status
    /// (docs: /documentation/gov-ae/documents/lifecycle).
    pub async fn status(
        st: &AppState,
        s: &AspSettings,
        asp_ref: &str,
        tdd: bool,
    ) -> AppResult<(EInvoiceState, Option<String>)> {
        with_session(st, s, |token| status_as(st, s, asp_ref, tdd, token)).await
    }

    async fn status_as(
        st: &AppState,
        s: &AspSettings,
        asp_ref: &str,
        tdd: bool,
        token: String,
    ) -> AppResult<(EInvoiceState, Option<String>)> {
        let id = segment(asp_ref)?;
        // The reference does not say what it is: an invoice first, then a credit note.
        for path in ["/invoices", "/credit-notes"] {
            let Some(d) = read(st, s, &token, &format!("{path}/{id}")).await? else { continue };
            let mut out = parse(&d)?;
            if !out.asp_ref.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(asp_ref.trim())) {
                return Err(another());
            }
            if !tdd || out.status == "rejected" {
                return Ok((out, None));
            }
            let url = checked_url(st, s.endpoint_url.as_deref(), &format!("{path}/{id}/tdd"))?;
            let res = st.asp_http.get(url).bearer_auth(&token).header(ACCEPT, "application/xml").send().await;
            let res = res.map_err(offline)?;
            let code = res.status();
            if code == StatusCode::UNAUTHORIZED {
                return Err(expired()); // the session ended between the two calls: both again with a new one
            }
            let body = crate::body_capped(res, 4 * 1024 * 1024).await.and_then(|b| String::from_utf8(b).ok());
            let doc = body.filter(|b| code == StatusCode::OK && tdd_xml(b));
            out.reporting =
                Some(Track { status: if doc.is_some() { "reported" } else { "pending" }.into(), ..Default::default() });
            return Ok((out, doc));
        }
        Err(asp_error("A-Cube does not know this document"))
    }

    /// Received invoices and credit notes of the company's legal entity (`direction=incoming`) with their source XML.
    /// A-Cube gives page numbers, without guaranteed ordering. A page of known documents can
    /// precede an unseen one. Resume the scan, then restart from the front after both lists.
    pub async fn incoming(
        st: &AppState,
        s: &AspSettings,
        tin: Option<&str>,
        cursor: Option<&str>,
        known: &HashSet<String>,
    ) -> AppResult<Inbox> {
        let tin = tin.ok_or_else(|| asp_error("The company has no TIN, by which A-Cube lists its documents"))?;
        with_session(st, s, |token| incoming_as(st, s, tin, cursor, known, token)).await
    }

    async fn incoming_as(
        st: &AppState,
        s: &AspSettings,
        tin: &str,
        cursor: Option<&str>,
        known: &HashSet<String>,
        token: String,
    ) -> AppResult<Inbox> {
        let tin = url::form_urlencoded::byte_serialize(tin.as_bytes()).collect::<String>();
        let mut out: Vec<Incoming> = Vec::new();
        let paths = ["/invoices", "/credit-notes"];
        let (start, mut page) = cursor
            .and_then(|c| c.split_once(':'))
            .and_then(|(i, n)| Some((i.parse::<usize>().ok()?, n.parse::<u32>().ok()?)))
            .filter(|&(i, n)| i < paths.len() && (1..=u32::MAX - INBOX_PAGES).contains(&n))
            .unwrap_or((0, 1));
        let mut left = INBOX_PAGES;
        for (i, path) in paths.iter().enumerate().skip(start) {
            loop {
                if left == 0 || full(&out) {
                    return Ok(Inbox { docs: out, next: Some(format!("{i}:{page}")), complete: false });
                }
                left -= 1;
                let asked = format!("{path}?direction=incoming&itemsPerPage=100&page={page}&tin={tin}");
                let docs = list(st, s, &token, &asked).await?;
                for id in docs.iter().filter_map(|d| reference(&d["uuid"])) {
                    if known.contains(id) || out.iter().any(|x| x.asp_ref == id) {
                        continue;
                    }
                    if full(&out) {
                        // The byte cap can fall in the middle of a page. Resume here and skip
                        // the references committed with this batch.
                        return Ok(Inbox { docs: out, next: Some(format!("{i}:{page}")), complete: false });
                    }
                    let Ok(id_path) = segment(id) else { continue };
                    let url = checked_url(st, s.endpoint_url.as_deref(), &format!("{path}/{id_path}/source"))?;
                    let res = st.asp_http.get(url).bearer_auth(&token).header(ACCEPT, "application/xml").send().await;
                    let res = res.map_err(offline)?;
                    if res.status() == StatusCode::UNAUTHORIZED {
                        return Err(expired());
                    }
                    // One without its XML is listed again by every scan.
                    out.push(Incoming { asp_ref: id.into(), xml: inbox_xml(res).await?, received_at: None });
                }
                if docs.len() < 100 {
                    break;
                }
                page += 1;
            }
            page = 1;
        }
        Ok(Inbox { docs: out, next: None, complete: true })
    }

    /// The company's legal entity at A-Cube (`GET /legal-entities`, the account's, read until the one of `tin`): its
    /// onboarding status, the registry data A-Cube holds from EmaraTax and the Peppol capabilities it publishes
    /// (`LegalEntityOutput` of the OpenAPI). `None`: not onboarded under this account.
    pub async fn legal_entity(st: &AppState, s: &AspSettings, tin: &str) -> AppResult<Option<Value>> {
        with_session(st, s, |token| async move {
            for page in 1..=10 {
                let all = list(st, s, &token, &format!("/legal-entities?itemsPerPage=100&page={page}")).await?;
                if let Some(e) = all.iter().find(|e| e["tin"].as_str() == Some(tin)) {
                    return Ok(Some(e.clone()));
                }
                if all.len() < 100 {
                    break;
                }
            }
            Ok(None)
        })
        .await
    }

    /// Has A-Cube publish the legal entity's capabilities on the Peppol SMP again (`POST /legal-entities/{uuid}/sync`).
    pub async fn republish(st: &AppState, s: &AspSettings, uuid: &str) -> AppResult<()> {
        let path = format!("/legal-entities/{}/sync", segment(uuid)?);
        with_session(st, s, |token| {
            let path = path.clone();
            async move {
                let url = checked_url(st, s.endpoint_url.as_deref(), &path)?;
                let res = st.asp_http.post(url).bearer_auth(&token).header(ACCEPT, "application/json").send().await;
                let res = res.map_err(offline)?;
                match res.status() {
                    StatusCode::UNAUTHORIZED => Err(expired()),
                    c if c.is_success() && !crate::web_page(&res) => Ok(()),
                    c => Err(asp_error(format!("A-Cube did not publish the capabilities again (HTTP {c})"))),
                }
            }
        })
        .await
    }

    pub async fn check(st: &AppState, s: &AspSettings) -> AppResult<()> {
        let found = with_session(st, s, |token| async move { list(st, s, &token, "/legal-entities").await }).await?;
        if found.is_empty() {
            return Err(asp_error("This A-Cube account has no legal entity yet: onboard the company in A-Cube first"));
        }
        Ok(())
    }

    /// The lifecycle (docs: /documentation/gov-ae/documents/lifecycle): `accepted` and `rejected`, the buyer's
    /// ASP's Message Level Status, are final, and `delivered` means the buyer's ASP has it; A-Cube retries
    /// everything else itself, failed hand-overs included.
    pub(super) fn parse(d: &Value) -> AppResult<EInvoiceState> {
        let id = nonblank(&d["uuid"]).ok_or_else(|| asp_error("A-Cube answered without a document id"))?;
        let status = nonblank(&d["status"]).unwrap_or("unknown");
        let (ours, exchange) = match status {
            "accepted" => ("accepted", "accepted"),
            "rejected" => ("rejected", "rejected"),
            "delivered" => ("submitted", "delivered"),
            _ => ("submitted", "pending"),
        };
        let mut out = state(ours, Some(id), format!("A-Cube: {}", status.replace('_', " ")));
        out.exchange = track(Some(exchange), &EXCHANGE, None);
        Ok(out)
    }

    /// A Tax Data Document as A-Cube serves it, an XML document: a proxy's or firewall's page answering in its place
    /// (HTML, even with a 200) is none, and would mark the document reported for good.
    pub(super) fn tdd_xml(b: &str) -> bool {
        crate::validate::xml(b.trim_start_matches('\u{feff}'))
            .is_ok_and(|d| !d.root_element().tag_name().name().eq_ignore_ascii_case("html"))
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

/// The sandbox Flick documents (docs.flick.network): its documents are test ones.
pub const FLICK_SANDBOX: &str = "https://sb-ae-api.flick.network";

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
        let named = nonblank(&b["data"]["document_id"]).or(nonblank(&b["data"]["id"]));
        if named.is_some_and(|d| Uuid::parse_str(d).ok() != Some(id)) {
            return Err(another());
        }
        // A 2xx without a status (a proxy's HTML page, a cut-off body) says nothing: the stored state stays.
        match nonblank(&b["data"]["status"]) {
            Some(_) if code.is_success() => Ok(parse(&b["data"], &id.to_string())),
            _ => Err(fail(code, &b)),
        }
    }

    pub async fn check(st: &AppState, s: &AspSettings) -> AppResult<()> {
        let (code, b) = call(st.asp_http.get(url(st, s, "")?), s).await?;
        if code.is_success() && b.is_object() { Ok(()) } else { Err(fail(code, &b)) }
    }

    /// The incoming event feed (`GET …/events?direction=incoming`): each `document.received` with its XML
    /// (`GET …/documents/{id}/xml?raw=true`, the document as received). The first page acknowledges `cursor`, what
    /// the last fetch committed (`ack_cursor`); the others only read on (`cursor`), so nothing is acknowledged before
    /// it is stored. The position stays before an event whose document has no XML yet, as in `bridge_incoming`.
    pub async fn incoming(
        st: &AppState,
        s: &AspSettings,
        cursor: Option<&str>,
        known: &HashSet<String>,
    ) -> AppResult<Inbox> {
        let (mut out, mut at): (Vec<Incoming>, Option<String>) = (Vec::new(), cursor.map(str::to_string));
        let mut again: Option<Option<String>> = None;
        for page in 0..INBOX_PAGES {
            let mut feed = url(st, s, "/events")?;
            feed.query_pairs_mut().append_pair("direction", "incoming").append_pair("limit", "100");
            if let Some(c) = &at {
                feed.query_pairs_mut().append_pair(if page == 0 { "ack_cursor" } else { "cursor" }, c);
            }
            let (code, b) = call(st.asp_http.get(feed), s).await?;
            if code == StatusCode::BAD_REQUEST && page == 0 && at.is_some() {
                return Err(AppError::new(
                    StatusCode::FAILED_DEPENDENCY,
                    "asp_cursor",
                    "Flick does not know the stored position of its feed",
                ));
            }
            let Some(events) = b["data"]["events"].as_array().filter(|_| code.is_success()) else {
                return Err(fail(code, &b));
            };
            for e in events {
                // Each event is its own resume point: whatever stops the reading, the next fetch starts after the last
                // event done.
                let done = reference(&e["id"]).map(str::to_string);
                let id = nonblank(&e["document_id"]).and_then(|i| Uuid::parse_str(i).ok()).map(|i| i.to_string());
                let Some(id) = id.filter(|i| e["type"] == "document.received" && !known.contains(i)) else {
                    at = done.or(at);
                    continue;
                };
                if out.iter().any(|x| x.asp_ref == id) {
                    at = done.or(at);
                    continue;
                }
                if full(&out) {
                    return Ok(Inbox { docs: out, next: again.unwrap_or(at), complete: false });
                }
                let mut key = HeaderValue::from_str(s.api_key.as_deref().unwrap_or_default())
                    .map_err(|_| asp_error("The Flick API key is not valid"))?;
                key.set_sensitive(true);
                let res = st
                    .asp_http
                    .get(url(st, s, &format!("/documents/{id}/xml?raw=true"))?)
                    .header("X-Flick-Auth-Key", key)
                    .header(ACCEPT, "application/xml")
                    .send()
                    .await
                    .map_err(offline)?;
                let xml = inbox_xml(res).await?;
                if matches!(xml, Err(NotBrought::Missing(_))) {
                    again.get_or_insert_with(|| at.clone());
                }
                out.push(Incoming { asp_ref: id, xml, received_at: super::time(&e["created_at"]) });
                at = done.or(at);
            }
            let p = &b["data"]["pagination"];
            if let Some(next) = reference(&p["next_cursor"]) {
                at = Some(next.to_string());
            }
            if p["has_more"] != true {
                return Ok(Inbox { docs: out, next: again.unwrap_or(at), complete: true });
            }
        }
        let next = super::resume(cursor, again, at, &mut out);
        Ok(Inbox { docs: out, next, complete: false })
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
    /// once a track has settled without success, otherwise Flick is still retrying. Each track is kept as well
    /// (`reporting`/`exchange` on a document, `reporting_status`/`exchange_status` on a submission's answer):
    /// Flick's `delivered` is the recipient's Message Level Status, its acceptance.
    pub(super) fn parse(d: &Value, id: &str) -> EInvoiceState {
        let status = nonblank(&d["status"]).unwrap_or("unknown");
        let settled = |t: &str| d[t]["settled"] == true && d[t]["ok"] == false;
        let ours = match status {
            "completed" => "accepted",
            "failed" if settled("reporting") || settled("exchange") => "failed",
            _ => "submitted",
        };
        let errors: Vec<&str> =
            d["errors"].as_array().into_iter().flatten().filter_map(|e| e["message"].as_str()).take(3).collect();
        let message = match (errors.is_empty(), d["is_duplicate"] == true) {
            (false, _) => errors.join("; "),
            (true, true) => format!("already filed with this number ({status})"),
            (true, false) => status.to_string(),
        };
        let mut out = state(ours, Some(id), format!("Flick: {message}"));
        let word = |t: &str| nonblank(&d[t]["status"]).or(nonblank(&d[format!("{t}_status")]));
        out.exchange = match word("exchange") {
            Some("delivered") => track(Some("accepted"), &EXCHANGE, None),
            Some("failed") if settled("exchange") => track(Some("rejected"), &EXCHANGE, None),
            Some("processing" | "failed") => track(Some("pending"), &EXCHANGE, None),
            other => track(other, &EXCHANGE, None), // not_required; `received` is an inbound document's
        };
        let reference = nonblank(&d["references"]["reporting_reference"]).or(nonblank(&d["reporting_reference"]));
        out.reporting = match word("reporting") {
            Some("failed" | "cancelled") if settled("reporting") => track(Some("failed"), &REPORTING, reference),
            Some("processing" | "failed") => track(Some("pending"), &REPORTING, reference),
            other => track(other, &REPORTING, reference),
        };
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A-Cube's VAT TRN against the profile's: one it lacks (onboarded before registering for VAT) differs too.
    #[test]
    fn a_registration_without_the_vat_trn_differs() {
        let trn = "100123456700003";
        let differs = |vat_trn: Value, registered: bool| {
            let p = crate::company::CompanyProfile {
                legal_name: "Falcon".into(),
                trn: Some(trn.into()),
                vat_registered: registered,
                ..Default::default()
            };
            registration_json(&json!({ "nameEn": "Falcon", "vatTrn": vat_trn }), &p)["differs"].clone()
        };
        assert_eq!(differs(Value::Null, true), json!(["trn"]));
        assert_eq!(differs(json!(" "), true), json!(["trn"]));
        assert_eq!(differs(json!(trn), true), json!([]));
        assert_eq!(differs(json!("100999999900003"), true), json!(["trn"]));
        assert_eq!(differs(Value::Null, false), json!([]), "not registered for VAT: no VAT TRN to have");
        assert_eq!(differs(json!(trn), false), json!(["trn"]));
    }

    #[test]
    fn public_ip_filter() {
        for ip in [
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "100.64.0.1",
            "192.0.0.1",
            "192.0.0.255",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.255",
            "::ffff:198.18.0.1",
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
        for ip in [
            "1.1.1.1",
            "94.200.1.1",
            "192.0.1.1",
            "192.88.98.1",
            "198.17.255.255",
            "198.20.0.1",
            "2a00:1450:4001::200e",
        ] {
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
        // Accepted by the buyer's side is not yet reported to the FTA: it is asked again until it is.
        let mut found = acube::taken(&json!({ "uuid": "a-1", "status": "accepted" })).unwrap();
        assert_eq!((found.status.as_str(), found.reporting.as_ref().unwrap().status.as_str()), ("accepted", "pending"));
        assert!(found.next_at().is_some());
        found.reporting = None;
        assert!(found.next_at().is_none());
        assert!(acube::taken(&json!({ "uuid": "a-1", "status": "rejected" })).unwrap().reporting.is_none());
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
    fn environments_and_tracks() {
        let s = |provider: &str, url: &str| AspSettings {
            provider: provider.into(),
            endpoint_url: Some(url.into()),
            ..Default::default()
        };
        assert_eq!(environment(&s("sandbox", "")), "sandbox");
        assert_eq!(environment(&s("acube", ACUBE_SANDBOX)), "test");
        assert_eq!(environment(&s("acube", ACUBE_PRODUCTION)), "live");
        assert_eq!(environment(&s("flick", "https://sb-ae-api.flick.network/")), "test");
        // The same host written otherwise is still the test host: its documents are never counted as sent.
        for same in [
            "https://SB-AE-API.Flick.Network",
            "https://sb-ae-api.flick.network:443/",
            "https://sb-ae-api.flick.network/v1",
        ] {
            assert_eq!(environment(&s("flick", same)), "test", "{same}");
        }
        assert_eq!(environment(&s("acube", "https://AE-SANDBOX.api.acubeapi.com:443")), "test");
        assert_eq!(environment(&s("flick", "https://sb-ae-api.flick.network.evil.example")), "live");
        assert_eq!(environment(&s("flick", "https://ae-api.flick.network")), "live");
        assert_eq!(environment(&s("http", "https://asp.example")), "live", "a bridge cannot say: live");
        // A-Cube: the buyer's ASP's Message Level Status is the delivery track.
        let exchange =
            |status: &str| acube::parse(&json!({ "uuid": "a-1", "status": status })).unwrap().exchange.unwrap().status;
        assert_eq!(
            ["accepted", "rejected", "delivered", "processed"].map(exchange),
            ["accepted", "rejected", "delivered", "pending"]
        );
        // Flick: both tracks, from a document or from a submission's answer.
        let flick = |d: Value| {
            let s = flick::parse(&d, "01a0");
            (s.status, s.exchange.map(|t| t.status), s.reporting.map(|t| (t.status, t.reference)))
        };
        let delivered = json!({ "status": "processing", "exchange": { "status": "delivered", "settled": true, "ok": true },
            "reporting": { "status": "processing", "settled": false, "ok": null }, "references": { "reporting_reference": null } });
        assert_eq!(flick(delivered), ("submitted".into(), Some("accepted".into()), Some(("pending".into(), None))));
        let reported = json!({ "status": "completed", "exchange": { "status": "delivered" },
            "reporting": { "status": "reported", "settled": true, "ok": true }, "references": { "reporting_reference": "R1" } });
        assert_eq!(flick(reported).2, Some(("reported".into(), Some("R1".into()))));
        let refused = json!({ "status": "failed", "reporting": { "status": "failed", "settled": true, "ok": false },
            "exchange": { "status": "failed", "settled": false, "ok": null } });
        assert_eq!(flick(refused), ("failed".into(), Some("pending".into()), Some(("failed".into(), None))));
        let answer =
            json!({ "status": "processing", "reporting_status": "reported", "exchange_status": "not_required" });
        assert_eq!(flick(answer).1, Some("not_required".into()));
        assert_eq!(flick(json!({ "status": "processing", "exchange_status": "received" })).1, None, "inbound: unknown");
        assert_eq!(flick(json!({ "status": "processing" })).2, None, "not said: unknown");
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

    #[test]
    fn bridge_refuses_only_for_the_document() {
        let answer = |code: u16| bridge_answer(StatusCode::from_u16(code).unwrap(), &json!({ "message": "no" }), None);
        assert_eq!(answer(422).unwrap().status, "rejected");
        assert_eq!(answer(400).unwrap().status, "rejected");
        // A gateway's own page: not the bridge's refusal.
        assert!(bridge_answer(StatusCode::NOT_FOUND, &Value::Null, None).is_err());
        assert!(bridge_answer(StatusCode::BAD_REQUEST, &json!("bad request"), None).is_err());
        // A refused key, a timeout or a rate limit: the document is queued and sent again, never refused.
        for code in [401, 403, 408, 429, 503] {
            assert!(matches!(answer(code), Err(AppError::Api { code: "asp_error", .. })), "{code}");
        }
        // A hand-over taken without a status is submitted.
        let taken = bridge_answer(StatusCode::OK, &json!({ "id": "B-1" }), None).unwrap();
        assert_eq!((taken.status.as_str(), taken.asp_ref.as_deref()), ("submitted", Some("B-1")));
        // A status check: a 404 (a wrong route, a reference pruned) or an answer without a status says nothing, so an
        // accepted document is neither refused nor made submitted again.
        let polled = |code: u16, body: Value| bridge_answer(StatusCode::from_u16(code).unwrap(), &body, Some("B-1"));
        for (code, body) in [
            (404, json!({ "message": "not found" })),
            (422, json!({})),
            (200, json!({})),
            (200, json!({ "status": "?" })),
        ] {
            assert!(
                matches!(polled(code, body.clone()), Err(AppError::Api { code: "asp_error", .. })),
                "{code} {body}"
            );
        }
        let now = polled(200, json!({ "status": "delivered" })).unwrap();
        assert_eq!((now.status.as_str(), now.asp_ref.as_deref()), ("accepted", Some("B-1")));
        assert_eq!(polled(200, json!({ "status": "rejected" })).unwrap().status, "rejected", "said in so many words");
    }

    #[test]
    fn endpoints_are_public_plain_https_addresses() {
        let url = |base: &str| endpoint_url(Some(base), "/documents", false).map(|u| u.to_string());
        assert_eq!(url("https://asp.example/api/").unwrap(), "https://asp.example/api/documents");
        // IP literals skip the resolver's check: refused here, IPv4 mapped into IPv6 included; plain http too.
        for base in [
            "https://127.0.0.1",
            "https://10.0.0.8:8443",
            "https://169.254.169.254",
            "https://[::1]",
            "https://[::ffff:127.0.0.1]",
            "https://[fd00::1]",
            "http://asp.example",
        ] {
            assert!(url(base).is_err(), "{base}");
        }
        assert!(url("https://1.1.1.1").is_ok(), "a public address");
        // Credentials, a query or a fragment in the endpoint: refused, even for a local test double.
        for base in [
            "https://user:pw@asp.example",
            "https://:pw@asp.example",
            "https://asp.example/api?key=1",
            "https://asp.example/#x",
        ] {
            assert!(!plain_endpoint(base), "{base}");
            assert!(endpoint_url(Some(base), "/documents", true).is_err(), "{base}");
        }
        assert!(endpoint_url(Some("http://127.0.0.1:9"), "/documents", true).is_ok(), "a test double");
        assert!(endpoint_url(None, "/documents", true).is_err());
        // A provider's reference is one segment: `.` and `..` would leave the document's path.
        for r in ["", " ", ".", "..", " .. "] {
            assert!(segment(r).is_err(), "{r:?}");
        }
        assert_eq!(segment("a/../b?c#d").unwrap(), "a%2F..%2Fb%3Fc%23d");
        assert_eq!(segment("INV 1+2").unwrap(), "INV%201%2B2", "a space is %20 in a path, never +");
        let doc =
            endpoint_url(Some("https://asp.example/api"), &format!("/documents/{}", segment("...").unwrap()), false);
        assert_eq!(doc.unwrap().path(), "/api/documents/...");
    }

    #[test]
    fn acube_reads_its_lists_and_tax_data_documents() {
        let doc = |date: &str| json!({ "uuid": "a", "invoiceDate": format!("{date}T00:00:00+00:00") });
        let credit = |date: &str| json!({ "uuid": "c", "creditNoteDate": format!("{date}T00:00:00+00:00") });
        assert_eq!((acube::day(&doc("2027-01-05")), acube::day(&credit("2027-01-04"))), ("2027-01-05", "2027-01-04"));
        assert!(acube::newest_first(&[doc("2027-01-05"), doc("2027-01-01")]));
        assert!(acube::newest_first(&[credit("2027-01-05"), credit("2027-01-01")]), "a credit note's own date");
        // One day only, oldest first, or no dates: the order is unknown, so the reading goes on.
        assert!(!acube::newest_first(&[doc("2027-01-05"), doc("2027-01-05")]));
        assert!(!acube::newest_first(&[doc("2027-01-01"), doc("2027-01-05")]));
        assert!(!acube::newest_first(&[json!({ "uuid": "x" }), json!({ "uuid": "y" })]));
        assert!(!acube::newest_first(&[doc("2027-01-05")]));
        // A Tax Data Document is XML; a proxy's HTML page in its place is not.
        assert!(acube::tdd_xml("\u{feff}<?xml version=\"1.0\"?><TaxDataDocument><ID>1</ID></TaxDataDocument>"));
        for page in ["<html><body>Gateway</body></html>", "<!DOCTYPE html><html><p>blocked</html>", "Error", ""] {
            assert!(!acube::tdd_xml(page), "{page}");
        }
    }
}
