//! Fiscenvo server library: HTTP API, encryption, PINT AE e-invoices.

pub mod access;
pub mod agent;
pub mod ai;
pub mod alerts;
pub mod aml;
pub mod approvals;
pub mod asp;
pub mod assembly;
pub mod attendance;
pub mod auth;
pub mod backup;
pub mod bank;
pub mod bankfeeds;
pub mod bills_mailbox;
pub mod budgets;
pub mod calc;
pub mod calls;
pub mod cash_purchases;
pub mod chain;
pub mod cheques;
pub mod claims;
pub mod closing;
pub mod codelists;
pub mod company;
pub mod config;
pub mod consolidation;
pub mod contracts;
pub mod corporate_tax;
pub mod crm;
pub mod crm_import;
pub mod crypto;
pub mod ct_schedule;
pub mod custom_fields;
pub mod customers;
pub mod db;
pub mod dbsc;
pub mod dimensions;
pub mod direct_debits;
pub mod disclosures;
pub mod documents;
pub mod einvoices;
pub mod emaratax;
pub mod error;
pub mod excise;
pub mod expenses;
pub mod facilities;
pub mod faf;
pub mod files;
pub mod filings;
pub mod forecast;
#[cfg(test)]
mod fuzz;
pub mod fx;
pub mod idempotency;
pub mod inbound;
pub mod integrations;
pub mod inventory;
pub mod invoices;
pub mod io;
pub mod items;
pub mod ledger;
pub mod local;
pub mod lots;
pub mod mail;
pub mod mandate;
pub mod marketplaces;
pub mod messengers;
pub mod migrate;
pub mod opening;
pub mod orders;
pub mod outreach;
pub mod packs;
pub mod participations;
pub mod passkeys;
pub mod payments;
pub mod payroll;
pub mod pdf;
pub mod people;
pub mod pint_ae;
pub mod plugins;
pub mod portal;
pub mod pos;
pub mod practice;
pub mod pricing;
pub mod projects;
pub mod purchasing;
pub mod qfzp;
pub mod recovery;
pub mod recruit;
pub mod registers;
pub mod registry;
pub mod reports;
pub mod retention;
pub mod return_file;
pub mod review;
pub mod revisions;
pub mod rules;
pub mod sales;
pub mod sanctions;
pub mod setup;
pub mod smtp;
pub mod statements;
pub mod subscriptions;
pub mod supplier_payments;
pub mod supplier_portal;
pub mod suppliers;
pub mod tax_account;
pub mod tax_group;
pub mod team;
pub mod transfer_pricing;
pub mod trash;
pub mod uaepass;
pub mod validate;
mod vat_group;
pub mod vat_records;
pub mod verification;
pub mod version;
pub mod virtual_accounts;
pub mod voice;
pub mod vouchers;
pub mod web;
pub mod webhooks;
pub mod words;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router, middleware};
use serde_json::json;
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::sync::watch;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::config::Config;
use crate::error::{AppError, AppResult};

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub cfg: Arc<Config>,
    /// Client for fixed, trusted hosts. Call it through `outbound`, which enforces https and residency.
    http: reqwest::Client,
    /// Client for admin-configured ASP endpoints (public addresses only).
    pub asp_http: reqwest::Client,
    pub guard: Arc<auth::Guard>,
    /// UAE calendar day for VAT adjustments and filing deadlines.
    pub filing_day: fn() -> time::Date,
    pub mailer: Option<Arc<mail::Mailer>>,
    /// Who may hold a connection while asking for another.
    pub turns: db::Turns,
    /// How long the work of a request to this path may take ([`time_limit`]).
    pub time_limit: fn(&str) -> Duration,
    /// Turns true when the server is told to stop. Whoever holds a receiver is waited for a little: see [`Self::stop`].
    life: Arc<watch::Sender<bool>>,
    /// When the database last answered `/api/health`, and whether it did: one question at a time, one a second.
    checked: Arc<tokio::sync::Mutex<Option<(Instant, bool)>>>,
}

impl AppState {
    pub fn new(db: PgPool, cfg: Config) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("Fiscenvo/", env!("CARGO_PKG_VERSION")))
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            // A redirect would skip the https and residency checks `outbound` made on the first URL.
            .redirect(reqwest::redirect::Policy::none())
            // A call that needs longer (AI) or should give up sooner sets its own limit.
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("HTTP client");
        Self {
            guard: Arc::new(auth::Guard::new(db.clone())),
            turns: db::Turns::new(&db),
            time_limit,
            life: Arc::new(watch::Sender::new(false)),
            checked: Arc::default(),
            db,
            filing_day: filings::today,
            mailer: mail::Mailer::from_config(cfg.smtp_url.as_deref(), &cfg.mail_from, cfg.cookie_secure).map(Arc::new),
            asp_http: asp::client(cfg.allow_insecure_asp),
            cfg: Arc::new(cfg),
            http,
        }
    }

    /// A transaction that asks the pool for more while it is open; `whose`: the company (or the user) whose work it is. A
    /// company's own writes use `CompanyCtx::begin`; one that only talks to its own connection needs no turn (`db::begin`).
    pub async fn begin(&self, whose: Option<Uuid>) -> AppResult<db::Tx> {
        self.turns.begin(&self.db, whose).await
    }

    /// Work that a stop waits for, while the receiver lives.
    pub(crate) fn work(&self) -> watch::Receiver<bool> {
        self.life.subscribe()
    }

    /// The server is stopping: take up no new piece of work.
    pub(crate) fn stopping(&self) -> bool {
        *self.life.borrow()
    }

    /// Tells background work to stop.
    pub fn stop(&self) {
        self.life.send_replace(true);
    }

    /// Ends once all work ([`Self::work`]) has.
    pub async fn idle(&self) {
        self.life.closed().await;
    }

    /// Every call to an outside service (AI, speech, Stripe, GLEIF) starts here: https only (plain
    /// http just for this machine) and, in data residency mode, only to approved in-country hosts.
    pub fn outbound(&self, method: reqwest::Method, url: &str) -> Result<reqwest::RequestBuilder, AppError> {
        // Not the URL itself: its path or query can hold an API key or a bot token.
        let parsed = reqwest::Url::parse(url).map_err(|_| AppError::internal("bad outbound URL"))?;
        let host = parsed.host_str().unwrap_or_default();
        if parsed.scheme() != "https" && !(parsed.scheme() == "http" && config::is_local(host)) {
            return Err(AppError::internal(format!("refusing plaintext outbound call to {host}")));
        }
        self.cfg.residency_check(host)?;
        Ok(self.http.request(method, parsed))
    }
}

/// Whether an answer is a web page: a gateway, a firewall or a sign-in page answered in the provider's place, so
/// neither its status nor its text says anything of what was asked.
pub fn web_page(res: &reqwest::Response) -> bool {
    let kind = res.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
    kind.is_some_and(|k| k.trim_start().to_ascii_lowercase().starts_with("text/html"))
}

/// A JSON response body of at most `max` bytes (`Null` when longer, cut off or not JSON: no answer, whatever the
/// status, never an empty one): an endpoint an admin configured cannot fill the server's memory.
pub async fn json_capped(res: reqwest::Response, max: usize) -> serde_json::Value {
    body_capped(res, max).await.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// A response body of at most `max` bytes: `None` when longer or cut off.
pub async fn body_capped(mut res: reqwest::Response, max: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > max {
            return None;
        }
    }
    Some(body)
}

/// The plain-text log with every record on one line: a CR or LF in a logged value (a name, a remote server's
/// error text) is written as `\r`/`\n`, so it cannot forge another record. tracing-subscriber already escapes
/// ANSI sequences, and the JSON format escapes both.
pub struct OneLine<W>(pub W);

impl<W: std::io::Write> std::io::Write for OneLine<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // The formatter writes one whole record per call, ending in its own newline.
        let body = buf.strip_suffix(b"\n").unwrap_or(buf);
        let mut out = Vec::with_capacity(buf.len() + 16);
        for &b in body {
            match b {
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                _ => out.push(b),
            }
        }
        out.extend_from_slice(&buf[body.len()..]);
        self.0.write_all(&out)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

pub fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
}

/// Appends to the audit log and to the `security` log target (for a SIEM). Actions listed in
/// `alerts::ALERTS` are flagged for a security email. Failures are logged, never surfaced: auditing
/// must not block work. Posting actions use [`audit_tx`] instead.
pub async fn audit(
    db: &PgPool,
    company: Option<Uuid>,
    user: Option<Uuid>,
    action: &str,
    details: serde_json::Value,
    ip: &str,
) {
    let failed = alerts::outcome(action) == "failure" || details["ok"] == false || details["outcome"] == "failed";
    if let Err(e) = write_audit(db, company, user, action, details, ip).await {
        tracing::warn!("audit log write failed for {action}: {e}");
    }
    // The entry says what was done, also by a single statement without a transaction of its own.
    if !failed {
        idempotency::wrote();
    }
}

/// [`audit`] in the transaction of the action it records, for the actions that post (issue, approve, post, reverse,
/// file): the entry commits with the action, and an entry that cannot be written fails it, so no posting exists
/// without its trail (FTA Requirements Document 3.2.3).
pub async fn audit_tx(
    db: &mut sqlx::PgConnection,
    company: Option<Uuid>,
    user: Option<Uuid>,
    action: &str,
    details: serde_json::Value,
    ip: &str,
) -> AppResult<()> {
    Ok(write_audit(db, company, user, action, details, ip).await?)
}

async fn write_audit<'e>(
    db: impl sqlx::PgExecutor<'e>,
    company: Option<Uuid>,
    user: Option<Uuid>,
    action: &str,
    details: serde_json::Value,
    ip: &str,
) -> Result<(), sqlx::Error> {
    // Identifiers only: details can hold names or document numbers.
    tracing::info!(
        target: "security",
        action,
        user = user.map(|u| u.to_string()),
        company = company.map(|c| c.to_string()),
        ip,
        outcome = alerts::outcome(action),
    );
    sqlx::query(
        "INSERT INTO audit_log (company_id, user_id, action, details, ip, alert_pending) \
         VALUES ($1, $2, $3, $4::jsonb, $5, $6)",
    )
    .bind(company)
    .bind(user)
    .bind(action)
    .bind(details.to_string())
    .bind(ip)
    .bind(alerts::find(action).is_some())
    .execute(db)
    .await?;
    Ok(())
}

/// A lease on `key` for up to 10 minutes: `None` when another instance (or request) holds it. Keep the
/// returned guard alive for the critical section. Unlike an advisory lock it holds no pool connection
/// while the work runs (many companies automating at once could otherwise exhaust the pool). Released
/// when dropped; expires on its own if the instance dies. Longer work must renew or stop in time.
pub async fn try_lock(db: &PgPool, key: &str) -> Result<Option<Lease>, AppError> {
    let owner = Uuid::new_v4();
    let got: Option<String> = sqlx::query_scalar(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '10 minutes', $2) \
         ON CONFLICT (key) DO UPDATE SET until = EXCLUDED.until, owner = EXCLUDED.owner \
         WHERE job_leases.until < now() RETURNING key",
    )
    .bind(key)
    .bind(owner)
    .fetch_optional(db)
    .await?;
    Ok(got.map(|key| Lease { db: db.clone(), key, owner }))
}

/// `work` holding the lease on `key`, released once it ends whatever it returns: `None` when another holds the lease.
/// A lease only dropped is released in the background, so a request right after could still find it held.
/// `work` waits on the heap: an async fn keeps its argument and a moved copy while awaiting it, so taken inline every
/// wrapped future doubled (nested leases four times), and with it each unoptimised caller's stack frame.
pub fn with_lease<T>(
    db: &PgPool,
    key: &str,
    work: impl std::future::Future<Output = T>,
) -> impl std::future::Future<Output = AppResult<Option<T>>> {
    let work = Box::pin(work);
    async move {
        let Some(lease) = try_lock(db, key).await? else { return Ok(None) };
        let out = work.await;
        lease.release().await;
        Ok(Some(out))
    }
}

pub struct Lease {
    db: PgPool,
    key: String,
    /// This acquisition: once the lease expired and another took it over, releasing leaves theirs alone.
    owner: Uuid,
}

impl Lease {
    /// Renew only this acquisition, in the same transaction as the job that owns it.
    pub(crate) async fn renew_in(&self, tx: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
        let changed =
            sqlx::query("UPDATE job_leases SET until = now() + interval '10 minutes' WHERE key = $1 AND owner = $2")
                .bind(&self.key)
                .bind(self.owner)
                .execute(tx)
                .await?;
        Ok(changed.rows_affected() == 1)
    }

    /// Releases the lease now; dropping it releases it in the background.
    pub async fn release(mut self) {
        let key = std::mem::take(&mut self.key);
        let _ = release_lease(&self.db, &key, self.owner).await;
    }
}

async fn release_lease(db: &PgPool, key: &str, owner: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM job_leases WHERE key = $1 AND owner = $2").bind(key).bind(owner).execute(db).await?;
    Ok(())
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.key.is_empty() {
            return; // already released
        }
        let (db, key, owner) = (self.db.clone(), std::mem::take(&mut self.key), self.owner);
        // The last resort (every path releases its leases itself); outside a runtime it expires on its own.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = release_lease(&db, &key, owner).await;
            });
        }
    }
}

/// The pause of a background worker between two rounds: true when the server is stopping.
pub(crate) async fn rest(life: &mut watch::Receiver<bool>, time: Duration) -> bool {
    tokio::select! {
        _ = life.wait_for(|stop| *stop) => true,
        () = tokio::time::sleep(time) => false,
    }
}

/// A round of a background worker, ended after an hour: one waiting for a database whose address went silent would
/// otherwise wait for ever, with its connection.
pub(crate) async fn round<T>(work: impl Future<Output = T>) -> Option<T> {
    let done = tokio::time::timeout(Duration::from_secs(3600), work).await.ok();
    if done.is_none() {
        tracing::warn!("a background round took over an hour and was ended");
    }
    done
}

/// Requests that may work long: they go through a company's whole books, many files or messages, or ask an AI several
/// times.
const LONG: [&str; 21] = [
    "/automation/run",
    "/chats",
    "/mcp",
    "/import",
    "/migrate",
    "/ai",
    "/extract",
    "/parse",
    "/justification",
    "/backup",
    "/archive",
    "/filings/",
    "/faf",
    "/sync",
    "/fetch",
    "/outreach",
    "/practice",
    "/email",
    "/einvoices/submit",
    "/rotate-key",
    "/members/",
];

/// After this the work of a request is stopped and its connection freed.
pub fn time_limit(path: &str) -> Duration {
    Duration::from_secs(60 * if LONG.iter().any(|l| path.contains(l)) { 30 } else { 5 })
}

/// `run` within `limit`. A write that was stopped may have been saved: the app says so.
pub(crate) async fn within(limit: Duration, read: bool, run: impl Future<Output = Response>) -> Response {
    tokio::time::timeout(limit, run).await.unwrap_or_else(|_| {
        tracing::error!("a request was stopped after {} s", limit.as_secs());
        let e = if read {
            db::busy()
        } else {
            AppError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "request_interrupted",
                "This took too long and was stopped: look whether it was saved before you do it again",
            )
        };
        e.into_response()
    })
}

async fn limited(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let limit = (st.time_limit)(req.uri().path());
    let read = matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD);
    within(limit, read, next.run(req)).await
}

/// Whether the database answers, asked at most once a second however many ask here.
async fn database_answers(st: &AppState) -> bool {
    let mut checked = st.checked.lock().await;
    if let Some((_, ok)) = checked.filter(|(at, _)| at.elapsed() < Duration::from_secs(1)) {
        return ok;
    }
    let asked = tokio::time::timeout(Duration::from_secs(2), sqlx::query("SELECT 1").execute(&st.db)).await;
    let ok = matches!(asked, Ok(Ok(_)));
    *checked = Some((Instant::now(), ok));
    ok
}

/// `503` while the database does not answer, so a load balancer sends nobody here.
async fn health(State(st): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let ok = database_answers(&st).await;
    let c = &st.cfg;
    // Which outside services may receive company data, so the UI can switch the others off.
    let residency = json!({
        "mode": if c.residency_ae { "ae" } else { "off" },
        "services": {
            "anthropic": c.url_allowed(&c.ai_anthropic_url),
            "openai": c.url_allowed(&c.ai_openai_url),
            "xai": c.url_allowed(&c.ai_xai_url),
            "qwen": c.url_allowed(&c.ai_qwen_url),
            "deepseek": c.url_allowed(&c.ai_deepseek_url),
            "google": c.url_allowed(&c.ai_google_url),
            "stripe": c.url_allowed(&c.stripe_api_url),
            "gleif": c.url_allowed(config::GLEIF_API),
        },
    });
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    let body = json!({ "ok": ok, "version": version::VERSION, "build": version::info().await, "email": st.mailer.is_some(), "residency": residency });
    (status, Json(body))
}

pub fn app(state: AppState) -> Router {
    let (auth_public, auth_private) = auth::routes();
    let private = Router::new()
        .merge(auth_private)
        .merge(idempotency::routes())
        .merge(company::routes())
        .merge(setup::routes())
        .merge(team::routes())
        .merge(chain::routes())
        .merge(access::routes())
        .merge(customers::routes())
        .merge(invoices::routes())
        .merge(vat_records::routes())
        .merge(expenses::routes())
        .merge(cash_purchases::routes())
        .merge(filings::routes())
        .merge(tax_account::routes())
        .merge(disclosures::routes())
        .merge(closing::routes())
        .merge(return_file::routes())
        .merge(recovery::routes())
        .merge(documents::routes())
        .merge(trash::routes())
        .merge(io::routes())
        .merge(backup::routes())
        .merge(payments::routes())
        .merge(agent::routes())
        .merge(registry::private_routes())
        .merge(alerts::routes())
        .merge(local::routes())
        .route_layer(middleware::from_fn_with_state(state.clone(), auth::require_session));
    let headers = Arc::new(web::Headers::new(&state.cfg.web_dir, state.cfg.cookie_secure));
    Router::new()
        .merge(auth_public)
        .merge(team::public_routes())
        .merge(registry::public_routes())
        .merge(local::public_routes())
        .merge(return_file::public_routes())
        .merge(dbsc::routes())
        .route("/api/health", get(health))
        .merge(private)
        .route("/api/{*rest}", any(|| async { AppError::not_found() }))
        .fallback_service(web::static_files(&state.cfg.web_dir))
        .layer(middleware::from_fn_with_state(state.clone(), limited))
        .layer(CatchPanicLayer::custom(panic_response))
        .layer(DefaultBodyLimit::max(auth::BODY_LIMIT))
        .layer(middleware::from_fn_with_state(headers, web::security_headers))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// A handler that panics answers the generic 500 instead of dropping the connection; what it said goes to the log only.
fn panic_response(err: Box<dyn std::any::Any + Send + 'static>) -> Response {
    let said = err.downcast_ref::<String>().map(String::as_str).or_else(|| err.downcast_ref::<&str>().copied());
    AppError::internal(format!("handler panicked: {}", said.unwrap_or("?"))).into_response()
}

/// Hourly: deletes expired sessions, stale invitations and reset tokens, and sends deadline reminders.
/// With several instances one of them runs each round (a lease); the others skip it.
pub async fn housekeeping(st: AppState) {
    let mut life = st.work();
    loop {
        // Each instance its own disk, so not under the lease.
        let _ = tokio::task::spawn_blocking(|| backup::sweep_scratch(&std::env::temp_dir())).await;
        match round(with_lease(&st.db, "housekeeping", housekeeping_round(&st))).await {
            None | Some(Ok(Some(()))) => {}
            Some(Ok(None)) => tracing::debug!("housekeeping runs on another instance"),
            Some(Err(e)) => tracing::warn!("housekeeping lock failed: {e:?}"),
        }
        if rest(&mut life, Duration::from_secs(3600)).await {
            return;
        }
    }
}

async fn housekeeping_round(st: &AppState) {
    let _ = sqlx::query("DELETE FROM sessions WHERE expires_at < now()").execute(&st.db).await;
    // Memberships past their end date (B161); a member's own request ends theirs at once.
    match team::expire(&st.db, None).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("ended {n} membership(s) past their end date"),
        Err(e) => tracing::warn!("membership expiry failed: {e:?}"),
    }
    let _ = sqlx::query("DELETE FROM invitations WHERE expires_at < now() - interval '30 days'").execute(&st.db).await;
    let _ = sqlx::query("DELETE FROM password_resets WHERE expires_at < now()").execute(&st.db).await;
    idempotency::purge(&st.db).await;
    let _ = sqlx::query("DELETE FROM data_migrations WHERE expires_at < now()").execute(&st.db).await;
    let _ = sqlx::query("DELETE FROM crm_imports WHERE expires_at < now()").execute(&st.db).await;
    // Backup parts not downloaded and restore uploads left behind (docs/BACKUP.md).
    let _ = sqlx::query("DELETE FROM backup_jobs WHERE expires_at < now()").execute(&st.db).await;
    let _ = sqlx::query("DELETE FROM email_codes WHERE expires_at < now()").execute(&st.db).await;
    // Messenger link codes that expired unused (the link token and grant go with them; the messenger
    // worker also does this every few seconds) and old webhook deliveries.
    let _ = sqlx::query(
        "DELETE FROM api_tokens WHERE id IN (SELECT id FROM messenger_links \
         WHERE chat_hash IS NULL AND code_expires_at < now())",
    )
    .execute(&st.db)
    .await;
    let _ =
        sqlx::query("DELETE FROM messenger_updates WHERE seen_at < now() - interval '2 days'").execute(&st.db).await;
    // Flick's event ids taken (it retries an event three times, then stops).
    let _ = sqlx::query("DELETE FROM einvoice_webhook_events WHERE received_at < now() - interval '30 days'")
        .execute(&st.db)
        .await;
    // Call tokens of calls whose stream never arrived (the call ends without them otherwise).
    let _ = sqlx::query("DELETE FROM api_tokens WHERE kind = 'call' AND expires_at < now()").execute(&st.db).await;
    if let Err(e) = calls::expire_stale(st).await {
        tracing::warn!("stale call cleanup failed: {e:?}");
    }
    let _ = sqlx::query("DELETE FROM email_verifications WHERE expires_at < now()").execute(&st.db).await;
    let _ = sqlx::query("DELETE FROM webauthn_challenges WHERE expires_at < now()").execute(&st.db).await;
    let _ = sqlx::query("DELETE FROM oauth_codes WHERE expires_at < now() - interval '1 day'").execute(&st.db).await;
    let _ = sqlx::query("DELETE FROM oauth_refresh_tokens WHERE expires_at < now()").execute(&st.db).await;
    match agent::purge(&st.db).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("deleted {n} chat(s) older than 90 days"),
        Err(e) => tracing::warn!("chat purge failed: {e:?}"),
    }
    // Rejected applicants past the company's retention period (docs/PEOPLE.md, UAE PDPL Art. 5(7)).
    match recruit::purge(&st.db).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("deleted {n} rejected applicant(s) past their retention period"),
        Err(e) => tracing::warn!("applicant purge failed: {e:?}"),
    }
    match trash::purge(&st.db).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("purged {n} item(s) older than 30 days from the trash"),
        Err(e) => tracing::warn!("trash purge failed: {e:?}"),
    }
    match filings::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} tax deadline reminder(s)"),
        Err(e) => tracing::warn!("reminders failed: {e:?}"),
    }
    match tax_account::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} unpaid tax and lapsing credit reminder(s)"),
        Err(e) => tracing::warn!("FTA account reminders failed: {e:?}"),
    }
    match people::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} employee document expiry reminder(s)"),
        Err(e) => tracing::warn!("document expiry reminders failed: {e:?}"),
    }
    match payroll::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} payroll due reminder(s)"),
        Err(e) => tracing::warn!("payroll reminders failed: {e:?}"),
    }
    match contracts::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} contract reminder(s)"),
        Err(e) => tracing::warn!("contract reminders failed: {e:?}"),
    }
    match facilities::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} bank facility reminder(s)"),
        Err(e) => tracing::warn!("bank facility reminders failed: {e:?}"),
    }
    match cheques::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} cheque reminder(s)"),
        Err(e) => tracing::warn!("cheque reminders failed: {e:?}"),
    }
    match files::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} file expiry reminder(s)"),
        Err(e) => tracing::warn!("file expiry reminders failed: {e:?}"),
    }
    match aml::send_reminders(st).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("sent {n} AML reminder(s)"),
        Err(e) => tracing::warn!("AML reminders failed: {e:?}"),
    }
    // Today's public exchange rates of the keyless providers, once published (docs/FX-RATES.md).
    fx::refresh(st).await;
    st.guard.purge().await;
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_long_work_gets_a_long_limit() {
        let minutes = |tail: &str| super::time_limit(&format!("/api/companies/0/{tail}")).as_secs() / 60;
        for ordinary in ["invoices", "invoices/1/issue", "bank/transactions/1/match", "dashboard", "members"] {
            assert_eq!(minutes(ordinary), 5, "{ordinary}");
        }
        // The first message of a chat asks the AI as often as any later one.
        for long in [
            "automation/run",
            "import/backup",
            "filings/vat/2026-01-01/mark-filed",
            "chats",
            "chats/1/messages",
            "ai/check",
        ] {
            assert_eq!(minutes(long), 30, "{long}");
        }
    }

    #[tokio::test]
    async fn a_panic_answers_a_plain_500() {
        use tower::ServiceExt;
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { panic!("secret 79228162514264337593543950335") }))
            .layer(tower_http::catch_panic::CatchPanicLayer::custom(super::panic_response));
        let req = axum::http::Request::builder().uri("/").body(axum::body::Body::empty()).unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), 500);
        let body = axum::body::to_bytes(res.into_body(), 1 << 16).await.unwrap();
        assert_eq!(body.as_ref(), br#"{"error":"internal","message":"Internal server error"}"#);
    }

    /// A value sealed with the company key is written in a transaction of `CompanyCtx::begin`, which holds the key's
    /// version until the commit (docs/SECURITY-MODEL.md): one written on the pool while the key rotates stays sealed
    /// with the old key, unreadable, and fails every later rotation.
    #[test]
    fn sealed_values_are_written_under_the_key_version() {
        let mut files = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(p) = files.pop() {
            if p.is_dir() {
                files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            // Every statement run on the pool, back to its `sqlx::query`.
            for (end, _) in text.match_indices("(&st.db)") {
                let head = &text[..end];
                let run = [".execute", ".fetch_one", ".fetch_optional", ".fetch_all"].iter().any(|f| head.ends_with(f));
                let Some(start) = head.rfind("sqlx::query").filter(|_| run) else { continue };
                let statement = &head[start..];
                let sealed = ["seal_doc(", "chain::seal("].iter().any(|s| statement.contains(s))
                    || (statement.contains("encrypt(") && statement.contains(".dek"));
                // Written only over the very bytes it was read from: a rotation meanwhile leaves nothing to match.
                let compared = statement.contains("AND data = $");
                assert!(
                    !sealed || compared,
                    "{}:{}: sealed outside `CompanyCtx::begin`",
                    p.display(),
                    head.lines().count()
                );
            }
        }
    }

    /// A transaction begun on the pool itself commits without a word to `idempotency`, and a repeated request would do the
    /// same again: every write begins with `db::begin` or a turn.
    #[test]
    fn no_commit_goes_unnoticed() {
        let mut files = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(p) = files.pop() {
            if p.is_dir() {
                files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            // One reads a snapshot, one marks what reminders read: neither is what a request was sent for.
            if p.extension().is_none_or(|x| x != "rs")
                || ["db.rs", "company.rs", "tax_account.rs"].iter().any(|f| p.ends_with(f))
            {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            assert!(!text.contains(concat!("db", ".begin()")), "{}: use `db::begin`", p.display());
        }
    }

    /// Whoever reads members' addresses writes to them: a membership past its last day is no longer one, also in the hour
    /// before housekeeping deletes it.
    #[test]
    fn members_addresses_are_read_of_current_members_only() {
        let mut files = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(p) = files.pop() {
            if p.is_dir() {
                files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            // One user's address by id says nothing of the company (`mail::member_email` does): only alerts about the
            // person's own account read it.
            let by_id = concat!("SELECT email FROM users ", "WHERE id");
            assert!(p.ends_with("alerts.rs") || !text.contains(by_id), "{}: not asked whether a member", p.display());
            for join in ["memberships m JOIN users u ON", "users u JOIN memberships m ON"] {
                for (at, _) in text.match_indices(join) {
                    let start = text[..at].rfind("sqlx::query").unwrap_or(at);
                    let end = at + text[at..].find(".bind(").unwrap_or(text.len() - at);
                    let (read, query) = (&text[start..at], &text[start..end]);
                    assert!(
                        !read.contains("u.email") || query.contains("m.valid_until > now()"),
                        "{}:{}: addresses of ended memberships",
                        p.display(),
                        text[..at].lines().count()
                    );
                }
            }
        }
    }

    /// No posting stands without its trail (FTA Requirements Document 3.2.3): what posts or changes a posting writes its
    /// audit entry with `audit_tx`, in the transaction of the change. Every action under these names does, but for the
    /// ones listed: they read, send, prepare a draft or change a setting that posts nothing by itself. Entries whose
    /// action is worked out are listed by their file.
    #[test]
    fn postings_are_audited_in_their_transaction() {
        const POSTING: &str = "invoice. expense. bank. cheque. claim. ledger. payroll. payment_batch. payments. \
            stock. stock_assembly. stock_landed_cost. stock_transfer. stock_count. item. delivery_note. \
            purchase_order. pos. facility. filing. disclosure. tax_group. ct. opening_items. marketplace. \
            migration.completed data.imported document.converted inbound.converted excise. tax_account.";
        const OTHERS: &str = "invoice.draft_created invoice.draft_updated invoice.reminders_paused invoice.reissued \
            invoice.bad_debt_notice expense.margin_invoice_printed bank.rule_created bank.rule_updated \
            bank.rule_deleted bank.cash_counted cheque.reminder cheque.printed claim.created claim.deleted \
            claim.submitted ledger.close_checklist_updated ledger.class_created ledger.account_classified \
            ledger.books_archived ledger.archive_failed payroll.run_created payroll.settings_updated \
            payroll.employee_created payroll.employee_updated payroll.employee_deleted payroll.attendance_applied \
            payroll.sif_created payroll.pension_exported payroll.scheme_exported payroll.bank_settings_updated \
            payroll.ministry_checked payroll.bank_file_status payroll.bank_file_sent payroll.import_presets_saved \
            payroll.payslip_downloaded payroll.payslips_sent payroll.settlement_statement payroll.due_reminder \
            payment_batch.exported payment_batch.remittance_emailed payment_batch.settings_changed \
            payment_batch.iban_warnings_confirmed payment_batch.bank_sent payments.settings_updated \
            payments.link_created payments.link_deactivated payments.link_unreadable payments.overpayment_skipped \
            payments.misdated_skipped payments.currency_mismatch_skipped payments.refund_resolved \
            payments.session_created stock.location_created stock.location_updated stock.reorder_ordered \
            stock.valuation_exported stock.expiry_exported stock.history_exported stock_transfer.created \
            stock_count.created stock_count.exported delivery_note.created delivery_note.updated \
            delivery_note.proof_recorded purchase_order.created purchase_order.updated purchase_order.deleted \
            purchase_order.cancelled purchase_order.marked_sent purchase_order.email pos.settings_updated pos.sale \
            pos.refund filing.review_requested filing.checklist filing.exported filing.template_filled \
            filing.archived filing.archive_failed disclosure.exported tax_group.computed excise.stamps_exported";
        // `action` or an event name chosen in the code: attendance, settings, plugins, people, statements, webhooks, and
        // a direct debit's status beside the payment it recorded.
        const CHOSEN: [&str; 11] = [
            "ai.rs",
            "attendance.rs",
            "auth.rs",
            "company.rs",
            "dimensions.rs",
            "direct_debits.rs",
            "lib.rs",
            "people.rs",
            "mod.rs",
            "statements.rs",
            "webhooks.rs",
        ];
        let others: Vec<&str> = OTHERS.split_whitespace().collect();
        let mut files = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(p) = files.pop() {
            if p.is_dir() {
                files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let (name, text) = (p.file_name().unwrap().to_str().unwrap(), std::fs::read_to_string(&p).unwrap());
            for call in [".audit(", "crate::audit("].iter().flat_map(|c| text.split(c).skip(1)) {
                let args = call.split(".await").next().unwrap();
                // The first text that looks like one: a column's name may come before it.
                let action = args.split('"').skip(1).step_by(2).find(|a| {
                    a.contains('.') && a.bytes().all(|b| matches!(b, b'a'..=b'z' | b'_' | b'.' | b'{' | b'}'))
                });
                let Some(action) = action else {
                    assert!(CHOSEN.contains(&name), "{}: an audit entry whose action cannot be read here", p.display());
                    continue;
                };
                assert!(
                    others.contains(&action) || !POSTING.split_whitespace().any(|x| action.starts_with(x)),
                    "{}: {action} posts, so it is written with `audit_tx` before the commit",
                    p.display()
                );
            }
        }
    }

    /// A lease only dropped is released in the background, so a request right after could still find it held (B166):
    /// every holder awaits `release` or runs under `with_lease`, so no lease is bound to an unused name.
    #[test]
    fn leases_are_released_not_dropped() {
        let mut files = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(p) = files.pop() {
            if p.is_dir() {
                files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            for word in ["lease", "lock"] {
                for bad in [format!("let _{word}"), format!("Some(_{word})")] {
                    assert!(!text.contains(&bad), "{}: `{bad}` drops a lease instead of releasing it", p.display());
                }
            }
        }
    }
}
