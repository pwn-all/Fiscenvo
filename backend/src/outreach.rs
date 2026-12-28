//! AI outreach (docs/OUTREACH.md): a campaign gives the assistant a goal (collect an overdue payment,
//! book a meeting, renew a contract, …) and a sequence of emails and calls; it drafts each touch from
//! the books, sends it (or queues it for approval), reads the replies from the company mailbox and
//! moves the customer, the deal and the tasks along.
//!
//! Campaigns run while nobody is signed in, so the server must open the company key on its own: the
//! "autonomous assistant" is an owner's or admin's opt-in on top of AI, like the messenger assistant.
//! It is an API token of kind `agent` (its own key pair, the company key sealed to it), whose secret is
//! wrapped under the operator's `AGENT_KEY`; switching it off deletes the token and rotates the company
//! key. The assistant acts with an accountant's role at most and never takes a critical action.
//!
//! Guardrails (UAE telemarketing rules, Cabinet Resolution No. 56 of 2024) are enforced in code, not
//! left to the model: calling hours, the national Do Not Call Registry flag, no call after a refusal,
//! at most one call a day and two a week, AI and identity disclosure, an opt-out in every email.
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{OffsetDateTime, UtcOffset};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use uuid::Uuid;

use crate::access::Area;
use crate::ai::{self, Part};
use crate::auth::Auth;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::config::Config;
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::integrations::{Scope, insert_token_tx, open_token};
use crate::registry::Rotated;
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, crm, customers, invoices, rfc3339};
use mail_parser::MimeHeaders;

/// Bumped when the consent text changes.
pub const CONSENT_VERSION: i32 = 1;
pub const GOALS: [&str; 6] =
    ["collect_overdue", "book_meeting", "renew_contract", "qualify_lead", "re_engage", "custom"];
pub const OUTCOMES: [&str; 8] =
    ["paid", "promised", "meeting", "interested", "not_interested", "opt_out", "wrong_contact", "escalate_to_human"];
const CHANNELS: [&str; 2] = ["email", "call"];
const MODES: [&str; 2] = ["approve", "auto"];
const LANGUAGES: [&str; 3] = ["auto", "en", "ar"];
/// TDRA: telemarketing calls only between 9:00 and 18:00 (UAE time).
const CALL_FROM: u8 = 9;
const CALL_UNTIL: u8 = 18;
/// UAE time (no daylight saving). shortcut: one zone for every contact; per-contact zones when the
/// customer record carries one.
const LOCAL: UtcOffset = match UtcOffset::from_hms(4, 0, 0) {
    Ok(o) => o,
    Err(_) => UtcOffset::UTC,
};
const IMAP_AAD: &str = "companies-imap";
/// Bytes read of one message from the mailbox.
pub(crate) const FETCH_MAX: usize = 2 * 1024 * 1024;
/// Bytes one IMAP command may collect before its tagged answer (a fetched message, a long SEARCH).
const COMMAND_MAX: usize = 4 * FETCH_MAX;
/// Phrases that mean "stop writing to me" (English and Arabic).
const OPT_OUT: [&str; 10] = [
    "unsubscribe",
    "opt out",
    "opt-out",
    "stop emailing",
    "remove me",
    "do not contact",
    "don't contact",
    "إلغاء الاشتراك",
    "لا تراسلني",
    "توقف عن مراسلتي",
];

// ---------------------------------------------------------------------------
// Configuration (operator environment)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct AgentConfig {
    /// `AGENT_KEY`: wraps the autonomous assistant's token secrets. Without it the feature is off.
    pub key: Option<Secret32>,
}

impl fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentConfig").field("key", &self.key.is_some()).finish()
    }
}

impl AgentConfig {
    pub fn from_env() -> Self {
        let key = std::env::var("AGENT_KEY").ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).map(|k| {
            let bytes = data_encoding::HEXLOWER_PERMISSIVE.decode(k.as_bytes()).ok().filter(|b| b.len() == 32);
            let bytes = bytes.unwrap_or_else(|| panic!("AGENT_KEY must be 64 hex characters (openssl rand -hex 32)"));
            let mut key = zeroize::Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            key
        });
        Self { key }
    }
}

fn agent_key(st: &AppState) -> AppResult<&Secret32> {
    st.cfg
        .agent
        .key
        .as_ref()
        .ok_or_else(|| AppError::conflict("agent_unavailable", "AGENT_KEY is not set on this server"))
}
/// The key that wraps the agent token's secret.
fn wrap_key(key: &Secret32, token: Uuid) -> Secret32 {
    crypto::hkdf32(key.as_slice(), token.as_bytes(), b"fiscenvo agent token")
}
fn wrap_aad(token: Uuid) -> Vec<u8> {
    format!("agent-grant:{token}").into_bytes()
}
/// Which `AGENT_KEY` wrapped a grant (a fingerprint, never the key).
fn key_fp(key: &Secret32) -> Secret32 {
    crypto::hkdf32(key.as_slice(), b"", b"fiscenvo agent key fingerprint")
}

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "companies.imap_enc",
        aad: IMAP_AAD,
        select: "SELECT id, imap_enc AS data FROM companies WHERE id = $1 AND imap_enc IS NOT NULL",
        update: "UPDATE companies SET imap_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "outreach_campaigns.data",
        aad: "outreach_campaigns",
        select: "SELECT id, data FROM outreach_campaigns WHERE company_id = $1",
        update: "UPDATE outreach_campaigns SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "outreach_targets.data",
        aad: "outreach_targets",
        select: "SELECT id, data FROM outreach_targets WHERE company_id = $1",
        update: "UPDATE outreach_targets SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "outreach_messages.data",
        aad: "outreach_messages",
        select: "SELECT id, data FROM outreach_messages WHERE company_id = $1",
        update: "UPDATE outreach_messages SET data = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/outreach";
    Router::new()
        .route(&format!("{p}/agent"), get(agent_status).put(agent_switch))
        .route(&format!("{p}/mailbox"), get(mailbox_get).put(mailbox_put).delete(mailbox_delete))
        .route(&format!("{p}/mailbox/test"), post(mailbox_test))
        .route(&format!("{p}/campaigns"), get(list_campaigns).post(create_campaign))
        .route(&format!("{p}/campaigns/{{id}}"), get(get_campaign).put(update_campaign).delete(delete_campaign))
        .route(&format!("{p}/campaigns/{{id}}/targets"), post(add_targets))
        .route(&format!("{p}/campaigns/{{id}}/status"), post(set_status))
        .route(&format!("{p}/targets/{{id}}"), get(get_target))
        .route(&format!("{p}/approvals"), get(approvals))
        .route(&format!("{p}/messages/{{id}}/approve"), post(approve))
        .route(&format!("{p}/messages/{{id}}/skip"), post(skip))
        .route(&format!("{p}/contacts/{{customer}}"), put(put_contact).get(get_contact))
        .route(&format!("{p}/run"), post(run_now))
}

/// People only: tokens and chat links never manage campaigns.
fn session_only(ctx: &CompanyCtx) -> AppResult<()> {
    if ctx.auth.token.is_some() { Err(AppError::forbidden()) } else { Ok(()) }
}

// ---------------------------------------------------------------------------
// The autonomous assistant (opt-in, server-held key)
// ---------------------------------------------------------------------------

async fn status_json(st: &AppState, cid: Uuid) -> AppResult<Value> {
    let r = sqlx::query(
        "SELECT c.agent_enabled, c.agent_enabled_at, c.ai_enabled, u.name AS by_name, \
                EXISTS (SELECT 1 FROM agent_grants g WHERE g.company_id = c.id) AS granted, \
                c.imap_enc IS NOT NULL AS mailbox \
         FROM companies c LEFT JOIN users u ON u.id = c.agent_enabled_by WHERE c.id = $1",
    )
    .bind(cid)
    .fetch_one(&st.db)
    .await?;
    let at: Option<OffsetDateTime> = r.get("agent_enabled_at");
    Ok(json!({
        "available": st.cfg.agent.key.is_some(),
        "enabled": r.get::<bool, _>("agent_enabled") && r.get::<bool, _>("granted"),
        "enabled_by": r.get::<Option<String>, _>("by_name"),
        "enabled_at": at.map(rfc3339),
        "ai_enabled": r.get::<bool, _>("ai_enabled"),
        "mailbox": r.get::<bool, _>("mailbox"),
        "consent_version": CONSENT_VERSION,
    }))
}

async fn agent_status(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    Ok(Json(status_json(&st, ctx.id).await?))
}

#[derive(Deserialize)]
struct SwitchIn {
    /// Required: an empty body must not switch it off (which revokes the grant and rotates the key).
    enabled: bool,
    #[serde(default)]
    consent: bool,
}

/// The owner's or admin's decision. On: a token of kind `agent` with the company key sealed to it.
/// Off: the token goes, campaigns stop, and the company key is rotated.
async fn agent_switch(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SwitchIn>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    if req.enabled {
        let key = agent_key(&st)?;
        if !ctx.ai_enabled {
            return Err(AppError::conflict("ai_disabled", "Switch AI on first (Settings → AI assistant)"));
        }
        if !req.consent {
            return Err(AppError::field("consent", "required"));
        }
        let mut tx = crate::db::begin(&st.db).await?;
        // FOR SHARE conflicts with switching AI off (an UPDATE of this row).
        let ai_on: bool = sqlx::query_scalar("SELECT ai_enabled FROM companies WHERE id = $1 FOR SHARE")
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
        if !ai_on {
            return Err(AppError::conflict("ai_disabled", "Switch AI on first (Settings → AI assistant)"));
        }
        // A fresh grant replaces any earlier one.
        sqlx::query("DELETE FROM api_tokens WHERE id IN (SELECT token_id FROM agent_grants WHERE company_id = $1)")
            .bind(ctx.id)
            .execute(&mut *tx)
            .await?;
        let (token, secret) = insert_token_tx(
            &mut tx,
            &ctx.auth,
            ctx.id,
            std::slice::from_ref(&ctx),
            "Autonomous assistant",
            Scope::Write,
            None,
            None,
            true,
            "agent",
        )
        .await?;
        sqlx::query("INSERT INTO agent_grants (company_id, token_id, wrapped_secret, key_fp) VALUES ($1, $2, $3, $4)")
            .bind(ctx.id)
            .bind(token)
            .bind(crypto::encrypt(&wrap_key(key, token), &wrap_aad(token), secret.as_slice()))
            .bind(key_fp(key).as_slice())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE companies SET agent_enabled = true, agent_enabled_by = $2, agent_enabled_at = now(), \
             agent_consent_version = $3 WHERE id = $1",
        )
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .bind(CONSENT_VERSION)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        ctx.audit(&st.db, "agent.enabled", json!({ "consent_version": CONSENT_VERSION })).await;
    } else {
        let mut tx = crate::db::begin(&st.db).await?;
        sqlx::query(
            "UPDATE companies SET agent_enabled = false, agent_enabled_by = NULL, agent_enabled_at = NULL, \
             agent_consent_version = NULL WHERE id = $1",
        )
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
        let revoked: i64 = sqlx::query_scalar(
            "WITH d AS (DELETE FROM api_tokens WHERE kind = 'agent' AND id IN \
               (SELECT token_id FROM agent_grants WHERE company_id = $1) RETURNING 1) SELECT count(*) FROM d",
        )
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
        let version = if revoked > 0 { Some(crate::team::rotate(&mut tx, &ctx).await?) } else { None };
        tx.commit().await?;
        if revoked > 0 {
            ctx.audit(&st.db, "agent.disabled", json!({ "key_version": version })).await;
        }
    }
    Ok(Json(status_json(&st, ctx.id).await?))
}

/// The company context the assistant works in while nobody is signed in. Re-checked every time: the
/// grant (token) still exists under the current `AGENT_KEY`, the person who switched it on is still a
/// member, AI and the assistant are still on. The role is capped at accountant.
pub async fn agent_ctx(st: &AppState, company: Uuid) -> AppResult<CompanyCtx> {
    let key = agent_key(st)?;
    let row = sqlx::query(
        "SELECT g.token_id, g.wrapped_secret, g.key_fp, c.agent_enabled FROM agent_grants g \
         JOIN companies c ON c.id = g.company_id WHERE g.company_id = $1",
    )
    .bind(company)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::conflict("agent_disabled", "The autonomous assistant is off"))?;
    if !row.get::<bool, _>("agent_enabled") {
        return Err(AppError::conflict("agent_disabled", "The autonomous assistant is off"));
    }
    if !crypto::ct_eq(&row.get::<Vec<u8>, _>("key_fp"), key_fp(key).as_slice()) {
        return Err(AppError::unauthorized("invalid_token"));
    }
    let token: Uuid = row.get("token_id");
    let secret = crypto::decrypt_key(&wrap_key(key, token), &wrap_aad(token), &row.get::<Vec<u8>, _>("wrapped_secret"))
        .map_err(|_| AppError::unauthorized("invalid_token"))?;
    let session = open_token(st, token, secret.as_slice(), "agent", "agent").await?;
    let mut ctx = CompanyCtx::load(st, Auth(Arc::new(session)), company).await?;
    ctx.role = ctx.role.min(Role::Accountant);
    Ok(ctx)
}

/// At start-up: grants wrapped under another `AGENT_KEY` (or all, when none is set) are revoked, the
/// assistant goes off, and the company key rotates at the next owner or admin visit.
pub async fn revoke_stale(st: &AppState) -> AppResult<u64> {
    let fp = st.cfg.agent.key.as_ref().map(|k| key_fp(k).to_vec());
    let mut tx = crate::db::begin(&st.db).await?;
    let gone: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT token_id, company_id FROM agent_grants WHERE $1::bytea IS NULL OR key_fp IS DISTINCT FROM $1 \
         UNION SELECT t.id, k.company_id FROM api_tokens t JOIN token_company_keys k ON k.token_id = t.id \
         WHERE t.kind = 'agent' AND NOT EXISTS (SELECT 1 FROM agent_grants g WHERE g.token_id = t.id)",
    )
    .bind(&fp)
    .fetch_all(&mut *tx)
    .await?;
    let (tokens, companies): (Vec<Uuid>, Vec<Uuid>) = gone.into_iter().unzip();
    sqlx::query("DELETE FROM api_tokens WHERE id = ANY($1)").bind(&tokens).execute(&mut *tx).await?;
    sqlx::query("UPDATE companies SET rotate_requested = true, agent_enabled = false WHERE id = ANY($1)")
        .bind(&companies)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(tokens.len() as u64)
}

pub async fn on_start(st: AppState) {
    match revoke_stale(&st).await {
        Ok(0) => {}
        Ok(n) => tracing::warn!("revoked {n} autonomous assistant grant(s) from another AGENT_KEY"),
        Err(e) => tracing::warn!("agent grant check failed: {}", error_text(&e)),
    }
}

fn error_text(e: &AppError) -> String {
    match e {
        AppError::Api { code, message, .. } => format!("{code}: {message}"),
        AppError::Validation(f) => format!("validation: {f:?}"),
        AppError::Internal(m) => m.to_string(),
    }
}

// ---------------------------------------------------------------------------
// The company mailbox (IMAP), where replies arrive
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct MailboxSettings {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Write-only: empty on update keeps the stored one for the same host and login.
    pub password: Option<String>,
    pub folder: String,
}

impl fmt::Debug for MailboxSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailboxSettings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("folder", &self.folder)
            .finish()
    }
}

async fn mailbox_load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<MailboxSettings>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT imap_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, IMAP_AAD, ctx.id, &d)).transpose()
}

/// The same account and folder, so a remembered UID still applies.
fn same_mailbox(a: &MailboxSettings, b: &MailboxSettings) -> bool {
    (&a.host, &a.username, &a.folder) == (&b.host, &b.username, &b.folder)
}

fn mailbox_json(m: Option<&MailboxSettings>) -> Value {
    match m {
        None => json!({ "configured": false }),
        Some(m) => json!({ "configured": true, "host": m.host, "port": m.port, "username": m.username,
                           "folder": m.folder, "has_password": m.password.is_some() }),
    }
}

async fn mailbox_get(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    Ok(Json(mailbox_json(mailbox_load(&st, &ctx).await?.as_ref())))
}

async fn mailbox_put(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<MailboxSettings>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let current = mailbox_load(&st, &ctx).await?;
    let host = req.host.trim().trim_end_matches('.').to_ascii_lowercase();
    let username = req.username.trim().to_string();
    let folder = if req.folder.trim().is_empty() { "INBOX".to_string() } else { req.folder.trim().to_string() };
    let port = if req.port == 0 { 993 } else { req.port };
    // Kept only for the same server and login: never sent to a server it was not entered for.
    let password = match req.password.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => Some(p.to_string()),
        None => current.as_ref().filter(|c| c.host == host && c.username == username).and_then(|c| c.password.clone()),
    };
    let mut e = Errors::default();
    if !crate::smtp::is_host(&host) {
        e.add("host", "invalid");
    }
    if !(port == 993 || (st.cfg.allow_insecure_smtp && port > 0)) {
        e.add("port", "invalid");
    }
    e.text("username", &username, 1, 256);
    if password.is_none() {
        e.add("password", "required");
    }
    e.opt_text("password", &req.password, 1024);
    e.text("folder", &folder, 1, 200);
    for (field, value) in [("username", &username), ("folder", &folder)] {
        if value.chars().any(|c| c.is_control()) {
            e.add(field, "invalid");
        }
    }
    e.finish()?;
    crate::smtp::check_smtp_host(&st.cfg, &host, port).await.map_err(|code| AppError::field("host", code))?;
    let settings = MailboxSettings { host, port, username, password, folder };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET imap_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, IMAP_AAD, ctx.id, &settings))
        .execute(&mut *tx)
        .await?;
    // Another account or folder: the remembered UID belongs to the old one.
    if !current.as_ref().is_some_and(|c| same_mailbox(c, &settings)) {
        sqlx::query("DELETE FROM outreach_mailbox_state WHERE company_id = $1").bind(ctx.id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "outreach.mailbox_updated", json!({})).await;
    Ok(Json(mailbox_json(Some(&settings))))
}

async fn mailbox_delete(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    sqlx::query("UPDATE companies SET imap_enc = NULL WHERE id = $1").bind(ctx.id).execute(&st.db).await?;
    sqlx::query("DELETE FROM outreach_mailbox_state WHERE company_id = $1").bind(ctx.id).execute(&st.db).await?;
    ctx.audit(&st.db, "outreach.mailbox_removed", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Signs in and opens the folder, nothing more.
async fn mailbox_test(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("imap-test:{}", ctx.id), 10, 600).await?;
    let m = mailbox_load(&st, &ctx)
        .await?
        .ok_or_else(|| AppError::conflict("mailbox_missing", "Set up the mailbox first"))?;
    let fetched = imap_fetch(&st.cfg, &m, None, 0).await.map_err(imap_error)?;
    Ok(Json(json!({ "ok": true, "messages": fetched.exists })))
}

pub(crate) fn imap_error(code: &'static str) -> AppError {
    AppError::new(StatusCode::BAD_GATEWAY, "imap_failed", format!("The mailbox could not be read ({code})"))
}

// --- A minimal IMAP4rev1 client: LOGIN, SELECT, UID SEARCH, UID FETCH BODY.PEEK[], LOGOUT -----------

pub(crate) struct Fetched {
    pub(crate) uid_validity: u64,
    pub(crate) exists: u64,
    /// (uid, raw RFC 5322 message)
    pub(crate) messages: Vec<(u64, Vec<u8>)>,
}

/// Reads up to `limit` messages after `last_uid` (all of them when the folder's UIDVALIDITY changed).
/// TLS is mandatory and the certificate is checked against the host name; plaintext only to a
/// loopback test server with `ALLOW_INSECURE_SMTP`.
pub(crate) async fn imap_fetch(
    cfg: &Config,
    m: &MailboxSettings,
    last: Option<(u64, u64)>,
    limit: usize,
) -> Result<Fetched, &'static str> {
    let addr = crate::smtp::check_smtp_host(cfg, &m.host, m.port).await?;
    let tcp = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| "connect_failed")?
        .map_err(|_| "connect_failed")?;
    let password = m.password.clone().ok_or("auth_failed")?;
    let work = async {
        if cfg.allow_insecure_smtp && addr.ip().is_loopback() {
            imap_session(tcp, m, &password, last, limit).await
        } else {
            let mut roots = tokio_rustls::rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
            let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|_| "tls_failed")?
                .with_root_certificates(roots)
                .with_no_client_auth();
            let name =
                tokio_rustls::rustls::pki_types::ServerName::try_from(m.host.clone()).map_err(|_| "tls_failed")?;
            let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(name, tcp)
                .await
                .map_err(|_| "tls_failed")?;
            imap_session(tls, m, &password, last, limit).await
        }
    };
    tokio::time::timeout(Duration::from_secs(60), work).await.map_err(|_| "timeout")?
}

/// An IMAP quoted string; control characters are refused (no command injection).
fn quoted(s: &str) -> Result<String, &'static str> {
    if s.chars().any(|c| c.is_control()) {
        return Err("invalid");
    }
    Ok(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// One untagged response line, with the literal that followed it (if any).
struct Untagged {
    line: String,
    literal: Option<Vec<u8>>,
}

struct Imap<S> {
    io: BufReader<S>,
    tag: u32,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Imap<S> {
    async fn read_line(&mut self) -> Result<String, &'static str> {
        let mut buf = Vec::new();
        let n = (&mut self.io).take(64 * 1024).read_until(b'\n', &mut buf).await.map_err(|_| "connect_failed")?;
        if n == 0 {
            return Err("connect_failed");
        }
        Ok(String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string())
    }

    /// Sends a command and collects untagged responses until the tagged one; `NO`/`BAD` are errors.
    async fn command(&mut self, cmd: &str, failure: &'static str) -> Result<Vec<Untagged>, &'static str> {
        self.tag += 1;
        let tag = format!("A{:03}", self.tag);
        self.io.get_mut().write_all(format!("{tag} {cmd}\r\n").as_bytes()).await.map_err(|_| "connect_failed")?;
        let (mut out, mut size) = (Vec::new(), 0);
        loop {
            let line = self.read_line().await?;
            // Capped: a hostile server could stream untagged responses until the timeout. Each one costs its
            // entry too, so a flood of empty lines is counted.
            size += line.len() + std::mem::size_of::<Untagged>();
            if size > COMMAND_MAX {
                return Err("too_large");
            }
            if let Some(rest) = line.strip_prefix(&format!("{tag} ")) {
                return if rest.starts_with("OK") { Ok(out) } else { Err(failure) };
            }
            // A literal `{n}` at the end of a line: exactly n bytes follow, then the line goes on.
            let literal = match line.rfind('{').filter(|_| line.ends_with('}')) {
                Some(at) => {
                    let n: usize = line[at + 1..line.len() - 1].parse().map_err(|_| "protocol")?;
                    if n > FETCH_MAX {
                        return Err("too_large");
                    }
                    size += n;
                    if size > COMMAND_MAX {
                        return Err("too_large");
                    }
                    let mut data = vec![0u8; n];
                    self.io.read_exact(&mut data).await.map_err(|_| "connect_failed")?;
                    let _rest = self.read_line().await?; // the closing ")" of the FETCH
                    Some(data)
                }
                None => None,
            };
            out.push(Untagged { line, literal });
        }
    }
}

pub(crate) async fn imap_session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    m: &MailboxSettings,
    password: &str,
    last: Option<(u64, u64)>,
    limit: usize,
) -> Result<Fetched, &'static str> {
    let mut c = Imap { io: BufReader::new(stream), tag: 0 };
    let greeting = c.read_line().await?;
    if !greeting.starts_with("* OK") {
        return Err("protocol");
    }
    c.command(&format!("LOGIN {} {}", quoted(&m.username)?, quoted(password)?), "auth_failed").await?;
    let selected = c.command(&format!("SELECT {}", quoted(&m.folder)?), "folder_missing").await?;
    let number = |line: &str, key: &str| -> Option<u64> {
        let at = line.find(key)? + key.len();
        line[at..].trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    };
    let uid_validity = selected.iter().find_map(|u| number(&u.line, "[UIDVALIDITY")).unwrap_or(0);
    let exists = selected.iter().find_map(|u| u.line.strip_suffix(" EXISTS").and_then(|l| number(l, "*"))).unwrap_or(0);
    let mut messages = Vec::new();
    if limit > 0 {
        let after = match last {
            Some((validity, uid)) if validity == uid_validity => uid,
            _ => 0,
        };
        let found = c.command(&format!("UID SEARCH UID {}:*", after.saturating_add(1)), "protocol").await?;
        let mut uids: Vec<u64> = found
            .iter()
            .filter_map(|u| u.line.strip_prefix("* SEARCH"))
            // UIDs are 32-bit (RFC 9051): anything larger is not one.
            .flat_map(|l| l.split_whitespace().filter_map(|x| x.parse::<u32>().ok().map(u64::from)).collect::<Vec<_>>())
            .filter(|&u| u > after) // "n:*" also returns the last message when n is past it
            .collect();
        uids.sort_unstable();
        uids.truncate(limit);
        for uid in uids {
            // The first 2 MiB only (headers and the text part come first): a large attachment can
            // neither stall the cursor nor take the memory.
            let r = c.command(&format!("UID FETCH {uid} (UID BODY.PEEK[]<0.{FETCH_MAX}>)"), "protocol").await?;
            if let Some(raw) = r.into_iter().find_map(|u| u.literal) {
                messages.push((uid, raw));
            }
        }
    }
    let _ = c.command("LOGOUT", "protocol").await;
    Ok(Fetched { uid_validity, exists, messages })
}

// ---------------------------------------------------------------------------
// Campaigns
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Step {
    /// "email" or "call".
    pub channel: String,
    /// Days after the previous touch.
    pub delay_days: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct CampaignData {
    pub name: String,
    pub goal: String,
    /// What to achieve, in the owner's words (required for a custom goal).
    pub goal_text: Option<String>,
    pub steps: Vec<Step>,
    /// "auto" (the customer's language from their record), "en" or "ar".
    pub language: String,
    pub tone: String,
    pub signature: Option<String>,
    pub max_touches: u32,
    /// Emails go out between these local hours (UAE time).
    pub send_from: u8,
    pub send_until: u8,
    pub end_date: Option<String>,
    /// "approve": every message and call waits for a person; "auto": sent within the limits.
    pub mode: String,
    /// Targets by filter when the campaign starts: customers with an invoice overdue this many days.
    pub overdue_days: Option<u32>,
}

impl Default for CampaignData {
    fn default() -> Self {
        Self {
            name: String::new(),
            goal: "collect_overdue".into(),
            goal_text: None,
            steps: vec![
                Step { channel: "email".into(), delay_days: 0 },
                Step { channel: "email".into(), delay_days: 5 },
            ],
            language: "auto".into(),
            tone: "polite and professional".into(),
            signature: None,
            max_touches: 3,
            send_from: 8,
            send_until: 20,
            end_date: None,
            mode: "approve".into(),
            overdue_days: None,
        }
    }
}

impl CampaignData {
    fn check(&mut self) -> AppResult<()> {
        let mut e = Errors::default();
        self.name = self.name.trim().to_string();
        e.text("name", &self.name, 1, 120);
        if !GOALS.contains(&self.goal.as_str()) {
            e.add("goal", "invalid");
        }
        self.goal_text = self.goal_text.take().map(|g| g.trim().to_string()).filter(|g| !g.is_empty());
        e.opt_text("goal_text", &self.goal_text, 2000);
        if self.goal == "custom" && self.goal_text.is_none() {
            e.add("goal_text", "required");
        }
        if self.steps.is_empty() || self.steps.len() > 10 {
            e.add("steps", "invalid");
        }
        for (i, s) in self.steps.iter().enumerate() {
            if !CHANNELS.contains(&s.channel.as_str()) {
                e.add(format!("steps.{i}.channel"), "invalid");
            }
            if s.delay_days > 90 {
                e.add(format!("steps.{i}.delay_days"), "out_of_range");
            }
        }
        if !LANGUAGES.contains(&self.language.as_str()) {
            e.add("language", "invalid");
        }
        self.tone = self.tone.trim().to_string();
        e.text("tone", &self.tone, 1, 200);
        e.opt_text("signature", &self.signature, 500);
        if !(1..=20).contains(&self.max_touches) {
            e.add("max_touches", "out_of_range");
        }
        if self.send_from >= self.send_until || self.send_until > 24 {
            e.add("send_until", "invalid");
        }
        if self.end_date.as_deref().is_some_and(|d| v::parse_date(d).is_none()) {
            e.add("end_date", "invalid_date");
        }
        if !MODES.contains(&self.mode.as_str()) {
            e.add("mode", "invalid");
        }
        if self.overdue_days.is_some_and(|d| d > 3650) {
            e.add("overdue_days", "out_of_range");
        }
        e.finish()
    }
}

/// The encrypted part of a target: what the conversation established so far.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TargetData {
    pub promised_date: Option<String>,
    pub summary: Option<String>,
}

/// One message or call (sealed): what was drafted, sent or received, and how a reply was read.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct MessageData {
    pub to: Option<String>,
    pub from: Option<String>,
    pub subject: Option<String>,
    pub body: String,
    pub outcome: Option<String>,
    pub detail: Option<Value>,
    pub call_id: Option<Uuid>,
    pub error: Option<String>,
    /// A collection email: the open invoices it was written for (numbers and amounts due).
    pub basis: Option<String>,
}

struct Campaign {
    id: Uuid,
    status: String,
    data: CampaignData,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

async fn load_campaign(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Campaign> {
    let r = sqlx::query(
        "SELECT id, status, data, created_at, updated_at FROM outreach_campaigns WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(Campaign {
        id,
        status: r.get("status"),
        data: open_doc(&ctx.dek, "outreach_campaigns", id, &r.get::<Vec<u8>, _>("data"))?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

async fn campaign_json(st: &AppState, c: &Campaign) -> AppResult<Value> {
    let counts: Vec<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT state, outcome, count(*) FROM outreach_targets WHERE campaign_id = $1 GROUP BY state, outcome",
    )
    .bind(c.id)
    .fetch_all(&st.db)
    .await?;
    let total: i64 = counts.iter().map(|x| x.2).sum();
    let mut by_state = serde_json::Map::new();
    let mut by_outcome = serde_json::Map::new();
    for (state, outcome, n) in &counts {
        *by_state.entry(state.clone()).or_insert(json!(0)) =
            json!(by_state.get(state).and_then(Value::as_i64).unwrap_or(0) + n);
        if let Some(o) = outcome {
            *by_outcome.entry(o.clone()).or_insert(json!(0)) =
                json!(by_outcome.get(o).and_then(Value::as_i64).unwrap_or(0) + n);
        }
    }
    let won: i64 =
        ["paid", "promised", "meeting", "interested"].iter().filter_map(|o| by_outcome.get(*o)?.as_i64()).sum();
    let mut out = serde_json::to_value(&c.data).map_err(|e| AppError::internal(e.to_string()))?;
    let o = out.as_object_mut().expect("object");
    o.insert("id".into(), json!(c.id));
    o.insert("status".into(), json!(c.status));
    o.insert("created_at".into(), json!(rfc3339(c.created_at)));
    o.insert("updated_at".into(), json!(rfc3339(c.updated_at)));
    o.insert(
        "results".into(),
        json!({ "targets": total, "states": by_state, "outcomes": by_outcome, "converted": won,
                "conversion": if total > 0 { (won * 100) / total } else { 0 } }),
    );
    Ok(out)
}

async fn list_campaigns(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    session_only(&ctx)?;
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM outreach_campaigns WHERE company_id = $1 ORDER BY created_at DESC")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.push(campaign_json(&st, &load_campaign(&st, &ctx, id).await?).await?);
    }
    Ok(Json(out))
}

async fn create_campaign(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut req): Input<CampaignData>,
) -> AppResult<(StatusCode, Json<Value>)> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    req.check()?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO outreach_campaigns (id, company_id, data, created_by) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "outreach_campaigns", id, &req))
        .bind(ctx.auth.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "outreach.campaign_created", json!({ "campaign": id, "goal": req.goal })).await;
    Ok((StatusCode::CREATED, Json(campaign_json(&st, &load_campaign(&st, &ctx, id).await?).await?)))
}

async fn get_campaign(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    let c = load_campaign(&st, &ctx, id).await?;
    let mut out = campaign_json(&st, &c).await?;
    out["targets"] = json!(targets_json(&st, &ctx, id).await?);
    Ok(Json(out))
}

async fn update_campaign(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut req, seen): Edit<CampaignData>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let c = load_campaign(&st, &ctx, id).await?;
    if c.status == "ended" {
        return Err(AppError::conflict("campaign_ended", "An ended campaign cannot change"));
    }
    req.check()?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "outreach_campaigns", ctx.id, id, seen).await?;
    sqlx::query("UPDATE outreach_campaigns SET data = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(seal_doc(&ctx.dek, "outreach_campaigns", id, &req))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(campaign_json(&st, &load_campaign(&st, &ctx, id).await?).await?))
}

async fn delete_campaign(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let c = load_campaign(&st, &ctx, id).await?;
    if c.status == "active" {
        return Err(AppError::conflict("campaign_active", "Pause or end the campaign first"));
    }
    sqlx::query("DELETE FROM outreach_campaigns WHERE id = $1").bind(id).execute(&st.db).await?;
    ctx.audit(&st.db, "outreach.campaign_deleted", json!({ "campaign": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TargetsIn {
    customer_ids: Vec<Uuid>,
    deal_ids: Vec<Uuid>,
}

/// Adds customers (directly, or through their deals). New targets start at the first step when the
/// campaign is active.
async fn add_targets(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<TargetsIn>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let c = load_campaign(&st, &ctx, id).await?;
    if c.status == "ended" {
        return Err(AppError::conflict("campaign_ended", "An ended campaign cannot change"));
    }
    if req.customer_ids.len() + req.deal_ids.len() > 1000 {
        return Err(AppError::field("customer_ids", "too_long"));
    }
    let mut pairs: Vec<(Uuid, Option<Uuid>)> = Vec::new();
    for cust in req.customer_ids {
        customers::load(&st.db, &ctx, cust).await.map_err(|_| AppError::field("customer_ids", "invalid"))?;
        pairs.push((cust, None));
    }
    for deal in req.deal_ids {
        let d = crm::deal_customer(&st, &ctx, deal).await.map_err(|_| AppError::field("deal_ids", "invalid"))?;
        pairs.push((d, Some(deal)));
    }
    let start = (c.status == "active").then(OffsetDateTime::now_utc);
    let mut tx = ctx.begin(&st.db).await?;
    let added = insert_targets(&mut tx, &ctx, id, &pairs, start).await?;
    tx.commit().await?;
    Ok(Json(json!({ "added": added, "targets": targets_json(&st, &ctx, id).await? })))
}

async fn insert_targets(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    campaign: Uuid,
    pairs: &[(Uuid, Option<Uuid>)],
    start: Option<OffsetDateTime>,
) -> AppResult<usize> {
    let mut added = 0;
    for (customer, deal) in pairs {
        let id = Uuid::now_v7();
        let r = sqlx::query(
            "INSERT INTO outreach_targets (id, campaign_id, company_id, customer_id, deal_id, thread, next_at, data) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (campaign_id, customer_id) DO NOTHING",
        )
        .bind(id)
        .bind(campaign)
        .bind(ctx.id)
        .bind(customer)
        .bind(deal)
        .bind(crypto::hex(&crypto::random_bytes::<12>()))
        .bind(start)
        .bind(seal_doc(&ctx.dek, "outreach_targets", id, &TargetData::default()))
        .execute(&mut *tx)
        .await?;
        added += r.rows_affected() as usize;
    }
    Ok(added)
}

#[derive(Deserialize)]
struct StatusIn {
    status: String,
}

/// Start, pause, resume or end. Starting adds the filter's customers and schedules every waiting
/// target; it needs the autonomous assistant (campaigns run while nobody is signed in).
async fn set_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<StatusIn>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let c = load_campaign(&st, &ctx, id).await?;
    v::check_seen(seen, c.updated_at)?;
    if !["active", "paused", "ended"].contains(&req.status.as_str()) || c.status == "ended" {
        return Err(AppError::field("status", "invalid"));
    }
    let mut overdue: Vec<(Uuid, Option<Uuid>)> = Vec::new();
    if req.status == "active" {
        let on: bool = sqlx::query_scalar("SELECT agent_enabled FROM companies WHERE id = $1")
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
        if !on {
            return Err(AppError::conflict(
                "agent_disabled",
                "Switch the autonomous assistant on first (Settings → Email)",
            ));
        }
        if let Some(days) = c.data.overdue_days {
            let today = invoices::today();
            overdue = invoices::load_all(&st, &ctx)
                .await?
                .into_iter()
                .filter(|s| {
                    let t = s.doc.totals();
                    s.kind == "invoice"
                        && s.imported.is_none()
                        && s.overdue(&t, today)
                        && s.doc.due_on(t.due, today).is_some_and(|d| (today - d).whole_days() >= i64::from(days))
                })
                .filter_map(|s| s.doc.input.customer_id.map(|c| (c, None)))
                .collect();
            overdue.sort();
            overdue.dedup();
        }
    }
    let mut tx = ctx.begin(&st.db).await?;
    let done = sqlx::query(
        "UPDATE outreach_campaigns SET status = $2, updated_at = now() \
         WHERE id = $1 AND ($3::timestamptz IS NULL OR updated_at = $3)",
    )
    .bind(id)
    .bind(&req.status)
    .bind(seen)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(v::record_changed());
    }
    if req.status == "active" {
        insert_targets(&mut tx, &ctx, id, &overdue, None).await?;
        sqlx::query(
            "UPDATE outreach_targets SET next_at = now() WHERE campaign_id = $1 AND state = 'pending' AND next_at IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "outreach.campaign_status", json!({ "campaign": id, "status": req.status })).await;
    Ok(Json(campaign_json(&st, &load_campaign(&st, &ctx, id).await?).await?))
}

struct Target {
    id: Uuid,
    campaign: Uuid,
    customer: Uuid,
    deal: Option<Uuid>,
    state: String,
    outcome: Option<String>,
    step: i32,
    touches: i32,
    attempts: i32,
    next_at: Option<OffsetDateTime>,
    last_error: Option<String>,
    thread: String,
    data: TargetData,
}

const TARGET_COLUMNS: &str = "id, campaign_id, customer_id, deal_id, state, outcome, step, touches, attempts, next_at, \
                              last_error, thread, data";

fn target_from(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Target> {
    let id: Uuid = r.get("id");
    Ok(Target {
        id,
        campaign: r.get("campaign_id"),
        customer: r.get("customer_id"),
        deal: r.get("deal_id"),
        state: r.get("state"),
        outcome: r.get("outcome"),
        step: r.get("step"),
        touches: r.get("touches"),
        attempts: r.get("attempts"),
        next_at: r.get("next_at"),
        last_error: r.get("last_error"),
        thread: r.get("thread"),
        data: open_doc(&ctx.dek, "outreach_targets", id, &r.get::<Vec<u8>, _>("data"))?,
    })
}

async fn load_target(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Target> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TARGET_COLUMNS} FROM outreach_targets WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    target_from(ctx, &r)
}

async fn targets_json(st: &AppState, ctx: &CompanyCtx, campaign: Uuid) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TARGET_COLUMNS} FROM outreach_targets WHERE campaign_id = $1 AND company_id = $2 ORDER BY id"
    )))
    .bind(campaign)
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let names = invoices::customer_map(st, ctx).await?;
    rows.iter()
        .map(|r| {
            let t = target_from(ctx, r)?;
            Ok(json!({
                "id": t.id, "customer_id": t.customer, "deal_id": t.deal,
                "customer_name": names.get(&t.customer).map(|c| c.data.name.clone()),
                "state": t.state, "outcome": t.outcome, "step": t.step, "touches": t.touches,
                "next_at": t.next_at.map(rfc3339), "last_error": t.last_error,
                "promised_date": t.data.promised_date, "summary": t.data.summary,
            }))
        })
        .collect()
}

fn message_json(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Value> {
    let id: Uuid = r.get("id");
    let d: MessageData = open_doc(&ctx.dek, "outreach_messages", id, &r.get::<Vec<u8>, _>("data"))?;
    let at: OffsetDateTime = r.get("created_at");
    Ok(json!({
        "id": id, "target_id": r.get::<Uuid, _>("target_id"), "direction": r.get::<String, _>("direction"),
        "channel": r.get::<String, _>("channel"), "status": r.get::<String, _>("status"), "step": r.get::<Option<i32>, _>("step"),
        "created_at": rfc3339(at), "to": d.to, "from": d.from, "subject": d.subject, "body": d.body,
        "outcome": d.outcome, "detail": d.detail, "call_id": d.call_id, "error": d.error,
    }))
}

/// One customer's conversation in a campaign: every draft, email, reply and call, oldest first.
async fn get_target(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    let t = load_target(&st, &ctx, id).await?;
    let rows = sqlx::query(
        "SELECT id, target_id, direction, channel, status, step, created_at, data FROM outreach_messages \
         WHERE target_id = $1 ORDER BY created_at, id",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let messages = rows.iter().map(|r| message_json(&ctx, r)).collect::<AppResult<Vec<_>>>()?;
    let customer = customers::load(&st.db, &ctx, t.customer).await?;
    Ok(Json(json!({
        "id": t.id, "campaign_id": t.campaign, "customer_id": t.customer, "customer_name": customer.data.name,
        "state": t.state, "outcome": t.outcome, "touches": t.touches, "next_at": t.next_at.map(rfc3339),
        "last_error": t.last_error, "promised_date": t.data.promised_date, "summary": t.data.summary,
        "contact": contact_json(&contact(&st, ctx.id, t.customer).await?), "messages": messages,
    })))
}

/// Drafts waiting for a person, across campaigns.
async fn approvals(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    session_only(&ctx)?;
    let rows = sqlx::query(
        "SELECT m.id, m.target_id, m.direction, m.channel, m.status, m.step, m.created_at, m.data, t.customer_id, t.campaign_id \
         FROM outreach_messages m JOIN outreach_targets t ON t.id = m.target_id \
         WHERE m.company_id = $1 AND m.status = 'draft' ORDER BY m.created_at LIMIT 200",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let names = invoices::customer_map(&st, &ctx).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let mut m = message_json(&ctx, r)?;
        let customer: Uuid = r.get("customer_id");
        let campaign = load_campaign(&st, &ctx, r.get("campaign_id")).await?;
        m["customer_name"] = json!(names.get(&customer).map(|c| c.data.name.clone()));
        m["campaign_id"] = json!(campaign.id);
        m["campaign_name"] = json!(campaign.data.name);
        out.push(m);
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApproveIn {
    subject: Option<String>,
    body: Option<String>,
}

struct Loaded {
    target: Uuid,
    channel: String,
    status: String,
    step: Option<i32>,
    data: MessageData,
}

async fn load_message(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Loaded> {
    let r = sqlx::query(
        "SELECT target_id, channel, status, step, data FROM outreach_messages WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let data = open_doc(&ctx.dek, "outreach_messages", id, &r.get::<Vec<u8>, _>("data"))?;
    Ok(Loaded {
        target: r.get("target_id"),
        channel: r.get("channel"),
        status: r.get("status"),
        step: r.get("step"),
        data,
    })
}

/// Campaigns send only while the autonomous assistant and AI are on.
async fn assistant_on(st: &AppState, company: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT agent_enabled AND ai_enabled FROM companies WHERE id = $1")
        .bind(company)
        .fetch_one(&st.db)
        .await?)
}

fn draft_outdated() -> AppError {
    AppError::conflict("draft_outdated", "This draft is out of date; a new one will be prepared")
}

/// A person approves a draft (optionally edited). It goes out now, or when the sending or calling
/// hours open, within the same guardrails.
async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ApproveIn>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Accountant)?;
    let Loaded { target: target_id, channel, status, step, data: mut d } = load_message(&st, &ctx, id).await?;
    if status != "draft" {
        return Err(AppError::conflict("already_decided", "This draft was already approved or skipped"));
    }
    // Emails only: a call goes out with the brief the reviewer saw.
    if channel == "email" {
        let mut e = Errors::default();
        if let Some(s) = req.subject.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            e.text("subject", &s, 1, 200);
            d.subject = Some(s);
        }
        if let Some(b) = req.body.map(|b| b.trim().to_string()).filter(|b| !b.is_empty()) {
            e.text("body", &b, 1, 20_000);
            d.body = ensure_footer(b);
        }
        e.finish()?;
    }
    let t = load_target(&st, &ctx, target_id).await?;
    let c = load_campaign(&st, &ctx, t.campaign).await?;
    if c.status != "active" {
        return Err(AppError::conflict("campaign_inactive", "Resume the campaign first"));
    }
    if !assistant_on(&st, ctx.id).await? {
        return Err(AppError::conflict(
            "agent_disabled",
            "Switch the autonomous assistant on first (Settings → Email)",
        ));
    }
    // A draft of an earlier step (the customer has moved on) never goes out.
    if step != Some(t.step) {
        sqlx::query("UPDATE outreach_messages SET status = 'skipped' WHERE id = $1 AND status = 'draft'")
            .bind(id)
            .execute(&st.db)
            .await?;
        return Err(draft_outdated());
    }
    let held = async {
        // Claimed while still a draft: a double click approves once.
        let mut tx = ctx.begin(&st.db).await?;
        let claimed = sqlx::query(
            "UPDATE outreach_messages SET status = 'approved', data = $3, decided_by = $2, decided_at = now() \
             WHERE id = $1 AND status = 'draft'",
        )
        .bind(id)
        .bind(ctx.auth.user_id)
        .bind(seal_doc(&ctx.dek, "outreach_messages", id, &d))
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() == 0 {
            return Err(AppError::conflict("already_decided", "This draft was already approved or skipped"));
        }
        // Due again with the approval: if the dispatch below defers (the assistant was switched off
        // meanwhile), the worker sends the approved message later instead of losing it.
        sqlx::query("UPDATE outreach_targets SET next_at = COALESCE(next_at, now()), updated_at = now() WHERE id = $1")
            .bind(target_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        ctx.audit(&st.db, "outreach.approved", json!({ "message": id, "channel": channel })).await;
        let now = OffsetDateTime::now_utc();
        if let Err(e) = dispatch(&st, &ctx, &c, &t, Pending { id, channel, data: d }, now).await {
            failed(&st, &ctx, &c, &t, &e, now).await?;
            return Err(e);
        }
        let status: String =
            sqlx::query_scalar("SELECT status FROM outreach_messages WHERE id = $1").bind(id).fetch_one(&st.db).await?;
        if status == "skipped" {
            return Err(draft_outdated()); // the customer's address or balance changed meanwhile
        }
        Ok::<_, AppError>(Json(json!({ "ok": true, "target": target_id, "status": status })))
    };
    crate::with_lease(&st.db, &format!("outreach-target:{target_id}"), held).await?.ok_or_else(|| {
        AppError::conflict("busy", "This customer is being contacted right now, try again in a moment")
    })?
}

/// A person skips a draft: nothing is sent and the target moves to its next step.
async fn skip(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Accountant)?;
    let Loaded { target: target_id, step, .. } = load_message(&st, &ctx, id).await?;
    let skipped = sqlx::query(
        "UPDATE outreach_messages SET status = 'skipped', decided_by = $2, decided_at = now() WHERE id = $1 AND status = 'draft'",
    )
    .bind(id)
    .bind(ctx.auth.user_id)
    .execute(&st.db)
    .await?;
    if skipped.rows_affected() == 0 {
        return Err(AppError::conflict("already_decided", "This draft was already approved or skipped"));
    }
    let t = load_target(&st, &ctx, target_id).await?;
    let c = load_campaign(&st, &ctx, t.campaign).await?;
    // Skipping an out-of-date draft does not skip the step the customer is on now.
    if step == Some(t.step) {
        advance(&st.db, &c, &t, OffsetDateTime::now_utc(), false).await?;
    }
    Ok(Json(json!({ "ok": true, "target": target_id })))
}

// ---------------------------------------------------------------------------
// Consent and do-not-contact
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Contact {
    /// The company's own list: never contact.
    pub do_not_contact: bool,
    /// The number is on the national Do Not Call Registry (DNCR): never call.
    pub dncr: bool,
    /// The customer asked for, or agreed to, calls.
    pub call_consent: bool,
    pub email_opt_out: bool,
    /// The customer declined on a call: TDRA forbids calling again.
    pub call_rejected: bool,
}

fn contact_json(c: &Contact) -> Value {
    serde_json::to_value(c).unwrap_or_default()
}

async fn contact(st: &AppState, company: Uuid, customer: Uuid) -> AppResult<Contact> {
    let r = sqlx::query(
        "SELECT do_not_contact, dncr, call_consent, email_opt_out, call_rejected FROM outreach_contacts \
         WHERE company_id = $1 AND customer_id = $2",
    )
    .bind(company)
    .bind(customer)
    .fetch_optional(&st.db)
    .await?;
    Ok(r.map(|r| Contact {
        do_not_contact: r.get("do_not_contact"),
        dncr: r.get("dncr"),
        call_consent: r.get("call_consent"),
        email_opt_out: r.get("email_opt_out"),
        call_rejected: r.get("call_rejected"),
    })
    .unwrap_or_default())
}

/// A change to some contact flags; the others keep their stored value (a stale form cannot undo a
/// newer opt-out).
#[derive(Deserialize, Default)]
#[serde(default)]
struct ContactPatch {
    do_not_contact: Option<bool>,
    dncr: Option<bool>,
    call_consent: Option<bool>,
    email_opt_out: Option<bool>,
    call_rejected: Option<bool>,
}

async fn save_contact(db: impl sqlx::PgExecutor<'_>, company: Uuid, customer: Uuid, c: &ContactPatch) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO outreach_contacts (company_id, customer_id, do_not_contact, dncr, call_consent, email_opt_out, call_rejected) \
         VALUES ($1, $2, COALESCE($3, false), COALESCE($4, false), COALESCE($5, false), COALESCE($6, false), COALESCE($7, false)) \
         ON CONFLICT (company_id, customer_id) DO UPDATE SET \
         do_not_contact = COALESCE($3, outreach_contacts.do_not_contact), dncr = COALESCE($4, outreach_contacts.dncr), \
         call_consent = COALESCE($5, outreach_contacts.call_consent), email_opt_out = COALESCE($6, outreach_contacts.email_opt_out), \
         call_rejected = COALESCE($7, outreach_contacts.call_rejected), updated_at = now()",
    )
    .bind(company)
    .bind(customer)
    .bind(c.do_not_contact)
    .bind(c.dncr)
    .bind(c.call_consent)
    .bind(c.email_opt_out)
    .bind(c.call_rejected)
    .execute(db)
    .await?;
    Ok(())
}

async fn get_contact(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    customers::load(&st.db, &ctx, customer).await?;
    Ok(Json(contact_json(&contact(&st, ctx.id, customer).await?)))
}

async fn put_contact(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
    Input(req): Input<ContactPatch>,
) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    customers::load(&st.db, &ctx, customer).await?;
    save_contact(&st.db, ctx.id, customer, &req).await?;
    ctx.audit(&st.db, "outreach.contact_updated", json!({ "customer": customer })).await;
    Ok(Json(contact_json(&contact(&st, ctx.id, customer).await?)))
}

// ---------------------------------------------------------------------------
// Calls (the calls module)
// ---------------------------------------------------------------------------

use crate::calls;

// ---------------------------------------------------------------------------
// The scheduler
// ---------------------------------------------------------------------------

/// What the guardrails allow for one touch now.
#[derive(Debug, PartialEq)]
pub enum Gate {
    Go,
    /// Not now: try again at this time (outside sending or calling hours, call limits).
    Later(OffsetDateTime),
    /// Never on this channel for this customer (the reason is recorded).
    Stop(&'static str),
}

/// The next moment the local hour is within `[from, until)`.
fn next_window(now: OffsetDateTime, from: u8, until: u8) -> Option<OffsetDateTime> {
    let local = now.to_offset(LOCAL);
    if (from..until).contains(&local.hour()) {
        return None;
    }
    let day = if local.hour() < from { local.date() } else { local.date().next_day()? };
    Some(day.with_hms(from, 0, 0).ok()?.assume_offset(LOCAL).to_offset(time::UtcOffset::UTC))
}

/// The rules for one touch, in code (docs/OUTREACH.md "Compliance"). `calls` are the times this
/// target was called before.
pub fn gate(
    c: &CampaignData,
    contact: &Contact,
    channel: &str,
    address: Option<&str>,
    calls: &[OffsetDateTime],
    touches: u32,
    now: OffsetDateTime,
) -> Gate {
    if c.end_date.as_deref().and_then(v::parse_date).is_some_and(|d| now.to_offset(LOCAL).date() > d) {
        return Gate::Stop("campaign_ended");
    }
    if touches >= c.max_touches {
        return Gate::Stop("max_touches");
    }
    if contact.do_not_contact {
        return Gate::Stop("do_not_contact");
    }
    if address.is_none_or(|a| a.trim().is_empty()) {
        return Gate::Stop(if channel == "call" { "no_phone" } else { "no_email" });
    }
    if channel == "email" {
        if contact.email_opt_out {
            return Gate::Stop("opted_out");
        }
        return next_window(now, c.send_from, c.send_until).map_or(Gate::Go, Gate::Later);
    }
    if contact.dncr {
        return Gate::Stop("dncr");
    }
    if contact.call_rejected {
        return Gate::Stop("call_rejected");
    }
    if let Some(at) = next_window(now, CALL_FROM, CALL_UNTIL) {
        return Gate::Later(at);
    }
    // At most one call a day and two a week (TDRA, unanswered calls).
    let day = calls.iter().filter(|t| now - **t < time::Duration::days(1)).max();
    if let Some(last) = day {
        return Gate::Later(*last + time::Duration::days(1));
    }
    let mut week: Vec<&OffsetDateTime> = calls.iter().filter(|t| now - **t < time::Duration::days(7)).collect();
    if week.len() >= 2 {
        week.sort();
        return Gate::Later(*week[0] + time::Duration::days(7));
    }
    Gate::Go
}

/// Every minute: active campaigns of companies with the assistant on and their automatic work not paused, one instance
/// per company.
pub async fn worker(st: AppState) {
    let mut life = st.work();
    while !crate::rest(&mut life, Duration::from_secs(60)).await {
        if st.cfg.agent.key.is_some()
            && let Some(Err(e)) = crate::round(work_round(&st, OffsetDateTime::now_utc())).await
        {
            tracing::warn!("outreach worker: {}", error_text(&e));
        }
    }
}

pub async fn work_round(st: &AppState, now: OffsetDateTime) -> AppResult<()> {
    let companies: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT c.company_id FROM outreach_campaigns c JOIN companies co ON co.id = c.company_id \
         WHERE c.status = 'active' AND co.agent_enabled AND NOT co.automation_paused",
    )
    .fetch_all(&st.db)
    .await?;
    for company in companies {
        if st.stopping() {
            break;
        }
        let round = async {
            match agent_ctx(st, company).await {
                Ok(ctx) => run_company(st, &ctx, now, false).await.map(|_| ()),
                Err(e) => Err(e),
            }
        };
        if let Some(Err(e)) = crate::with_lease(&st.db, &format!("outreach:{company}"), round).await? {
            tracing::warn!("outreach for {company}: {}", error_text(&e));
        }
    }
    Ok(())
}

/// A person asks for a round now ("Check replies now"): same work, with their session.
async fn run_now(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let round = run_company(&st, &ctx, OffsetDateTime::now_utc(), true);
    let done = crate::with_lease(&st.db, &format!("outreach:{}", ctx.id), round).await?;
    Ok(Json(done.ok_or_else(|| AppError::conflict("busy", "A round is already running"))??))
}

/// How long a round takes new targets: a step started before then (its AI call may take 180 s) ends before the round's
/// 10-minute lease does, so no second round starts beside it.
const ROUND_BUDGET: std::time::Duration = std::time::Duration::from_secs(6 * 60);

/// One round for a company: read the mailbox, collect call outcomes, run due steps.
pub async fn run_company(
    st: &AppState,
    ctx: &CompanyCtx,
    now: OffsetDateTime,
    force_mailbox: bool,
) -> AppResult<Value> {
    // The clock moves on during the round (drafting takes time): sending hours are checked against it.
    let started = std::time::Instant::now();
    let replies = poll_mailbox(st, ctx, now, force_mailbox).await.unwrap_or_else(|e| {
        tracing::warn!("outreach mailbox for {}: {}", ctx.id, error_text(&e));
        0
    });
    let calls = collect_calls(st, ctx).await?;
    // Replies are still read with the assistant off, or in a restored company nobody resumed; nothing is drafted or sent.
    if !assistant_on(st, ctx.id).await? || crate::registry::paused(&st.db, ctx.id).await? {
        return Ok(json!({ "replies": replies, "calls": calls, "steps": 0 }));
    }
    // Constant column names only (no input reaches this SQL).
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM outreach_targets t JOIN outreach_campaigns c ON c.id = t.campaign_id \
         WHERE t.company_id = $1 AND c.status = 'active' AND t.next_at <= $2 AND t.state IN ('pending', 'contacted', 'outcome') \
         ORDER BY t.next_at LIMIT 25",
        TARGET_COLUMNS.split(", ").map(|c| format!("t.{c}")).collect::<Vec<_>>().join(", ")
    )))
    .bind(ctx.id)
    .bind(now)
    .fetch_all(&st.db)
    .await?;
    let mut done = 0;
    for r in &rows {
        if started.elapsed() > ROUND_BUDGET {
            break; // the rest are still due: the next round takes them
        }
        let t = target_from(ctx, r)?;
        let one = async {
            let c = load_campaign(st, ctx, t.campaign).await?;
            if c.status != "active" {
                return Ok(false); // paused or ended since the round started
            }
            let now = now + started.elapsed();
            match step(st, ctx, &c, &t, now).await {
                Ok(()) => Ok(true),
                Err(e) => failed(st, ctx, &c, &t, &e, now).await.map(|_| false),
            }
        };
        // A person approving this customer's draft right now goes first.
        if let Some(stepped) = crate::with_lease(&st.db, &format!("outreach-target:{}", t.id), one).await? {
            done += usize::from(stepped?);
        }
    }
    Ok(json!({ "replies": replies, "calls": calls, "steps": done }))
}

fn error_code(e: &AppError) -> String {
    match e {
        AppError::Api { code, .. } => code.to_string(),
        AppError::Validation(_) => "validation_failed".into(),
        AppError::Internal(_) => "internal".into(),
    }
}

/// The phone or email a channel uses.
fn address(customer: &customers::Customer, channel: &str) -> Option<String> {
    let d = &customer.data;
    if channel == "call" { d.phone.clone() } else { d.email.clone() }
}

async fn call_times(st: &AppState, target: Uuid) -> AppResult<Vec<OffsetDateTime>> {
    Ok(sqlx::query_scalar(
        "SELECT created_at FROM outreach_messages WHERE target_id = $1 AND channel = 'call' \
         AND status IN ('placed', 'completed') AND created_at > now() - interval '8 days'",
    )
    .bind(target)
    .fetch_all(&st.db)
    .await?)
}

/// An approved email or call of a target's current step, not sent yet.
struct Pending {
    id: Uuid,
    channel: String,
    data: MessageData,
}

/// Runs the target's current step: an approved message goes out; otherwise the step is drafted and
/// sent (auto) or queued for approval.
async fn step(st: &AppState, ctx: &CompanyCtx, c: &Campaign, t: &Target, now: OffsetDateTime) -> AppResult<()> {
    let started = std::time::Instant::now();
    let Some(s) = c.data.steps.get(t.step as usize) else {
        return finish(st, t, None, "done").await;
    };
    let waiting = sqlx::query(
        "SELECT id, channel, status, data FROM outreach_messages WHERE target_id = $1 AND step = $2 \
         AND direction = 'out' AND status IN ('draft', 'approved', 'sending') ORDER BY created_at DESC LIMIT 1",
    )
    .bind(t.id)
    .bind(t.step)
    .fetch_optional(&st.db)
    .await?;
    if let Some(r) = waiting {
        let id: Uuid = r.get("id");
        let status: String = r.get("status");
        if status == "draft" {
            // Already waiting for a person (a resumed campaign must not draft the step twice).
            sqlx::query("UPDATE outreach_targets SET next_at = NULL, updated_at = now() WHERE id = $1")
                .bind(t.id)
                .execute(&st.db)
                .await?;
            return Ok(());
        }
        let mut data: MessageData = open_doc(&ctx.dek, "outreach_messages", id, &r.get::<Vec<u8>, _>("data"))?;
        if status == "sending" {
            // Interrupted while going out (a crash): it may have been sent, so it is never repeated.
            data.error = Some("unconfirmed".into());
            return settle(st, ctx, c, t, id, "sent", None, &data, now, true).await;
        }
        return dispatch(st, ctx, c, t, Pending { id, channel: r.get("channel"), data }, now).await;
    }
    let customer = customers::load(&st.db, ctx, t.customer).await?;
    let to = address(&customer, &s.channel);
    if !allowed(st, ctx, c, t, &s.channel, to.as_deref(), now).await? {
        return Ok(());
    }
    let facts = facts(st, ctx, &c.data, &customer, true).await?;
    // Collecting: nothing left to pay means the goal is reached (no reminder to a customer who paid).
    if c.data.goal == "collect_overdue" && facts["open_invoices"].as_array().is_none_or(|a| a.is_empty()) {
        return finish(st, t, Some("paid"), "done").await;
    }
    let d = if s.channel == "call" {
        MessageData { to, body: call_brief(&c.data), ..Default::default() }
    } else {
        let (subject, body) = draft(st, ctx, &c.data, &customer, &facts).await?;
        MessageData {
            to,
            subject: Some(subject),
            body: ensure_footer(body),
            basis: Some(basis(&facts)),
            ..Default::default()
        }
    };
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    if c.data.mode == "approve" {
        // The target waits for a person (the approvals queue).
        insert_message(&mut tx, ctx, id, t.id, "out", &s.channel, "draft", None, Some(t.step), &d).await?;
        sqlx::query("UPDATE outreach_targets SET next_at = NULL, last_error = NULL, updated_at = now() WHERE id = $1")
            .bind(t.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    insert_message(&mut tx, ctx, id, t.id, "out", &s.channel, "approved", None, Some(t.step), &d).await?;
    tx.commit().await?;
    let now = now + started.elapsed();
    dispatch(st, ctx, c, t, Pending { id, channel: s.channel.clone(), data: d }, now).await
}

/// What a collection email was written for: its open invoices, by number, amount due and payment link
/// (a link switched off or replaced since makes the draft out of date).
fn basis(facts: &Value) -> String {
    let open = facts["open_invoices"].as_array().into_iter().flatten();
    open.map(|i| format!("{}={}@{}", i["number"], i["amount_due"], i["payment_link"])).collect::<Vec<_>>().join(",")
}

/// The guardrails for a touch now. When they say no, the target is rescheduled (outside the hours),
/// moved to its next step (this channel is closed for the customer) or finished; `false` then.
async fn allowed(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &Campaign,
    t: &Target,
    channel: &str,
    to: Option<&str>,
    now: OffsetDateTime,
) -> AppResult<bool> {
    let contact = contact(st, ctx.id, t.customer).await?;
    let calls = if channel == "call" { call_times(st, t.id).await? } else { Vec::new() };
    match gate(&c.data, &contact, channel, to, &calls, t.touches as u32, now) {
        Gate::Go => return Ok(true),
        Gate::Later(at) => {
            sqlx::query("UPDATE outreach_targets SET next_at = $2, updated_at = now() WHERE id = $1")
                .bind(t.id)
                .bind(at)
                .execute(&st.db)
                .await?;
        }
        Gate::Stop(reason) => {
            sqlx::query("UPDATE outreach_messages SET status = 'skipped' WHERE target_id = $1 AND status IN ('draft', 'approved')")
                .bind(t.id)
                .execute(&st.db)
                .await?;
            if matches!(reason, "do_not_contact" | "opted_out" | "campaign_ended" | "max_touches") {
                finish(st, t, (reason == "opted_out").then_some("opt_out"), "done").await?;
            } else {
                advance(&st.db, c, t, now, false).await?;
            }
            sqlx::query("UPDATE outreach_targets SET last_error = $2 WHERE id = $1")
                .bind(t.id)
                .bind(reason)
                .execute(&st.db)
                .await?;
        }
    }
    Ok(false)
}

/// Sends an approved email or places an approved call, if the guardrails still allow it (a person may
/// approve hours after the draft). At most once: the message is claimed before it goes out.
async fn dispatch(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &Campaign,
    t: &Target,
    p: Pending,
    now: OffsetDateTime,
) -> AppResult<()> {
    // Checked at the moment of sending: the campaign may have been paused, or the assistant switched
    // off, while the round was drafting. The message waits.
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT c.status = 'active' AND co.agent_enabled AND co.ai_enabled FROM outreach_campaigns c \
         JOIN companies co ON co.id = c.company_id WHERE c.id = $1",
    )
    .bind(c.id)
    .fetch_optional(&st.db)
    .await?;
    if live != Some(true) {
        return Ok(());
    }
    // A draft is written for one address and one balance; a person may approve it days later.
    let customer = match customers::load(&st.db, ctx, t.customer).await {
        Ok(x) => Some(x),
        Err(AppError::Api { code: "not_found", .. }) => None,
        Err(e) => return Err(e),
    };
    let facts = match &customer {
        Some(cu) if c.data.goal == "collect_overdue" => Some(facts(st, ctx, &c.data, cu, false).await?),
        _ => None,
    };
    let stale = match (&customer, &facts) {
        (None, _) => Some("customer_deleted"),
        (Some(cu), _) if address(cu, &p.channel) != p.data.to => Some("recipient_changed"),
        (_, Some(f)) if f["open_invoices"].as_array().is_none_or(|a| a.is_empty()) => Some("paid"),
        (_, Some(f)) if p.data.basis.as_ref().is_some_and(|b| *b != basis(f)) => Some("balance_changed"),
        _ => None,
    };
    if let Some(reason) = stale {
        let mut d = p.data;
        d.error = Some(reason.into());
        update_message(st, ctx, p.id, "skipped", None, &d).await?;
        match reason {
            "paid" => finish(st, t, Some("paid"), "done").await?,
            "customer_deleted" => finish(st, t, None, "done").await?,
            // Drafted again with the new address or amounts at the next round.
            _ => {
                sqlx::query("UPDATE outreach_targets SET next_at = $2, updated_at = now() WHERE id = $1")
                    .bind(t.id)
                    .bind(now)
                    .execute(&st.db)
                    .await?;
            }
        }
        sqlx::query("UPDATE outreach_targets SET last_error = $2 WHERE id = $1")
            .bind(t.id)
            .bind(reason)
            .execute(&st.db)
            .await?;
        return Ok(());
    }
    if !allowed(st, ctx, c, t, &p.channel, p.data.to.as_deref(), now).await? {
        return Ok(());
    }
    let claimed = sqlx::query("UPDATE outreach_messages SET status = 'sending' WHERE id = $1 AND status = 'approved'")
        .bind(p.id)
        .execute(&st.db)
        .await?;
    if claimed.rows_affected() == 0 {
        return Ok(());
    }
    match (p.channel.as_str(), customer) {
        ("call", Some(customer)) => place(st, ctx, c, t, p, &customer, facts, now).await,
        _ => deliver(st, ctx, c, t, p, now).await,
    }
}

/// A failed step: retried with a back-off; after five attempts the target stops and admins hear of it.
async fn failed(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &Campaign,
    t: &Target,
    e: &AppError,
    now: OffsetDateTime,
) -> AppResult<()> {
    let attempts = t.attempts + 1;
    let next = (attempts < 5).then(|| now + time::Duration::minutes(15 * i64::from(attempts)));
    sqlx::query(
        "UPDATE outreach_targets SET attempts = $2, last_error = $3, next_at = $4, updated_at = now() WHERE id = $1",
    )
    .bind(t.id)
    .bind(attempts)
    .bind(error_code(e))
    .bind(next)
    .execute(&st.db)
    .await?;
    if next.is_none() {
        ctx.audit(&st.db, "outreach.failed", json!({ "campaign": c.id, "target": t.id, "error": error_code(e) })).await;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn insert_message(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    target: Uuid,
    direction: &str,
    channel: &str,
    status: &str,
    message_id: Option<&str>,
    step: Option<i32>,
    d: &MessageData,
) -> AppResult<bool> {
    let r = sqlx::query(
        "INSERT INTO outreach_messages (id, company_id, target_id, direction, channel, status, message_id, step, data) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT (company_id, message_id) DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(target)
    .bind(direction)
    .bind(channel)
    .bind(status)
    .bind(message_id)
    .bind(step)
    .bind(seal_doc(&ctx.dek, "outreach_messages", id, d))
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

async fn update_message(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    status: &str,
    message_id: Option<&str>,
    d: &MessageData,
) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    set_message(&mut tx, ctx, id, status, message_id, d).await?;
    tx.commit().await?;
    Ok(())
}

async fn set_message(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    status: &str,
    message_id: Option<&str>,
    d: &MessageData,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE outreach_messages SET status = $2, message_id = COALESCE($3, message_id), data = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(message_id)
    .bind(seal_doc(&ctx.dek, "outreach_messages", id, d))
    .execute(tx)
    .await?;
    Ok(())
}

/// A message's final status and the target's next step, in one transaction: a crash between the two
/// would leave the step due and send it again.
#[allow(clippy::too_many_arguments)]
async fn settle(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &Campaign,
    t: &Target,
    id: Uuid,
    status: &str,
    message_id: Option<&str>,
    d: &MessageData,
    now: OffsetDateTime,
    touched: bool,
) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    set_message(&mut tx, ctx, id, status, message_id, d).await?;
    advance(&mut *tx, c, t, now, touched).await?;
    tx.commit().await?;
    Ok(())
}

/// Moves to the next step after a touch (or a skipped one). Past the last step the target waits for a
/// reply if it was contacted, else it is done.
async fn advance<'e>(
    db: impl sqlx::PgExecutor<'e>,
    c: &Campaign,
    t: &Target,
    now: OffsetDateTime,
    touched: bool,
) -> AppResult<()> {
    let next = t.step + 1;
    let at = c.data.steps.get(next as usize).map(|s| now + time::Duration::days(i64::from(s.delay_days)));
    let contacted = touched || t.state == "contacted" || t.touches > 0;
    let state = match (contacted, at) {
        (true, _) => "contacted",
        (false, Some(_)) => "pending",
        (false, None) => "done",
    };
    sqlx::query(
        "UPDATE outreach_targets SET step = $2, touches = touches + $3, next_at = $4, state = $5, attempts = 0, \
         last_error = CASE WHEN $3 = 1 THEN NULL ELSE last_error END, updated_at = now() WHERE id = $1",
    )
    .bind(t.id)
    .bind(next)
    .bind(i32::from(touched))
    .bind(at)
    .bind(state)
    .execute(db)
    .await?;
    Ok(())
}

async fn finish(st: &AppState, t: &Target, outcome: Option<&str>, state: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE outreach_targets SET state = $2, outcome = COALESCE($3, outcome), next_at = NULL, updated_at = now() WHERE id = $1",
    )
    .bind(t.id)
    .bind(state)
    .bind(outcome)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// A domain for Message-IDs: the company's sender, else the instance sender.
async fn mail_domain(st: &AppState, ctx: &CompanyCtx) -> String {
    let from = crate::smtp::load(st, ctx).await.ok().flatten().map(|s| s.from_email.clone());
    from.or_else(|| Some(st.cfg.mail_from.clone()))
        .and_then(|f| f.rsplit('@').next().map(|d| d.trim_end_matches('>').trim().to_string()))
        .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .unwrap_or_else(|| "fiscenvo.invalid".into())
}

/// Sends a claimed email in the target's thread and moves the target along. A failure puts it back
/// to approved, for the retry.
async fn deliver(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &Campaign,
    t: &Target,
    p: Pending,
    now: OffsetDateTime,
) -> AppResult<()> {
    let mut d = p.data;
    let result = async {
        let mailer = crate::smtp::mailer(st, ctx)
            .await?
            .ok_or_else(|| AppError::conflict("email_disabled", "No email server is configured for this company"))?;
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT message_id FROM outreach_messages WHERE target_id = $1 AND direction = 'out' AND status = 'sent' \
             AND message_id IS NOT NULL ORDER BY created_at DESC LIMIT 1",
        )
        .bind(t.id)
        .fetch_optional(&st.db)
        .await?;
        let message_id = format!(
            "<outreach.{}.{}@{}>",
            t.thread,
            crypto::hex(&crypto::random_bytes::<8>()),
            mail_domain(st, ctx).await
        );
        // Replies go to the mailbox the assistant reads (when its login is an address).
        let reply_to = mailbox_load(st, ctx).await?.map(|m| m.username.clone()).filter(|u| v::is_email(u));
        let out = crate::mail::Outgoing {
            to: d.to.clone().into_iter().collect(),
            cc: Vec::new(),
            reply_to,
            from_name: Some(ctx.profile(&st.db).await?.display_name().to_string()),
            subject: d.subject.clone().unwrap_or_default(),
            body: d.body.clone(),
            attachments: Vec::new(),
        };
        match mailer.send_threaded(&out, &message_id, previous.as_deref()).await {
            Ok(()) => {}
            // It may have arrived: counted as sent, for the retry would write to the customer twice.
            Err(e) if e == crate::smtp::UNANSWERED => tracing::warn!("outreach email not confirmed by the mail server"),
            Err(e) => {
                tracing::warn!("outreach email failed: {}", e.chars().take(200).collect::<String>());
                return Err(AppError::new(StatusCode::BAD_GATEWAY, "email_failed", "The email could not be sent"));
            }
        }
        Ok::<_, AppError>(message_id)
    }
    .await;
    let message_id = match result {
        Ok(id) => id,
        Err(e) => {
            d.error = Some(error_code(&e));
            update_message(st, ctx, p.id, "approved", None, &d).await?;
            return Err(e);
        }
    };
    d.error = None;
    settle(st, ctx, c, t, p.id, "sent", Some(&message_id), &d, now, true).await?;
    let note = crm::NoteIn {
        customer_id: Some(t.customer),
        deal_id: t.deal,
        kind: Some("email".into()),
        text: format!("Outreach email sent ({}): {}", c.data.name, d.subject.unwrap_or_default()),
    };
    let _ = crm::insert_note(st, ctx, note).await; // the timeline entry is a convenience, not a condition
    ctx.audit(&st.db, "outreach.sent", json!({ "campaign": c.id, "target": t.id, "channel": "email" })).await;
    Ok(())
}

/// Places a claimed call through the calls module. If calls are not available the step is recorded
/// as failed (with the reason) and the sequence goes on.
#[allow(clippy::too_many_arguments)]
async fn place(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &Campaign,
    t: &Target,
    p: Pending,
    customer: &customers::Customer,
    facts: Option<Value>,
    now: OffsetDateTime,
) -> AppResult<()> {
    let facts = match facts {
        Some(f) => f,
        None => self::facts(st, ctx, &c.data, customer, false).await?,
    };
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let req = calls::CallRequest {
        customer_id: t.customer,
        phone: p.data.to.clone().unwrap_or_default(),
        // The brief the reviewer approved, not the campaign's goal as edited since.
        goal: p.data.body.strip_prefix(CALL_BRIEF).unwrap_or(&p.data.body).to_string(),
        // Campaign calls are recorded, and the opening says so (docs/OUTREACH.md "Compliance").
        context: json!({ "facts": facts, "disclosure": disclosure_call(&company), "tone": c.data.tone, "record": true }),
        // "auto" starts in English; the model switches when the customer speaks another language.
        language: if c.data.language == "ar" { "ar".into() } else { "en".into() },
        ui_language: if c.data.language == "ar" { "ar".into() } else { "en".into() },
        campaign_target: Some(t.id),
    };
    let mut d = p.data;
    match calls::place_call(st, ctx.clone(), req).await {
        Ok(call) => {
            d.call_id = Some(call);
            settle(st, ctx, c, t, p.id, "placed", None, &d, now, true).await?;
            ctx.audit(&st.db, "outreach.sent", json!({ "campaign": c.id, "target": t.id, "channel": "call" })).await;
        }
        Err(e) => {
            d.error = Some(error_code(&e));
            settle(st, ctx, c, t, p.id, "failed", None, &d, now, false).await?;
            sqlx::query("UPDATE outreach_targets SET last_error = $2 WHERE id = $1")
                .bind(t.id)
                .bind(error_code(&e))
                .execute(&st.db)
                .await?;
        }
    }
    Ok(())
}

/// Outcomes of placed calls, from the calls module.
async fn collect_calls(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let rows = sqlx::query(
        "SELECT id, target_id, data FROM outreach_messages WHERE company_id = $1 AND channel = 'call' AND status = 'placed'",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for r in rows {
        let id: Uuid = r.get("id");
        let mut d: MessageData = open_doc(&ctx.dek, "outreach_messages", id, &r.get::<Vec<u8>, _>("data"))?;
        let Some(call) = d.call_id else { continue };
        let Some((outcome, s)) = calls::outcome(st, ctx, call).await? else { continue };
        // The date the person agreed on the call, so the follow-up waits for it.
        let detail = json!({ "summary": s.summary, "date": s.promised_date });
        d.outcome = Some(outcome.clone());
        d.detail = Some(detail.clone());
        let mapped = call_outcome(&outcome);
        let t = load_target(st, ctx, r.get("target_id")).await?;
        let mut tx = ctx.begin(&st.db).await?;
        let claimed = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM outreach_messages WHERE id=$1 AND company_id=$2 AND status='placed' FOR UPDATE",
        )
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?;
        if claimed.is_none() {
            continue;
        }
        set_message(&mut tx, ctx, id, "completed", None, &d).await?;
        if let Some(result) = mapped {
            suppress(&mut tx, ctx, &t, result, &detail, "call").await?;
        }
        tx.commit().await?;
        n += 1;
        // Nobody reached (no answer, busy, voicemail, …): the sequence goes on as scheduled.
        let Some(mapped) = mapped else { continue };
        let c = load_campaign(st, ctx, t.campaign).await?;
        apply_outcome(st, ctx, &c, &t, mapped, &detail, "call").await?;
    }
    Ok(n)
}

/// A call's outcome (calls module) in campaign terms; `None` when nobody was reached.
fn call_outcome(o: &str) -> Option<&'static str> {
    Some(match o {
        "promise_to_pay" => "promised",
        "paid" => "paid",
        "dispute" | "callback" => "escalate_to_human",
        "wrong_person" => "wrong_contact",
        "not_interested" => "not_interested",
        "opt_out" => "opt_out",
        "reached" | "other" => "other",
        _ => return None, // voicemail, no_answer, busy, canceled, failed, no_conversation, completed
    })
}

// ---------------------------------------------------------------------------
// Drafting (AI, from the books only)
// ---------------------------------------------------------------------------

fn goal_text(c: &CampaignData) -> String {
    let base = match c.goal.as_str() {
        "collect_overdue" => {
            "Collect the overdue payment: remind politely, state the open invoices exactly, offer the payment link."
        }
        "book_meeting" => "Book a meeting: propose a short call or visit and ask for a convenient time.",
        "renew_contract" => "Renew the contract: remind of the end date and invite the customer to renew.",
        "qualify_lead" => "Qualify the lead: learn whether they have a need, a budget and a timeline.",
        "re_engage" => "Re-engage a customer who has not bought for a while: offer help, no pressure.",
        _ => "",
    };
    match &c.goal_text {
        Some(g) if base.is_empty() => g.clone(),
        Some(g) => format!("{base} {g}"),
        None => base.into(),
    }
}

const CALL_BRIEF: &str = "Call: ";

fn call_brief(c: &CampaignData) -> String {
    format!("{CALL_BRIEF}{}", goal_text(c))
}

/// Facts the assistant may use, and nothing else: the customer, their open invoices (with payment
/// links) and their last invoice date. Internal notes never reach a draft.
/// The books' facts for a draft. `links`: create missing payment links (drafting); a send-time check
/// reads only, so it never replaces a link the draft already quotes.
async fn facts(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &CampaignData,
    customer: &customers::Customer,
    links: bool,
) -> AppResult<Value> {
    let today = invoices::today();
    let mut open = Vec::new();
    let mut last: Option<String> = None;
    // The assistant works with the access of the member who switched it on: without sales, no invoices; without
    // full sales, no new payment links (as `payments/link`).
    let all = if ctx.reaches(Area::Sales, false) { invoices::load_all(st, ctx).await? } else { Vec::new() };
    let links = links && ctx.reaches(Area::Sales, true);
    for mut s in all {
        if s.kind != "invoice" || !s.issued() || s.doc.input.customer_id != Some(customer.id) {
            continue;
        }
        last = last.max(Some(s.doc.input.issue_date.clone()));
        let t = s.doc.totals();
        if t.due <= rust_decimal::Decimal::ZERO {
            continue;
        }
        // A payment link for an overdue invoice, when online payments are set up (best effort).
        if links && c.goal == "collect_overdue" && s.doc.online_payment.as_ref().is_none_or(|p| !p.asks(t.due)) {
            if let Ok(updated) = crate::payments::create_for(st, ctx, s.id).await {
                s = updated;
            }
        }
        let t = s.doc.totals();
        open.push(json!({
            "number": s.number, "issue_date": s.doc.input.issue_date,
            "due_date": s.doc.due_on(t.due, today).map(|d| d.to_string()),
            "currency": s.doc.input.currency, "amount_due": t.due.to_string(), "overdue": s.overdue(&t, today),
            "payment_link": s.doc.online_payment.as_ref().filter(|p| p.asks(t.due)).map(|p| p.url.clone()),
        }));
    }
    Ok(json!({
        "customer": { "name": customer.data.name, "legal_name": customer.data.legal_name },
        "open_invoices": open, "last_invoice_date": last, "today": today.to_string(),
    }))
}

fn language_of(c: &CampaignData, customer: &customers::Customer) -> &'static str {
    match c.language.as_str() {
        "ar" => "Arabic",
        "en" => "English",
        _ if customer.data.legal_name_ar.is_some() && customer.data.address.country == "AE" => {
            "English (the customer may reply in Arabic; then use Arabic)"
        }
        _ => "English",
    }
}

/// Subject and body for one email, from the facts only. The disclosure and opt-out are added by code.
pub async fn draft(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &CampaignData,
    customer: &customers::Customer,
    facts: &Value,
) -> AppResult<(String, String)> {
    let settings = ai::load(st, ctx).await?;
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let system = format!(
        "You write one business email for {company} to a customer. Goal: {goal}\n\
         Rules: use only the facts given (names, invoice numbers, amounts, dates, links) and never invent any; \
         if a fact is missing, do not mention it. Tone: {tone}. Language: {lang}. Plain text, no markdown, \
         at most 180 words, a clear subject under 90 characters. Sign as {signature}. Do not add a footer: \
         the disclosure and unsubscribe line are added automatically.",
        goal = goal_text(c),
        tone = c.tone,
        lang = language_of(c, customer),
        signature = c.signature.clone().unwrap_or_else(|| company.clone()),
    );
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["subject", "body"],
        "properties": { "subject": { "type": "string" }, "body": { "type": "string" } }
    });
    let v = ai::json_call(
        st,
        ctx,
        &settings,
        "outreach_draft",
        &system,
        vec![Part::Text(format!("Facts: {facts}"))],
        schema,
    )
    .await?;
    let subject: String = v["subject"].as_str().unwrap_or_default().trim().chars().take(200).collect();
    let body: String = v["body"].as_str().unwrap_or_default().trim().chars().take(20_000).collect();
    if subject.is_empty() || body.is_empty() {
        return Err(ai::ai_error("The model returned an empty draft"));
    }
    Ok((subject, body))
}

const FOOTER: &str = "This message was prepared with an AI assistant and reviewed under our policies. \
Reply \"unsubscribe\" and we will not email you again.\n\
أُعدّت هذه الرسالة بمساعدة الذكاء الاصطناعي. للتوقف عن تلقي هذه الرسائل، ردّ بكلمة \"إلغاء الاشتراك\".";

/// Every outreach email says it was prepared with AI and how to stop the emails (in English and
/// Arabic), whatever the model or a person wrote above it: the whole footer, word for word.
pub fn ensure_footer(body: String) -> String {
    if body.contains(FOOTER) {
        return body;
    }
    format!("{body}\n\n—\n{FOOTER}")
}

fn disclosure_call(company: &str) -> String {
    format!(
        "Start by saying you are an AI assistant calling on behalf of {company}, that the call is recorded, and ask \
         whether it is a good time. If the customer says no or asks not to be called, apologise and end the call."
    )
}

// ---------------------------------------------------------------------------
// Replies
// ---------------------------------------------------------------------------

/// What a reply says, read by the AI (or by the rules for opt-outs, bounces and auto-replies).
pub async fn classify(st: &AppState, ctx: &CompanyCtx, c: &CampaignData, reply: &str) -> AppResult<Value> {
    let settings = ai::load(st, ctx).await?;
    let system = format!(
        "You read a customer's reply to a business email. The email's goal: {goal}\n\
         Classify the reply as one of: {outcomes}, or \"other\". \"promised\": they promise to pay or act by a date \
         (give it as YYYY-MM-DD; today is {today}). \"meeting\": they accept or propose a meeting (give the date if \
         any). \"escalate_to_human\": a complaint, a dispute, a legal matter, or a question you cannot answer from \
         the email. \"opt_out\": they ask not to be contacted. Summarise the reply in one sentence in English.",
        goal = goal_text(c),
        outcomes = OUTCOMES.join(", "),
        today = invoices::today(),
    );
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["outcome", "date", "amount", "summary"],
        "properties": {
            "outcome": { "type": "string", "enum": OUTCOMES.iter().copied().chain(["other"]).collect::<Vec<_>>() },
            "date": ai::nullable("A date the reply gives (YYYY-MM-DD), else null"),
            "amount": ai::nullable("An amount the reply gives, as a plain decimal, else null"),
            "summary": { "type": "string" }
        }
    });
    let text: String = reply.chars().take(8000).collect();
    ai::json_call(st, ctx, &settings, "outreach_classify", &system, vec![Part::Text(text)], schema).await
}

/// The text a person wrote: the plain part (else the HTML without tags), without the quoted thread.
pub(crate) fn reply_text(m: &mail_parser::Message) -> String {
    let body = m
        .body_text(0)
        .map(|t| t.to_string())
        .or_else(|| m.body_html(0).map(|h| crate::crm_import::plain(&h)))
        .unwrap_or_default();
    strip_quoted(&body)
}

/// Cuts the quoted earlier messages a mail client appends.
pub fn strip_quoted(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        let marker = l.starts_with('>')
            || l.starts_with("-----Original Message")
            || l.starts_with("________________________________")
            || (l.starts_with("On ") && l.ends_with("wrote:"))
            || (l.starts_with("في ") && l.ends_with("كتب:"))
            || l.starts_with("From:") && !kept.is_empty();
        if marker {
            break;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_string()
}

pub fn is_opt_out(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.trim() == "stop" || OPT_OUT.iter().any(|p| lower.contains(p))
}

pub(crate) fn is_bounce(m: &mail_parser::Message) -> bool {
    let from = m.from().and_then(|f| f.first()).and_then(|a| a.address()).unwrap_or_default().to_ascii_lowercase();
    let report = m.content_type().is_some_and(|ct| {
        ct.ctype().eq_ignore_ascii_case("multipart") && ct.subtype().is_some_and(|s| s.eq_ignore_ascii_case("report"))
    });
    report || from.starts_with("mailer-daemon@") || from.starts_with("postmaster@")
}

pub(crate) fn is_auto_reply(m: &mail_parser::Message) -> bool {
    let auto = m.header_raw("Auto-Submitted").is_some_and(|v| !v.trim().eq_ignore_ascii_case("no"));
    let subject = m.subject().unwrap_or_default().to_ascii_lowercase();
    auto || m.header_raw("X-Autoreply").is_some()
        || subject.starts_with("automatic reply")
        || subject.contains("out of office")
}

/// Reads new mail from the company mailbox (every five minutes, or now when a person asks) and
/// handles the replies to outreach threads. Returns how many replies were handled.
async fn poll_mailbox(st: &AppState, ctx: &CompanyCtx, now: OffsetDateTime, force: bool) -> AppResult<usize> {
    let Some(m) = mailbox_load(st, ctx).await? else { return Ok(0) };
    let state: Option<(Option<i64>, i64, Option<OffsetDateTime>)> =
        sqlx::query_as("SELECT uid_validity, last_uid, checked_at FROM outreach_mailbox_state WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    if !force && state.as_ref().and_then(|s| s.2).is_some_and(|at| now - at < time::Duration::minutes(5)) {
        return Ok(0);
    }
    let last = state.as_ref().and_then(|(v, u, _)| v.map(|v| (v as u64, *u as u64)));
    let fetched = imap_fetch(&st.cfg, &m, last, 100).await.map_err(imap_error)?;
    let mut handled = 0;
    let mut highest = match last {
        Some((v, u)) if v == fetched.uid_validity => u,
        _ => 0,
    };
    for (uid, raw) in &fetched.messages {
        highest = highest.max(*uid);
        if handle_reply(st, ctx, raw).await? {
            handled += 1;
        }
    }
    // Saved only while the mailbox is still the one read: settings changed meanwhile reset the
    // position (mailbox_put), and an old poll must not write the old folder's UID back. The row lock
    // orders this against that change.
    let mut tx = crate::db::begin(&st.db).await?;
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT imap_enc FROM companies WHERE id = $1 FOR SHARE")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    let still = enc
        .and_then(|d| open_doc::<MailboxSettings>(&ctx.dek, IMAP_AAD, ctx.id, &d).ok())
        .is_some_and(|c| same_mailbox(&c, &m));
    if still {
        sqlx::query(
            "INSERT INTO outreach_mailbox_state (company_id, uid_validity, last_uid, checked_at) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (company_id) DO UPDATE SET uid_validity = $2, last_uid = $3, checked_at = $4",
        )
        .bind(ctx.id)
        .bind(fetched.uid_validity as i64)
        .bind(highest as i64)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(handled)
}

/// One fetched message: matched to an outreach thread by In-Reply-To / References, stored once
/// (sealed), then read. `false` when it is not a reply to outreach (or was seen before).
pub async fn handle_reply(st: &AppState, ctx: &CompanyCtx, raw: &[u8]) -> AppResult<bool> {
    let Some(m) = mail_parser::MessageParser::default().parse(raw) else { return Ok(false) };
    let mut refs: Vec<String> = Vec::new();
    for h in [m.in_reply_to(), m.references()] {
        refs.extend(h.as_text_list().unwrap_or_default().iter().map(|r| format!("<{}>", r.trim_matches(['<', '>']))));
    }
    // Bounces quote our Message-ID in the body rather than the headers.
    let text_all = String::from_utf8_lossy(raw);
    if is_bounce(&m) {
        for part in text_all.split(['<', '>']).filter(|p| p.starts_with("outreach.")) {
            refs.push(format!("<{part}>"));
        }
    }
    if refs.is_empty() {
        return Ok(false);
    }
    let target: Option<Uuid> = sqlx::query_scalar(
        "SELECT target_id FROM outreach_messages WHERE company_id = $1 AND direction = 'out' AND message_id = ANY($2) LIMIT 1",
    )
    .bind(ctx.id)
    .bind(&refs)
    .fetch_optional(&st.db)
    .await?;
    let Some(target) = target else { return Ok(false) };
    let own_id = m.message_id().map(|id| format!("<{}>", id.trim_matches(['<', '>'])));
    let text = reply_text(&m);
    let from = m.from().and_then(|f| f.first()).and_then(|a| a.address()).map(str::to_string);
    let mut d = MessageData {
        from,
        subject: m.subject().map(str::to_string),
        body: text.chars().take(20_000).collect(),
        ..Default::default()
    };
    let t = load_target(st, ctx, target).await?;
    let c = load_campaign(st, ctx, t.campaign).await?;
    let id = Uuid::now_v7();
    let (status, outcome, detail) = if is_bounce(&m) {
        ("bounce", Some("wrong_contact".to_string()), json!({ "summary": "The email bounced." }))
    } else if is_auto_reply(&m) {
        ("auto_reply", None, json!({}))
    } else if is_opt_out(&text) {
        ("received", Some("opt_out".to_string()), json!({ "summary": "Asked not to be contacted." }))
    } else if raw.len() >= FETCH_MAX {
        // Only its first part was fetched (a large attachment may come before the text): a person
        // reads it, so a request not to be contacted further on is never missed.
        let summary = "The reply is too large to read automatically; read it in the mailbox.";
        ("received", Some("escalate_to_human".to_string()), json!({ "summary": summary }))
    } else {
        // A reply the model cannot read goes to a person (not retried forever).
        let v = classify(st, ctx, &c.data, &text).await.unwrap_or_else(|e| {
            tracing::warn!("outreach reply classification failed: {}", error_code(&e));
            json!({ "outcome": "other", "summary": "" })
        });
        let o = v["outcome"].as_str().filter(|o| OUTCOMES.contains(o)).map(str::to_string);
        ("received", o.or(Some("other".into())), v)
    };
    d.outcome = outcome.clone();
    d.detail = Some(detail.clone());
    let mut tx = ctx.begin(&st.db).await?;
    if !insert_message(&mut tx, ctx, id, target, "in", "email", status, own_id.as_deref(), None, &d).await? {
        return Ok(false); // seen before
    }
    if let Some(o) = &outcome {
        suppress(&mut tx, ctx, &t, o, &detail, "email").await?;
    }
    tx.commit().await?;
    if let Some(o) = outcome {
        apply_outcome(st, ctx, &c, &t, &o, &detail, "email").await?;
    }
    Ok(true)
}

fn stop_contact(outcome: &str, channel: &str) -> Option<ContactPatch> {
    match (channel, outcome) {
        ("email", "opt_out") => {
            Some(ContactPatch { email_opt_out: Some(true), do_not_contact: Some(true), ..Default::default() })
        }
        ("call", "not_interested" | "opt_out") => {
            Some(ContactPatch { call_rejected: Some(true), ..Default::default() })
        }
        _ => None,
    }
}

/// A refusal must take effect before the reply ID or completed call can suppress a retry.
async fn suppress(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    t: &Target,
    outcome: &str,
    detail: &Value,
    channel: &str,
) -> AppResult<()> {
    if let Some(stop) = stop_contact(outcome, channel) {
        save_contact(&mut *tx, ctx.id, t.customer, &stop).await?;
        let mut data = t.data.clone();
        data.summary = detail["summary"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        save_outcome(tx, ctx, t, "done", outcome, None, &data).await?;
    }
    Ok(())
}

async fn save_outcome(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    t: &Target,
    state: &str,
    outcome: &str,
    next_at: Option<OffsetDateTime>,
    data: &TargetData,
) -> AppResult<()> {
    // Drafts written before the reply are out of date.
    sqlx::query(
        "UPDATE outreach_messages SET status = 'skipped' WHERE target_id = $1 AND status IN ('draft', 'approved')",
    )
    .bind(t.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE outreach_targets SET state = $2, outcome = $3, next_at = $4, data = $5, updated_at = now() WHERE id = $1",
    )
    .bind(t.id)
    .bind(state)
    .bind((outcome != "other").then_some(outcome))
    .bind(next_at)
    .bind(seal_doc(&ctx.dek, "outreach_targets", t.id, data))
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Moves the customer along after a reply or a call: the target's state, the deal stage and tasks,
/// and a line on the CRM timeline.
async fn apply_outcome(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &Campaign,
    t: &Target,
    outcome: &str,
    detail: &Value,
    channel: &str,
) -> AppResult<()> {
    let summary = detail["summary"].as_str().unwrap_or_default().to_string();
    let date = detail["date"].as_str().filter(|d| v::parse_date(d).is_some()).map(str::to_string);
    let mut data = t.data.clone();
    data.summary = Some(summary.clone()).filter(|s| !s.is_empty());
    let customer = customers::load(&st.db, ctx, t.customer).await?;
    let name = customer.data.name.clone();
    // Tasks go to the person who switched the assistant on (or who ran the round).
    let task = |title: String, due: Option<String>| {
        let req = crm::TaskIn {
            title,
            notes: Some(format!("{}: {summary}", c.data.name)),
            due_date: due,
            due_at: None,
            assignee_id: None,
            customer_id: Some(t.customer),
            deal_id: t.deal,
            ..Default::default()
        };
        async move {
            let _ = crm::insert_task(st, ctx, req).await;
        }
    };
    let (state, next_at) = match outcome {
        "promised" => {
            data.promised_date = date.clone();
            let promised = date.as_deref().and_then(v::parse_date);
            let follow =
                Some(promised.and_then(|d| d.next_day()).unwrap_or(invoices::today() + time::Duration::days(7)));
            task(format!("Check {name}'s promised payment"), follow.map(|d| d.to_string())).await;
            // The sequence pauses until the day after the promise, then follows up if still unpaid.
            let at =
                follow.and_then(|d| d.with_hms(9, 0, 0).ok()).map(|d| d.assume_offset(LOCAL).to_offset(UtcOffset::UTC));
            ("outcome", at)
        }
        "paid" => {
            task(format!("Confirm the payment {name} reports"), None).await;
            ("done", None)
        }
        "meeting" | "interested" => {
            let title =
                if outcome == "meeting" { format!("Meeting with {name}") } else { format!("Follow up with {name}") };
            task(title, date.clone()).await;
            if let Some(deal) = t.deal {
                let _ = crm::move_after_outcome(st, ctx, deal, true).await;
            }
            ("done", None)
        }
        "not_interested" => {
            if let Some(deal) = t.deal {
                let _ = crm::move_after_outcome(st, ctx, deal, false).await;
            }
            ("done", None)
        }
        "wrong_contact" => {
            task(format!("Find the right contact at {name}"), None).await;
            ("done", None)
        }
        "escalate_to_human" => {
            task(format!("Reply to {name} in person"), None).await;
            ctx.audit(&st.db, "outreach.escalated", json!({ "campaign": c.id, "target": t.id })).await;
            ("done", None)
        }
        "opt_out" => ("done", None),
        _ => {
            let title =
                if channel == "call" { format!("Review the call with {name}") } else { format!("Read {name}'s reply") };
            task(title, None).await;
            ("replied", None)
        }
    };
    if stop_contact(outcome, channel).is_none() {
        let mut tx = ctx.begin(&st.db).await?;
        save_outcome(&mut tx, ctx, t, state, outcome, next_at, &data).await?;
        tx.commit().await?;
    }
    let note = crm::NoteIn {
        customer_id: Some(t.customer),
        deal_id: t.deal,
        kind: Some(if channel == "call" { "call" } else { "email" }.into()),
        text: format!("{} ({}): {outcome}. {summary}", if channel == "call" { "Call" } else { "Reply" }, c.data.name),
    };
    let _ = crm::insert_note(st, ctx, note).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn campaign() -> CampaignData {
        CampaignData { name: "Overdue".into(), max_touches: 5, ..Default::default() }
    }

    #[test]
    fn email_waits_for_sending_hours() {
        let c = campaign();
        let contact = Contact::default();
        // 22:00 UAE time is 18:00 UTC: the next window opens at 08:00 UAE (04:00 UTC) the next day.
        let late = datetime!(2026-12-10 18:00 UTC);
        assert_eq!(
            gate(&c, &contact, "email", Some("a@b.ae"), &[], 0, late),
            Gate::Later(datetime!(2026-12-11 4:00 UTC))
        );
        assert_eq!(gate(&c, &contact, "email", Some("a@b.ae"), &[], 0, datetime!(2026-12-10 8:00 UTC)), Gate::Go);
    }

    #[test]
    fn calls_follow_the_telemarketing_rules() {
        let c = campaign();
        let ok = Contact::default();
        let noon = datetime!(2026-12-10 8:00 UTC); // 12:00 UAE
        assert_eq!(gate(&c, &ok, "call", Some("+971500000000"), &[], 0, noon), Gate::Go);
        // 19:00 UAE: after hours, next day 09:00.
        assert_eq!(
            gate(&c, &ok, "call", Some("+971500000000"), &[], 0, datetime!(2026-12-10 15:00 UTC)),
            Gate::Later(datetime!(2026-12-11 5:00 UTC))
        );
        let dncr = Contact { dncr: true, ..Default::default() };
        assert_eq!(gate(&c, &dncr, "call", Some("+971500000000"), &[], 0, noon), Gate::Stop("dncr"));
        let rejected = Contact { call_rejected: true, ..Default::default() };
        assert_eq!(gate(&c, &rejected, "call", Some("+971500000000"), &[], 0, noon), Gate::Stop("call_rejected"));
        // Once a day, twice a week.
        let earlier = [datetime!(2026-12-10 6:00 UTC)];
        assert_eq!(
            gate(&c, &ok, "call", Some("+9715"), &earlier, 0, noon),
            Gate::Later(datetime!(2026-12-11 6:00 UTC))
        );
        let twice = [datetime!(2026-12-07 6:00 UTC), datetime!(2026-12-08 6:00 UTC)];
        assert_eq!(gate(&c, &ok, "call", Some("+9715"), &twice, 0, noon), Gate::Later(datetime!(2026-12-14 6:00 UTC)));
        assert_eq!(gate(&c, &ok, "call", None, &[], 0, noon), Gate::Stop("no_phone"));
    }

    #[test]
    fn limits_and_lists_stop_everything() {
        let c = campaign();
        let now = datetime!(2026-12-10 8:00 UTC);
        assert_eq!(gate(&c, &Contact::default(), "email", Some("a@b.ae"), &[], 5, now), Gate::Stop("max_touches"));
        let dnc = Contact { do_not_contact: true, ..Default::default() };
        assert_eq!(gate(&c, &dnc, "email", Some("a@b.ae"), &[], 0, now), Gate::Stop("do_not_contact"));
        let ended = CampaignData { end_date: Some("2026-12-01".into()), ..campaign() };
        assert_eq!(
            gate(&ended, &Contact::default(), "email", Some("a@b.ae"), &[], 0, now),
            Gate::Stop("campaign_ended")
        );
    }

    #[test]
    fn replies_lose_the_quoted_thread_and_opt_outs_are_seen() {
        let text = "Paid today, thanks.\n\nOn Tue, 10 Dec 2026, Falcon <billing@falcon.ae> wrote:\n> Dear Omar";
        assert_eq!(strip_quoted(text), "Paid today, thanks.");
        assert!(is_opt_out("Please UNSUBSCRIBE me"));
        assert!(is_opt_out("stop"));
        assert!(is_opt_out("أرجو إلغاء الاشتراك"));
        assert!(!is_opt_out("We will pay next week"));
        let footed = ensure_footer("Hello".into());
        assert!(footed.contains("unsubscribe") && footed.contains("الذكاء الاصطناعي"));
        assert_eq!(ensure_footer(footed.clone()), footed, "the footer is added once");
        // A reviewer who keeps the disclosure but deletes the opt-out line gets the whole footer back.
        let cut = "Hello\n\nThis message was prepared with an AI assistant.".to_string();
        assert!(ensure_footer(cut).ends_with(FOOTER));
    }

    #[test]
    fn phone_outcomes_read_in_campaign_terms() {
        assert_eq!(call_outcome("promise_to_pay"), Some("promised"));
        assert_eq!(call_outcome("wrong_person"), Some("wrong_contact"));
        assert_eq!(call_outcome("dispute"), Some("escalate_to_human"));
        for nobody in ["no_answer", "busy", "voicemail", "canceled", "failed", "no_conversation", "completed"] {
            assert_eq!(call_outcome(nobody), None, "{nobody}: the sequence goes on");
        }
    }

    #[test]
    fn imap_strings_cannot_inject_commands() {
        assert_eq!(quoted("a\"b\\c").unwrap(), "\"a\\\"b\\\\c\"");
        assert!(quoted("x\r\nA2 DELETE").is_err());
    }

    #[tokio::test]
    async fn imap_empty_lines_count_against_the_command_cap() {
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let flood = "\r\n".repeat(COMMAND_MAX / 40);
            let _ = server.write_all(format!("{flood}A001 OK\r\n").as_bytes()).await;
        });
        let mut c = Imap { io: BufReader::new(client), tag: 0 };
        assert_eq!(c.command("NOOP", "protocol").await.err(), Some("too_large"));
    }
}
