//! The assistant in Telegram and WhatsApp (docs/MESSENGERS.md).
//!
//! A bot must answer when a message arrives, with nobody signed in, so the server has to open the
//! company key on its own. That relaxes the rule that the server never holds a company key, and only
//! for companies whose owner or admin switches the messenger assistant on:
//! - a link is an API token of kind `messenger`: its own key pair, the company key sealed to it like
//!   any token grant, so key rotation, removing the member and switching AI off cover it;
//! - its access secret is encrypted under a key derived from the operator's `MESSENGER_KEY`: the
//!   database alone opens nothing, the running server (which has that key) can;
//! - switching the messenger assistant off deletes every link and rotates the company key.
//!
//! Chats are known by a keyed hash of their id (on WhatsApp, the phone number); replies go to the chat
//! an update came from. Group chats are ignored: company data only goes to a private chat.
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::Auth;
use crate::company::{CompanyCtx, Role};
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::integrations::{Scope, insert_token_tx, open_token};
use crate::validate::Input;
use crate::{AppState, agent, rfc3339, voice};

/// Bumped when the consent text changes.
const CONSENT_VERSION: i32 = 2;
/// How long a link code from the app stays valid.
const CODE_MINUTES: i32 = 10;
/// Webhook bodies are small JSON documents (voice notes are fetched separately).
const MAX_UPDATE: usize = 256 * 1024;
/// Text sent in one message (Telegram allows 4096 characters, WhatsApp 4096).
const MAX_TEXT: usize = 3500;

// ---------------------------------------------------------------------------
// Configuration (operator environment)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct MessengerConfig {
    /// `MESSENGER_KEY`: wraps link secrets. Required when a platform is configured.
    pub key: Option<Secret32>,
    pub telegram: Option<Telegram>,
    pub whatsapp: Option<WhatsApp>,
}

#[derive(Clone)]
pub struct Telegram {
    pub token: String,
    pub username: String,
    pub secret: String,
    pub api: String,
}

#[derive(Clone)]
pub struct WhatsApp {
    pub token: String,
    pub phone_id: String,
    pub app_secret: String,
    pub verify_token: String,
    /// Digits only, for wa.me links.
    pub number: String,
    pub api: String,
}

impl fmt::Debug for MessengerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessengerConfig")
            .field("telegram", &self.telegram.is_some())
            .field("whatsapp", &self.whatsapp.is_some())
            .finish_non_exhaustive()
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// All of `names`, or none; a partial set stops the server.
fn together(names: &[&str]) -> Option<Vec<String>> {
    let values: Vec<Option<String>> = names.iter().map(|n| env(n)).collect();
    if values.iter().all(Option::is_none) {
        return None;
    }
    if values.iter().any(Option::is_none) {
        panic!("{} must be set together", names.join(", "));
    }
    Some(values.into_iter().flatten().collect())
}

impl MessengerConfig {
    /// Reads the operator's settings; an incomplete platform or a missing key stops the server.
    pub fn from_env() -> Self {
        let telegram = together(&["TELEGRAM_BOT_TOKEN", "TELEGRAM_BOT_USERNAME", "TELEGRAM_WEBHOOK_SECRET"]).map(|v| {
            let secret_ok =
                v[2].len() <= 256 && v[2].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            assert!(secret_ok, "TELEGRAM_WEBHOOK_SECRET may only use A-Z, a-z, 0-9, _ and - (up to 256)");
            Telegram {
                token: v[0].clone(),
                username: v[1].trim_start_matches('@').to_string(),
                secret: v[2].clone(),
                api: env("TELEGRAM_API_URL").unwrap_or_else(|| "https://api.telegram.org".into()),
            }
        });
        let whatsapp = together(&[
            "WHATSAPP_ACCESS_TOKEN",
            "WHATSAPP_PHONE_NUMBER_ID",
            "WHATSAPP_APP_SECRET",
            "WHATSAPP_VERIFY_TOKEN",
            "WHATSAPP_NUMBER",
        ])
        .map(|v| WhatsApp {
            token: v[0].clone(),
            phone_id: v[1].clone(),
            app_secret: v[2].clone(),
            verify_token: v[3].clone(),
            number: v[4].chars().filter(char::is_ascii_digit).collect(),
            api: env("WHATSAPP_API_URL").unwrap_or_else(|| "https://graph.facebook.com/v24.0".into()),
        });
        let key = env("MESSENGER_KEY").map(|k| {
            let bytes = data_encoding::HEXLOWER_PERMISSIVE.decode(k.as_bytes()).ok().filter(|b| b.len() == 32);
            let bytes =
                bytes.unwrap_or_else(|| panic!("MESSENGER_KEY must be 64 hex characters (openssl rand -hex 32)"));
            let mut key = zeroize::Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            key
        });
        if (telegram.is_some() || whatsapp.is_some()) && key.is_none() {
            panic!("MESSENGER_KEY (openssl rand -hex 32) is required when Telegram or WhatsApp is configured");
        }
        Self { key, telegram, whatsapp }
    }
}

fn messenger_key(st: &AppState) -> AppResult<&Secret32> {
    st.cfg.messengers.key.as_ref().ok_or_else(|| AppError::internal("MESSENGER_KEY is not set"))
}

/// The key that wraps one link's access secret.
fn link_key(key: &Secret32, link: Uuid) -> Secret32 {
    crypto::hkdf32(key.as_slice(), link.as_bytes(), b"fiscenvo messenger link")
}
fn link_aad(link: Uuid) -> Vec<u8> {
    format!("messenger-link:{link}").into_bytes()
}
/// A keyed hash of a chat id: links are found by it, and the id itself (a phone number on WhatsApp)
/// is never stored.
fn chat_hash(key: &Secret32, platform: &str, chat: &str) -> Secret32 {
    crypto::hkdf32(key.as_slice(), format!("{platform}:{chat}").as_bytes(), b"fiscenvo messenger chat")
}
/// Which `MESSENGER_KEY` wrapped a paired link (a fingerprint, never the key itself).
fn key_fp(key: &Secret32) -> Secret32 {
    crypto::hkdf32(key.as_slice(), b"", b"fiscenvo messenger key fingerprint")
}
/// Until a chat is paired, the link secret is wrapped under its one-time code: the database plus
/// `MESSENGER_KEY` open nothing that nobody has linked yet.
fn code_key(code: &str, link: Uuid) -> Secret32 {
    crypto::hkdf32(code.as_bytes(), link.as_bytes(), b"fiscenvo messenger code")
}
/// Encrypts stored webhook deliveries (message text, chat ids) until they are handled.
fn work_key(key: &Secret32) -> Secret32 {
    crypto::hkdf32(key.as_slice(), b"", b"fiscenvo messenger work")
}
fn work_aad(platform: &str, update: &str) -> Vec<u8> {
    format!("messenger-work:{platform}:{update}").into_bytes()
}

// ---------------------------------------------------------------------------
// Settings in the app (session only)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/messengers", get(overview))
        .route("/api/companies/{cid}/messengers/enabled", put(switch))
        .route("/api/companies/{cid}/messengers/links", post(create_link))
        .route("/api/companies/{cid}/messengers/links/{id}", delete(remove_link))
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/messengers/telegram", post(telegram_hook))
        .route("/api/messengers/whatsapp", get(whatsapp_verify).post(whatsapp_hook))
        .layer(DefaultBodyLimit::max(MAX_UPDATE))
}

fn api_of(st: &AppState, platform: &str) -> Option<String> {
    match platform {
        "telegram" => st.cfg.messengers.telegram.as_ref().map(|t| t.api.clone()),
        "whatsapp" => st.cfg.messengers.whatsapp.as_ref().map(|w| w.api.clone()),
        _ => None,
    }
}

async fn overview_json(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let c = sqlx::query(
        "SELECT c.messenger_enabled, c.messenger_enabled_at, u.name AS enabled_by FROM companies c \
         LEFT JOIN users u ON u.id = c.messenger_enabled_by WHERE c.id = $1",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    let links = sqlx::query(
        "SELECT l.id, l.platform, l.user_id, u.name AS user_name, l.linked_at FROM messenger_links l \
         JOIN users u ON u.id = l.user_id \
         WHERE l.company_id = $1 AND l.chat_hash IS NOT NULL AND (l.user_id = $2 OR $3) ORDER BY l.linked_at DESC",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(ctx.role >= Role::Admin)
    .fetch_all(&st.db)
    .await?;
    let platform = |id: &str| {
        let api = api_of(st, id);
        json!({ "id": id, "configured": api.is_some(), "allowed": api.is_some_and(|a| st.cfg.url_allowed(&a)) })
    };
    Ok(json!({
        "enabled": c.get::<bool, _>("messenger_enabled"),
        "enabled_by": c.get::<Option<String>, _>("enabled_by"),
        "enabled_at": c.get::<Option<OffsetDateTime>, _>("messenger_enabled_at").map(rfc3339),
        "ai_enabled": ctx.ai_enabled,
        "can_manage": ctx.role >= Role::Admin,
        "platforms": [platform("telegram"), platform("whatsapp")],
        "links": links.iter().map(|r| json!({
            "id": r.get::<Uuid, _>("id"), "platform": r.get::<String, _>("platform"),
            "user_name": r.get::<String, _>("user_name"), "mine": r.get::<Uuid, _>("user_id") == ctx.auth.user_id,
            "linked_at": r.get::<Option<OffsetDateTime>, _>("linked_at").map(rfc3339),
        })).collect::<Vec<_>>(),
    }))
}

fn session_only(ctx: &CompanyCtx) -> AppResult<()> {
    if ctx.auth.token.is_some() { Err(AppError::forbidden()) } else { Ok(()) }
}

async fn overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    Ok(Json(overview_json(&st, &ctx).await?))
}

#[derive(Deserialize)]
struct SwitchIn {
    /// Required: an empty body must not switch it off (which revokes every link and rotates the key).
    enabled: bool,
    #[serde(default)]
    consent: bool,
}

/// The owner's or admin's decision. Switching off deletes every link of the company and rotates the
/// company key, so a copied link secret plus an old database dump cannot read anything written later.
async fn switch(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<SwitchIn>) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let on: bool = sqlx::query_scalar("SELECT messenger_enabled FROM companies WHERE id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if req.enabled {
        if !ctx.ai_enabled {
            return Err(AppError::conflict("ai_disabled", "Switch AI on first (Settings → AI assistant)"));
        }
        if !req.consent {
            return Err(AppError::field("consent", "required"));
        }
        sqlx::query(
            "UPDATE companies SET messenger_enabled = true, messenger_enabled_by = $2, messenger_enabled_at = now(), \
             messenger_consent_version = $3 WHERE id = $1",
        )
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .bind(CONSENT_VERSION)
        .execute(&st.db)
        .await?;
        ctx.audit(&st.db, "messenger.enabled", json!({ "consent_version": CONSENT_VERSION })).await;
    } else if on {
        let mut tx = st.db.begin().await?;
        sqlx::query(
            "UPDATE companies SET messenger_enabled = false, messenger_enabled_by = NULL, messenger_enabled_at = NULL, \
             messenger_consent_version = NULL WHERE id = $1",
        )
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
        // Every messenger grant of the company, paired or still waiting for its code.
        let revoked: i64 = sqlx::query_scalar(
            "WITH d AS (DELETE FROM api_tokens WHERE kind = 'messenger' AND \
               (id IN (SELECT id FROM messenger_links WHERE company_id = $1) \
                OR id IN (SELECT token_id FROM token_company_keys WHERE company_id = $1)) \
             RETURNING 1) SELECT count(*) FROM d",
        )
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
        let version = crate::team::rotate(&mut tx, &ctx).await?;
        tx.commit().await?;
        ctx.audit(&st.db, "messenger.disabled", json!({ "links_revoked": revoked, "key_version": version })).await;
    }
    Ok(Json(overview_json(&st, &ctx).await?))
}

#[derive(Deserialize)]
struct LinkIn {
    platform: String,
}

/// A pending link with a one-time code, from a multi-factor session: the user opens the deep link (or
/// scans the QR code) and the bot finishes the link when the code arrives from their chat.
async fn create_link(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<LinkIn>) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    let platform = req.platform.as_str();
    let api = api_of(&st, platform).ok_or_else(|| AppError::field("platform", "invalid"))?;
    messenger_key(&st)?;
    st.cfg.residency_check(reqwest::Url::parse(&api).ok().as_ref().and_then(|u| u.host_str()).unwrap_or_default())?;
    st.guard.hit(&format!("messenger-link:{}", ctx.auth.user_id), 10, 3600).await?;
    let mut tx = st.db.begin().await?;
    // FOR SHARE conflicts with both switches (an UPDATE of this row): a switch-off either sees this link
    // and revokes it, or runs first and the link is refused here.
    let (ai_on, on): (bool, bool) =
        sqlx::query_as("SELECT ai_enabled, messenger_enabled FROM companies WHERE id = $1 FOR SHARE")
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    if !on || !ai_on {
        return Err(AppError::conflict(
            "messenger_disabled",
            "An owner or admin must switch the messenger assistant on first",
        ));
    }
    // The user's earlier codes that were never used go first, and any code that has expired.
    sqlx::query(
        "DELETE FROM api_tokens WHERE id IN (SELECT id FROM messenger_links WHERE chat_hash IS NULL \
         AND ((company_id = $1 AND user_id = $2) OR code_expires_at < now()))",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .execute(&mut *tx)
    .await?;
    let name = if platform == "telegram" { "Telegram" } else { "WhatsApp" };
    let (id, secret) = insert_token_tx(
        &mut tx,
        &ctx.auth,
        ctx.id,
        std::slice::from_ref(&ctx),
        name,
        Scope::Full,
        None,
        None,
        false,
        "messenger",
    )
    .await?;
    let code = crypto::b64u(&crypto::random_bytes::<12>());
    sqlx::query(
        "INSERT INTO messenger_links (id, company_id, user_id, platform, wrapped_secret, code_hash, code_expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(mins => $7))",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(platform)
    .bind(crypto::encrypt(&code_key(&code, id), &link_aad(id), secret.as_slice()))
    .bind(crypto::sha256(code.as_bytes()).as_slice())
    .bind(CODE_MINUTES)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let url = match (&st.cfg.messengers.telegram, &st.cfg.messengers.whatsapp, platform) {
        (Some(t), _, "telegram") => format!("https://t.me/{}?start={code}", t.username),
        (_, Some(w), _) => format!("https://wa.me/{}?text=link%20{code}", w.number),
        _ => return Err(AppError::field("platform", "invalid")),
    };
    let qr = qrcode::QrCode::new(url.as_bytes())
        .map_err(|e| AppError::internal(format!("qr: {e}")))?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(200, 200)
        .build();
    Ok(Json(
        json!({ "id": id, "platform": platform, "url": url, "code": code, "qr_svg": qr, "expires_in_minutes": CODE_MINUTES }),
    ))
}

/// The member revokes their own link; an admin can revoke anyone's link in the company.
async fn remove_link(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    session_only(&ctx)?;
    let row = sqlx::query("SELECT user_id, platform FROM messenger_links WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let owner: Uuid = row.get("user_id");
    if owner != ctx.auth.user_id && ctx.role < Role::Admin {
        return Err(AppError::not_found());
    }
    sqlx::query("DELETE FROM api_tokens WHERE id = $1").bind(id).execute(&st.db).await?;
    ctx.audit(
        &st.db,
        "messenger.unlinked",
        json!({ "platform": row.get::<String, _>("platform"), "by_admin": owner != ctx.auth.user_id }),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Conversation (shared by both platforms)
// ---------------------------------------------------------------------------

/// What the bot sends: a message, or a prepared action with Confirm and Cancel buttons.
#[derive(Debug, PartialEq)]
enum Out {
    Text(String),
    Confirm { action: Uuid, text: String },
}

struct Link {
    id: Uuid,
    company: Uuid,
    chat_id: Option<Uuid>,
    wrapped: Vec<u8>,
}

fn name_of(platform: &str) -> &'static str {
    if platform == "telegram" { "Telegram" } else { "WhatsApp" }
}

fn not_linked(platform: &str) -> String {
    let p = name_of(platform);
    format!(
        "This chat is not linked to a Fiscenvo company. In Fiscenvo open Settings → Integrations → Messengers and choose Connect {p}.\n\
         هذه المحادثة غير مرتبطة بشركة في Fiscenvo. افتح الإعدادات ← التكاملات ← المراسلة واختر ربط {p}."
    )
}

const HELP: &str = "I am the Fiscenvo assistant. Ask about invoices, customers, expenses, payments or VAT, in English or \
Arabic, or send a voice note. Actions that issue, send or delete wait for your Confirm. Send /stop to disconnect this chat.\n\
أنا مساعد Fiscenvo. اسأل عن الفواتير أو العملاء أو المصروفات أو الدفعات أو ضريبة القيمة المضافة، أو أرسل رسالة صوتية. \
الإجراءات التي تُصدر أو ترسل أو تحذف تنتظر تأكيدك. أرسل ‎/stop‎ لفصل هذه المحادثة.";

const BAD_CODE: &str = "This link code is invalid or has expired. Create a new one in Fiscenvo: Settings → Integrations → Messengers.\n\
رمز الربط غير صالح أو منتهي الصلاحية. أنشئ رمزًا جديدًا في Fiscenvo: الإعدادات ← التكاملات ← المراسلة.";

const NO_SPEECH: &str = "Voice notes need speech recognition: an owner or admin can set it up in Fiscenvo → Settings → AI \
assistant → Voice. You can type your question instead.";

/// A link code as created in the app: 16 URL-safe base64 characters.
fn is_code(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn error_text(e: &AppError) -> String {
    match e {
        AppError::Api { code: "rate_limited", .. } => "Too many messages for now. Please try again later.".into(),
        AppError::Api { code: "residency_blocked", .. } => {
            "This is blocked by the data residency setting of this Fiscenvo server.".into()
        }
        AppError::Api { message, .. } => format!("Sorry, that did not work: {message}"),
        AppError::Validation(_) => "Sorry, that did not work: some details were not valid.".into(),
        AppError::Internal(_) => "Sorry, something went wrong. Please try again.".into(),
    }
}

/// Replies for a result; failures become a short message (internal ones are logged, without secrets).
fn replies(r: AppResult<Vec<Out>>) -> Vec<Out> {
    r.unwrap_or_else(|e| {
        if let AppError::Internal(m) = &e {
            tracing::warn!("messenger: {m}");
        }
        vec![Out::Text(error_text(&e))]
    })
}

async fn find(st: &AppState, platform: &str, chat: &str) -> AppResult<Option<Link>> {
    let hash = chat_hash(messenger_key(st)?, platform, chat);
    let row = sqlx::query(
        "SELECT l.id, l.company_id, l.chat_id, l.wrapped_secret FROM messenger_links l JOIN api_tokens t ON t.id = l.id \
         WHERE l.platform = $1 AND l.chat_hash = $2 AND t.active",
    )
    .bind(platform)
    .bind(hash.as_slice())
    .fetch_optional(&st.db)
    .await?;
    Ok(row.map(|r| Link {
        id: r.get("id"),
        company: r.get("company_id"),
        chat_id: r.get("chat_id"),
        wrapped: r.get("wrapped_secret"),
    }))
}

/// The company context of a link, re-checked on every message: the link (token) still exists, the
/// person is still a member (with their current role), AI and the messenger assistant are still on.
async fn open(st: &AppState, platform: &str, link: &Link) -> AppResult<CompanyCtx> {
    let secret = crypto::decrypt_key(&link_key(messenger_key(st)?, link.id), &link_aad(link.id), &link.wrapped)
        .map_err(|_| AppError::unauthorized("invalid_token"))?;
    let session = open_token(st, link.id, secret.as_slice(), platform, "messenger").await?;
    let ctx = CompanyCtx::load(st, Auth(Arc::new(session)), link.company).await?;
    let on: bool = sqlx::query_scalar("SELECT messenger_enabled FROM companies WHERE id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if !on {
        return Err(AppError::not_found());
    }
    Ok(ctx)
}

/// A text message: a command, a link code, or a question for the assistant.
async fn on_text(st: &AppState, platform: &str, chat: &str, text: &str) -> Vec<Out> {
    let text = text.trim();
    let words: Vec<&str> = text.split_whitespace().collect();
    match words.as_slice() {
        ["/start" | "link" | "Link" | "LINK", code] if is_code(code) => replies(link(st, platform, chat, code).await),
        ["/stop" | "stop" | "Stop" | "STOP"] => replies(unlink(st, platform, chat).await),
        ["/help" | "help" | "Help" | "/start"] => vec![Out::Text(HELP.into())],
        _ => replies(converse(st, platform, chat, text.to_string()).await),
    }
}

async fn link(st: &AppState, platform: &str, chat: &str, code: &str) -> AppResult<Vec<Out>> {
    let key = messenger_key(st)?;
    let hash = chat_hash(key, platform, chat);
    let mut tx = st.db.begin().await?;
    let row: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id, wrapped_secret FROM messenger_links \
         WHERE code_hash = $1 AND platform = $2 AND code_expires_at > now() FOR UPDATE",
    )
    .bind(crypto::sha256(code.as_bytes()).as_slice())
    .bind(platform)
    .fetch_optional(&mut *tx)
    .await?;
    // Only now, with the code from the person's own chat, can the server open the grant; from here on it
    // is wrapped under MESSENGER_KEY so the bot can answer.
    let secret = row.as_ref().and_then(|(id, w)| crypto::decrypt_key(&code_key(code, *id), &link_aad(*id), w).ok());
    let (Some((id, _)), Some(secret)) = (row, secret) else {
        return Ok(vec![Out::Text(BAD_CODE.into())]);
    };
    // One company per chat: a new link replaces the chat's previous one.
    sqlx::query(
        "DELETE FROM api_tokens WHERE id IN (SELECT id FROM messenger_links WHERE platform = $1 AND chat_hash = $2)",
    )
    .bind(platform)
    .bind(hash.as_slice())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE messenger_links SET chat_hash = $2, code_hash = NULL, code_expires_at = NULL, linked_at = now(), \
         wrapped_secret = $3, key_fp = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(hash.as_slice())
    .bind(crypto::encrypt(&link_key(key, id), &link_aad(id), secret.as_slice()))
    .bind(key_fp(key).as_slice())
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE api_tokens SET active = true WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    let link = find(st, platform, chat).await?.ok_or_else(AppError::not_found)?;
    let ctx = open(st, platform, &link).await?;
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    ctx.audit(&st.db, "messenger.linked", json!({ "platform": platform })).await;
    Ok(vec![Out::Text(format!("Connected to **{company}** as {} ({}). {HELP}", ctx.auth.name, ctx.role.as_str()))])
}

async fn unlink(st: &AppState, platform: &str, chat: &str) -> AppResult<Vec<Out>> {
    let Some(link) = find(st, platform, chat).await? else {
        return Ok(vec![Out::Text(not_linked(platform))]);
    };
    if let Ok(ctx) = open(st, platform, &link).await {
        ctx.audit(&st.db, "messenger.unlinked", json!({ "platform": platform, "by_chat": true })).await;
    }
    sqlx::query("DELETE FROM api_tokens WHERE id = $1").bind(link.id).execute(&st.db).await?;
    Ok(vec![Out::Text(
        "Disconnected: this chat can no longer reach your company. Link it again from Fiscenvo: Settings → \
         Integrations → Messengers.\nتم الفصل: لم تعد هذه المحادثة تصل إلى شركتك."
            .into(),
    )])
}

async fn converse(st: &AppState, platform: &str, chat: &str, text: String) -> AppResult<Vec<Out>> {
    let Some(link) = find(st, platform, chat).await? else {
        return Ok(vec![Out::Text(not_linked(platform))]);
    };
    let Ok(ctx) = open(st, platform, &link).await else {
        return Ok(vec![Out::Text(not_linked(platform))]);
    };
    turn_limit(st, &link).await?;
    talk(st, &ctx, &link, text).await
}

/// Turns per link (a voice note counts before it is downloaded or transcribed).
async fn turn_limit(st: &AppState, link: &Link) -> AppResult<()> {
    st.guard.hit(&format!("messenger:{}", link.id), 30, 600).await
}

/// One turn with the in-app agent, in the link's own chat (kept 90 days like any chat). Callers hold
/// the link's lease (see `process`), so a chat is created or looked up by one turn at a time.
async fn talk(st: &AppState, ctx: &CompanyCtx, link: &Link, text: String) -> AppResult<Vec<Out>> {
    // The conversation may have been purged after 90 quiet days: a new one starts.
    let chat = match link.chat_id {
        Some(id) => sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM chats WHERE id = $1)")
            .bind(id)
            .fetch_one(&st.db)
            .await?
            .then_some(id),
        None => None,
    };
    let (id, data, _, _) = agent::say(st, ctx, chat, text).await?;
    if link.chat_id != Some(id) {
        sqlx::query("UPDATE messenger_links SET chat_id = $2 WHERE id = $1")
            .bind(link.id)
            .bind(id)
            .execute(&st.db)
            .await?;
    }
    let Some(last) = data.messages.last() else { return Ok(vec![]) };
    let mut out = Vec::new();
    if !last.text.trim().is_empty() {
        out.push(Out::Text(last.text.clone()));
    }
    for p in last.pending.iter().filter(|p| p.state == "pending") {
        out.push(Out::Confirm { action: p.id, text: p.summary.clone() });
    }
    Ok(out)
}

/// A voice note: transcribed with the company's speech-to-text provider, then answered like text.
/// `fetch` (the download) only runs for an active link within its turn limit, so an unknown sender
/// or an exhausted quota costs no download and no speech-to-text.
async fn on_voice(
    st: &AppState,
    platform: &str,
    chat: &str,
    fetch: impl std::future::Future<Output = AppResult<Vec<u8>>>,
) -> Vec<Out> {
    replies(
        async {
            let Some(link) = find(st, platform, chat).await? else {
                return Ok(vec![Out::Text(not_linked(platform))]);
            };
            let Ok(ctx) = open(st, platform, &link).await else {
                return Ok(vec![Out::Text(not_linked(platform))]);
            };
            turn_limit(st, &link).await?;
            let audio = fetch.await?;
            let text = match voice::transcribe_audio(st, &ctx, &audio, &None).await {
                Ok((text, _, _)) => text.trim().to_string(),
                Err(AppError::Api { code: "voice_not_configured", .. }) => {
                    return Ok(vec![Out::Text(NO_SPEECH.into())]);
                }
                Err(e) => return Err(e),
            };
            if text.is_empty() {
                return Ok(vec![Out::Text("I could not hear anything in that voice note.".into())]);
            }
            let mut out = vec![Out::Text(format!("🎤 {text}"))];
            out.extend(talk(st, &ctx, &link, text).await?);
            Ok(out)
        }
        .await,
    )
}

/// A Confirm or Cancel button: `c:<action>` or `x:<action>`. The action must be in this chat's own
/// conversation, so a button cannot act from another chat.
async fn on_button(st: &AppState, platform: &str, chat: &str, data: &str) -> Vec<Out> {
    let (confirm, action) = match data.split_once(':') {
        Some(("c", a)) => (true, a),
        Some(("x", a)) => (false, a),
        _ => return vec![],
    };
    let Ok(action) = action.parse::<Uuid>() else { return vec![] };
    replies(
        async {
            let Some(link) = find(st, platform, chat).await? else {
                return Ok(vec![Out::Text(not_linked(platform))]);
            };
            let Ok(ctx) = open(st, platform, &link).await else {
                return Ok(vec![Out::Text(not_linked(platform))]);
            };
            let gone = || Ok(vec![Out::Text("That action is not available in this chat.".into())]);
            let Some(chat_id) = link.chat_id else { return gone() };
            match agent::decide_action(st, &ctx, chat_id, action, confirm).await {
                Ok(_) if !confirm => Ok(vec![Out::Text("Cancelled.".into())]),
                Ok((data, _, _)) => {
                    let card = data.messages.last().and_then(|m| m.actions.first());
                    Ok(vec![Out::Text(match card {
                        Some(c) if c.ok => format!("✅ {}", c.summary),
                        Some(c) => format!("⚠️ {}", c.summary),
                        None => "Done.".into(),
                    })])
                }
                Err(AppError::Api { code: "already_decided", .. }) => {
                    Ok(vec![Out::Text("This action was already confirmed or cancelled.".into())])
                }
                Err(AppError::Api { status: StatusCode::NOT_FOUND, .. }) => gone(),
                Err(e) => Err(e),
            }
        }
        .await,
    )
}

// ---------------------------------------------------------------------------
// Stored webhook work
// ---------------------------------------------------------------------------

const INTERRUPTED: &str = "Your previous message was interrupted by a server restart. Check Fiscenvo before sending \
it again: part of it may already be done.\n\
انقطعت رسالتك السابقة بسبب إعادة تشغيل الخادم. تحقّق في Fiscenvo قبل إرسالها مجددًا: ربما نُفّذ جزء منها.";

/// Saves a delivery before it is acknowledged, encrypted under a key derived from `MESSENGER_KEY`.
/// `Ok(false)`: already stored (the platform delivered it again).
pub async fn accept(st: &AppState, platform: &str, update: &str, chat: &str, payload: &Value) -> AppResult<bool> {
    let key = messenger_key(st)?;
    let sealed = crypto::encrypt(&work_key(key), &work_aad(platform, update), payload.to_string().as_bytes());
    let r = sqlx::query(
        "INSERT INTO messenger_updates (platform, update_key, state, chat_hash, payload) \
         VALUES ($1, $2, 'pending', $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(platform)
    .bind(update)
    .bind(chat_hash(key, platform, chat).as_slice())
    .bind(sealed)
    .execute(&st.db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// The webhook answer: a delivery that could not be stored is refused, so the platform retries it.
fn ack(stored: &AppResult<bool>) -> StatusCode {
    if stored.is_ok() { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE }
}

/// Handles a stored delivery, then the chat's next waiting ones. Never fails: problems are logged.
pub async fn process(st: &AppState, platform: &str, update: &str) {
    let mut next = Some(update.to_string());
    while let Some(update) = next.take() {
        match process_one(st, platform, &update).await {
            Ok(n) => next = n,
            Err(AppError::Internal(m)) => tracing::warn!("messenger work: {m}"),
            Err(e) => tracing::warn!("messenger work: {}", error_text(&e)),
        }
    }
}

/// One delivery. Deliveries of a chat run in arrival order, one at a time across instances (a lease
/// per link). One interrupted mid-turn by a restart is not run again, because its actions may already
/// be done: the chat is told instead. Returns the chat's next waiting delivery.
async fn process_one(st: &AppState, platform: &str, update: &str) -> AppResult<Option<String>> {
    // Only rows stored by `accept` can be claimed: they always have a payload and a chat hash.
    let claimed: Option<(i32, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "UPDATE messenger_updates u SET state = 'processing', attempts = attempts + 1, \
           lease_until = now() + interval '5 minutes' \
         WHERE platform = $1 AND update_key = $2 \
           AND (state = 'pending' OR (state = 'processing' AND lease_until < now())) \
           AND NOT EXISTS (SELECT 1 FROM messenger_updates o WHERE o.platform = u.platform AND o.chat_hash = u.chat_hash \
                           AND o.state <> 'done' AND o.seen_at < u.seen_at) \
         RETURNING attempts, payload, chat_hash",
    )
    .bind(platform)
    .bind(update)
    .fetch_optional(&st.db)
    .await?;
    let Some((attempts, sealed, chat_key)) = claimed else { return Ok(None) };
    let done = async || -> AppResult<Option<String>> {
        sqlx::query(
            "UPDATE messenger_updates SET state = 'done', payload = NULL, lease_until = NULL \
             WHERE platform = $1 AND update_key = $2",
        )
        .bind(platform)
        .bind(update)
        .execute(&st.db)
        .await?;
        Ok(sqlx::query_scalar(
            "SELECT update_key FROM messenger_updates WHERE platform = $1 AND chat_hash = $2 AND state = 'pending' \
             ORDER BY seen_at LIMIT 1",
        )
        .bind(platform)
        .bind(&chat_key)
        .fetch_optional(&st.db)
        .await?)
    };
    let plain = crypto::decrypt(&work_key(messenger_key(st)?), &work_aad(platform, update), &sealed)
        .map_err(|_| AppError::internal("stored delivery does not open (MESSENGER_KEY changed?)"));
    let Some(payload) = plain.ok().and_then(|p| serde_json::from_slice::<Value>(&p).ok()) else { return done().await };
    let tg = st.cfg.messengers.telegram.clone();
    let wa = st.cfg.messengers.whatsapp.clone();
    let chat = match (platform, &tg, &wa) {
        ("telegram", Some(_), _) => telegram_chat(&payload).map(|c| c.to_string()),
        ("whatsapp", _, Some(_)) => payload["from"].as_str().map(str::to_string),
        _ => None, // the platform is no longer configured
    };
    let Some(chat) = chat else { return done().await };
    if attempts > 1 {
        let notice = vec![Out::Text(INTERRUPTED.into())];
        match (platform, tg, wa) {
            ("telegram", Some(tg), _) => tg_reply(st, &tg, chat.parse().unwrap_or_default(), notice).await,
            (_, _, Some(wa)) => wa_reply(st, &wa, &chat, notice).await,
            _ => {}
        }
        return done().await;
    }
    // One turn per link at a time, across instances: a busy link leaves this delivery for the next round.
    let _lease = match find(st, platform, &chat).await? {
        Some(link) => match crate::try_lock(&st.db, &format!("msg-link:{}", link.id)).await? {
            Some(lease) => Some(lease),
            None => {
                sqlx::query(
                    "UPDATE messenger_updates SET state = 'pending', attempts = attempts - 1, lease_until = NULL \
                     WHERE platform = $1 AND update_key = $2",
                )
                .bind(platform)
                .bind(update)
                .execute(&st.db)
                .await?;
                return Ok(None);
            }
        },
        None => None,
    };
    match (platform, tg, wa) {
        ("telegram", Some(tg), _) => telegram_update(st, &tg, &payload).await,
        (_, _, Some(wa)) => whatsapp_message(st, &wa, &payload).await,
        _ => {}
    }
    done().await
}

/// Every few seconds: deliveries not handled at once (their chat was busy, or an instance restarted),
/// and link codes that expired unused (their token and grant go with them).
pub async fn worker(st: AppState) {
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if st.cfg.messengers.key.is_some()
            && let Err(e) = work_round(&st).await
        {
            tracing::warn!("messenger worker: {}", error_text(&e));
        }
    }
}

pub async fn work_round(st: &AppState) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM api_tokens WHERE id IN (SELECT id FROM messenger_links \
         WHERE chat_hash IS NULL AND code_expires_at < now())",
    )
    .execute(&st.db)
    .await?;
    let open: Vec<(String, String)> = sqlx::query_as(
        "SELECT platform, update_key FROM messenger_updates \
         WHERE state = 'pending' OR (state = 'processing' AND lease_until < now()) ORDER BY seen_at LIMIT 50",
    )
    .fetch_all(&st.db)
    .await?;
    for (platform, update) in open {
        let st = st.clone();
        tokio::spawn(async move { process(&st, &platform, &update).await });
    }
    Ok(())
}

/// At start-up: links wrapped under another `MESSENGER_KEY` (or every link when none is set) are
/// revoked, because a replaced key may have leaked, and their companies' keys are rotated at the next
/// owner or admin visit. Returns how many links were revoked.
pub async fn revoke_stale_links(st: &AppState) -> AppResult<u64> {
    let fp = st.cfg.messengers.key.as_ref().map(|k| key_fp(k).to_vec());
    let mut tx = st.db.begin().await?;
    let gone: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT l.id, l.company_id FROM messenger_links l \
         WHERE l.chat_hash IS NOT NULL AND ($1::bytea IS NULL OR l.key_fp IS DISTINCT FROM $1) \
         UNION SELECT t.id, k.company_id FROM api_tokens t JOIN token_company_keys k ON k.token_id = t.id \
         WHERE t.kind = 'messenger' AND NOT EXISTS (SELECT 1 FROM messenger_links l WHERE l.id = t.id)",
    )
    .bind(&fp)
    .fetch_all(&mut *tx)
    .await?;
    let (tokens, companies): (Vec<Uuid>, Vec<Uuid>) = gone.into_iter().unzip();
    sqlx::query("DELETE FROM api_tokens WHERE id = ANY($1)").bind(&tokens).execute(&mut *tx).await?;
    sqlx::query("UPDATE companies SET rotate_requested = true WHERE id = ANY($1)")
        .bind(&companies)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(tokens.len() as u64)
}

/// Rotates the company key once after `revoke_stale_links` (or `outreach::revoke_stale`) asked for it,
/// when an owner or admin opens the company (only a member holds the key). `true` when rotated: the
/// caller's key is now old.
pub async fn rotate_if_requested(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    if ctx.role < Role::Admin || ctx.auth.token.is_some() {
        return Ok(false);
    }
    let mut tx = st.db.begin().await?;
    let wanted: bool = sqlx::query_scalar("SELECT rotate_requested FROM companies WHERE id = $1 FOR UPDATE")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    if !wanted {
        return Ok(false);
    }
    let version = crate::team::rotate(&mut tx, ctx).await?;
    sqlx::query("UPDATE companies SET rotate_requested = false WHERE id = $1").bind(ctx.id).execute(&mut *tx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "company.key_rotated", json!({ "key_version": version, "reason": "server_key_replaced" })).await;
    Ok(true)
}

/// Start-up: revoke links of a replaced `MESSENGER_KEY`, then register the Telegram webhook.
pub async fn on_start(st: AppState) {
    match revoke_stale_links(&st).await {
        Ok(0) => {}
        Ok(n) => tracing::warn!(
            "revoked {n} messenger link(s) from another MESSENGER_KEY; company keys rotate at the next admin visit"
        ),
        Err(e) => tracing::warn!("messenger link check failed: {}", error_text(&e)),
    }
    register_webhook(st).await;
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text.to_string();
    }
    text.chars().take(MAX_TEXT).collect::<String>() + "…"
}

// ---------------------------------------------------------------------------
// Telegram
// ---------------------------------------------------------------------------

/// The assistant writes plain text with **bold**; Telegram gets HTML with everything else escaped.
fn telegram_html(text: &str) -> String {
    let escaped = shorten(text).replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let parts: Vec<&str> = escaped.split("**").collect();
    if parts.len() % 2 == 0 {
        return escaped; // unbalanced markers: leave them as typed
    }
    parts.iter().enumerate().map(|(i, p)| if i % 2 == 1 { format!("<b>{p}</b>") } else { (*p).to_string() }).collect()
}

/// A Bot API call. Errors never include the URL, which holds the bot token.
async fn tg_call(st: &AppState, tg: &Telegram, method: &str, body: Value) -> AppResult<Value> {
    let fail = |e: reqwest::Error| AppError::internal(format!("telegram {method}: {}", e.without_url()));
    let res = st
        .outbound(Method::POST, &format!("{}/bot{}/{method}", tg.api, tg.token))?
        .timeout(Duration::from_secs(30))
        .json(&body)
        .send()
        .await
        .map_err(fail)?;
    let v: Value = res.json().await.map_err(fail)?;
    if v["ok"] != true {
        return Err(AppError::internal(format!(
            "telegram {method}: {}",
            v["description"].as_str().unwrap_or("failed")
        )));
    }
    Ok(v["result"].clone())
}

async fn tg_send(st: &AppState, tg: &Telegram, chat: i64, out: Out) -> AppResult<()> {
    let body = match out {
        Out::Text(t) => json!({ "chat_id": chat, "text": telegram_html(&t), "parse_mode": "HTML",
                                "link_preview_options": { "is_disabled": true } }),
        Out::Confirm { action, text } => json!({
            "chat_id": chat, "text": telegram_html(&text), "parse_mode": "HTML",
            "reply_markup": { "inline_keyboard": [[
                { "text": "✅ Confirm · تأكيد", "callback_data": format!("c:{action}") },
                { "text": "Cancel · إلغاء", "callback_data": format!("x:{action}") },
            ]] },
        }),
    };
    tg_call(st, tg, "sendMessage", body).await.map(|_| ())
}

async fn tg_download(st: &AppState, tg: &Telegram, file_id: &str) -> AppResult<Vec<u8>> {
    let file = tg_call(st, tg, "getFile", json!({ "file_id": file_id })).await?;
    if file["file_size"].as_u64().is_some_and(|s| s > voice::MAX_AUDIO as u64) {
        return Err(AppError::field("audio", "too_large"));
    }
    let path = file["file_path"].as_str().ok_or_else(|| AppError::internal("telegram getFile: no file_path"))?;
    let fail = |e: reqwest::Error| AppError::internal(format!("telegram file: {}", e.without_url()));
    let bytes = st
        .outbound(Method::GET, &format!("{}/file/bot{}/{path}", tg.api, tg.token))?
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(fail)?
        .bytes()
        .await
        .map_err(fail)?;
    if bytes.len() > voice::MAX_AUDIO {
        return Err(AppError::field("audio", "too_large"));
    }
    Ok(bytes.to_vec())
}

/// The private chat an update belongs to (a button press or a message); group chats have none.
fn telegram_chat(u: &Value) -> Option<i64> {
    if let Some(cb) = u.get("callback_query") {
        return cb["message"]["chat"]["id"].as_i64();
    }
    let m = u.get("message")?;
    // Company data never goes to a group chat.
    if m["chat"]["type"] != "private" {
        return None;
    }
    m["chat"]["id"].as_i64()
}

/// `POST /api/messengers/telegram`: checked against the webhook secret and stored before it is
/// acknowledged, then answered in the background (an agent turn can take longer than Telegram waits).
async fn telegram_hook(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> StatusCode {
    let Some(tg) = &st.cfg.messengers.telegram else { return StatusCode::NOT_FOUND };
    let given = headers.get("x-telegram-bot-api-secret-token").map(|v| v.as_bytes()).unwrap_or_default();
    if !crypto::ct_eq(given, tg.secret.as_bytes()) {
        return StatusCode::UNAUTHORIZED;
    }
    let Ok(update) = serde_json::from_slice::<Value>(&body) else { return StatusCode::BAD_REQUEST };
    let (Some(update_id), Some(chat)) = (update["update_id"].as_i64(), telegram_chat(&update)) else {
        return StatusCode::OK; // nothing to answer
    };
    let key = update_id.to_string();
    let stored = accept(&st, "telegram", &key, &chat.to_string(), &update).await;
    if matches!(stored, Ok(true)) {
        let st = st.clone();
        tokio::spawn(async move { process(&st, "telegram", &key).await });
    }
    ack(&stored)
}

async fn telegram_update(st: &AppState, tg: &Telegram, u: &Value) {
    let Some(chat) = telegram_chat(u) else { return };
    let out = if let Some(cb) = u.get("callback_query") {
        if let Err(e) = tg_call(st, tg, "answerCallbackQuery", json!({ "callback_query_id": cb["id"] })).await {
            tracing::warn!("{}", error_text(&e));
        }
        on_button(st, "telegram", &chat.to_string(), cb["data"].as_str().unwrap_or_default()).await
    } else {
        let m = &u["message"];
        if let Some(text) = m["text"].as_str() {
            on_text(st, "telegram", &chat.to_string(), text).await
        } else if let Some(file) = m["voice"]["file_id"].as_str() {
            on_voice(st, "telegram", &chat.to_string(), tg_download(st, tg, file)).await
        } else {
            return;
        }
    };
    tg_reply(st, tg, chat, out).await;
}

async fn tg_reply(st: &AppState, tg: &Telegram, chat: i64, out: Vec<Out>) {
    for o in out {
        if let Err(e) = tg_send(st, tg, chat, o).await {
            tracing::warn!(
                "telegram reply not sent: {}",
                match &e {
                    AppError::Internal(m) => m.clone(),
                    other => error_text(other),
                }
            );
        }
    }
}

/// Registers the webhook at start-up when Telegram is configured. Logs the outcome, never the token.
pub async fn register_webhook(st: AppState) {
    let Some(tg) = st.cfg.messengers.telegram.clone() else { return };
    let url = format!("{}/api/messengers/telegram", st.cfg.public_url);
    let body = json!({ "url": url, "secret_token": tg.secret, "allowed_updates": ["message", "callback_query"] });
    match tg_call(&st, &tg, "setWebhook", body).await {
        Ok(_) => tracing::info!("telegram webhook set to {url}"),
        Err(AppError::Internal(m)) => tracing::warn!("telegram webhook not set: {m}"),
        Err(e) => tracing::warn!("telegram webhook not set: {}", error_text(&e)),
    }
}

// ---------------------------------------------------------------------------
// WhatsApp (Meta Cloud API)
// ---------------------------------------------------------------------------

/// WhatsApp shows *single asterisks* as bold.
fn whatsapp_text(text: &str) -> String {
    shorten(text).replace("**", "*")
}

async fn wa_call(st: &AppState, wa: &WhatsApp, method: Method, url: &str, body: Option<Value>) -> AppResult<Value> {
    let fail = |e: reqwest::Error| AppError::internal(format!("whatsapp: {}", e.without_url()));
    let mut req = st.outbound(method, url)?.bearer_auth(&wa.token).timeout(Duration::from_secs(30));
    if let Some(b) = body {
        req = req.json(&b);
    }
    let res = req.send().await.map_err(fail)?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::internal(format!(
            "whatsapp error {status}: {}",
            v["error"]["message"].as_str().unwrap_or("failed")
        )));
    }
    Ok(v)
}

async fn wa_send(st: &AppState, wa: &WhatsApp, to: &str, out: Out) -> AppResult<()> {
    let body = match out {
        Out::Text(t) => json!({ "messaging_product": "whatsapp", "recipient_type": "individual", "to": to,
                                "type": "text", "text": { "preview_url": false, "body": whatsapp_text(&t) } }),
        Out::Confirm { action, text } => json!({
            "messaging_product": "whatsapp", "recipient_type": "individual", "to": to, "type": "interactive",
            "interactive": {
                "type": "button",
                "body": { "text": whatsapp_text(&text).chars().take(1024).collect::<String>() },
                "action": { "buttons": [
                    { "type": "reply", "reply": { "id": format!("c:{action}"), "title": "Confirm" } },
                    { "type": "reply", "reply": { "id": format!("x:{action}"), "title": "Cancel" } },
                ] },
            },
        }),
    };
    wa_call(st, wa, Method::POST, &format!("{}/{}/messages", wa.api, wa.phone_id), Some(body)).await.map(|_| ())
}

async fn wa_download(st: &AppState, wa: &WhatsApp, media: &str) -> AppResult<Vec<u8>> {
    // Media ids are numeric: nothing else may reach the URL path.
    if media.is_empty() || !media.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::field("audio", "invalid"));
    }
    let meta = wa_call(st, wa, Method::GET, &format!("{}/{media}", wa.api), None).await?;
    if meta["file_size"].as_u64().is_some_and(|s| s > voice::MAX_AUDIO as u64) {
        return Err(AppError::field("audio", "too_large"));
    }
    let url = meta["url"].as_str().ok_or_else(|| AppError::internal("whatsapp media: no url"))?;
    let fail = |e: reqwest::Error| AppError::internal(format!("whatsapp media: {}", e.without_url()));
    let bytes = st
        .outbound(Method::GET, url)?
        .bearer_auth(&wa.token)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(fail)?
        .bytes()
        .await
        .map_err(fail)?;
    if bytes.len() > voice::MAX_AUDIO {
        return Err(AppError::field("audio", "too_large"));
    }
    Ok(bytes.to_vec())
}

#[derive(Deserialize)]
struct VerifyQuery {
    #[serde(rename = "hub.mode")]
    mode: Option<String>,
    #[serde(rename = "hub.verify_token")]
    token: Option<String>,
    #[serde(rename = "hub.challenge")]
    challenge: Option<String>,
}

/// `GET /api/messengers/whatsapp`: Meta's subscription check.
async fn whatsapp_verify(State(st): State<AppState>, Query(q): Query<VerifyQuery>) -> Response {
    let Some(wa) = &st.cfg.messengers.whatsapp else { return StatusCode::NOT_FOUND.into_response() };
    match (q.mode.as_deref(), q.token, q.challenge) {
        (Some("subscribe"), Some(token), Some(challenge))
            if crypto::ct_eq(token.as_bytes(), wa.verify_token.as_bytes())
                && challenge.len() <= 64
                && challenge.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            challenge.into_response()
        }
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

/// `POST /api/messengers/whatsapp`: the body must carry Meta's HMAC-SHA256 signature with the app
/// secret; messages are then answered in the background.
async fn whatsapp_hook(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> StatusCode {
    let Some(wa) = st.cfg.messengers.whatsapp.clone() else { return StatusCode::NOT_FOUND };
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("sha256="))
        .and_then(|h| data_encoding::HEXLOWER_PERMISSIVE.decode(h.as_bytes()).ok());
    let Some(signature) = signature else { return StatusCode::UNAUTHORIZED };
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(wa.app_secret.as_bytes()).expect("any key length");
    mac.update(&body);
    if mac.verify_slice(&signature).is_err() {
        return StatusCode::UNAUTHORIZED;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else { return StatusCode::BAD_REQUEST };
    // The app's signature covers every business number of the Meta app: only ours is answered.
    let messages: Vec<Value> = v["entry"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|e| e["changes"].as_array().cloned().unwrap_or_default())
        .filter(|c| c["value"]["metadata"]["phone_number_id"].as_str() == Some(wa.phone_id.as_str()))
        .flat_map(|c| c["value"]["messages"].as_array().cloned().unwrap_or_default())
        .collect();
    for m in messages {
        let (Some(id), Some(from)) = (m["id"].as_str(), m["from"].as_str()) else { continue };
        let stored = accept(&st, "whatsapp", id, from, &m).await;
        if stored.is_err() {
            return ack(&stored); // Meta redelivers the whole batch; stored ones are skipped then
        }
        if matches!(stored, Ok(true)) {
            let (st, id) = (st.clone(), id.to_string());
            tokio::spawn(async move { process(&st, "whatsapp", &id).await });
        }
    }
    StatusCode::OK
}

async fn whatsapp_message(st: &AppState, wa: &WhatsApp, m: &Value) {
    let Some(from) = m["from"].as_str() else { return };
    let out = match m["type"].as_str() {
        Some("text") => on_text(st, "whatsapp", from, m["text"]["body"].as_str().unwrap_or_default()).await,
        Some("interactive") => {
            on_button(st, "whatsapp", from, m["interactive"]["button_reply"]["id"].as_str().unwrap_or_default()).await
        }
        Some("audio") => {
            on_voice(st, "whatsapp", from, wa_download(st, wa, m["audio"]["id"].as_str().unwrap_or_default())).await
        }
        _ => return,
    };
    wa_reply(st, wa, from, out).await;
}

async fn wa_reply(st: &AppState, wa: &WhatsApp, from: &str, out: Vec<Out>) {
    for o in out {
        if let Err(e) = wa_send(st, wa, from, o).await {
            tracing::warn!(
                "whatsapp reply not sent: {}",
                match &e {
                    AppError::Internal(m) => m.clone(),
                    other => error_text(other),
                }
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_html_escapes_and_bolds() {
        assert_eq!(telegram_html("Total **AED 1,050** <due>"), "Total <b>AED 1,050</b> &lt;due&gt;");
        assert_eq!(telegram_html("a ** b"), "a ** b", "unbalanced markers stay as typed");
        assert_eq!(whatsapp_text("**AED 5**"), "*AED 5*");
    }

    #[test]
    fn a_delivery_not_stored_is_refused_so_it_is_retried() {
        assert_eq!(ack(&Ok(true)), StatusCode::OK);
        assert_eq!(ack(&Ok(false)), StatusCode::OK, "already stored: a redelivery");
        assert_eq!(ack(&Err(AppError::internal("db down"))), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn link_codes_and_chat_hashes() {
        let code = crypto::b64u(&crypto::random_bytes::<12>());
        assert!(is_code(&code) && !is_code("short") && !is_code("abc def ghi jklm"));
        let key = zeroize::Zeroizing::new([7u8; 32]);
        assert_eq!(chat_hash(&key, "telegram", "42").as_slice(), chat_hash(&key, "telegram", "42").as_slice());
        assert_ne!(chat_hash(&key, "telegram", "42").as_slice(), chat_hash(&key, "whatsapp", "42").as_slice());
    }
}
