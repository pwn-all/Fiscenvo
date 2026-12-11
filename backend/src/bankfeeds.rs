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
use uuid::Uuid;

use crate::bank::{self, FeedLine, Line};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::validate::Input;
use crate::{AppState, crypto, invoices, rfc3339};

const AAD: &str = "bank_feeds";
/// A redirect consent must come back within this time.
const PENDING_SECS: i64 = 15 * 60;
/// Automation syncs a connection again after this long.
const STALE_SECS: i64 = 6 * 3600;
const FIRST_SYNC_DAYS: i64 = 90;
const OVERLAP_DAYS: i64 = 5;
/// Pages per account and sync, so a misbehaving bridge cannot loop forever.
const MAX_PAGES: usize = 200;
/// A sync stops starting bridge calls after this long and resumes next time: its 10-minute lease
/// (`crate::try_lock`) must outlast it, or a second sync could overwrite the sealed row.
const SYNC_BUDGET: Duration = Duration::from_secs(8 * 60);

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "bank_feeds.data",
    aad: AAD,
    select: "SELECT id, data FROM bank_feeds WHERE company_id = $1",
    update: "UPDATE bank_feeds SET data = $2 WHERE id = $1",
}];

/// The operator's bank bridge: `BANK_BRIDGE_URL` and `BANK_BRIDGE_TOKEN`, both or neither.
#[derive(Clone)]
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
    /// mapped account already had (from statement files), so the feed never repeats them.
    handover: BTreeMap<String, String>,
    /// Bank account id at the bank → an unfinished fetch (page cap reached): resumed by the next sync
    /// before the checkpoint moves.
    resume: BTreeMap<String, Resume>,
    /// The last sync: counts and balances per account.
    last: Option<Value>,
    /// The account a sync cut short by its time budget had not finished: the next one starts there, so a
    /// slow first account cannot keep the others waiting forever.
    next_account: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Resume {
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

/// A failed bridge call: the protocol's error code, or our own error (residency, network).
enum Fail {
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

fn bridge(st: &AppState) -> AppResult<&Bridge> {
    st.cfg.bank_bridge.as_ref().ok_or_else(AppError::not_found)
}

async fn call(st: &AppState, method: Method, path: &str, body: Option<&Value>) -> Result<Value, Fail> {
    let b = bridge(st)?;
    let mut req =
        st.outbound(method, &format!("{}{path}", b.url))?.bearer_auth(&b.token).timeout(Duration::from_secs(60));
    if let Some(body) = body {
        req = req.json(body);
    }
    let res = req.send().await.map_err(|_| Fail::Bridge("provider_unavailable"))?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or_default();
    if status.is_success() { Ok(v) } else { Err(Fail::Bridge(known(v["error"].as_str().unwrap_or_default()))) }
}

/// The providers the bridge offers, cached for five minutes.
async fn providers(st: &AppState) -> Result<Vec<Value>, Fail> {
    static CACHE: Mutex<Option<(String, Instant, Vec<Value>)>> = Mutex::new(None);
    let b = bridge(st)?;
    let _ = st.outbound(Method::GET, &b.url)?; // residency and transport hold for cached answers too
    if let Some((url, at, list)) = CACHE.lock().unwrap().as_ref()
        && *url == b.url
        && at.elapsed() < Duration::from_secs(300)
    {
        return Ok(list.clone());
    }
    let v = call(st, Method::GET, "/v1/providers", None).await?;
    let list = v["providers"].as_array().cloned().unwrap_or_default();
    *CACHE.lock().unwrap() = Some((b.url.clone(), Instant::now(), list.clone()));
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
    Ok(Json(json!({ "configured": st.cfg.bank_bridge.is_some(), "connections": list, "bank_accounts": banks })))
}

async fn list_providers(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(json!({ "providers": providers(&st).await? })))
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
    let list = providers(&st).await?;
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
    let v = call(&st, Method::POST, "/v1/connections", Some(&body)).await?;
    let mut data = FeedData::default();
    let status = match v["status"].as_str() {
        Some("connected") => {
            data.connection = v["connection"].as_str().map(str::to_string);
            "connected"
        }
        Some("redirect") if redirect => {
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
    let v = call(&st, Method::POST, "/v1/connections/complete", Some(&body)).await?;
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
    let v = match call(st, Method::POST, "/v1/accounts", Some(&body)).await {
        Ok(v) => v,
        Err(e) => return Err(failed(st, ctx, &mut f, e).await),
    };
    refresh(&mut f.data, &v);
    f.data.accounts = serde_json::from_value(v["accounts"].clone()).unwrap_or_default();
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
        match app {
            Some(app) => {
                if let Some(last) = bank::last_line_date(st, ctx, app).await? {
                    f.data.handover.insert(ext.clone(), (last + time::Duration::days(1)).to_string());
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

/// Fetches new lines for every mapped account and imports them; then compares balances. One sync per
/// connection at a time, across instances.
async fn sync_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let Some(lease) = crate::try_lock(&st.db, &format!("bankfeed:{id}")).await? else {
        return Ok(json!({ "skipped": "busy" }));
    };
    let res = sync_locked(st, ctx, id).await;
    lease.release().await; // on errors too: the next edit may follow at once
    res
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
        if started.elapsed() > SYNC_BUDGET {
            skipped.get_or_insert_with(|| ext.clone());
            results.push(
                json!({ "account": ext, "bank_account_id": app, "imported": 0, "duplicates": 0, "incomplete": true }),
            );
            continue; // its checkpoint is untouched: the next sync starts there
        }
        let handover = f.data.handover.get(&ext).and_then(|d| date(d));
        let resume = f.data.resume.get(&ext).cloned();
        let (from, to, mut cursor) = match resume.as_ref().and_then(|r| Some((date(&r.from)?, date(&r.to)?, &r.cursor)))
        {
            Some((from, to, c)) => (from, to, Some(c.clone())),
            None => {
                let from = f
                    .data
                    .synced_to
                    .get(&ext)
                    .and_then(|d| date(d))
                    .map_or(today - time::Duration::days(FIRST_SYNC_DAYS), |d| d - time::Duration::days(OVERLAP_DAYS));
                (handover.map_or(from, |h| from.max(h)), today, None)
            }
        };
        let (mut lines, mut bad, mut latest) = (Vec::new(), 0, None::<Date>);
        for _ in 0..MAX_PAGES {
            if started.elapsed() > SYNC_BUDGET {
                break; // the cursor is kept below, so the next sync resumes here
            }
            let mut body = json!({ "provider": f.provider, "connection": f.data.connection, "account": ext,
                                   "from": from.to_string(), "to": to.to_string() });
            if let Some(c) = &cursor {
                body["cursor"] = json!(c);
            }
            let v = match call(st, Method::POST, "/v1/statements", Some(&body)).await {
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
        // Lines the account already had from statement files stay with them.
        lines.retain(|l| handover.is_none_or(|h| l.line.date >= h));
        let (imported, duplicates, skipped) =
            bank::feed_import(st, ctx, app, &format!("{}:{ext}", f.provider), &lines).await?;
        imported_total += imported;
        // The checkpoint moves only once the whole range was read; otherwise the next sync resumes it.
        let incomplete = cursor.is_some();
        match cursor.take() {
            Some(c) => {
                f.data.resume.insert(ext.clone(), Resume { from: from.to_string(), to: to.to_string(), cursor: c });
            }
            None => {
                f.data.resume.remove(&ext);
                if let Some(d) = latest {
                    let keep = f.data.synced_to.get(&ext).and_then(|s| date(s)).max(Some(d)).unwrap_or(d);
                    f.data.synced_to.insert(ext.clone(), keep.to_string());
                }
            }
        }
        let balance =
            if started.elapsed() > SYNC_BUDGET { Value::Null } else { balance_check(st, ctx, &mut f, &ext, app).await };
        if incomplete {
            unfinished.get_or_insert_with(|| ext.clone());
        }
        results.push(json!({ "account": ext, "bank_account_id": app, "imported": imported, "duplicates": duplicates,
                             "skipped": skipped, "invalid": bad, "balance": balance, "incomplete": incomplete }));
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
        },
    })
}

/// The bank's balance against the app's for one mapped account; `null` when the bridge has none.
async fn balance_check(st: &AppState, ctx: &CompanyCtx, f: &mut Feed, ext: &str, app: Uuid) -> Value {
    let body = json!({ "provider": f.provider, "connection": f.data.connection, "account": ext });
    let Ok(v) = call(st, Method::POST, "/v1/balances", Some(&body)).await else {
        return Value::Null; // optional feature: a provider may not offer balances
    };
    refresh(&mut f.data, &v);
    let Some(current) = v["current"].as_str().and_then(|c| Decimal::from_str(c).ok()) else { return Value::Null };
    let Ok((book, currency)) = bank::book_balance(st, ctx, app).await else { return Value::Null };
    let same = v["currency"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(&currency));
    json!({ "bank": current, "book": book, "currency": currency, "as_of": v["as_of"],
            "difference": same.then(|| crate::calc::round2(current - book)) })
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
        let _ = call(&st, Method::POST, "/v1/connections/revoke", Some(&body)).await;
    }
    sqlx::query("DELETE FROM bank_feeds WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    ctx.audit(&st.db, "bankfeed.disconnected", json!({ "connection_id": id, "provider": f.provider })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// When a member opens the company: sync connections not synced for six hours, and drop abandoned
/// consent pages.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if st.cfg.bank_bridge.is_none() || ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    sqlx::query(
        "DELETE FROM bank_feeds WHERE company_id = $1 AND status = 'pending' AND created_at < now() - make_interval(secs => $2)",
    )
    .bind(ctx.id)
    .bind(PENDING_SECS as f64)
    .execute(&st.db)
    .await?;
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM bank_feeds WHERE company_id = $1 AND status IN ('connected', 'error') \
         AND (last_sync_at IS NULL OR last_sync_at < now() - make_interval(secs => $2))",
    )
    .bind(ctx.id)
    .bind(STALE_SECS as f64)
    .fetch_all(&st.db)
    .await?;
    let mut imported = 0;
    for id in due {
        // One failing bank does not stop the others; the failure is on the connection.
        if let Ok(v) = sync_one(st, ctx, id).await {
            imported += v["imported"].as_u64().unwrap_or(0);
        }
    }
    Ok(json!({ "imported": imported }))
}

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/bank-feeds";
    Router::new()
        .route(p, get(list).post(connect))
        .route(&format!("{p}/providers"), get(list_providers))
        .route(&format!("{p}/{{id}}"), axum::routing::delete(disconnect))
        .route(&format!("{p}/{{id}}/complete"), post(complete))
        .route(&format!("{p}/{{id}}/accounts"), post(accounts))
        .route(&format!("{p}/{{id}}/mapping"), put(mapping))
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
    fn unknown_bridge_errors_are_unavailability() {
        assert_eq!(known("consent_expired"), "consent_expired");
        assert_eq!(known("something new"), "provider_unavailable");
    }
}
