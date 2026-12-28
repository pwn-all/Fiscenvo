//! Outbound webhooks for Zapier, Make, n8n, ERPs and CRMs (docs/WEBHOOKS.md).
//!
//! - **Thin events.** A delivery says what happened (`invoice.paid`, an id, a number, a status), never
//!   amounts, names or other business data: those are encrypted with the company key, which the server
//!   does not hold on its own. Receivers fetch details through the API with an API token.
//! - **Signed.** `Fiscenvo-Signature: t=<unix seconds>,v1=<hex HMAC-SHA256(secret, "<t>.<body>")>`. The
//!   secret is shown once and stored encrypted under the operator's `WEBHOOK_KEY` (HKDF per endpoint),
//!   so the background worker can sign without a company key; a leaked `WEBHOOK_KEY` only lets someone
//!   forge deliveries to these endpoints. The endpoint's address is encrypted the same way: those of Zapier,
//!   Make and Slack are the receiving flow's only credential.
//! - **Outbox.** Each event and endpoint is a row. An instance claims an endpoint with `FOR UPDATE SKIP LOCKED` and a
//!   lease, then sends its due rows one after another: each at least once, one at a time per endpoint, a few
//!   endpoints side by side, companies in turn; a crash only delays. Failures retry with exponential backoff for
//!   about three days. While the receiver is away they hold the endpoint's other rows back; one it refuses waits
//!   alone. An endpoint that took nothing for days is paused and the company's admins are alerted.
//! - **Safe targets.** https only, public addresses only (checked when saved and when dialled), and the
//!   data residency allow-list; `ALLOW_PRIVATE_WEBHOOKS` allows http and private networks for an
//!   automation tool running next to the server (e.g. self-hosted n8n).
//! - **REST hooks.** Zapier and Make subscribe with an API token (`/hooks`, docs/ZAPIER-MAKE.md): the
//!   subscription is an ordinary endpoint owned by that token, deleted with it.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post, routing::put};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::{CompanyCtx, Role};
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};
use crate::{AppState, rfc3339};

/// Events a company can subscribe to.
pub const EVENTS: &[&str] = &[
    "invoice.issued",
    "invoice.paid",
    "invoice.partially_paid",
    "credit_note.issued",
    "payment.recorded",
    "payment.deleted",
    "cheque.bounced",
    "quote.created",
    "quote.converted",
    "sales_order.created",
    "sales_order.confirmed",
    "delivery_note.delivered",
    "expense.created",
    "expense.approved",
    "customer.created",
    "purchase_order.sent",
    "filing.approved",
    "filing.filed",
    "bank.lines_imported",
    "call.ended",
];
/// Sent only by "Send test event", to that endpoint.
const TEST_EVENT: &str = "webhook.test";
/// Delays after each failed attempt: about 2.7 days in all, then the delivery is given up.
const BACKOFF_SECS: &[i64] = &[60, 300, 1800, 7200, 18_000, 36_000, 43_200, 43_200, 43_200, 43_200];
/// An endpoint is paused when an attempt fails this long after the first failure since its last success: with the last
/// retry of a delivery (65.6 hours after its first attempt), never within a delivery's own retries.
const PAUSE_HOURS: i32 = 60;
/// Endpoints one instance delivers to at once, and those of one company (over all instances): its slow receivers never
/// take every lane.
const LANES: usize = 8;
const COMPANY_LANES: i64 = 4;
/// How often the outbox is looked at.
const POLL: Duration = Duration::from_secs(3);
/// How long, and how many deliveries, one claim of an endpoint lasts before others get the lane. With one more attempt
/// (5 s to resolve, 10 s to answer) well within the endpoint's lease of two minutes.
const CLAIM_TIME: Duration = Duration::from_secs(60);
const CLAIM_ROWS: usize = 20;
const MAX_ENDPOINTS: i64 = 20;
/// SQL: endpoint `e` is no REST hook, or its token still works: unexpired access or an unused, unexpired
/// refresh token (an OAuth grant). Revoking a token deletes its hooks; an expired one leaves them silent.
const TOKEN_LIVE: &str = "(e.token_id IS NULL OR EXISTS (SELECT 1 FROM api_tokens t WHERE t.id = e.token_id AND t.active \
     AND COALESCE(GREATEST(t.expires_at, (SELECT max(r.expires_at) FROM oauth_refresh_tokens r \
                                          WHERE r.token_id = t.id AND r.used_at IS NULL)), 'infinity') > now()))";

/// Operator settings (env). Without `WEBHOOK_KEY` webhooks are off.
#[derive(Clone, Default)]
pub struct WebhookConfig {
    pub key: Option<Secret32>,
    /// `ALLOW_PRIVATE_WEBHOOKS`: http and private addresses (an automation tool on the same network).
    pub allow_private: bool,
}

impl std::fmt::Debug for WebhookConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = if self.key.is_some() { "[set]" } else { "[unset]" };
        f.debug_struct("WebhookConfig").field("key", &key).field("allow_private", &self.allow_private).finish()
    }
}

impl WebhookConfig {
    pub fn from_env() -> Self {
        let key = std::env::var("WEBHOOK_KEY").ok().filter(|k| !k.trim().is_empty()).map(|k| {
            let bytes = data_encoding::HEXLOWER_PERMISSIVE.decode(k.trim().as_bytes()).ok().filter(|b| b.len() == 32);
            let bytes = bytes.unwrap_or_else(|| panic!("WEBHOOK_KEY must be 64 hex characters (openssl rand -hex 32)"));
            let mut key = zeroize::Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            key
        });
        let allow_private = std::env::var("ALLOW_PRIVATE_WEBHOOKS").is_ok_and(|v| v.trim() == "true");
        Self { key, allow_private }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/webhooks", get(list).post(create))
        .route("/api/companies/{cid}/webhooks/{id}", put(update).delete(remove))
        .route("/api/companies/{cid}/webhooks/{id}/deliveries", get(deliveries))
        .route("/api/companies/{cid}/webhooks/{id}/test", post(test))
        .route("/api/companies/{cid}/webhooks/{id}/deliveries/{did}/redeliver", post(redeliver))
        .route("/api/companies/{cid}/hooks", post(subscribe))
        .route("/api/companies/{cid}/hooks/{id}", delete(unsubscribe))
}

fn secret_key(key: &Secret32, endpoint: Uuid) -> Secret32 {
    crypto::hkdf32(key.as_slice(), endpoint.as_bytes(), b"fiscenvo webhook secret")
}

fn aad(endpoint: Uuid) -> Vec<u8> {
    format!("webhook:{endpoint}").into_bytes()
}

fn seal_url(key: &Secret32, endpoint: Uuid, url: &str) -> Vec<u8> {
    crypto::encrypt(&secret_key(key, endpoint), format!("webhook-url:{endpoint}").as_bytes(), url.trim().as_bytes())
}

/// The address in a row's `id`, `url` (saved before addresses were encrypted) and `url_enc`; `None` when WEBHOOK_KEY is
/// not the one it was saved under.
fn open_url(key: Option<&Secret32>, r: &sqlx::postgres::PgRow) -> Option<String> {
    let id: Uuid = r.get("id");
    match r.get::<Option<Vec<u8>>, _>("url_enc") {
        None => r.get("url"),
        Some(enc) => {
            let url = crypto::decrypt(&secret_key(key?, id), format!("webhook-url:{id}").as_bytes(), &enc).ok()?;
            Some(String::from_utf8_lossy(&url).into_owned())
        }
    }
}

/// Encrypts the addresses saved before they were.
pub async fn seal_urls(st: &AppState) -> AppResult<()> {
    let Some(key) = &st.cfg.webhooks.key else { return Ok(()) };
    let plain: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, url FROM webhook_endpoints WHERE url IS NOT NULL").fetch_all(&st.db).await?;
    for (id, url) in plain {
        sqlx::query("UPDATE webhook_endpoints SET url_enc = $2, url = NULL WHERE id = $1 AND url = $3")
            .bind(id)
            .bind(seal_url(key, id, &url))
            .bind(url)
            .execute(&st.db)
            .await?;
    }
    Ok(())
}

/// `t=<ts>,v1=<hex>` for a body sent at `ts`.
pub fn signature(secret: &str, ts: i64, body: &str) -> String {
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("{ts}.{body}").as_bytes());
    format!("t={ts},v1={}", crypto::hex(&mac.finalize().into_bytes()))
}

// ---------------------------------------------------------------------------
// Emitting
// ---------------------------------------------------------------------------

/// Records `kind` for every active endpoint of the company subscribed to it. Best effort, after the
/// change committed (like `audit`). `data` holds only `object`, `id`, `number`, `status`-style fields.
pub async fn emit(st: &AppState, company: Uuid, kind: &str, data: Value) {
    let result = async {
        let mut connection = st.db.acquire().await?;
        emit_in(st, &mut connection, company, kind, &data).await
    }
    .await;
    if let Err(e) = result {
        tracing::warn!("webhook event {kind} not recorded: {e:?}");
    }
}

/// Queue deliveries and local listeners on the writer's connection. Workers only see committed
/// rows and make every network call outside this transaction.
pub(crate) async fn emit_in(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    company: Uuid,
    kind: &str,
    data: &Value,
) -> AppResult<()> {
    // Plugins and automation rules hear the same events, with or without webhook endpoints.
    crate::plugins::jobs::enqueue_event(st, tx, company, kind, data).await?;
    crate::rules::on_webhook_event(tx, company, kind, data).await?;
    if st.cfg.webhooks.key.is_none() {
        return Ok(());
    }
    let sql = format!(
        "WITH targets AS (SELECT e.id FROM webhook_endpoints e \
                          WHERE e.company_id = $2 AND e.active AND $3 = ANY(e.events) AND {TOKEN_LIVE}), \
              event AS (INSERT INTO webhook_events (id, company_id, type, data) \
                        SELECT $1, $2, $3, $4::jsonb WHERE EXISTS (SELECT 1 FROM targets) RETURNING id) \
         INSERT INTO webhook_deliveries (id, endpoint_id, event_id) \
         SELECT gen_random_uuid(), t.id, e.id FROM targets t, event e"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(Uuid::now_v7())
        .bind(company)
        .bind(kind)
        .bind(data.to_string())
        .execute(tx)
        .await?;
    Ok(())
}

/// Records `kind` for one active endpoint of the company (an automation rule's "call a webhook"), whatever
/// events it subscribes to; `false` when it is not there, paused or webhooks are off. Thin like `emit`.
pub async fn emit_to(st: &AppState, company: Uuid, endpoint: Uuid, kind: &str, data: Value) -> bool {
    if st.cfg.webhooks.key.is_none() {
        return false;
    }
    let res = sqlx::query(
        "WITH target AS (SELECT e.id FROM webhook_endpoints e WHERE e.id = $5 AND e.company_id = $2 AND e.active \
                         AND e.token_id IS NULL), \
              event AS (INSERT INTO webhook_events (id, company_id, type, data) \
                        SELECT $1, $2, $3, $4::jsonb WHERE EXISTS (SELECT 1 FROM target) RETURNING id) \
         INSERT INTO webhook_deliveries (id, endpoint_id, event_id) SELECT gen_random_uuid(), t.id, e.id FROM target t, event e",
    )
    .bind(Uuid::now_v7())
    .bind(company)
    .bind(kind)
    .bind(data.to_string())
    .bind(endpoint)
    .execute(&st.db)
    .await;
    match res {
        Ok(r) => r.rows_affected() > 0,
        Err(e) => {
            tracing::warn!("webhook event {kind} not recorded: {e}");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------

/// Public-only https client, or (ALLOW_PRIVATE_WEBHOOKS) one that may reach the local network.
fn client(allow_private: bool) -> &'static reqwest::Client {
    static PUBLIC: OnceLock<reqwest::Client> = OnceLock::new();
    static PRIVATE: OnceLock<reqwest::Client> = OnceLock::new();
    let cell = if allow_private { &PRIVATE } else { &PUBLIC };
    cell.get_or_init(|| crate::asp::client(allow_private))
}

/// SQL: delivery `d` is due: its time came, or the instance that sent it died.
const DUE: &str =
    "((d.state = 'pending' AND d.next_attempt_at <= now()) OR (d.state = 'delivering' AND d.lease_until < now()))";

/// Delivers the pending deliveries that are due; returns how many were attempted. Safe to run on every
/// instance at once.
pub async fn deliver_due(st: &AppState) -> AppResult<usize> {
    let Some(key) = st.cfg.webhooks.key.clone() else { return Ok(0) };
    let (started, mut sent, mut lanes) = (Instant::now(), 0, FuturesUnordered::new());
    loop {
        // Bounded, so the worker's hourly work gets its turn under a steady stream of events.
        while lanes.len() < LANES && started.elapsed() < Duration::from_secs(600) && !st.stopping() {
            let Some(claim) = claim_endpoint(st).await? else { break };
            lanes.push(serve(st, &key, claim));
        }
        // A slow receiver does not keep the free lanes from what fell due meanwhile.
        match tokio::time::timeout(POLL, lanes.next()).await {
            Ok(Some(n)) => sent += n,
            Ok(None) => return Ok(sent),
            Err(_) => {}
        }
    }
}

/// Claims an endpoint with something due that nobody delivers to: of the company with the fewest under way, the one
/// that waited longest. Returns it with its lease, which tells this claim from a later one.
async fn claim_endpoint(st: &AppState) -> AppResult<Option<(Uuid, OffsetDateTime)>> {
    let sql = format!(
        "UPDATE webhook_endpoints SET busy_until = now() + interval '2 minutes' WHERE id = ( \
           SELECT e.id FROM webhook_endpoints e \
           CROSS JOIN LATERAL (SELECT min(d.next_attempt_at) AS since FROM webhook_deliveries d \
                               WHERE d.endpoint_id = e.id AND {DUE}) due \
           CROSS JOIN LATERAL (SELECT count(*) AS n FROM webhook_endpoints b \
                               WHERE b.company_id = e.company_id AND b.busy_until > now()) busy \
           WHERE e.active AND {TOKEN_LIVE} AND due.since IS NOT NULL AND busy.n < $1 \
             AND COALESCE(e.busy_until, '-infinity') < now() AND COALESCE(e.held_until, '-infinity') <= now() \
           ORDER BY busy.n, due.since LIMIT 1 FOR UPDATE OF e SKIP LOCKED) \
         RETURNING id, busy_until"
    );
    // One claim at a time, over all instances: two at once would both count the company's lanes before either took one.
    let mut tx = crate::db::begin(&st.db).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('webhook-claim', 0))").execute(&mut *tx).await?;
    let claim = sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(COMPANY_LANES).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(claim)
}

/// Sends a claimed endpoint's due deliveries one after another until none is left, one fails or the claim's time is
/// up, then lets it go; returns how many were attempted.
async fn serve(st: &AppState, key: &Secret32, (endpoint, lease): (Uuid, OffsetDateTime)) -> usize {
    // Each row is claimed right before its send. A failure holds the endpoint back (`held_until`).
    let claim = format!(
        "UPDATE webhook_deliveries SET state = 'delivering', lease_until = now() + interval '2 minutes', \
                attempts = attempts + 1 \
         WHERE id = (SELECT d.id FROM webhook_deliveries d JOIN webhook_endpoints e ON e.id = d.endpoint_id \
                     WHERE d.endpoint_id = $1 AND {DUE} AND e.active AND COALESCE(e.held_until, '-infinity') <= now() \
                     ORDER BY d.next_attempt_at, d.created_at LIMIT 1 FOR UPDATE OF d SKIP LOCKED) \
         RETURNING id, event_id, attempts"
    );
    let (started, mut sent) = (Instant::now(), 0);
    while sent < CLAIM_ROWS && started.elapsed() < CLAIM_TIME && !st.stopping() {
        let next = async {
            let row: Option<(Uuid, Uuid, i32)> =
                sqlx::query_as(sqlx::AssertSqlSafe(claim.as_str())).bind(endpoint).fetch_optional(&st.db).await?;
            let Some((id, event, attempts)) = row else { return Ok(false) };
            deliver_one(st, key, id, endpoint, event, attempts).await.map(|()| true)
        };
        match next.await {
            Ok(true) => sent += 1,
            Ok(false) => break,
            Err(e) => {
                tracing::warn!("webhook delivery to endpoint {endpoint} failed: {e:?}");
                break;
            }
        }
    }
    let free = sqlx::query("UPDATE webhook_endpoints SET busy_until = NULL WHERE id = $1 AND busy_until = $2")
        .bind(endpoint)
        .bind(lease)
        .execute(&st.db)
        .await;
    if let Err(e) = free {
        tracing::warn!("webhook endpoint {endpoint} not released, waits for its lease: {e}");
    }
    sent
}

/// What a receiver that is up refuses (a 4xx, but not "later": 408, 425, 429): only that delivery waits for its retry.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Refusal {
    /// This event; it may well take the next one.
    Event,
    /// Its address or key is no good (a deleted flow): the endpoint is still paused when nothing else gets through.
    Address,
}

fn refusal(status: Option<i32>) -> Option<Refusal> {
    match status? {
        408 | 425 | 429 => None,
        401 | 403 | 404 | 410 => Some(Refusal::Address),
        400..500 => Some(Refusal::Event),
        _ => None,
    }
}

async fn receiver_is_up(st: &AppState, endpoint: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE webhook_endpoints SET failures = 0, failing_since = NULL, held_until = NULL WHERE id = $1")
        .bind(endpoint)
        .execute(&st.db)
        .await?;
    Ok(())
}

async fn deliver_one(
    st: &AppState,
    key: &Secret32,
    id: Uuid,
    endpoint: Uuid,
    event: Uuid,
    attempts: i32,
) -> AppResult<()> {
    let e = sqlx::query(
        "SELECT id, company_id, url, url_enc, wrapped_secret, token_id FROM webhook_endpoints WHERE id = $1",
    )
    .bind(endpoint)
    .fetch_one(&st.db)
    .await?;
    let ev = sqlx::query("SELECT type, data::text AS data, created_at FROM webhook_events WHERE id = $1")
        .bind(event)
        .fetch_one(&st.db)
        .await?;
    let company: Uuid = e.get("company_id");
    let body = json!({
        "id": event, "type": ev.get::<String, _>("type"), "created_at": rfc3339(ev.get("created_at")),
        "company_id": company,
        "data": serde_json::from_str::<Value>(&ev.get::<String, _>("data")).unwrap_or_default(),
    })
    .to_string();
    let secret = crypto::decrypt(&secret_key(key, endpoint), &aad(endpoint), &e.get::<Vec<u8>, _>("wrapped_secret"));
    let started = Instant::now();
    let target = match secret.ok().zip(open_url(Some(key), &e)) {
        Some((secret, url)) => {
            check_url(st, &url).await.map(|url| (String::from_utf8_lossy(&secret).into_owned(), url))
        }
        None => Err("key_changed"), // saved under another WEBHOOK_KEY
    };
    let outcome: Result<u16, String> = match target {
        Err(code) => Err(code.to_string()),
        Ok((secret, url)) => {
            let sent = client(st.cfg.webhooks.allow_private)
                .post(url)
                .timeout(Duration::from_secs(10))
                .header("content-type", "application/json")
                .header("fiscenvo-signature", signature(&secret, OffsetDateTime::now_utc().unix_timestamp(), &body))
                .header("fiscenvo-event-id", event.to_string())
                .body(body)
                .send()
                .await;
            match sent {
                Ok(res) if res.status().is_success() => Ok(res.status().as_u16()),
                Ok(res) => Err(format!("HTTP {}", res.status().as_u16())),
                // The error text can hold the URL with its query string: keep only the kind.
                Err(e) if e.is_timeout() => Err("timeout".into()),
                Err(e) if e.is_connect() => Err("connect_failed".into()),
                Err(_) => Err("request_failed".into()),
            }
        }
    };
    let ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
    // Only the claim that sent it settles it: `attempts` changes whenever another instance takes the row over.
    match outcome {
        Ok(code) => {
            let done = sqlx::query(
                "UPDATE webhook_deliveries SET state = 'delivered', last_status = $2, last_error = NULL, duration_ms = $3, \
                        delivered_at = now(), lease_until = NULL WHERE id = $1 AND state = 'delivering' AND attempts = $4",
            )
            .bind(id)
            .bind(i32::from(code))
            .bind(ms)
            .bind(attempts)
            .execute(&st.db)
            .await?;
            if done.rows_affected() == 0 {
                return Ok(());
            }
            receiver_is_up(st, endpoint).await?;
        }
        Err(err) => {
            let status: Option<i32> = err.strip_prefix("HTTP ").and_then(|c| c.parse().ok());
            // REST hook convention (Zapier): 410 Gone means the receiver dropped the subscription.
            // Only the target that answered, for a claim still current: the URL may have changed meanwhile
            // (then this counts as an ordinary failure and the new URL gets the retry).
            if status == Some(410) && e.get::<Option<Uuid>, _>("token_id").is_some() {
                // Endpoint first, then the claim: the same order as any delete of the endpoint (which cascades
                // to its deliveries), so two of these or an API delete cannot deadlock. A worker that took the
                // delivery over meanwhile wins.
                let mut tx = crate::db::begin(&st.db).await?;
                // Encrypted anew at every change, so the same bytes are the same address.
                let same = "id = $1 AND url IS NOT DISTINCT FROM $2 AND url_enc IS NOT DISTINCT FROM $3";
                let target: Option<i32> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT 1 FROM webhook_endpoints WHERE {same} FOR UPDATE"
                )))
                .bind(endpoint)
                .bind(e.get::<Option<String>, _>("url"))
                .bind(e.get::<Option<Vec<u8>>, _>("url_enc"))
                .fetch_optional(&mut *tx)
                .await?;
                let current: Option<i32> =
                    match target {
                        Some(_) => sqlx::query_scalar(
                            "SELECT attempts FROM webhook_deliveries WHERE id = $1 AND state = 'delivering' FOR UPDATE",
                        )
                        .bind(id)
                        .fetch_optional(&mut *tx)
                        .await?,
                        None => None,
                    };
                let deleted = if current == Some(attempts) {
                    // Still the row locked above.
                    sqlx::query("DELETE FROM webhook_endpoints WHERE id = $1")
                        .bind(endpoint)
                        .execute(&mut *tx)
                        .await?
                        .rows_affected()
                } else {
                    0
                };
                tx.commit().await?;
                if deleted > 0 {
                    let details = json!({ "endpoint_id": endpoint, "reason": "gone" });
                    crate::audit(&st.db, Some(company), None, "webhook.deleted", details, "").await;
                    return Ok(());
                }
            }
            let gap = BACKOFF_SECS.get((attempts - 1).max(0) as usize).copied();
            let done = sqlx::query(
                "UPDATE webhook_deliveries SET state = $2, last_status = $3, last_error = $4, duration_ms = $5, \
                        next_attempt_at = now() + make_interval(secs => $6), lease_until = NULL \
                 WHERE id = $1 AND state = 'delivering' AND attempts = $7",
            )
            .bind(id)
            .bind(if gap.is_some() { "pending" } else { "failed" })
            .bind(status)
            .bind(&err)
            .bind(ms)
            .bind(gap.unwrap_or(0) as f64)
            .bind(attempts)
            .execute(&st.db)
            .await?;
            if done.rows_affected() == 0 {
                return Ok(());
            }
            let refused = refusal(status);
            if refused == Some(Refusal::Event) {
                return receiver_is_up(st, endpoint).await;
            }
            // The endpoint's other deliveries wait a little: every few minutes one of them finds out whether the receiver
            // is back, and then the rest follow at once. One that answers is up: nothing else waits for it.
            let paused: Option<bool> = sqlx::query_scalar(
                "UPDATE webhook_endpoints SET failures = failures + 1, failing_since = COALESCE(failing_since, now()), \
                        held_until = CASE WHEN $3 THEN NULL \
                                     ELSE now() + make_interval(mins => CASE WHEN failures = 0 THEN 1 ELSE 5 END) END, \
                        active = COALESCE(failing_since > now() - make_interval(hours => $2), true), \
                        paused_reason = CASE WHEN failing_since <= now() - make_interval(hours => $2) THEN 'failing' \
                                             ELSE paused_reason END \
                 WHERE id = $1 AND active RETURNING NOT active",
            )
            .bind(endpoint)
            .bind(PAUSE_HOURS)
            .bind(refused.is_some())
            .fetch_optional(&st.db)
            .await?;
            if paused == Some(true) {
                crate::audit(&st.db, Some(company), None, "webhook.paused", json!({ "endpoint_id": endpoint }), "")
                    .await;
            }
        }
    }
    Ok(())
}

/// Delivers due events every few seconds and prunes old ones hourly. Runs on every instance.
pub async fn worker(st: AppState) {
    let mut life = st.work();
    let mut cleaned: Option<Instant> = None;
    loop {
        if let Some(Err(e)) = crate::round(deliver_due(&st)).await {
            tracing::warn!("webhook delivery failed: {e:?}");
        }
        if cleaned.is_none_or(|at| at.elapsed() >= Duration::from_secs(3600)) {
            cleaned = Some(Instant::now());
            if let Err(e) = seal_urls(&st).await {
                tracing::warn!("webhook addresses not encrypted: {e:?}");
            }
            let _ = sqlx::query("DELETE FROM webhook_events WHERE created_at < now() - interval '30 days'")
                .execute(&st.db)
                .await;
        }
        if crate::rest(&mut life, POLL).await {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Endpoints (owner and admin, browser sessions only)
// ---------------------------------------------------------------------------

/// A public https URL on the residency allow-list, or `ALLOW_PRIVATE_WEBHOOKS`.
async fn check_url(st: &AppState, raw: &str) -> Result<reqwest::Url, &'static str> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| "invalid_url")?;
    let private_ok = st.cfg.webhooks.allow_private;
    if url.scheme() != "https" && !(private_ok && url.scheme() == "http") {
        return Err("https_required");
    }
    let host = url.host_str().ok_or("invalid_url")?.to_string();
    if !st.cfg.outbound_allowed(&host) {
        return Err("residency_blocked");
    }
    if !private_ok {
        // Resolved now for a clear error; the client's resolver checks again when it dials.
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs: Vec<std::net::SocketAddr> = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((host.trim_start_matches('[').trim_end_matches(']'), port)),
        )
        .await
        .map_err(|_| "unresolved")?
        .map_err(|_| "unresolved")?
        .collect();
        if addrs.is_empty() || addrs.iter().any(|a| !crate::asp::is_public(a.ip())) {
            return Err("private_address");
        }
    }
    Ok(url)
}

fn admin_session(ctx: &CompanyCtx) -> AppResult<()> {
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    ctx.require(Role::Admin)
}

fn endpoint_json(st: &AppState, r: &sqlx::postgres::PgRow) -> Value {
    json!({
        "id": r.get::<Uuid, _>("id"), "url": open_url(st.cfg.webhooks.key.as_ref(), r).unwrap_or_default(), "description": r.get::<String, _>("description"),
        "events": r.get::<Vec<String>, _>("events"), "active": r.get::<bool, _>("active"),
        "paused_reason": r.get::<Option<String>, _>("paused_reason"), "failures": r.get::<i32, _>("failures"),
        "created_at": rfc3339(r.get("created_at")),
    })
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    admin_session(&ctx)?;
    let rows = sqlx::query(
        "SELECT id, url, url_enc, description, events, active, paused_reason, failures, created_at FROM webhook_endpoints \
         WHERE company_id = $1 ORDER BY created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!({
        "enabled": st.cfg.webhooks.key.is_some(),
        "events": EVENTS,
        "endpoints": rows.iter().map(|r| endpoint_json(&st, r)).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EndpointIn {
    url: Option<String>,
    description: Option<String>,
    events: Option<Vec<String>>,
    active: Option<bool>,
}

async fn validate(st: &AppState, req: &EndpointIn, creating: bool) -> AppResult<()> {
    let mut e = Errors::default();
    match &req.url {
        Some(url) => {
            if let Err(code) = check_url(st, url).await {
                e.add("url", code);
            }
        }
        None if creating => e.add("url", "required"),
        None => {}
    }
    match &req.events {
        Some(ev) if ev.is_empty() => e.add("events", "required"),
        Some(ev) if ev.iter().any(|x| !EVENTS.contains(&x.as_str())) => e.add("events", "invalid"),
        None if creating => e.add("events", "required"),
        _ => {}
    }
    e.opt_text("description", &req.description, 200);
    e.finish()
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<EndpointIn>) -> AppResult<Response> {
    admin_session(&ctx)?;
    let key = enabled_key(&st)?;
    validate(&st, &req, true).await?;
    let (row, secret) = insert_endpoint(&st, &ctx, &key, req, None).await?;
    // The secret is shown once.
    Ok((StatusCode::CREATED, Json(json!({ "endpoint": endpoint_json(&st, &row), "secret": secret }))).into_response())
}

fn enabled_key(st: &AppState) -> AppResult<Secret32> {
    st.cfg
        .webhooks
        .key
        .clone()
        .ok_or_else(|| AppError::conflict("webhooks_disabled", "The server has no WEBHOOK_KEY: webhooks are off"))
}

/// Stores a validated endpoint (owned by `token` for a REST hook) with a new signing secret.
async fn insert_endpoint(
    st: &AppState,
    ctx: &CompanyCtx,
    key: &Secret32,
    req: EndpointIn,
    token: Option<Uuid>,
) -> AppResult<(sqlx::postgres::PgRow, String)> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_endpoints WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if count >= MAX_ENDPOINTS {
        return Err(AppError::field("url", "too_many"));
    }
    let id = Uuid::now_v7();
    let secret = format!("whsec_{}", crypto::b64u(&crypto::random_bytes::<32>()));
    let mut events = req.events.unwrap_or_default();
    events.sort();
    events.dedup();
    let row = sqlx::query(
        "INSERT INTO webhook_endpoints (id, company_id, url_enc, description, events, wrapped_secret, created_by, token_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         RETURNING id, url, url_enc, description, events, active, paused_reason, failures, created_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_url(key, id, &req.url.unwrap_or_default()))
    .bind(req.description.unwrap_or_default().trim())
    .bind(&events)
    .bind(crypto::encrypt(&secret_key(key, id), &aad(id), secret.as_bytes()))
    .bind(ctx.auth.user_id)
    .bind(token)
    .fetch_one(&st.db)
    .await?;
    ctx.audit(&st.db, "webhook.created", json!({ "endpoint_id": id, "events": events })).await;
    Ok((row, secret))
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EndpointIn>,
) -> AppResult<Json<Value>> {
    admin_session(&ctx)?;
    validate(&st, &req, false).await?;
    let mut events = req.events.clone();
    if let Some(ev) = events.as_mut() {
        ev.sort();
        ev.dedup();
    }
    let url = match &req.url {
        Some(url) => Some(seal_url(&enabled_key(&st)?, id, url)),
        None => None,
    };
    // Resuming clears the failures and the pause reason; it and a new address let what waited go out at once.
    let row = sqlx::query(
        "UPDATE webhook_endpoints SET url_enc = COALESCE($3, url_enc), url = CASE WHEN $3 IS NULL THEN url END, description = COALESCE($4, description), \
                events = COALESCE($5, events), active = COALESCE($6, active), \
                failures = CASE WHEN $6 THEN 0 ELSE failures END, \
                failing_since = CASE WHEN $6 OR $3 IS NOT NULL THEN NULL ELSE failing_since END, \
                held_until = CASE WHEN $6 OR $3 IS NOT NULL THEN NULL ELSE held_until END, \
                paused_reason = CASE WHEN $6 IS NULL THEN paused_reason WHEN $6 THEN NULL ELSE 'paused' END \
         WHERE id = $1 AND company_id = $2 \
         RETURNING id, url, url_enc, description, events, active, paused_reason, failures, created_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(url)
    .bind(req.description.as_deref().map(str::trim))
    .bind(events)
    .bind(req.active)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    if req.active == Some(true) {
        sqlx::query(
            "UPDATE webhook_deliveries SET next_attempt_at = now() WHERE endpoint_id = $1 AND state = 'pending'",
        )
        .bind(id)
        .execute(&st.db)
        .await?;
    }
    let action = match req.active {
        Some(false) => "webhook.paused",
        Some(true) => "webhook.resumed",
        None => "webhook.updated",
    };
    ctx.audit(&st.db, action, json!({ "endpoint_id": id })).await;
    Ok(Json(endpoint_json(&st, &row)))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    admin_session(&ctx)?;
    let done = sqlx::query("DELETE FROM webhook_endpoints WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "webhook.deleted", json!({ "endpoint_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn owned(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let found: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM webhook_endpoints WHERE id = $1 AND company_id = $2)")
            .bind(id)
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    if found { Ok(()) } else { Err(AppError::not_found()) }
}

/// The latest 50 deliveries: status and timing only (no response bodies are kept).
async fn deliveries(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    admin_session(&ctx)?;
    owned(&st, &ctx, id).await?;
    let rows = sqlx::query(
        "SELECT d.id, d.event_id, ev.type, d.state, d.attempts, d.last_status, d.last_error, d.duration_ms, \
                d.created_at, d.delivered_at, d.next_attempt_at \
         FROM webhook_deliveries d JOIN webhook_events ev ON ev.id = d.event_id \
         WHERE d.endpoint_id = $1 ORDER BY d.created_at DESC LIMIT 50",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<Uuid, _>("id"), "event_id": r.get::<Uuid, _>("event_id"), "type": r.get::<String, _>("type"),
                "state": r.get::<String, _>("state"), "attempts": r.get::<i32, _>("attempts"),
                "last_status": r.get::<Option<i32>, _>("last_status"), "last_error": r.get::<Option<String>, _>("last_error"),
                "duration_ms": r.get::<Option<i32>, _>("duration_ms"), "created_at": rfc3339(r.get("created_at")),
                "delivered_at": r.get::<Option<OffsetDateTime>, _>("delivered_at").map(rfc3339),
                "next_attempt_at": rfc3339(r.get("next_attempt_at")),
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

/// Sends a `webhook.test` event to this endpoint now and reports the outcome.
async fn test(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    admin_session(&ctx)?;
    owned(&st, &ctx, id).await?;
    let key = enabled_key(&st)?;
    st.guard.hit(&format!("webhook-test:{id}"), 10, 600).await?;
    let (event, delivery) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = crate::db::begin(&st.db).await?;
    sqlx::query("INSERT INTO webhook_events (id, company_id, type, data) VALUES ($1, $2, $3, $4::jsonb)")
        .bind(event)
        .bind(ctx.id)
        .bind(TEST_EVENT)
        .bind(json!({ "object": "webhook_endpoint", "id": id }).to_string())
        .execute(&mut *tx)
        .await?;
    // Claimed straight away (attempt 1) so the worker leaves it to this request.
    sqlx::query(
        "INSERT INTO webhook_deliveries (id, endpoint_id, event_id, state, attempts, lease_until) \
         VALUES ($1, $2, $3, 'delivering', 1, now() + interval '2 minutes')",
    )
    .bind(delivery)
    .bind(id)
    .bind(event)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    deliver_one(&st, &key, delivery, id, event, 1).await?;
    // Gone when a REST hook answered 410 and was removed.
    let r = sqlx::query("SELECT state, last_status, last_error, duration_ms FROM webhook_deliveries WHERE id = $1")
        .bind(delivery)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(Json(json!({
        "ok": r.get::<String, _>("state") == "delivered", "status": r.get::<Option<i32>, _>("last_status"),
        "error": r.get::<Option<String>, _>("last_error"), "duration_ms": r.get::<Option<i32>, _>("duration_ms"),
    })))
}

/// Queues a delivery again (a failed one, or one the receiver lost).
async fn redeliver(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, did)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    admin_session(&ctx)?;
    owned(&st, &ctx, id).await?;
    let done = sqlx::query(
        "UPDATE webhook_deliveries SET state = 'pending', next_attempt_at = now(), attempts = 0, lease_until = NULL \
         WHERE id = $1 AND endpoint_id = $2 AND state <> 'delivering'",
    )
    .bind(did)
    .bind(id)
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    // Asked for by a person: not held back by the endpoint's last failure.
    sqlx::query("UPDATE webhook_endpoints SET held_until = NULL WHERE id = $1").bind(id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// REST hooks for Zapier and Make (a full-scope token or an owner/admin session)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct HookIn {
    target_url: Option<String>,
    event: Option<String>,
}

/// Subscribes `target_url` to one event: an endpoint owned by the calling token, so it dies with it.
async fn subscribe(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<HookIn>) -> AppResult<Response> {
    crate::integrations::require_full_scope(&ctx.auth)?;
    ctx.require(Role::Admin)?;
    let key = enabled_key(&st)?;
    let token = ctx.auth.token.as_ref();
    let req = EndpointIn {
        url: req.target_url,
        description: Some(token.map_or("REST hook".into(), |t| format!("REST hook (token: {})", t.name))),
        events: req.event.map(|e| vec![e]),
        active: None,
    };
    // Same rules as Settings endpoints, reported under this body's field names.
    let renamed = |e: AppError| match e {
        AppError::Validation(f) => {
            let name = |k: String| match k.as_str() {
                "url" => "target_url".into(),
                "events" => "event".into(),
                _ => k,
            };
            AppError::Validation(f.into_iter().map(|(k, c)| (name(k), c)).collect())
        }
        e => e,
    };
    validate(&st, &req, true).await.map_err(renamed)?;
    let (row, secret) = insert_endpoint(&st, &ctx, &key, req, token.map(|t| t.id)).await.map_err(renamed)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": row.get::<Uuid, _>("id"), "target_url": open_url(Some(&key), &row),
                     "event": row.get::<Vec<String>, _>("events")[0], "secret": secret })),
    )
        .into_response())
}

/// A token removes only its own subscriptions; an owner or admin session any endpoint of the company.
async fn unsubscribe(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    crate::integrations::require_full_scope(&ctx.auth)?;
    ctx.require(Role::Admin)?;
    let done = sqlx::query(
        "DELETE FROM webhook_endpoints WHERE id = $1 AND company_id = $2 AND ($3::uuid IS NULL OR token_id = $3)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.token.as_ref().map(|t| t.id))
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "webhook.deleted", json!({ "endpoint_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::{Refusal, refusal};

    #[test]
    fn only_a_receiver_that_is_away_holds_the_others_back() {
        for away in [None, Some(301), Some(408), Some(425), Some(429), Some(500), Some(503)] {
            assert_eq!(refusal(away), None, "{away:?}");
        }
        for event in [400, 409, 413, 422, 499] {
            assert_eq!(refusal(Some(event)), Some(Refusal::Event), "{event}");
        }
        for address in [401, 403, 404, 410] {
            assert_eq!(refusal(Some(address)), Some(Refusal::Address), "{address}");
        }
    }

    /// Whoever sets up a receiver reads what it can subscribe to in the guide.
    #[test]
    fn every_event_is_in_the_guide() {
        let guide = include_str!("../../docs/WEBHOOKS.md");
        let missing: Vec<_> = super::EVENTS.iter().filter(|e| !guide.contains(&format!("`{e}`"))).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn signature_matches_the_documented_recipe() {
        // HMAC-SHA256("whsec_test", "1700000000.{}") computed independently (Python hmac).
        let s = super::signature("whsec_test", 1_700_000_000, "{}");
        assert_eq!(s, "t=1700000000,v1=35495024f4ef3f94e5a93e22221544c4b75e9a42300cd965ab81cb85cd994e91");
    }
}
