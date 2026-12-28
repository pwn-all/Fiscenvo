//! Bank feeds: statement lines arrive from the bank through a separately deployed "bank bridge" that
//! speaks the vendor-neutral protocol in docs/BANK-CONNECTORS.md. Provider adapters live in the
//! bridge, not here.
//!
//! - A connection belongs to one company. Its opaque bridge token, the pending consent step and the
//!   account mapping are sealed with the company key (`bank_feeds.data`, rotated with it). Credentials
//!   are passed through once and never stored after connecting; nothing secret is returned.
//! - No server-held keys: a sync needs the company key, so it runs when a member opens the company
//!   (automation) or presses Sync now. Lines go through the bank module's import path, so dedupe,
//!   rules and match suggestions are the same as for statement files.
//! - Owners and admins connect, map and disconnect; accountants sync; everyone else reads the status.
//!   Sessions only: API tokens and messenger links never reach these routes.
//! - Other modules use a connection's further capabilities (IBAN checks, payments, payroll files…) through one
//!   client: `offers`/`offer` pick the connection, `capability`/`call_locked` call it; what the bank refuses for a
//!   connection stays hidden.
//! - Bank notifications (`events`): lines the bank announces before its statement, pulled in the same runs
//!   and kept provisional until the statement's line pairs with them (`bank::feed_import`).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post, routing::put};
use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::Row;
use time::Date;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::bank::{self, FeedLine, Line};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::validate::Input;
use crate::{AppState, crypto, invoices, rfc3339};

const AAD: &str = "bank_feeds";
const BRIDGE_AAD: &str = "companies-bridge";
/// A redirect consent must come back within this time.
const PENDING_SECS: i64 = 15 * 60;
/// Automation syncs a connection again after this long.
const STALE_SECS: i64 = 6 * 3600;
const FIRST_SYNC_DAYS: i64 = 90;
const OVERLAP_DAYS: i64 = 5;
/// Pages per account and sync, so a misbehaving bridge cannot loop forever.
const MAX_PAGES: usize = 200;
/// The capability of bank notifications.
const EVENTS: &str = "events";
/// Calls for notifications per connection and run (each acknowledges the previous answer), and events
/// read from one answer: a bridge that keeps sending cannot hold the run.
const EVENT_CALLS: usize = 10;
const EVENTS_PER_CALL: usize = 500;
/// A sync stops starting bridge calls after this long and resumes next time: its 10-minute lease
/// (`crate::try_lock`) must outlast it, or a second sync could overwrite the sealed row.
pub const SYNC_BUDGET: Duration = Duration::from_secs(8 * 60);

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "bank_feeds.data",
        aad: AAD,
        select: "SELECT id, data FROM bank_feeds WHERE company_id = $1",
        update: "UPDATE bank_feeds SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "companies.bridge_enc",
        aad: BRIDGE_AAD,
        select: "SELECT id, bridge_enc AS data FROM companies WHERE id = $1 AND bridge_enc IS NOT NULL",
        update: "UPDATE companies SET bridge_enc = $2 WHERE id = $1",
    },
];

/// A bank bridge: the operator's (`BANK_BRIDGE_URL` and `BANK_BRIDGE_TOKEN`, both or neither), the
/// default; or a company's own, set in Settings (`companies.bridge_enc`).
#[derive(Clone, Serialize, Deserialize)]
pub struct Bridge {
    pub url: String,
    pub token: String,
}

impl fmt::Debug for Bridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bridge").field("url", &self.url).field("token", &"[redacted]").finish()
    }
}

impl Bridge {
    pub fn from_env() -> Option<Self> {
        let get = |n: &str| std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        match (get("BANK_BRIDGE_URL"), get("BANK_BRIDGE_TOKEN")) {
            (Some(url), Some(token)) => Some(Self { url: url.trim_end_matches('/').to_string(), token }),
            (None, None) => None,
            _ => panic!("BANK_BRIDGE_URL and BANK_BRIDGE_TOKEN must be set together"),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct ExtAccount {
    id: String,
    name: String,
    iban: Option<String>,
    currency: String,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// The sealed part of a connection.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct FeedData {
    /// The bridge's opaque connection; replaced whenever the bridge returns a fresh one.
    connection: Option<String>,
    /// The bridge's opaque pending step of a redirect consent, with the hash of our `state`.
    pending: Option<String>,
    state_hash: Option<String>,
    /// Only between a redirect start and its completion, for providers that take both.
    credentials: Option<Map<String, Value>>,
    /// The bank's accounts as last listed (names for the UI).
    accounts: Vec<ExtAccount>,
    /// Bank account id at the bank → bank account in the app.
    mapping: BTreeMap<String, Uuid>,
    /// Bank account id at the bank → latest booking date received.
    synced_to: BTreeMap<String, String>,
    /// Bank account id at the bank → first booking date the feed brings: the day after the last line the
    /// mapped account already had, so the feed never repeats them; a few days before that line (`Overlap::from`) once
    /// the first fetch finds that this feed brought it.
    handover: BTreeMap<String, String>,
    /// Bank account id at the bank → the days the feed may read again, until its first fetch since the mapping says
    /// whether it brought the account's last line.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    overlap: BTreeMap<String, Overlap>,
    /// Bank account id at the bank → an unfinished fetch (page cap reached): resumed by the next sync
    /// before the checkpoint moves.
    resume: BTreeMap<String, Resume>,
    /// The last sync: counts and balances per account.
    last: Option<Value>,
    /// The account a sync cut short by its time budget had not finished: the next one starts there, so a
    /// slow first account cannot keep the others waiting forever.
    next_account: Option<String>,
    /// Capabilities the bank answered `not_supported` for this connection (its service is off for the client), with
    /// the Unix time: hidden for a day, or until the accounts are loaded again.
    refused: BTreeMap<String, i64>,
    /// The last answer of a read capability (`wps_status`, `wage_verification`), for the pages that show it.
    answers: BTreeMap<String, Answer>,
    /// An owner or admin turned the bank's notifications off for this connection.
    events_off: bool,
    /// When the bank recorded the newest notification received (RFC 3339).
    last_event_at: Option<String>,
}

/// A capability's answer and when it came.
#[derive(Serialize, Deserialize, Clone)]
pub struct Answer {
    pub at: String,
    pub value: Value,
}

#[derive(Serialize, Deserialize, Clone)]
struct Overlap {
    /// The day of the account's last line when it was mapped.
    last: String,
    /// `OVERLAP_DAYS` before it, never a day a statement file or another feed reached.
    from: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct Resume {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    issues: Vec<bank::FeedIssue>,
    from: String,
    to: String,
    cursor: String,
}

struct Feed {
    id: Uuid,
    provider: String,
    status: String,
    created_by: Uuid,
    created_at: time::OffsetDateTime,
    last_sync_at: Option<time::OffsetDateTime>,
    last_error: Option<String>,
    data: FeedData,
}

// ---------------------------------------------------------------------------
// Bridge calls
// ---------------------------------------------------------------------------

/// A failed bridge call: the protocol's error code, or our own error (residency, a missing connection).
pub enum Fail {
    Bridge(&'static str),
    App(AppError),
}

impl From<AppError> for Fail {
    fn from(e: AppError) -> Self {
        Fail::App(e)
    }
}

impl From<Fail> for AppError {
    fn from(f: Fail) -> Self {
        match f {
            Fail::App(e) => e,
            // Prefixed, so the app never confuses a bank's answer with its own codes (sign-in etc.).
            Fail::Bridge(code) => {
                let (status, code) = match code {
                    "invalid_credentials" => (StatusCode::UNPROCESSABLE_ENTITY, "bank_invalid_credentials"),
                    "invalid_request" => (StatusCode::UNPROCESSABLE_ENTITY, "bank_invalid_request"),
                    "consent_expired" => (StatusCode::CONFLICT, "bank_consent_expired"),
                    "not_supported" => (StatusCode::CONFLICT, "bank_not_supported"),
                    "rate_limited" => (StatusCode::TOO_MANY_REQUESTS, "bank_rate_limited"),
                    _ => (StatusCode::BAD_GATEWAY, "bank_unavailable"),
                };
                AppError::new(status, code, "The bank bridge refused the request")
            }
        }
    }
}

/// The protocol's error codes; anything else counts as the provider being unavailable.
fn known(code: &str) -> &'static str {
    match code {
        "invalid_credentials" => "invalid_credentials",
        "consent_expired" => "consent_expired",
        "rate_limited" => "rate_limited",
        "not_supported" => "not_supported",
        "invalid_request" => "invalid_request",
        _ => "provider_unavailable",
    }
}

async fn own_bridge(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Bridge>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT bridge_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, BRIDGE_AAD, ctx.id, &d)).transpose()
}

/// The bridge a company uses and whether it is its own. An own bridge is a URL an admin entered: it
/// is dialled like an e-invoicing endpoint, public https addresses only (`asp::checked_url`).
async fn bridge(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Bridge, bool)> {
    match own_bridge(st, ctx).await? {
        Some(b) => Ok((b, true)),
        None => st.cfg.bank_bridge.clone().map(|b| (b, false)).ok_or_else(AppError::not_found),
    }
}

fn request(st: &AppState, (b, own): &(Bridge, bool), method: Method, path: &str) -> AppResult<reqwest::RequestBuilder> {
    Ok(if *own {
        st.asp_http.request(method, crate::asp::checked_url(st, Some(&b.url), path)?)
    } else {
        st.outbound(method, &format!("{}{path}", b.url))?
    })
}

async fn call(
    st: &AppState,
    ctx: &CompanyCtx,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, Fail> {
    send(st, &bridge(st, ctx).await?, method, path, body).await
}

async fn send(
    st: &AppState,
    b: &(Bridge, bool),
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, Fail> {
    let mut req = request(st, b, method, path)?.bearer_auth(&b.0.token).timeout(Duration::from_secs(60));
    if let Some(body) = body {
        req = req.json(body);
    }
    let res = req.send().await.map_err(|_| Fail::Bridge("provider_unavailable"))?;
    let status = res.status();
    // A page of transactions is well under this.
    let v = crate::json_capped(res, 16 * 1024 * 1024).await;
    match status.is_success() {
        true if v.is_object() => Ok(v),
        // A page that broke off or a gateway's web page is no answer, not an empty one.
        true => Err(Fail::Bridge("provider_unavailable")),
        false => Err(Fail::Bridge(known(v["error"].as_str().unwrap_or_default()))),
    }
}

/// An answer that must hold the list `key`: without it nothing was said, which is not an empty list.
fn with_list(v: Value, key: &str) -> Result<Value, Fail> {
    if v[key].is_array() { Ok(v) } else { Err(Fail::Bridge("provider_unavailable")) }
}

/// The providers the bridge offers, cached for five minutes (per bridge and token).
async fn providers(st: &AppState, ctx: &CompanyCtx) -> Result<Vec<Value>, Fail> {
    static CACHE: Mutex<Option<(String, Instant, Vec<Value>)>> = Mutex::new(None);
    let b = bridge(st, ctx).await?;
    let _ = request(st, &b, Method::GET, "")?; // residency and transport hold for cached answers too
    let which = crypto::hex(&crypto::sha256(format!("{}\n{}", b.0.url, b.0.token).as_bytes()));
    if let Some((w, at, list)) = CACHE.lock().unwrap().as_ref()
        && *w == which
        && at.elapsed() < Duration::from_secs(300)
    {
        return Ok(list.clone());
    }
    let v = with_list(call(st, ctx, Method::GET, "/v1/providers", None).await?, "providers")?;
    let list = v["providers"].as_array().cloned().unwrap_or_default();
    *CACHE.lock().unwrap() = Some((which, Instant::now(), list.clone()));
    Ok(list)
}

/// A returned connection replaces the stored one (token refresh).
fn refresh(d: &mut FeedData, v: &Value) {
    if let Some(c) = v["connection"].as_str().filter(|c| !c.is_empty()) {
        d.connection = Some(c.to_string());
    }
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Feed> {
    let id: Uuid = r.get("id");
    Ok(Feed {
        id,
        provider: r.get("provider"),
        status: r.get("status"),
        created_by: r.get("created_by"),
        created_at: r.get("created_at"),
        last_sync_at: r.get("last_sync_at"),
        last_error: r.get("last_error"),
        data: open_doc(&ctx.dek, AAD, id, r.get::<Vec<u8>, _>("data").as_slice())?,
    })
}

async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Feed> {
    let r = sqlx::query(
        "SELECT id, provider, status, created_by, created_at, last_sync_at, last_error, data FROM bank_feeds WHERE id = $1 AND company_id = $2",
    )
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

async fn save(st: &AppState, ctx: &CompanyCtx, f: &Feed) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "UPDATE bank_feeds SET status = $3, last_sync_at = $4, last_error = $5, data = $6, updated_at = now() \
         WHERE id = $1 AND company_id = $2",
    )
    .bind(f.id)
    .bind(ctx.id)
    .bind(&f.status)
    .bind(f.last_sync_at)
    .bind(&f.last_error)
    .bind(seal_doc(&ctx.dek, AAD, f.id, &f.data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// What the app shows: never the connection, the pending step or credentials.
fn out(f: &Feed, banks: &[(Uuid, String, String)]) -> Value {
    let accounts: Vec<Value> = f
        .data
        .accounts
        .iter()
        .map(|a| {
            let mapped = f.data.mapping.get(&a.id);
            json!({ "id": a.id, "name": a.name, "iban": a.iban, "currency": a.currency, "type": a.kind,
                    "from": f.data.handover.get(&a.id),
                    "mapped_to": mapped, "mapped_name": mapped.and_then(|m| banks.iter().find(|b| b.0 == *m).map(|b| b.1.clone())) })
        })
        .collect();
    json!({
        "id": f.id, "provider": f.provider, "status": f.status, "last_sync_at": f.last_sync_at.map(rfc3339),
        "last_error": f.last_error, "accounts": accounts, "last": f.data.last,
        "events": { "enabled": !f.data.events_off, "refused": refused(&f.data, EVENTS),
                    "last_at": f.data.last_event_at },
    })
}

fn session_admin(ctx: &CompanyCtx) -> AppResult<()> {
    ctx.require(Role::Admin)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let rows = sqlx::query(
        "SELECT id, provider, status, created_by, created_at, last_sync_at, last_error, data FROM bank_feeds WHERE company_id = $1 ORDER BY created_at",
    )
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let banks = bank::account_names(&st, &ctx).await?;
    let mut list = Vec::new();
    for r in &rows {
        let f = decode(&ctx, r)?;
        // An abandoned consent page is not a connection.
        if f.status == "pending" && expired(&f) {
            continue;
        }
        list.push(out(&f, &banks));
    }
    let banks: Vec<Value> =
        banks.iter().map(|(id, name, cur)| json!({ "id": id, "name": name, "currency": cur })).collect();
    let configured = bridge(&st, &ctx).await.is_ok();
    Ok(Json(json!({ "configured": configured, "connections": list, "bank_accounts": banks })))
}

async fn list_providers(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(json!({ "providers": providers(&st, &ctx).await? })))
}

#[derive(Deserialize)]
struct ConnectIn {
    provider: String,
    #[serde(default)]
    credentials: Map<String, Value>,
}

/// Credentials must match the provider's fields: strings, required ones present, nothing extra.
fn check_credentials(provider: &Value, given: &Map<String, Value>) -> AppResult<()> {
    let fields = provider["fields"].as_array().cloned().unwrap_or_default();
    let mut e = crate::validate::Errors::default();
    for f in &fields {
        let name = f["name"].as_str().unwrap_or_default();
        let value = given.get(name).and_then(Value::as_str).map(str::trim).unwrap_or_default();
        if f["required"].as_bool() == Some(true) && value.is_empty() {
            e.add(format!("credentials.{name}"), "required");
        }
        if value.chars().count() > 4000 {
            e.add(format!("credentials.{name}"), "too_long");
        }
    }
    for (k, v) in given {
        if !fields.iter().any(|f| f["name"] == *k) || !v.is_string() {
            e.add(format!("credentials.{k}"), "invalid");
        }
    }
    e.finish()
}

async fn connect(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ConnectIn>) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    st.guard.hit(&format!("bankfeed-connect:{}", ctx.id), 20, 3600).await?;
    let list = providers(&st, &ctx).await?;
    let provider = list
        .iter()
        .find(|p| p["id"].as_str() == Some(req.provider.as_str()))
        .ok_or_else(|| AppError::field("provider", "invalid"))?;
    check_credentials(provider, &req.credentials)?;
    let id = Uuid::now_v7();
    let redirect = provider["auth"] == "redirect";
    let state = crypto::hex(&crypto::random_bytes::<24>());
    let mut body = json!({ "provider": req.provider });
    if !req.credentials.is_empty() {
        body["credentials"] = Value::Object(req.credentials.clone());
    }
    if redirect {
        body["redirect_uri"] = json!(format!("{}/bank-feeds/callback", st.cfg.public_url));
        body["state"] = json!(state);
    }
    let b = bridge(&st, &ctx).await?;
    let v = send(&st, &b, Method::POST, "/v1/connections", Some(&body)).await?;
    let mut data = FeedData::default();
    let status = match v["status"].as_str() {
        Some("connected") => {
            data.connection = v["connection"].as_str().map(str::to_string);
            "connected"
        }
        // The browser is sent there: a bank's consent page, never another scheme (`javascript:` would run here).
        Some("redirect") if redirect && v["redirect_url"].as_str().is_some_and(|u| u.starts_with("https://")) => {
            data.pending = v["pending"].as_str().map(str::to_string);
            data.state_hash = Some(crypto::hex(&crypto::sha256(state.as_bytes())));
            data.credentials = (!req.credentials.is_empty()).then_some(req.credentials);
            "pending"
        }
        _ => return Err(Fail::Bridge("provider_unavailable").into()),
    };
    if status == "connected" && data.connection.is_none() {
        return Err(Fail::Bridge("provider_unavailable").into());
    }
    let mut tx = ctx.begin(&st.db).await?;
    if bridge_url_locked(&st, &ctx, &mut tx).await?.as_ref() != Some(&b.0.url) {
        drop(tx);
        // No feed will hold what the old bridge just made: revoked there, best effort (as `disconnect`).
        let body = json!({ "provider": req.provider, "connection": data.connection.or(data.pending) });
        if let Err(e) = send(&st, &b, Method::POST, "/v1/connections/revoke", Some(&body)).await {
            tracing::warn!(
                "bank feeds: revoking a connection after the bridge changed failed: {:?}",
                AppError::from(e)
            );
        }
        return Err(AppError::conflict("bridge_changed", "The bank bridge changed while connecting; connect again"));
    }
    sqlx::query(
        "INSERT INTO bank_feeds (id, company_id, provider, status, created_by, data) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(provider["id"].as_str().unwrap_or_default())
    .bind(status)
    .bind(ctx.auth.user_id)
    .bind(seal_doc(&ctx.dek, AAD, id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if status == "pending" {
        return Ok(Json(json!({ "id": id, "status": "redirect", "redirect_url": v["redirect_url"] })));
    }
    ctx.audit(&st.db, "bankfeed.connected", json!({ "connection_id": id, "provider": req.provider })).await;
    let f = load(&st, &ctx, id).await?;
    Ok(Json(out(&f, &bank::account_names(&st, &ctx).await?)))
}

fn expired(f: &Feed) -> bool {
    (time::OffsetDateTime::now_utc() - f.created_at).whole_seconds() > PENDING_SECS
}

#[derive(Deserialize)]
struct CompleteIn {
    state: String,
    #[serde(default)]
    callback: Map<String, Value>,
}

/// The bank's consent page sent the user back: the state must be ours (this company, this user, this
/// pending step, recent), then the bridge finishes the connection.
async fn complete(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CompleteIn>,
) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    let mut f = load(&st, &ctx, id).await?;
    let given = crypto::hex(&crypto::sha256(req.state.as_bytes()));
    let ours = f.data.state_hash.as_deref().is_some_and(|h| crypto::ct_eq(h.as_bytes(), given.as_bytes()));
    if f.status != "pending" || f.created_by != ctx.auth.user_id || !ours {
        return Err(AppError::field("state", "invalid"));
    }
    if expired(&f) {
        sqlx::query("DELETE FROM bank_feeds WHERE id = $1").bind(id).execute(&st.db).await?;
        return Err(AppError::field("state", "expired"));
    }
    let body = json!({ "provider": f.provider, "pending": f.data.pending, "callback": req.callback });
    let v = call(&st, &ctx, Method::POST, "/v1/connections/complete", Some(&body)).await?;
    let connection =
        v["connection"].as_str().filter(|_| v["status"] == "connected").ok_or(Fail::Bridge("provider_unavailable"))?;
    f.data = FeedData { connection: Some(connection.to_string()), ..Default::default() };
    f.status = "connected".into();
    save(&st, &ctx, &f).await?;
    ctx.audit(&st.db, "bankfeed.connected", json!({ "connection_id": id, "provider": f.provider })).await;
    Ok(Json(out(&f, &bank::account_names(&st, &ctx).await?)))
}

fn connected(f: &Feed) -> AppResult<&str> {
    match (&f.data.connection, f.status.as_str()) {
        (Some(c), "connected" | "error") => Ok(c),
        _ => Err(AppError::conflict("not_connected", "Connect the bank again first")),
    }
}

/// Lists the bank's accounts (and remembers them for the mapping).
async fn accounts(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    let lease = sync_lease(&st, id).await?;
    let res = load_accounts(&st, &ctx, id).await;
    lease.release().await; // on errors too: the next edit may follow at once
    let f = res?;
    Ok(Json(out(&f, &bank::account_names(&st, &ctx).await?)))
}

async fn load_accounts(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Feed> {
    let mut f = load(st, ctx, id).await?;
    let body = json!({ "provider": f.provider, "connection": connected(&f)? });
    let v = match call(st, ctx, Method::POST, "/v1/accounts", Some(&body)).await.and_then(|v| with_list(v, "accounts"))
    {
        Ok(v) => v,
        Err(e) => return Err(failed(st, ctx, &mut f, e).await),
    };
    refresh(&mut f.data, &v);
    f.data.accounts = serde_json::from_value(v["accounts"].clone()).unwrap_or_default();
    f.data.refused.clear(); // the bank is asked again
    save(st, ctx, &f).await?;
    Ok(f)
}

#[derive(Deserialize)]
struct MappingIn {
    /// Bank account id at the bank → bank account in the app, or null to stop syncing it.
    mapping: BTreeMap<String, Option<Uuid>>,
}

async fn mapping(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<MappingIn>,
) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    let lease = sync_lease(&st, id).await?;
    let res = save_mapping(&st, &ctx, id, req).await;
    lease.release().await; // on errors too: the next edit may follow at once
    let (f, banks) = res?;
    Ok(Json(out(&f, &banks)))
}

async fn save_mapping(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    req: MappingIn,
) -> AppResult<(Feed, Vec<(Uuid, String, String)>)> {
    let mut f = load(st, ctx, id).await?;
    let banks = bank::account_names(st, ctx).await?;
    let mut e = crate::validate::Errors::default();
    for (ext, app) in &req.mapping {
        let Some(account) = f.data.accounts.iter().find(|a| &a.id == ext) else {
            e.add(format!("mapping.{ext}"), "invalid");
            continue;
        };
        if let Some(app) = app {
            match banks.iter().find(|b| b.0 == *app) {
                None => e.add(format!("mapping.{ext}"), "invalid"),
                Some(b) if !b.2.eq_ignore_ascii_case(&account.currency) => {
                    e.add(format!("mapping.{ext}"), "other_currency")
                }
                Some(_) => {}
            }
        }
    }
    e.finish()?;
    for (ext, app) in req.mapping {
        if f.data.mapping.get(&ext).copied() == app {
            continue; // unchanged: keeps its checkpoint
        }
        // A new destination has its own history: no checkpoint, and it takes over after the last line
        // the account already has, so statements imported before are not repeated.
        f.data.synced_to.remove(&ext);
        f.data.resume.remove(&ext);
        f.data.handover.remove(&ext);
        f.data.overlap.remove(&ext);
        match app {
            Some(app) => {
                let source = format!("{}:{ext}", f.provider);
                let (last, elsewhere) = bank::last_line_dates(st, ctx, app, &source).await?;
                if let Some(last) = last {
                    let after = |d: Date| d + time::Duration::days(1);
                    f.data.handover.insert(ext.clone(), after(last).to_string());
                    let from = (last - time::Duration::days(OVERLAP_DAYS)).max(elsewhere.map_or(Date::MIN, after));
                    if from <= last {
                        let days = Overlap { last: last.to_string(), from: from.to_string() };
                        f.data.overlap.insert(ext.clone(), days);
                    }
                }
                f.data.mapping.insert(ext, app);
            }
            None => {
                f.data.mapping.remove(&ext);
            }
        }
    }
    save(st, ctx, &f).await?;
    Ok((f, banks))
}

/// Records a bridge failure on the connection: an expired consent or refused credentials need the
/// user to reconnect; anything else is retried by the next sync.
async fn failed(st: &AppState, ctx: &CompanyCtx, f: &mut Feed, e: Fail) -> AppError {
    if let Fail::Bridge(code) = e {
        f.status =
            if matches!(code, "consent_expired" | "invalid_credentials") { "needs_reconnect" } else { "error" }.into();
        f.last_error = Some(code.into());
        if let Err(err) = save(st, ctx, f).await {
            return err;
        }
        ctx.audit(&st.db, "bankfeed.failed", json!({ "connection_id": f.id, "error": code })).await;
    }
    e.into()
}

fn date(s: &str) -> Option<Date> {
    crate::validate::parse_date(s)
}

/// One writer per connection at a time: a sync, an account refresh or a mapping change. Each saves the
/// whole sealed row, so overlapping them would lose the other's change.
async fn sync_lease(st: &AppState, id: Uuid) -> AppResult<crate::Lease> {
    crate::try_lock(&st.db, &format!("bankfeed:{id}")).await?.ok_or_else(|| {
        AppError::conflict("sync_running", "A sync is running for this connection; try again in a moment")
    })
}

/// Fetches new lines for every mapped account and imports them; then compares balances, and takes the
/// bank's notifications. One sync per connection at a time, across instances.
async fn sync_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let Some(lease) = crate::try_lock(&st.db, &format!("bankfeed:{id}")).await? else {
        return Ok(json!({ "skipped": "busy" }));
    };
    let started = Instant::now();
    let res = sync_locked(st, ctx, id).await;
    let events = match res {
        Ok(_) => events_locked(st, ctx, id, started).await.unwrap_or_else(|e| {
            tracing::warn!("bank feeds: notifications not taken: {e:?}");
            Value::Null
        }),
        Err(_) => Value::Null,
    };
    lease.release().await; // on errors too: the next edit may follow at once
    let mut res = res?;
    res["notifications"] = events;
    Ok(res)
}

async fn sync_locked(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let started = Instant::now();
    let mut f = load(st, ctx, id).await?;
    connected(&f)?;
    let today = invoices::today();
    let mut results = Vec::new();
    let mut imported_total = 0;
    let mut order: Vec<(String, Uuid)> = f.data.mapping.clone().into_iter().collect();
    if let Some(i) = f.data.next_account.as_ref().and_then(|n| order.iter().position(|(e, _)| e == n)) {
        order.rotate_left(i);
    }
    let (mut skipped, mut unfinished): (Option<String>, Option<String>) = (None, None);
    let active = bank::account_names(st, ctx).await?; // archived accounts are left out
    for (ext, app) in order {
        if !active.iter().any(|b| b.0 == app) {
            // An archived account takes no lines; its checkpoint waits until it is brought back.
            results.push(
                json!({ "account": ext, "bank_account_id": app, "imported": 0, "duplicates": 0, "archived": true }),
            );
            continue;
        }
        if started.elapsed() > st.cfg.bank_budget {
            skipped.get_or_insert_with(|| ext.clone());
            results.push(
                json!({ "account": ext, "bank_account_id": app, "imported": 0, "duplicates": 0, "incomplete": true }),
            );
            continue; // its checkpoint is untouched: the next sync starts there
        }
        let mut handover = f.data.handover.get(&ext).and_then(|d| date(d));
        let resume = f.data.resume.get(&ext).cloned();
        let synced = f.data.synced_to.get(&ext).and_then(|d| date(d));
        let overlap = f.data.overlap.get(&ext).and_then(|o| Some((date(&o.last)?, date(&o.from)?)));
        let (from, to, mut cursor) = match resume.as_ref().and_then(|r| Some((date(&r.from)?, date(&r.to)?, &r.cursor)))
        {
            Some((from, to, c)) => (from, to, Some(c.clone())),
            None => {
                let from = synced
                    .map_or(today - time::Duration::days(FIRST_SYNC_DAYS), |d| d - time::Duration::days(OVERLAP_DAYS));
                let start = overlap.map(|(_, from)| from).or(handover);
                (start.map_or(from, |h| from.max(h)), today, None)
            }
        };
        let (mut lines, mut bad, mut latest) = (Vec::new(), 0, None::<Date>);
        for _ in 0..MAX_PAGES {
            if started.elapsed() > st.cfg.bank_budget {
                break; // the cursor is kept below, so the next sync resumes here
            }
            let mut body = json!({ "provider": f.provider, "connection": f.data.connection, "account": ext,
                                   "from": from.to_string(), "to": to.to_string() });
            if let Some(c) = &cursor {
                body["cursor"] = json!(c);
            }
            let page = call(st, ctx, Method::POST, "/v1/statements", Some(&body)).await;
            let v = match page.and_then(|v| with_list(v, "lines")) {
                Ok(v) => v,
                Err(e) => return Err(failed(st, ctx, &mut f, e).await),
            };
            refresh(&mut f.data, &v);
            for l in v["lines"].as_array().into_iter().flatten() {
                match feed_line(l) {
                    Some(fl) => {
                        latest = latest.max(Some(fl.line.date));
                        lines.push(fl);
                    }
                    None => bad += 1,
                }
            }
            cursor = v["next_cursor"].as_str().filter(|c| !c.is_empty()).map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        // The last line the account had is this feed's (its bank connected again): what the bank booked late around that
        // day is taken, and the lines already here are known by their keys. That line may be on any page of the fetch:
        // earlier pages, read by a sync before this one, left those days out, so the next sync reads them all again.
        let source = format!("{}:{ext}", f.provider);
        let mut again = false;
        if let Some((last, start)) = overlap {
            let ours = bank::fed_on(st, ctx, app, &source, &lines, last).await?;
            if ours {
                handover = Some(start);
                f.data.handover.insert(ext.clone(), start.to_string());
                again = resume.is_some();
            }
            if ours || cursor.is_none() {
                f.data.overlap.remove(&ext);
            }
        }
        // Lines the account already had from elsewhere stay with it.
        lines.retain(|l| handover.is_none_or(|h| l.line.date >= h));
        let (imported, duplicates, skipped, mut issues) =
            bank::feed_import(st, ctx, app, &source, &lines, false).await?;
        imported_total += imported;
        if let Some(prev) = resume {
            issues.extend(prev.issues);
        }
        // Never advance beyond an unresolved booking, even when it came on an earlier page.
        let retry = issues.iter().filter(|i| i.code != "date_kept").filter_map(|i| date(&i.booking_date)).min();
        // The checkpoint moves only once the whole range was read; otherwise the next sync resumes it.
        let incomplete = again || cursor.is_some();
        match cursor.take() {
            _ if again => {
                f.data.resume.remove(&ext);
            }
            Some(c) => {
                f.data.resume.insert(
                    ext.clone(),
                    Resume { from: from.to_string(), to: to.to_string(), cursor: c, issues: issues.clone() },
                );
            }
            None => {
                f.data.resume.remove(&ext);
                if let Some(d) = latest {
                    let keep = f.data.synced_to.get(&ext).and_then(|s| date(s)).max(Some(d)).unwrap_or(d);
                    f.data.synced_to.insert(ext.clone(), retry.map_or(keep, |r| r.min(keep)).to_string());
                }
            }
        }
        let balance = if started.elapsed() > st.cfg.bank_budget {
            Value::Null
        } else {
            balance_check(st, ctx, &mut f, &ext, app).await
        };
        if incomplete {
            unfinished.get_or_insert_with(|| ext.clone());
        }
        results.push(json!({ "account": ext, "bank_account_id": app, "imported": imported, "duplicates": duplicates,
                             "skipped": skipped, "issues":issues, "invalid": bad, "balance": balance, "incomplete": incomplete }));
    }
    // An account never reached goes first next time; else the one the budget cut short.
    f.data.next_account = skipped.or(unfinished);
    let at = time::OffsetDateTime::now_utc();
    f.status = "connected".into();
    f.last_error = None;
    f.last_sync_at = Some(at);
    f.data.last = Some(json!({ "at": rfc3339(at), "accounts": results }));
    save(st, ctx, &f).await?;
    ctx.audit(
        &st.db,
        "bankfeed.synced",
        json!({ "connection_id": id, "imported": imported_total, "accounts": results.len() }),
    )
    .await;
    Ok(json!({ "imported": imported_total, "accounts": results }))
}

/// One bridge line as a bank line; `None` when a required field is missing or malformed.
fn feed_line(l: &Value) -> Option<FeedLine> {
    let s = |k: &str| l[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let amount = Decimal::from_str(&s("amount")?).ok()?;
    Some(FeedLine {
        id: s("id")?,
        currency: s("currency")?,
        line: Line {
            date: date(&s("booking_date")?)?,
            amount,
            description: s("description").unwrap_or_default(),
            reference: s("reference"),
            counterparty: s("counterparty"),
            balance: s("balance_after").and_then(|b| Decimal::from_str(&b).ok()),
            batch_identity: None,
            fitid: None,
            corrects: None,
        },
        bank_reference: s("bank_reference").map(|r| r.chars().take(200).collect()),
    })
}

/// An event id as the bridge must send it back: printable, short.
fn event_id(e: &Value) -> Option<&str> {
    e["id"].as_str().filter(|i| !i.is_empty() && i.len() <= 128 && i.bytes().all(|b| b.is_ascii_graphic()))
}

/// One answer of `POST /v1/events`: the ids to acknowledge, the lines per account at the bank, and when the
/// bank recorded the newest event (never later than `now`). An event without a usable id is skipped (it
/// cannot be acknowledged); a line needs the bank's reference, or no statement line could pair with it.
pub(crate) fn read_events(
    answer: &Value,
    now: time::OffsetDateTime,
) -> (Vec<String>, BTreeMap<String, Vec<FeedLine>>, Option<time::OffsetDateTime>) {
    let (mut ack, mut lines, mut newest) = (Vec::new(), BTreeMap::<String, Vec<FeedLine>>::new(), None);
    for e in answer["events"].as_array().into_iter().flatten().take(EVENTS_PER_CALL) {
        let Some(id) = event_id(e) else { continue };
        let at = e["at"].as_str().and_then(|a| time::OffsetDateTime::parse(a, &Rfc3339).ok());
        newest = newest.max(at.map(|a| a.min(now)));
        if e["kind"] == "transaction"
            && let Some(ext) = e["account"].as_str().filter(|a| !a.is_empty() && a.len() <= 200)
            && let Some(l) = feed_line(&e["line"]).filter(|l| l.bank_reference.is_some())
        {
            lines.entry(ext.to_string()).or_default().push(l);
        }
        ack.push(id.to_string());
    }
    (ack, lines, newest)
}

/// Takes the bank's notifications for one connection (`POST /v1/events`): the lines of its mapped accounts
/// go in as provisional lines, then each answer is acknowledged with the next call, so nothing is lost if
/// this stops halfway (the bridge sends what was not acknowledged again, and the lines dedupe). Skipped when
/// the provider does not offer them, the bank refused them for this connection or an owner or admin turned
/// them off. `payment_status` events are counted: payment batches ask the bank for their status themselves.
/// No call starts once the run is `SYNC_BUDGET` old (`started`: when the lease was taken).
async fn events_locked(st: &AppState, ctx: &CompanyCtx, id: Uuid, started: Instant) -> AppResult<Value> {
    let mut f = load(st, ctx, id).await?;
    if connected(&f).is_err()
        || f.data.events_off
        || refused(&f.data, EVENTS)
        || !listed(st, ctx, &f.provider, EVENTS).await.unwrap_or(false)
    {
        return Ok(Value::Null);
    }
    let active = bank::account_names(st, ctx).await?;
    let (mut received, mut imported, mut error) = (0, 0, None);
    let mut ack: Vec<String> = Vec::new();
    for call_no in 0..=EVENT_CALLS {
        if started.elapsed() > st.cfg.bank_budget {
            break; // the lease must outlast the run: the rest (acknowledgement included) waits for the next one
        }
        let v = match feed_call(st, ctx, &mut f, EVENTS, EVENTS, json!({ "ack": ack })).await {
            Ok(v) => v,
            Err(Fail::Bridge(code)) => {
                error = Some(code);
                break; // what was stored and not acknowledged comes again next time
            }
            Err(Fail::App(e)) => return Err(e),
        };
        let (ids, lines, newest) = read_events(&v, time::OffsetDateTime::now_utc());
        if ids.is_empty() || call_no == EVENT_CALLS {
            break; // the last call only acknowledged; past the cap, the rest waits for the next run
        }
        received += ids.len();
        let last = f.data.last_event_at.as_deref().and_then(|l| time::OffsetDateTime::parse(l, &Rfc3339).ok());
        if let Some(n) = newest.filter(|n| last.is_none_or(|l| *n > l)) {
            f.data.last_event_at = Some(rfc3339(n.to_offset(time::UtcOffset::UTC)));
        }
        for (ext, mut list) in lines {
            // Accounts not synced into the app (or archived there) take no lines: their statements decide.
            let Some(app) = f.data.mapping.get(&ext).copied().filter(|a| active.iter().any(|b| b.0 == *a)) else {
                continue;
            };
            let handover = f.data.handover.get(&ext).and_then(|d| date(d));
            list.retain(|l| handover.is_none_or(|h| l.line.date >= h));
            // An error stops here, unacknowledged: the next run takes the same events again.
            imported += bank::feed_import(st, ctx, app, &format!("{}:{ext}", f.provider), &list, true).await?.0;
        }
        ack = ids;
    }
    save(st, ctx, &f).await?;
    Ok(json!({ "received": received, "imported": imported, "error": error }))
}

#[derive(Deserialize)]
struct EventsIn {
    enabled: bool,
}

/// Turns the bank's notifications on or off for one connection (owners and admins).
async fn set_events(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EventsIn>,
) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    let lease = sync_lease(&st, id).await?;
    let res = async {
        let mut f = load(&st, &ctx, id).await?;
        f.data.events_off = !req.enabled;
        save(&st, &ctx, &f).await?;
        Ok::<_, AppError>(f)
    }
    .await;
    lease.release().await; // on errors too
    let f = res?;
    ctx.audit(&st.db, "bankfeed.events_changed", json!({ "connection_id": id, "enabled": req.enabled })).await;
    Ok(Json(out(&f, &bank::account_names(&st, &ctx).await?)))
}

/// The bank's balance against the app's for one mapped account; `null` when the bridge has none.
async fn balance_check(st: &AppState, ctx: &CompanyCtx, f: &mut Feed, ext: &str, app: Uuid) -> Value {
    let body = json!({ "provider": f.provider, "connection": f.data.connection, "account": ext });
    let Ok(v) = call(st, ctx, Method::POST, "/v1/balances", Some(&body)).await else {
        return Value::Null; // optional feature: a provider may not offer balances
    };
    refresh(&mut f.data, &v);
    let Some(current) = v["current"].as_str().and_then(|c| Decimal::from_str(c).ok()) else { return Value::Null };
    let Ok((book, currency)) = bank::book_balance(st, ctx, app).await else { return Value::Null };
    let same = v["currency"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(&currency));
    json!({ "bank": current, "book": book, "currency": currency, "as_of": v["as_of"],
            "difference": same.then(|| current.checked_sub(book).map(crate::calc::round2)).flatten() })
}

async fn sync(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    st.guard.hit(&format!("bankfeed-sync:{id}"), 30, 3600).await?;
    let mut res = sync_one(&st, &ctx, id).await?;
    res["automation"] = bank::automate(&st, &ctx).await?;
    Ok(Json(res))
}

async fn disconnect(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    session_admin(&ctx)?;
    let f = load(&st, &ctx, id).await?;
    // Revoked at the bank when possible; removed here in any case.
    if f.data.connection.is_some() || f.data.pending.is_some() {
        let body =
            json!({ "provider": f.provider, "connection": f.data.connection.as_ref().or(f.data.pending.as_ref()) });
        let _ = call(&st, &ctx, Method::POST, "/v1/connections/revoke", Some(&body)).await;
    }
    sqlx::query("DELETE FROM bank_feeds WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    ctx.audit(&st.db, "bankfeed.disconnected", json!({ "connection_id": id, "provider": f.provider })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// When a member opens the company: sync connections not synced for six hours, take every connection's
/// bank notifications, and drop abandoned consent pages.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant || bridge(st, ctx).await.is_err() {
        return Ok(json!({}));
    }
    sqlx::query(
        "DELETE FROM bank_feeds WHERE company_id = $1 AND status = 'pending' AND created_at < now() - make_interval(secs => $2)",
    )
    .bind(ctx.id)
    .bind(PENDING_SECS as f64)
    .execute(&st.db)
    .await?;
    let feeds: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, (last_sync_at IS NULL OR last_sync_at < now() - make_interval(secs => $2)) FROM bank_feeds \
         WHERE company_id = $1 AND status IN ('connected', 'error')",
    )
    .bind(ctx.id)
    .bind(STALE_SECS as f64)
    .fetch_all(&st.db)
    .await?;
    let (mut imported, mut notified) = (0, 0);
    for (id, due) in feeds {
        // One failing bank does not stop the others; the failure is on the connection.
        if due {
            if let Ok(v) = sync_one(st, ctx, id).await {
                imported += v["imported"].as_u64().unwrap_or(0);
                notified += v["notifications"]["imported"].as_u64().unwrap_or(0);
            }
            continue;
        }
        let Ok(Some(lease)) = crate::try_lock(&st.db, &format!("bankfeed:{id}")).await else { continue };
        let res = events_locked(st, ctx, id, Instant::now()).await;
        lease.release().await; // on errors too
        match res {
            Ok(v) => notified += v["imported"].as_u64().unwrap_or(0),
            Err(e) => tracing::warn!("bank feeds: notifications not taken: {e:?}"),
        }
    }
    Ok(json!({ "imported": imported, "notified": notified }))
}

// ---------------------------------------------------------------------------
// Capabilities beyond statements, for other modules (docs/BANK-CONNECTORS.md "Capabilities"): one client for all of
// them. `offers`/`offer` pick the connection, `capability`/`call_locked` call it; a capability the bank refuses is
// hidden (`FeedData::refused`), and errors map the same way for every caller.
// ---------------------------------------------------------------------------

/// A connected bank connection and what it offers.
#[derive(Clone, Debug)]
pub struct Offer {
    pub feed: Uuid,
    /// The provider's id.
    pub provider: String,
    /// The provider's name as the bridge lists it.
    pub provider_name: String,
    /// The bridge says the provider is a bank's test environment: no real money moves. Unsaid means live.
    pub sandbox: bool,
    /// The provider's capabilities, less those the bank refused for this connection.
    pub features: Vec<String>,
    /// The bank's accounts as last listed: id, name, currency.
    pub accounts: Vec<(String, String, String)>,
    /// Accounts at the bank mapped to the app's bank accounts.
    pub mapping: Vec<(String, Uuid)>,
}

impl Offer {
    pub fn offers(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }
}

/// A capability refused for a connection stays hidden for a day, or until its accounts are loaded again.
const REFUSAL_SECS: i64 = 86_400;

fn refused(d: &FeedData, feature: &str) -> bool {
    d.refused.get(feature).is_some_and(|at| *at > time::OffsetDateTime::now_utc().unix_timestamp() - REFUSAL_SECS)
}

/// The company's connections that can call their bank, with what each offers; none without a bridge. While the
/// bridge does not answer: `502 bank_unavailable`.
pub async fn offers(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Offer>> {
    list_offers(st, ctx).await.map_err(AppError::from)
}

async fn list_offers(st: &AppState, ctx: &CompanyCtx) -> Result<Vec<Offer>, Fail> {
    if bridge(st, ctx).await.is_err() {
        return Ok(Vec::new()); // no bridge any more: its connections offer nothing
    }
    let rows = sqlx::query(
        "SELECT id, provider, status, created_by, created_at, last_sync_at, last_error, data FROM bank_feeds \
         WHERE company_id = $1 AND status IN ('connected', 'error') ORDER BY created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await
    .map_err(AppError::from)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let list = providers(st, ctx).await?;
    let mut out = Vec::new();
    for r in &rows {
        let f = decode(ctx, r)?;
        let Some(p) = list.iter().find(|p| p["id"].as_str() == Some(f.provider.as_str())) else { continue };
        if f.data.connection.is_none() {
            continue;
        }
        let features = p["features"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|c| !refused(&f.data, c))
            .map(str::to_string)
            .collect();
        out.push(Offer {
            feed: f.id,
            provider: f.provider.clone(),
            provider_name: p["name"].as_str().unwrap_or(&f.provider).chars().take(100).collect(),
            sandbox: p["sandbox"] == true,
            features,
            accounts: f.data.accounts.iter().map(|a| (a.id.clone(), a.name.clone(), a.currency.clone())).collect(),
            mapping: f.data.mapping.iter().map(|(ext, app)| (ext.clone(), *app)).collect(),
        });
    }
    Ok(out)
}

/// `offers` of `feature`; none while the bridge does not answer.
async fn offering(st: &AppState, ctx: &CompanyCtx, feature: &str) -> AppResult<Vec<Offer>> {
    match list_offers(st, ctx).await {
        Err(Fail::Bridge(_)) => Ok(Vec::new()),
        r => Ok(r?.into_iter().filter(|o| o.offers(feature)).collect()),
    }
}

/// The first connection offering `feature` (`verify_iban`); none while the bridge does not answer.
pub async fn offer(st: &AppState, ctx: &CompanyCtx, feature: &str) -> AppResult<Option<Offer>> {
    Ok(offering(st, ctx, feature).await?.into_iter().next())
}

/// One of the app's bank accounts that a connection offering a capability maps, and its id at the bank.
#[derive(Clone, Debug)]
pub struct PayRoute {
    pub feed: Uuid,
    pub provider: String,
    pub provider_name: String,
    /// The account's id at the bank.
    pub account: String,
    /// The app's bank account.
    pub bank_account_id: Uuid,
    pub sandbox: bool,
}

/// Every app bank account that a connection offering `feature` maps (`payments`, `direct_debits`, `virtual_accounts`
/// work on one); none while the bridge does not answer.
pub async fn pay_routes(st: &AppState, ctx: &CompanyCtx, feature: &str) -> AppResult<Vec<PayRoute>> {
    Ok(offering(st, ctx, feature)
        .await?
        .into_iter()
        .flat_map(|o| {
            o.mapping
                .iter()
                .map(|(ext, app)| PayRoute {
                    feed: o.feed,
                    provider: o.provider.clone(),
                    provider_name: o.provider_name.clone(),
                    account: ext.clone(),
                    bank_account_id: *app,
                    sandbox: o.sandbox,
                })
                .collect::<Vec<_>>()
        })
        .collect())
}

/// The route of the app's bank `account` for `feature`, if a connection offers it.
pub async fn pay_route(st: &AppState, ctx: &CompanyCtx, account: Uuid, feature: &str) -> AppResult<Option<PayRoute>> {
    Ok(pay_routes(st, ctx, feature).await?.into_iter().find(|r| r.bank_account_id == account))
}

/// The connection's lease (one bridge writer per connection: syncs, mapping, capability calls); `409 sync_running`
/// while another holds it. Release it on every path.
pub async fn lease(st: &AppState, feed: Uuid) -> AppResult<crate::Lease> {
    sync_lease(st, feed).await
}

/// Calls `feature` on connection `feed` (`POST /v1/{path}` with `{ provider, connection, ...body }`), taking its lease
/// for the call; with `keep`, the answer is kept as its last one (`answer`). See `call_locked`.
pub async fn capability(
    st: &AppState,
    ctx: &CompanyCtx,
    feed: Uuid,
    feature: &str,
    path: &str,
    body: Value,
    keep: bool,
) -> AppResult<Value> {
    let lease = sync_lease(st, feed).await?;
    let res = call_feed(st, ctx, feed, feature, path, body, keep).await;
    lease.release().await; // on errors too: the next call may follow at once
    res.map_err(AppError::from)
}

/// `capability` for a caller holding the connection's `lease` across its own steps (money: the instruction is
/// recorded before it leaves). `Fail::App` means nothing reached the bank (an app error, never `bank_*`);
/// `Fail::Bridge(code)` is the bridge's answer, where `provider_unavailable` means "sent, answer unknown".
pub async fn call_locked(
    st: &AppState,
    ctx: &CompanyCtx,
    feed: Uuid,
    feature: &str,
    path: &str,
    body: Value,
) -> Result<Value, Fail> {
    call_feed(st, ctx, feed, feature, path, body, false).await
}

async fn call_feed(
    st: &AppState,
    ctx: &CompanyCtx,
    feed: Uuid,
    feature: &str,
    path: &str,
    body: Value,
    keep: bool,
) -> Result<Value, Fail> {
    let mut f = load(st, ctx, feed).await?;
    let before = (f.data.connection.clone(), f.status.clone());
    let res = feed_call(st, ctx, &mut f, feature, path, body).await;
    if keep && let Ok(v) = &res {
        let at = rfc3339(time::OffsetDateTime::now_utc());
        f.data.answers.insert(feature.into(), Answer { at, value: v.clone() });
    }
    let refused_now = matches!(res, Err(Fail::Bridge("not_supported")));
    if keep || refused_now || before != (f.data.connection.clone(), f.status.clone()) {
        match save(st, ctx, &f).await {
            // The bank's answer stands even so: it has acted on the request.
            Err(e) => tracing::warn!("bank connection {} not saved after a {feature} call: {e:?}", f.id),
            Ok(()) => {
                if let Err(Fail::Bridge(code @ ("consent_expired" | "invalid_credentials"))) = res {
                    ctx.audit(&st.db, "bankfeed.failed", json!({ "connection_id": f.id, "error": code })).await;
                }
            }
        }
    }
    res
}

/// Whether the bridge lists `feature` for `provider` (its provider list, cached).
async fn listed(st: &AppState, ctx: &CompanyCtx, provider: &str, feature: &str) -> Result<bool, Fail> {
    Ok(providers(st, ctx).await?.iter().any(|p| {
        p["id"].as_str() == Some(provider) && p["features"].as_array().is_some_and(|a| a.iter().any(|x| x == feature))
    }))
}

/// One call of `feature` on a loaded connection (`POST /v1/{path}` with `{ provider, connection, ...body }`); the
/// caller holds its lease and saves `f`. A renewed connection is taken into `f`, `not_supported` hides the feature
/// (`refused`), and refused consent or credentials mark the connection; any other failure belongs to this call.
async fn feed_call(
    st: &AppState,
    ctx: &CompanyCtx,
    f: &mut Feed,
    feature: &str,
    path: &str,
    body: Value,
) -> Result<Value, Fail> {
    let conn = connected(f)?.to_string();
    // Listing the providers may call the bridge: its failure is still before the request leaves.
    let offered = listed(st, ctx, &f.provider, feature)
        .await
        .map_err(|_| AppError::new(StatusCode::BAD_GATEWAY, "bridge_unavailable", "The bank bridge did not answer"))?;
    if !offered || refused(&f.data, feature) {
        return Err(Fail::App(AppError::conflict("not_supported", "This bank connection does not offer it")));
    }
    let mut req = json!({ "provider": f.provider, "connection": conn });
    if let (Value::Object(r), Value::Object(b)) = (&mut req, body) {
        r.extend(b);
    }
    match call(st, ctx, Method::POST, &format!("/v1/{path}"), Some(&req)).await {
        Ok(mut v) => {
            refresh(&mut f.data, &v);
            if let Value::Object(o) = &mut v {
                o.remove("connection"); // the bridge's own: never kept with an answer or passed on
            }
            Ok(v)
        }
        Err(Fail::Bridge(code)) => {
            if code == "not_supported" {
                f.data.refused.insert(feature.into(), time::OffsetDateTime::now_utc().unix_timestamp());
            }
            if matches!(code, "consent_expired" | "invalid_credentials") {
                f.status = "needs_reconnect".into();
                f.last_error = Some(code.into());
            }
            Err(Fail::Bridge(code))
        }
        Err(e) => Err(e),
    }
}

/// The last answer `feature` gave on this connection (`capability(.., keep)`); none for a connection that is gone.
pub async fn answer(st: &AppState, ctx: &CompanyCtx, feed: Uuid, feature: &str) -> AppResult<Option<Answer>> {
    match load(st, ctx, feed).await {
        Ok(f) => Ok(f.data.answers.get(feature).cloned()),
        Err(AppError::Api { code: "not_found", .. }) => Ok(None),
        Err(e) => Err(e),
    }
}
// ---------------------------------------------------------------------------
// Settings → Services → the company's own bridge (owners and admins, in the app)
// ---------------------------------------------------------------------------

/// Never the token.
fn bridge_json(st: &AppState, own: Option<&Bridge>) -> Value {
    json!({
        "own": own.is_some(), "url": own.map(|b| &b.url), "has_token": own.is_some(),
        "instance": st.cfg.bank_bridge.is_some(), "allowed": own.is_none_or(|b| st.cfg.url_allowed(&b.url)),
    })
}

async fn get_bridge(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    Ok(Json(bridge_json(&st, own_bridge(&st, &ctx).await?.as_ref())))
}

/// The URL of the bridge in use, with the company row locked: connecting and changing the bridge both
/// take this lock, so a connection is stored only while the bridge that made it is still the one in use.
async fn bridge_url_locked(st: &AppState, ctx: &CompanyCtx, tx: &mut sqlx::PgConnection) -> AppResult<Option<String>> {
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT bridge_enc FROM companies WHERE id = $1 FOR NO KEY UPDATE")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    let own: Option<Bridge> = enc.map(|d| open_doc(&ctx.dek, BRIDGE_AAD, ctx.id, &d)).transpose()?;
    Ok(own.or_else(|| st.cfg.bank_bridge.clone()).map(|b| b.url))
}

/// Connections belong to the bridge that made them: their opaque strings never go to another bridge.
async fn bridge_change(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    to: Option<&str>,
) -> AppResult<()> {
    let from = bridge_url_locked(st, ctx, tx).await?;
    let connected: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM bank_feeds WHERE company_id = $1)")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    if from.as_deref() != to && connected {
        return Err(AppError::conflict("bank_feeds_connected", "Disconnect the bank feeds before changing the bridge"));
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BridgeIn {
    url: String,
    /// Write-only. Empty keeps the stored one for the same URL.
    token: Option<String>,
}

async fn put_bridge(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<BridgeIn>,
) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    let current = own_bridge(&st, &ctx).await?;
    let url = req.url.trim().trim_end_matches('/').to_string();
    let token = req.token.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let token = token.or_else(|| current.as_ref().filter(|b| b.url == url).map(|b| b.token.clone()));
    let mut e = crate::validate::Errors::default();
    match crate::asp::checked_url(&st, Some(&url), "") {
        _ if url.is_empty() => e.add("url", "required"),
        Err(AppError::Api { code: "residency_blocked", .. }) => e.add("url", "residency_blocked"),
        Err(_) => e.add("url", "public_https"),
        Ok(u) if u.host_str().is_none() || !u.username().is_empty() || u.query().is_some() => e.add("url", "invalid"),
        Ok(_) => {}
    }
    match &token {
        None => e.add("token", "required"),
        Some(t) if t.len() > 1000 || !t.bytes().all(|b| b.is_ascii_graphic()) => e.add("token", "invalid"),
        _ => {}
    }
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    bridge_change(&st, &ctx, &mut tx, Some(&url)).await?;
    let b = Bridge { url, token: token.unwrap_or_default() };
    sqlx::query("UPDATE companies SET bridge_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, BRIDGE_AAD, ctx.id, &b))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "bankfeed.bridge_saved", json!({})).await;
    Ok(Json(bridge_json(&st, Some(&b))))
}

async fn remove_bridge(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    session_admin(&ctx)?;
    own_bridge(&st, &ctx).await?.ok_or_else(AppError::not_found)?;
    let mut tx = ctx.begin(&st.db).await?;
    bridge_change(&st, &ctx, &mut tx, st.cfg.bank_bridge.as_ref().map(|b| b.url.as_str())).await?;
    sqlx::query("UPDATE companies SET bridge_enc = NULL WHERE id = $1").bind(ctx.id).execute(&mut *tx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "bankfeed.bridge_removed", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Lists the providers of the company's own bridge with its token (no cache).
async fn test_bridge(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_admin(&ctx)?;
    st.guard.hit(&format!("bankfeed-bridge-test:{}", ctx.id), 10, 600).await?;
    if own_bridge(&st, &ctx).await?.is_none() {
        return Err(AppError::conflict("bridge_not_configured", "Save the company's own bridge first"));
    }
    let v = with_list(call(&st, &ctx, Method::GET, "/v1/providers", None).await?, "providers")?;
    Ok(Json(json!({ "ok": true, "providers": v["providers"].as_array().map_or(0, Vec::len) })))
}

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/bank-feeds";
    Router::new()
        .route(p, get(list).post(connect))
        .route(&format!("{p}/bridge"), get(get_bridge).put(put_bridge).delete(remove_bridge))
        .route(&format!("{p}/bridge/test"), post(test_bridge))
        .route(&format!("{p}/providers"), get(list_providers))
        .route(&format!("{p}/{{id}}"), axum::routing::delete(disconnect))
        .route(&format!("{p}/{{id}}/complete"), post(complete))
        .route(&format!("{p}/{{id}}/accounts"), post(accounts))
        .route(&format!("{p}/{{id}}/mapping"), put(mapping))
        .route(&format!("{p}/{{id}}/events"), put(set_events))
        .route(&format!("{p}/{{id}}/sync"), post(sync))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_lines_need_id_date_amount_currency() {
        let ok = feed_line(&json!({ "id": "t1", "booking_date": "2026-12-01", "amount": "-12.50", "currency": "AED",
                                     "description": "Card", "balance_after": "100.00" }))
        .unwrap();
        assert_eq!(
            (ok.id.as_str(), ok.line.amount, ok.line.balance),
            ("t1", Decimal::new(-1250, 2), Some(Decimal::new(10000, 2)))
        );
        assert!(
            feed_line(&json!({ "booking_date": "2026-12-01", "amount": "1", "currency": "AED" })).is_none(),
            "no id"
        );
        assert!(
            feed_line(&json!({ "id": "t", "booking_date": "01/12/2026", "amount": "1", "currency": "AED" })).is_none()
        );
        assert!(
            feed_line(&json!({ "id": "t", "booking_date": "2026-12-01", "amount": "abc", "currency": "AED" }))
                .is_none()
        );
    }

    #[test]
    fn notifications_need_an_id_and_lines_the_bank_reference() {
        let now = time::macros::datetime!(2026-12-14 10:00 UTC);
        let line = |r: Value| {
            json!({ "id": "n1", "booking_date": "2026-12-14", "amount": "-100.00", "currency": "AED",
                                       "bank_reference": r })
        };
        let answer = json!({ "events": [
            { "id": "e1", "at": "2026-12-14T09:00:00+04:00", "kind": "transaction", "account": "A1", "line": line(json!("R1")) },
            { "id": "e2", "at": "2027-01-01T00:00:00Z", "kind": "transaction", "account": "A1", "line": line(Value::Null) },
            { "id": "e3", "kind": "payment_status", "status": "completed" },
            { "id": "", "kind": "transaction", "account": "A1", "line": line(json!("R2")) },
            { "id": "e\u{0}x", "kind": "transaction" },
            { "kind": "transaction", "account": "A1", "line": line(json!("R3")) }
        ] });
        let (ack, lines, newest) = read_events(&answer, now);
        assert_eq!(ack, ["e1", "e2", "e3"], "acknowledged: what has an id, kept or not");
        assert_eq!(lines["A1"].len(), 1, "a line without the bank's reference is left out");
        assert_eq!(lines["A1"][0].bank_reference.as_deref(), Some("R1"));
        assert_eq!(newest, Some(now), "a time ahead of now is taken as now");
        assert_eq!(read_events(&json!({ "events": "x" }), now).0.len(), 0);
    }

    #[test]
    fn unknown_bridge_errors_are_unavailability() {
        assert_eq!(known("consent_expired"), "consent_expired");
        assert_eq!(known("something new"), "provider_unavailable");
    }
}
