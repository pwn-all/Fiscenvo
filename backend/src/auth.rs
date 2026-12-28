//! Accounts, sessions and request authentication.
//!
//! A session is three things that must all match on every request:
//! 1. the cookie (`session id || session key`, HttpOnly, SameSite=Strict),
//! 2. a signature from the browser's non-extractable P-256 device key over the request,
//! 3. the binding recorded at login: fingerprint, User-Agent and client network.
//!
//! The user's private key is stored in the session row encrypted with the session key that lives
//! only in the cookie, so a database dump contains no usable key material.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::ops::Deref;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use time::OffsetDateTime;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::config::{Config, IpBinding};
use crate::crypto::{self, KdfParams, PasswordKeys, Secret32};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input, is_email};
use crate::{AppState, audit, idempotency};

pub const BODY_LIMIT: usize = 8 * 1024 * 1024; // 5 MiB receipts arrive base64-encoded
const SIGNATURE_WINDOW_MS: i64 = 5 * 60 * 1000;

/// Keeps the inclusive request timestamp window well-defined for every parsed i64.
fn signature_in_window(now_ms: i64, timestamp_ms: i64) -> bool {
    now_ms.abs_diff(timestamp_ms) <= SIGNATURE_WINDOW_MS as u64
}

// ---------------------------------------------------------------------------
// Guards: rate limiting and the signature replay cache (shared by all instances through
// PostgreSQL, see migrations/0018_shared_state.sql), and KDF concurrency (per process, CPU-bound)
// ---------------------------------------------------------------------------

pub struct Guard {
    db: sqlx::PgPool,
    kdf: Semaphore,
}

impl Guard {
    pub fn new(db: sqlx::PgPool) -> Self {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        Self { db, kdf: Semaphore::new(cpus.max(2)) }
    }

    /// Fixed-window counter: at most `max` hits per `window` seconds for `key`, across all instances.
    pub async fn hit(&self, key: &str, max: u32, window: i64) -> AppResult<()> {
        let hits: i32 = sqlx::query_scalar(
            "INSERT INTO rate_limits AS r (key, hits, expires_at) VALUES ($1, 1, now() + make_interval(secs => $2)) \
             ON CONFLICT (key) DO UPDATE SET \
                hits = CASE WHEN r.expires_at <= now() THEN 1 ELSE r.hits + 1 END, \
                expires_at = CASE WHEN r.expires_at <= now() THEN EXCLUDED.expires_at ELSE r.expires_at END \
             RETURNING hits",
        )
        .bind(key)
        .bind(window as f64)
        .fetch_one(&self.db)
        .await?;
        if hits as u32 > max {
            return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Too many attempts, try later"));
        }
        Ok(())
    }

    /// Whether `key` has its `max` hits already, without another one: for what is counted only once it is done.
    pub(crate) async fn spent(&self, key: &str, max: u32) -> AppResult<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM rate_limits WHERE key = $1 AND expires_at > now() AND hits >= $2)",
        )
        .bind(key)
        .bind(max as i32)
        .fetch_one(&self.db)
        .await?)
    }

    pub async fn reset(&self, key: &str) {
        if let Err(e) = sqlx::query("DELETE FROM rate_limits WHERE key = $1").bind(key).execute(&self.db).await {
            tracing::warn!("rate limit reset failed: {e}");
        }
    }

    /// False when this (normalised) signature was already used, on any instance.
    async fn fresh_signature(&self, sig: &[u8], ts_ms: i64) -> AppResult<bool> {
        let expires = ts_ms / 1000 + SIGNATURE_WINDOW_MS / 1000 + 1;
        let inserted = sqlx::query(
            "INSERT INTO seen_signatures (hash, expires_at) VALUES ($1, to_timestamp($2)) ON CONFLICT DO NOTHING",
        )
        .bind(crypto::sha256(sig).as_slice())
        .bind(expires as f64)
        .execute(&self.db)
        .await?
        .rows_affected();
        Ok(inserted == 1)
    }

    /// A slot of the KDF concurrency, for Argon2id that does not run through `derive_keys`.
    pub async fn kdf_permit(&self) -> AppResult<tokio::sync::SemaphorePermit<'_>> {
        self.kdf.acquire().await.map_err(|_| AppError::internal("kdf semaphore closed"))
    }

    /// Deletes expired counters and signatures (hourly housekeeping).
    pub async fn purge(&self) {
        let _ = sqlx::query("DELETE FROM rate_limits WHERE expires_at < now()").execute(&self.db).await;
        let _ = sqlx::query("DELETE FROM seen_signatures WHERE expires_at < now()").execute(&self.db).await;
        let _ = sqlx::query("DELETE FROM dbsc_challenges WHERE expires_at < now()").execute(&self.db).await;
    }
}

/// Runs Argon2id off the async runtime, bounded to the number of CPUs.
pub async fn derive_keys(st: &AppState, password: &str, salt: &[u8], params: KdfParams) -> AppResult<PasswordKeys> {
    let _permit = st.guard.kdf_permit().await?;
    let (password, salt) = (zeroize::Zeroizing::new(password.to_string()), salt.to_vec());
    tokio::task::spawn_blocking(move || crypto::derive_password_keys(&password, &salt, params))
        .await
        .map_err(|e| AppError::internal(format!("kdf task: {e}")))
}

// ---------------------------------------------------------------------------
// AAD labels: bind every ciphertext to its owner so blobs cannot be swapped
// ---------------------------------------------------------------------------

pub fn user_secret_aad(user: Uuid) -> Vec<u8> {
    format!("user-secret:{user}").into_bytes()
}
fn totp_aad(user: Uuid) -> Vec<u8> {
    format!("user-totp:{user}").into_bytes()
}
fn session_aad(id_hash: &[u8]) -> Vec<u8> {
    format!("session:{}", crypto::hex(id_hash)).into_bytes()
}

// ---------------------------------------------------------------------------
// Authenticated request context
// ---------------------------------------------------------------------------

pub struct Session {
    pub user_id: Uuid,
    pub email: String,
    pub name: String,
    pub public_key: [u8; 32],
    /// The user's X25519 secret key, unlocked for the duration of this request only.
    pub secret: Secret32,
    pub id_hash: Vec<u8>,
    pub ip: String,
    /// Set when the request authenticated with an API token instead of a browser session.
    pub token: Option<crate::integrations::TokenInfo>,
    /// A second factor was proven or enrolled in this session. Without it only `MFA_SETUP_PATHS` answer.
    pub mfa: bool,
    /// The companies this request opened and the version of the key it read first (`CompanyCtx::open`).
    pub(crate) keys: Mutex<HashMap<Uuid, i32>>,
}

impl Session {
    /// Whether a company this request opened has another key by now.
    async fn key_replaced(&self, db: &sqlx::PgPool) -> bool {
        let (ids, versions): (Vec<Uuid>, Vec<i32>) =
            self.keys.lock().expect("not poisoned").iter().map(|(id, v)| (*id, *v)).unzip();
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM unnest($1::uuid[], $2::int[]) k(id, version) \
             JOIN companies c ON c.id = k.id WHERE c.key_version <> k.version)",
        )
        .bind(ids)
        .bind(versions)
        .fetch_one(db)
        .await
        .unwrap_or(false)
    }
}

/// Everything a session of a user who must change their password may reach (`users.password_change_required`).
const PASSWORD_CHANGE_PATHS: &[&str] = &["/api/me", "/api/auth/logout", "/api/auth/password"];

/// `403 password_change_required`.
pub fn password_change_required() -> AppError {
    AppError::new(StatusCode::FORBIDDEN, "password_change_required", "Change your password first")
}

/// Everything a session without a second factor may reach: enough to enrol one, nothing with company data.
const MFA_SETUP_PATHS: &[&str] = &[
    "/api/me",
    "/api/auth/logout",
    "/api/auth/totp/setup",
    "/api/auth/totp/enable",
    "/api/auth/passkeys/options",
    "/api/auth/passkeys",
    "/api/auth/verify-email/resend",
];

#[derive(Clone)]
pub struct Auth(pub Arc<Session>);

impl Deref for Auth {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Auth {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<Auth>().cloned().ok_or_else(|| AppError::unauthorized("unauthenticated"))
    }
}

/// Client IP: the socket peer, or the last `X-Forwarded-For` hop when behind a trusted proxy (in the last
/// header line: a proxy may append its own line after one the client sent).
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, cfg: &Config) -> String {
    let forwarded = cfg
        .trust_proxy
        .then(|| {
            let last = headers.get_all("x-forwarded-for").iter().next_back()?;
            last.to_str().ok()?.rsplit(',').next()?.trim().parse::<IpAddr>().ok()
        })
        .flatten();
    forwarded.or(peer.map(|p| p.ip())).map(|ip| ip.to_canonical().to_string()).unwrap_or_else(|| "127.0.0.1".into())
}

/// The address limits are counted by: an IPv4 address as it is, an IPv6 address by its /64, which one home or server line
/// has whole. The audit log and the session binding keep the full address.
pub fn network(ip: &str) -> String {
    match ip.parse() {
        Ok(IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let [a, b, c, d, ..] = v6.segments();
            format!("{}/64", std::net::Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
        _ => ip.to_string(),
    }
}

pub(crate) fn ip_matches(binding: IpBinding, a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (a.parse::<IpAddr>(), b.parse::<IpAddr>()) else { return binding == IpBinding::Off };
    match (binding, a, b) {
        (IpBinding::Off, ..) => true,
        (IpBinding::Strict, a, b) => a == b,
        (IpBinding::Subnet, IpAddr::V4(a), IpAddr::V4(b)) => a.octets()[..3] == b.octets()[..3],
        (IpBinding::Subnet, IpAddr::V6(a), IpAddr::V6(b)) => a.segments()[..3] == b.segments()[..3],
        _ => false,
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// The User-Agent as sessions store and compare it (at most 512 characters).
pub(crate) fn user_agent(headers: &HeaderMap) -> String {
    header_str(headers, "user-agent").chars().take(512).collect()
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<([u8; 32], Secret32)> {
    let raw = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).find_map(|cookies| {
        cookies.split(';').find_map(|c| c.trim().strip_prefix(name)?.strip_prefix('=').map(str::to_string))
    })?;
    let bytes = zeroize::Zeroizing::new(crypto::b64u_decode(&raw)?);
    if bytes.len() != 64 {
        return None;
    }
    let sid: [u8; 32] = bytes[..32].try_into().ok()?;
    let key: [u8; 32] = bytes[32..].try_into().ok()?;
    Some((sid, zeroize::Zeroizing::new(key)))
}

fn session_cookie(cfg: &Config, value: &str, max_age: i64) -> HeaderValue {
    let secure = if cfg.secure_cookie() { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}",
        cfg.cookie_name()
    ))
    .expect("cookie value is ASCII")
}

/// Middleware for every authenticated route.
pub async fn require_session(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let (state, limit) = (st.clone(), (st.time_limit)(req.uri().path()));
    let read = matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD);
    let run = async move {
        let req = match authenticate(&st, req).await {
            Ok(req) => req,
            Err(e) => return e.into_response(),
        };
        let auth = req.extensions().get::<Auth>().expect("authenticated").clone();
        let work = async {
            match read {
                true => next.run(req).await,
                false => write_once(&st, req, next).await.unwrap_or_else(IntoResponse::into_response),
            }
        };
        let (res, wrote) = idempotency::watch(work).await;
        // The records were sealed anew after this request read the key: nothing is wrong with them. A write that saved
        // something is not to be sent again.
        let failed = res.status() == StatusCode::INTERNAL_SERVER_ERROR;
        if failed && (read || !wrote) && auth.key_replaced(&st.db).await {
            tracing::info!("the company key was rotated during this request");
            return AppError::conflict("key_rotated", "The company key was rotated, please retry").into_response();
        }
        res
    };
    if read { run.await } else { to_its_end(&state, limit, run).await }
}

/// A write runs to its end in a task of its own: hyper drops a handler's future when the client disconnects (a
/// closed tab, a proxy's timeout), which would stop a write between its steps (a bank line saved as matched
/// before its payments are recorded). Only the response is lost then. It ends at `limit`, and a stopping server waits
/// for it a little.
pub(crate) async fn to_its_end(
    st: &AppState,
    limit: std::time::Duration,
    run: impl Future<Output = Response> + Send + 'static,
) -> Response {
    use tracing::Instrument;
    let working = st.work();
    let run = async move {
        let done = crate::within(limit, false, run).await;
        drop(working);
        done
    };
    tokio::spawn(run.in_current_span()).await.unwrap_or_else(|e| {
        tracing::error!("request handler failed: {e}");
        AppError::internal("request handler failed").into_response()
    })
}

/// A write with an `Idempotency-Key` is done once per user and key.
async fn write_once(st: &AppState, req: Request, next: Next) -> AppResult<Response> {
    let (mut parts, body) = req.into_parts();
    // Taken off here: the key opens the kept answer, so no handler sees or logs it.
    let Some(key) = parts.headers.remove(idempotency::HEADER) else {
        return Ok(next.run(Request::from_parts(parts, body)).await);
    };
    let user = parts.extensions.get::<Auth>().expect("authenticated").user_id;
    let bytes = read_body(body).await?;
    let method = parts.method.clone();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
    let work = next.run(Request::from_parts(parts, Body::from(bytes.clone())));
    idempotency::once(&st.db, user, &key, (&method, &path, &bytes), work).await
}

async fn read_body(body: Body) -> AppResult<axum::body::Bytes> {
    axum::body::to_bytes(body, BODY_LIMIT).await.map_err(|_| AppError::bad_request("Request body too large"))
}

pub(crate) async fn revoke_session(st: &AppState, id_hash: &[u8], user: Uuid, ip: &str, reason: &str) {
    let _ = sqlx::query("DELETE FROM sessions WHERE id_hash = $1").bind(id_hash).execute(&st.db).await;
    audit(&st.db, None, Some(user), "session.revoked_suspicious", json!({ "reason": reason }), ip).await;
}

async fn authenticate(st: &AppState, req: Request) -> AppResult<Request> {
    let (mut parts, body) = req.into_parts();
    let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let ip = client_ip(&parts.headers, peer, &st.cfg);
    // API tokens (Authorization: Bearer) stand in for cookie, device signature and binding.
    if let Some(session) = crate::integrations::bearer_session(st, &parts, &ip).await? {
        parts.extensions.insert(Auth(Arc::new(session)));
        return Ok(Request::from_parts(parts, body));
    }
    let (sid, skey) =
        read_cookie(&parts.headers, st.cfg.cookie_name()).ok_or_else(|| AppError::unauthorized("unauthenticated"))?;
    let id_hash = crypto::sha256(&sid).to_vec();

    let row = sqlx::query(
        "SELECT s.user_id, s.secret_enc, s.device_key, s.fingerprint, s.user_agent, s.ip, s.last_seen_at, \
                s.expires_at, s.mfa, u.email, u.name, u.public_key, u.password_change_required, \
                s.dbsc_key IS NOT NULL AS dbsc, s.dbsc_cookie, s.dbsc_until, s.dbsc_cookie_prev, s.dbsc_prev_until \
         FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.id_hash = $1",
    )
    .bind(&id_hash)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::unauthorized("unauthenticated"))?;
    let user_id: Uuid = row.get("user_id");

    let now = OffsetDateTime::now_utc();
    let last_seen: OffsetDateTime = row.get("last_seen_at");
    let expires: OffsetDateTime = row.get("expires_at");
    if expires <= now || (now - last_seen).whole_seconds() > st.cfg.session_idle_secs {
        sqlx::query("DELETE FROM sessions WHERE id_hash = $1").bind(&id_hash).execute(&st.db).await?;
        return Err(AppError::unauthorized("session_expired"));
    }

    // Requests without device headers (e.g. an address-bar visit) are refused but do not burn the session.
    let ua = user_agent(&parts.headers);
    let fp = header_str(&parts.headers, "x-einv-fp");
    if fp.is_empty() || !parts.headers.contains_key("x-einv-sig") {
        return Err(AppError::unauthorized("bad_signature"));
    }
    // Binding checks: a cookie replayed from another browser or network is revoked on first use.
    let reason = if ua != row.get::<String, _>("user_agent") {
        Some("user_agent")
    } else if !crypto::ct_eq(fp.as_bytes(), row.get::<String, _>("fingerprint").as_bytes()) {
        Some("fingerprint")
    } else if !ip_matches(st.cfg.ip_binding, &ip, &row.get::<String, _>("ip")) {
        Some("ip")
    } else {
        None
    };
    if let Some(reason) = reason {
        revoke_session(st, &id_hash, user_id, &ip, reason).await;
        return Err(AppError::unauthorized("session_binding_mismatch"));
    }
    // A session Chrome bound to the device's key (DBSC, B163): its short-lived cookie too, which only that key renews.
    // Never dropped on the device signature alone: a copied browser profile carries that key. With `DBSC` off the
    // cookie is not asked for.
    if st.cfg.dbsc && row.get::<bool, _>("dbsc") && !crate::dbsc::bound(&parts.headers, &row, now) {
        return Err(AppError::unauthorized("dbsc_refresh_required"));
    }

    // Proof of possession of the device key.
    let ts: i64 =
        header_str(&parts.headers, "x-einv-ts").parse().map_err(|_| AppError::unauthorized("bad_signature"))?;
    if !signature_in_window(now.unix_timestamp() * 1000, ts) {
        return Err(AppError::unauthorized("bad_signature"));
    }
    let sig = crypto::b64u_decode(header_str(&parts.headers, "x-einv-sig"))
        .and_then(|b| Signature::from_slice(&b).ok())
        .ok_or_else(|| AppError::unauthorized("bad_signature"))?
        .normalize_s(); // canonical form, so a malleated copy cannot bypass the replay cache
    let bytes = read_body(body).await?;
    let path = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let message = format!("{ts}\n{}\n{path}\n{}", parts.method, crypto::hex(&crypto::sha256(&bytes)));
    let device_key: Vec<u8> = row.get("device_key");
    let valid = VerifyingKey::from_sec1_bytes(&device_key).is_ok_and(|k| k.verify(message.as_bytes(), &sig).is_ok());
    if !valid {
        revoke_session(st, &id_hash, user_id, &ip, "signature").await;
        return Err(AppError::unauthorized("bad_signature"));
    }
    // Not a forged one: a browser sends a request again by itself when its connection closed without an answer. Nothing
    // is done or answered here; the client signs the request anew.
    if !st.guard.fresh_signature(&sig.to_bytes(), ts).await? {
        return Err(AppError::conflict("request_repeated", "This request was already received: sign it again"));
    }
    let mfa: bool = row.get("mfa");
    // An owner or admin asked for a new password (`team::require_password_change`): nothing else until then, not
    // even enrolling a second factor, which would outlive the change.
    if row.get::<bool, _>("password_change_required") {
        if !PASSWORD_CHANGE_PATHS.contains(&parts.uri.path()) {
            return Err(password_change_required());
        }
    } else if !mfa && !MFA_SETUP_PATHS.contains(&parts.uri.path()) {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "mfa_setup_required",
            "Set up a passkey or an authenticator app first",
        ));
    }

    let secret = crypto::decrypt_key(&skey, &session_aad(&id_hash), row.get::<Vec<u8>, _>("secret_enc").as_slice())
        .map_err(|_| AppError::unauthorized("unauthenticated"))?;
    if (now - last_seen).whole_seconds() > 60 {
        sqlx::query("UPDATE sessions SET last_seen_at = now() WHERE id_hash = $1")
            .bind(&id_hash)
            .execute(&st.db)
            .await?;
    }
    let public_key: Vec<u8> = row.get("public_key");
    parts.extensions.insert(Auth(Arc::new(Session {
        user_id,
        email: row.get("email"),
        name: row.get("name"),
        public_key: public_key.try_into().map_err(|_| AppError::internal("bad public key length"))?,
        secret,
        id_hash,
        ip,
        token: None,
        mfa,
        keys: Mutex::default(),
    })));
    Ok(Request::from_parts(parts, Body::from(bytes)))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> (Router<AppState>, Router<AppState>) {
    let public = Router::new()
        .route("/api/auth/register", post(register))
        .route("/api/auth/login", post(login))
        .route("/api/auth/recover", post(recover))
        .route("/api/auth/forgot", post(forgot))
        .route("/api/auth/reset", post(reset));
    let private = Router::new()
        .route("/api/auth/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/auth/password", post(change_password))
        .route("/api/auth/sessions", get(list_sessions))
        .route("/api/auth/sessions/{id}", delete(revoke_one_session))
        .route("/api/auth/totp/setup", post(totp_setup))
        .route("/api/auth/totp/enable", post(totp_enable))
        .route("/api/auth/totp/disable", post(totp_disable));
    (public, private)
}

#[derive(Serialize)]
pub(crate) struct UserOut {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) email: String,
    pub(crate) totp_enabled: bool,
}

/// Device binding sent with register, login and recover.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct DeviceIn {
    device_key: String,
    pub(crate) fingerprint: String,
}

impl DeviceIn {
    pub(crate) fn check(&self, e: &mut Errors) -> Vec<u8> {
        let key = crypto::b64u_decode(&self.device_key)
            .filter(|k| k.len() == 65 && VerifyingKey::from_sec1_bytes(k).is_ok())
            .unwrap_or_default();
        if key.is_empty() {
            e.add("device_key", "invalid");
        }
        if self.fingerprint.len() != 64 || !self.fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
            e.add("fingerprint", "invalid");
        }
        key
    }
}

/// Length 12-256 and a blocklist instead of composition rules (NIST SP 800-63B §3.1.1.2: at least 8,
/// allow 64 or more, refuse commonly used, expected or compromised values). `email` is the account's,
/// for the context-specific check.
pub(crate) fn password_rules(e: &mut Errors, field: &str, password: &str, email: &str) {
    match password.chars().count() {
        0 => e.add(field, "required"),
        1..12 => e.add(field, "too_short"),
        257.. => e.add(field, "too_long"),
        _ if weak_password(password, email) => e.add(field, "too_common"),
        _ => {}
    }
}

const SEQUENCES: [&str; 3] =
    ["abcdefghijklmnopqrstuvwxyz", "012345678901234567890123456789", "qwertyuiopasdfghjklzxcvbnm"];
/// Base words of the most used passwords, and the product's own name.
const COMMON: [&str; 16] = [
    "password",
    "qwerty",
    "letmein",
    "welcome",
    "admin",
    "administrator",
    "iloveyou",
    "monkey",
    "dragon",
    "football",
    "baseball",
    "sunshine",
    "princess",
    "master",
    "trustno",
    "fiscenvo",
];

/// The passwords found most often in breach corpuses (NIST SP 800-63B rev. 4 §3.1.1.2): whole passwords of 12
/// characters or more and base words, lowercase and sorted (`assets/passwords/README.md`).
static BREACHED: std::sync::LazyLock<Vec<&str>> =
    std::sync::LazyLock::new(|| include_str!("../assets/passwords/common.txt").lines().collect());

fn breached(word: &str) -> bool {
    BREACHED.binary_search(&word).is_ok()
}

/// Repeated or sequential characters, a password of a breach corpus, a common or breached word with only digits or
/// symbols around it (letters written as digits do not help: "P@ssw0rd2024!", "Summer2024!!"), or the name part of the
/// account's email.
fn weak_password(password: &str, email: &str) -> bool {
    let p = password.to_lowercase();
    let distinct = p.chars().collect::<std::collections::HashSet<_>>().len();
    let sequence = SEQUENCES.iter().any(|s| s.contains(&p) || s.chars().rev().collect::<String>().contains(&p));
    let base: String = p
        .trim_matches(|c: char| !c.is_alphabetic())
        .chars()
        .map(|c| match c {
            '0' => 'o',
            '1' => 'i',
            '3' => 'e',
            '4' | '@' => 'a',
            '5' | '$' => 's',
            '7' => 't',
            c => c,
        })
        .collect();
    let name = email.split('@').next().unwrap_or_default().to_lowercase();
    // A base of three letters or fewer is left to the other checks: refusing every password around "cat" would refuse
    // strong ones too.
    let listed = breached(&p) || (base.chars().count() >= 4 && breached(&base));
    distinct < 5
        || sequence
        || listed
        || COMMON.contains(&base.as_str())
        || (name.chars().count() >= 4 && p.contains(&name))
}

/// A new password may not repeat the current one or the previous `PASSWORD_HISTORY - 1` (FTA Tax
/// Accounting Software checklist: password history).
const PASSWORD_HISTORY: i64 = 5;

/// `password_reused` when `password` is the current password or one kept in `password_history`. One
/// Argon2id run per stored verifier, each with its own salt and parameters.
async fn ensure_new_password(st: &AppState, user: &StoredUser, field: &str, password: &str) -> AppResult<()> {
    let rows = sqlx::query(
        "SELECT kdf_salt, kdf_params, auth_hash FROM password_history WHERE user_id = $1 ORDER BY id DESC LIMIT $2",
    )
    .bind(user.id)
    .bind(PASSWORD_HISTORY - 1)
    .fetch_all(&st.db)
    .await?;
    let previous = rows.iter().map(|r| {
        let params = KdfParams::decode(r.get("kdf_params")).unwrap_or(st.cfg.kdf);
        (r.get::<Vec<u8>, _>("kdf_salt"), params, r.get::<Vec<u8>, _>("auth_hash"))
    });
    for (salt, params, hash) in
        std::iter::once((user.salt.clone(), user.params, user.auth_hash.clone())).chain(previous)
    {
        if crypto::ct_eq(&derive_keys(st, password, &salt, params).await?.auth_hash, &hash) {
            return Err(AppError::field(field, "password_reused"));
        }
    }
    Ok(())
}

/// Keeps the verifier of the password being replaced and drops what is beyond the history. Call in the
/// transaction that replaces it, before `UPDATE users`.
async fn remember_password(tx: &mut sqlx::PgConnection, user: Uuid) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO password_history (user_id, kdf_salt, kdf_params, auth_hash) \
         SELECT id, kdf_salt, kdf_params, auth_hash FROM users WHERE id = $1",
    )
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM password_history WHERE user_id = $1 AND id NOT IN \
         (SELECT id FROM password_history WHERE user_id = $1 ORDER BY id DESC LIMIT $2)",
    )
    .bind(user)
    .bind(PASSWORD_HISTORY - 1)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Request metadata every auth handler needs.
pub struct ReqMeta {
    pub ip: String,
    pub user_agent: String,
    /// Local mode, a request made on this computer itself: from a loopback address, to a local host name, through no
    /// proxy. An HTTP tunnel the owner runs (cloudflared, ngrok http) connects from loopback too, but sends the public
    /// host name or adds forwarding headers. A raw TCP relay (ngrok tcp, ssh -R) passes as here, so this alone never
    /// proves anything.
    pub here: bool,
}

impl ReqMeta {
    /// The key of every per-address limit ([`network`]).
    pub(crate) fn network(&self) -> String {
        network(&self.ip)
    }
}

/// Headers a proxy or tunnel adds on the way.
const FORWARDING: [&str; 6] =
    ["forwarded", "x-forwarded-for", "x-forwarded-host", "x-real-ip", "cf-connecting-ip", "true-client-ip"];

fn from_here(parts: &Parts, ip: &str, cfg: &Config) -> bool {
    let host = match parts.headers.get(header::HOST) {
        Some(h) => h.to_str().ok().and_then(|h| h.parse::<axum::http::uri::Authority>().ok()),
        None => parts.uri.authority().cloned(),
    };
    cfg.local.is_some()
        && !cfg.trust_proxy
        && ip.parse::<IpAddr>().is_ok_and(|a| a.is_loopback())
        && host.is_some_and(|h| crate::config::is_local(h.host()))
        && !FORWARDING.iter().any(|h| parts.headers.contains_key(*h))
}

impl<S: Send + Sync> FromRequestParts<S> for ReqMeta
where
    AppState: axum::extract::FromRef<S>,
{
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let st = <AppState as axum::extract::FromRef<S>>::from_ref(state);
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        let ip = client_ip(&parts.headers, peer, &st.cfg);
        let here = from_here(parts, &ip, &st.cfg);
        Ok(Self { ip, user_agent: user_agent(&parts.headers), here })
    }
}

/// A new session's cookie, and for a full one the invitation to bind it to the device (`dbsc::registration`).
pub(crate) struct NewSession {
    cookie: HeaderValue,
    registration: Option<HeaderValue>,
}

pub(crate) async fn create_session(
    st: &AppState,
    user: Uuid,
    secret: &[u8; 32],
    device_key: &[u8],
    fingerprint: &str,
    meta: &ReqMeta,
    mfa: bool,
) -> AppResult<NewSession> {
    let sid: [u8; 32] = crypto::random_bytes();
    let skey = crypto::random_key();
    let id_hash = crypto::sha256(&sid);
    sqlx::query(
        "INSERT INTO sessions (id_hash, user_id, secret_enc, device_key, fingerprint, user_agent, ip, expires_at, mfa) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now() + make_interval(secs => $8), $9)",
    )
    .bind(id_hash.as_slice())
    .bind(user)
    .bind(crypto::encrypt(&skey, &session_aad(&id_hash), secret))
    .bind(device_key)
    .bind(fingerprint.to_ascii_lowercase())
    .bind(&meta.user_agent)
    .bind(&meta.ip)
    .bind(st.cfg.session_ttl_secs as f64)
    .bind(mfa)
    .execute(&st.db)
    .await?;
    let value = zeroize::Zeroizing::new(crypto::b64u(&[sid.as_slice(), skey.as_slice()].concat()));
    let registration = if mfa { crate::dbsc::registration(st, &id_hash).await? } else { None };
    Ok(NewSession { cookie: session_cookie(&st.cfg, &value, st.cfg.session_ttl_secs), registration })
}

pub(crate) fn with_cookie(status: StatusCode, session: NewSession, body: impl Serialize) -> Response {
    let mut res = (status, Json(body)).into_response();
    res.headers_mut().insert(header::SET_COOKIE, session.cookie);
    with_registration(res, session.registration)
}

/// The DBSC registration header on a response, when there is one.
pub(crate) fn with_registration(mut res: Response, registration: Option<HeaderValue>) -> Response {
    if let Some(r) = registration {
        res.headers_mut().insert("secure-session-registration", r);
    }
    res
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RegisterIn {
    name: String,
    email: String,
    password: String,
    /// An invitation token for this email: on a local install, how everyone after its first account signs up.
    invitation: Option<String>,
    #[serde(flatten)]
    device: DeviceIn,
}

async fn register(State(st): State<AppState>, meta: ReqMeta, Input(req): Input<RegisterIn>) -> AppResult<Response> {
    st.guard.hit(&format!("register:{}", meta.network()), 10, 3600).await?;
    let email = req.email.to_lowercase();
    let mut e = Errors::default();
    e.text("name", &req.name, 1, 100);
    if !is_email(&email) {
        e.add("email", "invalid_email");
    }
    password_rules(&mut e, "password", &req.password, &email);
    let device_key = req.device.check(&mut e);
    e.finish()?;
    // A local install keeps one business's books, and may be open to the network or the internet: after its first
    // account, only someone invited to one of its companies signs up (docs/OPERATIONS.md "Local mode").
    let invitation_required = || {
        AppError::new(
            StatusCode::FORBIDDEN,
            "invitation_required",
            "New accounts here need an invitation: ask the owner to invite you from Team, then open the invitation link",
        )
    };
    let mut first = false;
    if st.cfg.local.is_some() {
        first = sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM users)").fetch_one(&st.db).await?;
        if !first && !crate::team::invited(&st, req.invitation.as_deref(), &email).await {
            return Err(invitation_required());
        }
    }

    let salt: [u8; 16] = crypto::random_bytes();
    let keys = derive_keys(&st, &req.password, &salt, st.cfg.kdf).await?;
    let (secret, public) = crypto::keypair();
    let id = Uuid::now_v7();
    let mut tx = crate::db::begin(&st.db).await?;
    if first {
        // Two first sign-ups at once (the check above is before the key derivation): one at a time from here, and
        // only one of them is the install's first account.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('local:first_account', 0))")
            .execute(&mut *tx)
            .await?;
        let still: bool = sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM users)").fetch_one(&mut *tx).await?;
        if !still {
            return Err(invitation_required());
        }
    }
    let inserted = sqlx::query(
        "INSERT INTO users (id, email, name, kdf_salt, kdf_params, auth_hash, public_key, secret_key_enc) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (email) DO NOTHING",
    )
    .bind(id)
    .bind(&email)
    .bind(&req.name)
    .bind(salt.as_slice())
    .bind(st.cfg.kdf.encode())
    .bind(keys.auth_hash.as_slice())
    .bind(public.as_slice())
    .bind(crypto::encrypt(&keys.kek, &user_secret_aad(id), secret.as_ref()))
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(AppError::conflict("email_taken", "An account with this email already exists"));
    }
    tx.commit().await?;
    // No factor yet: the session can only enrol one, before any company exists.
    let cookie = create_session(&st, id, &secret, &device_key, &req.device.fingerprint, &meta, false).await?;
    let first_device = crate::alerts::device(&req.device.fingerprint, &meta.ip);
    audit(&st.db, None, Some(id), "user.registered", first_device, &meta.ip).await;
    crate::passkeys::send_verification(&st, id, &email).await?;
    Ok(with_cookie(
        StatusCode::CREATED,
        cookie,
        json!({ "user": UserOut { id, name: req.name, email, totp_enabled: false } }),
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LoginIn {
    email: String,
    password: String,
    totp: Option<String>,
    email_code: Option<String>,
    #[serde(flatten)]
    device: DeviceIn,
}

struct StoredUser {
    id: Uuid,
    name: String,
    email: String,
    salt: Vec<u8>,
    params: KdfParams,
    auth_hash: Vec<u8>,
    secret_enc: Vec<u8>,
    totp_enc: Option<Vec<u8>>,
    totp_last_step: i64,
}

async fn load_user(st: &AppState, by_email: Option<&str>, by_id: Option<Uuid>) -> AppResult<Option<StoredUser>> {
    let row = sqlx::query(
        "SELECT id, name, email, kdf_salt, kdf_params, auth_hash, secret_key_enc, totp_enc, totp_last_step \
         FROM users WHERE email = $1 OR id = $2",
    )
    .bind(by_email)
    .bind(by_id)
    .fetch_optional(&st.db)
    .await?;
    Ok(row.map(|r| StoredUser {
        id: r.get("id"),
        name: r.get("name"),
        email: r.get("email"),
        salt: r.get("kdf_salt"),
        params: KdfParams::decode(r.get("kdf_params")).unwrap_or(st.cfg.kdf),
        auth_hash: r.get("auth_hash"),
        secret_enc: r.get("secret_key_enc"),
        totp_enc: r.get("totp_enc"),
        totp_last_step: r.get("totp_last_step"),
    }))
}

/// Verifies a password; on success returns the KEK. Always spends one KDF run, even for unknown users,
/// so response timing does not reveal which emails exist.
async fn verify_password(st: &AppState, user: Option<&StoredUser>, password: &str) -> AppResult<Option<PasswordKeys>> {
    let (salt, params) = match user {
        Some(u) => (u.salt.clone(), u.params),
        None => (vec![0u8; 16], st.cfg.kdf),
    };
    let keys = derive_keys(st, password, &salt, params).await?;
    Ok(user.filter(|u| crypto::ct_eq(&keys.auth_hash, &u.auth_hash)).map(|_| keys))
}

fn build_totp(secret: &[u8]) -> AppResult<totp_rs::Totp> {
    totp_rs::Builder::new()
        .with_algorithm(totp_rs::Algorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(secret.to_vec())
        .build()
        .map_err(|e| AppError::internal(format!("totp: {e:?}")))
}

/// Checks a TOTP code and burns its time step so a code works only once, noting who used it (`device`, the browser's
/// device key): `invalid_totp` for a code that does not verify, `totp_reused` for a
/// right one whose step was used already (a retry after a lost answer, or a replay).
async fn check_totp(
    st: &AppState,
    user: Uuid,
    secret: &[u8],
    code: &str,
    last_step: i64,
    device: &[u8],
    ip: &str,
) -> AppResult<()> {
    let Some(step) = build_totp(secret)?.check_current(code.trim()).map(|s| s as i64) else {
        return Err(AppError::unauthorized("invalid_totp"));
    };
    let fresh = step > last_step
        && sqlx::query(
            "UPDATE users SET totp_last_step = $2, totp_last_device = $3, totp_last_ip = $4 \
             WHERE id = $1 AND totp_last_step < $2",
        )
        .bind(user)
        .bind(step)
        .bind(device)
        .bind(ip)
        .execute(&st.db)
        .await?
        .rows_affected()
            == 1;
    if fresh { Ok(()) } else { Err(AppError::unauthorized("totp_reused")) }
}

/// The device key the session is bound to (none for an API token).
async fn session_device(st: &AppState, auth: &Auth) -> AppResult<Vec<u8>> {
    let key = sqlx::query_scalar("SELECT device_key FROM sessions WHERE id_hash = $1")
        .bind(&auth.id_hash)
        .fetch_optional(&st.db)
        .await?;
    Ok(key.unwrap_or_default())
}

/// A right authenticator code entered again at sign-in. The user's own retry (a lost answer, a second click) comes from
/// the browser and address that used it first and is only recorded; from anywhere else it is a replay of a password and
/// code someone saw, and the user is told (alerts.rs).
async fn totp_reused(st: &AppState, user: Uuid, device: &[u8], meta: &ReqMeta) {
    let first: Option<(Option<Vec<u8>>, Option<String>)> =
        sqlx::query_as("SELECT totp_last_device, totp_last_ip FROM users WHERE id = $1")
            .bind(user)
            .fetch_optional(&st.db)
            .await
            .ok()
            .flatten();
    let (first_device, first_ip) = first.unwrap_or_default();
    let same = first_device.as_deref() == Some(device) && first_ip.as_deref() == Some(meta.ip.as_str());
    let id = |d: &[u8]| (!d.is_empty()).then(|| crypto::hex(&crypto::sha256(d)[..8]));
    let details = json!({
        "device": id(device),
        "first_device": first_device.as_deref().and_then(id),
        "first_ip": first_ip,
    });
    let action = if same { "user.totp_reused" } else { "user.totp_replayed" };
    audit(&st.db, None, Some(user), action, details, &meta.ip).await;
}

async fn login(State(st): State<AppState>, meta: ReqMeta, Input(req): Input<LoginIn>) -> AppResult<Response> {
    let email = req.email.to_lowercase();
    st.guard.hit(&format!("login-ip:{}", meta.network()), 30, 900).await?;
    st.guard.hit(&format!("login:{email}"), 10, 900).await?;
    let mut e = Errors::default();
    let device_key = req.device.check(&mut e);
    e.finish()?;

    let user = load_user(&st, Some(&email), None).await?;
    let keys = verify_password(&st, user.as_ref(), &req.password).await?;
    let (Some(user), Some(keys)) = (user, keys) else {
        audit(&st.db, None, None, "user.login_failed", json!({ "email": email }), &meta.ip).await;
        return Err(AppError::new(StatusCode::UNAUTHORIZED, "invalid_credentials", "Wrong email or password"));
    };
    let secret = crypto::decrypt_key(&keys.kek, &user_secret_aad(user.id), &user.secret_enc)?;
    let mfa = if let Some(totp_enc) = &user.totp_enc {
        let Some(code) = &req.totp else {
            return Err(AppError::new(StatusCode::UNAUTHORIZED, "totp_required", "Enter your authenticator code"));
        };
        let totp_secret = crypto::decrypt(&keys.kek, &totp_aad(user.id), totp_enc)?;
        if let Err(e) = check_totp(&st, user.id, &totp_secret, code, user.totp_last_step, &device_key, &meta.ip).await {
            // The password was right, so whoever this is knows it: the user is told (alerts.rs).
            match e {
                AppError::Api { code: "invalid_totp", .. } => {
                    audit(&st.db, None, Some(user.id), "user.totp_failed", json!({}), &meta.ip).await
                }
                AppError::Api { code: "totp_reused", .. } => totp_reused(&st, user.id, &device_key, &meta).await,
                _ => {}
            }
            return Err(e);
        }
        true
    } else if crate::passkeys::count(&st, user.id).await? > 0 {
        // The passkey is the second factor; a password alone never opens a full session.
        return Err(AppError::new(StatusCode::UNAUTHORIZED, "passkey_required", "Sign in with your passkey"));
    } else {
        // No factor yet: a restricted session that can only enrol one. An account that already holds
        // company keys (created before MFA was mandatory) must first prove its email address too.
        if holds_keys(&st, user.id).await? {
            email_code(&st, user.id, &user.email, "enrol", req.email_code.as_deref(), &meta).await?;
        }
        false
    };
    st.guard.reset(&format!("login:{email}")).await;
    let cookie = create_session(&st, user.id, &secret, &device_key, &req.device.fingerprint, &meta, mfa).await?;
    crate::alerts::signed_in(
        &st,
        user.id,
        &req.device.fingerprint,
        &meta.ip,
        json!({ "method": "password", "mfa": mfa }),
    )
    .await;
    let out = UserOut { id: user.id, name: user.name, email: user.email, totp_enabled: user.totp_enc.is_some() };
    Ok(with_cookie(StatusCode::OK, cookie, json!({ "user": out })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RecoverIn {
    email: String,
    recovery_key: String,
    new_password: String,
    email_code: Option<String>,
    #[serde(flatten)]
    device: DeviceIn,
}

/// Restores an owner's account with a company recovery key: new password, new key pair,
/// the recovered companies re-granted, every other membership waits for an admin re-grant.
async fn recover(State(st): State<AppState>, meta: ReqMeta, Input(req): Input<RecoverIn>) -> AppResult<Response> {
    st.guard.hit(&format!("recover:{}", meta.network()), 10, 3600).await?;
    let email = req.email.to_lowercase();
    let mut e = Errors::default();
    password_rules(&mut e, "new_password", &req.new_password, &email);
    let device_key = req.device.check(&mut e);
    let recovery = crypto::parse_recovery_key(&req.recovery_key);
    if recovery.is_none() {
        e.add("recovery_key", "invalid");
    }
    e.finish()?;
    let recovery_secret = crypto::recovery_secret(&recovery.unwrap());
    let invalid = || AppError::new(StatusCode::UNAUTHORIZED, "invalid_credentials", "Wrong email or recovery key");

    let user = load_user(&st, Some(&email), None).await?.ok_or_else(invalid)?;
    let owned = sqlx::query(
        "SELECT c.id, c.key_version, c.recovery_wrapped_dek FROM memberships m JOIN companies c ON c.id = m.company_id \
         WHERE m.user_id = $1 AND m.role = 'owner'",
    )
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;
    let open = |cid: Uuid, version: i32, wrapped: &[u8]| {
        crypto::open_sealed_key(&recovery_secret, &crate::company::recovery_aad(cid, version), wrapped)
    };
    let recovered: Vec<Uuid> = owned
        .iter()
        .filter(|r| {
            open(r.get("id"), r.get("key_version"), r.get::<Vec<u8>, _>("recovery_wrapped_dek").as_slice()).is_ok()
        })
        .map(|r| r.get("id"))
        .collect();
    if recovered.is_empty() {
        audit(&st.db, None, Some(user.id), "user.recover_failed", json!({}), &meta.ip).await;
        return Err(invalid());
    }
    // Before the emailed code is spent, so a refused password does not cost a new one.
    ensure_new_password(&st, &user, "new_password", &req.new_password).await?;
    // The recovery key is one factor; a code sent to the account's email is the second.
    email_code(&st, user.id, &user.email, "recover", req.email_code.as_deref(), &meta).await?;

    let salt: [u8; 16] = crypto::random_bytes();
    let keys = derive_keys(&st, &req.new_password, &salt, st.cfg.kdf).await?;
    let (secret, public) = crypto::keypair();
    let mut tx = crate::db::begin(&st.db).await?;
    // The companies are locked first, as key rotation does, and their keys opened again under the lock: a
    // rotation since the check above sealed a new key version.
    let mut deks = Vec::new();
    for r in sqlx::query(
        "SELECT id, key_version, recovery_wrapped_dek FROM companies WHERE id = ANY($1) ORDER BY id FOR KEY SHARE",
    )
    .bind(&recovered)
    .fetch_all(&mut *tx)
    .await?
    {
        let (cid, version): (Uuid, i32) = (r.get("id"), r.get("key_version"));
        let dek = open(cid, version, r.get::<Vec<u8>, _>("recovery_wrapped_dek").as_slice()).map_err(|_| invalid())?;
        deks.push((cid, version, dek));
    }
    remember_password(&mut tx, user.id).await?;
    sqlx::query(
        "UPDATE users SET kdf_salt = $2, kdf_params = $3, auth_hash = $4, public_key = $5, secret_key_enc = $6, \
         totp_enc = NULL, totp_last_step = 0, password_change_required = false WHERE id = $1",
    )
    .bind(user.id)
    .bind(salt.as_slice())
    .bind(st.cfg.kdf.encode())
    .bind(keys.auth_hash.as_slice())
    .bind(public.as_slice())
    .bind(crypto::encrypt(&keys.kek, &user_secret_aad(user.id), secret.as_ref()))
    .execute(&mut *tx)
    .await?;
    // The old private key is gone, so every wrapped company key for this user is unreadable now.
    sqlx::query("UPDATE memberships SET wrapped_dek = NULL WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM passkeys WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?; // they wrap the old key
    for (cid, version, dek) in &deks {
        let wrapped = crypto::seal(&public, &crate::company::member_aad(*cid, user.id, *version), dek.as_ref())?;
        sqlx::query("UPDATE memberships SET wrapped_dek = $3 WHERE company_id = $1 AND user_id = $2")
            .bind(cid)
            .bind(user.id)
            .bind(wrapped)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    // Tokens hold company keys of their own: a recovered account starts without them, like sessions.
    sqlx::query("DELETE FROM api_tokens WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    tx.commit().await?;

    for cid in &recovered {
        audit(&st.db, Some(*cid), Some(user.id), "user.recovered", json!({}), &meta.ip).await;
    }
    // TOTP and passkeys were bound to the old keys and are gone: the session must enrol a new factor.
    let cookie = create_session(&st, user.id, &secret, &device_key, &req.device.fingerprint, &meta, false).await?;
    let out = UserOut { id: user.id, name: user.name, email: user.email, totp_enabled: false };
    Ok(with_cookie(StatusCode::OK, cookie, json!({ "user": out })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ForgotIn {
    email: String,
}

/// Emails a single-use reset link. Always answers 204 so it cannot be used to probe for accounts.
async fn forgot(State(st): State<AppState>, meta: ReqMeta, Input(req): Input<ForgotIn>) -> AppResult<StatusCode> {
    let email = req.email.to_lowercase();
    st.guard.hit(&format!("forgot-ip:{}", meta.network()), 10, 3600).await?;
    if st.guard.hit(&format!("forgot:{email}"), 3, 3600).await.is_err() || st.mailer.is_none() {
        return Ok(StatusCode::NO_CONTENT);
    }
    let user: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM users WHERE email = $1").bind(&email).fetch_optional(&st.db).await?;
    if let Some(user) = user {
        let token: [u8; 32] = crypto::random_bytes();
        sqlx::query("DELETE FROM password_resets WHERE user_id = $1").bind(user).execute(&st.db).await?;
        sqlx::query(
            "INSERT INTO password_resets (token_hash, user_id, expires_at) VALUES ($1, $2, now() + interval '1 hour')",
        )
        .bind(crypto::sha256(&token).as_slice())
        .bind(user)
        .execute(&st.db)
        .await?;
        let (subject, body) =
            crate::mail::password_reset(&format!("{}/reset#{}", st.cfg.public_url, crypto::b64u(&token)));
        crate::mail::send_later(&st, vec![email], subject, body);
        audit(&st.db, None, Some(user), "user.password_reset_requested", json!({}), &meta.ip).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ResetIn {
    token: String,
    new_password: String,
    #[serde(flatten)]
    device: DeviceIn,
}

/// Completes an email reset. The old private key is unrecoverable, so every company membership
/// waits for an owner/admin re-grant; they are notified and should verify the person first.
async fn reset(State(st): State<AppState>, meta: ReqMeta, Input(req): Input<ResetIn>) -> AppResult<Response> {
    st.guard.hit(&format!("reset:{}", meta.network()), 10, 3600).await?;
    let mut e = Errors::default();
    let device_key = req.device.check(&mut e);
    e.finish()?;
    let token =
        crypto::b64u_decode(&req.token).filter(|t| t.len() == 32).ok_or_else(|| AppError::field("token", "invalid"))?;
    let token_hash = crypto::sha256(&token);
    let user: Uuid =
        sqlx::query_scalar("SELECT user_id FROM password_resets WHERE token_hash = $1 AND expires_at > now()")
            .bind(token_hash.as_slice())
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(|| AppError::field("token", "invalid"))?;
    let stored = load_user(&st, None, Some(user)).await?.ok_or_else(AppError::not_found)?;
    let mut e = Errors::default();
    password_rules(&mut e, "new_password", &req.new_password, &stored.email);
    e.finish()?;
    ensure_new_password(&st, &stored, "new_password", &req.new_password).await?;
    // Spent only now, so a refused password does not burn the link; one statement, so it works once.
    let spent =
        sqlx::query("DELETE FROM password_resets WHERE token_hash = $1 AND user_id = $2 AND expires_at > now()")
            .bind(token_hash.as_slice())
            .bind(user)
            .execute(&st.db)
            .await?;
    if spent.rows_affected() != 1 {
        return Err(AppError::field("token", "invalid"));
    }

    let salt: [u8; 16] = crypto::random_bytes();
    let keys = derive_keys(&st, &req.new_password, &salt, st.cfg.kdf).await?;
    let (secret, public) = crypto::keypair();
    let mut tx = crate::db::begin(&st.db).await?;
    remember_password(&mut tx, user).await?;
    sqlx::query(
        "UPDATE users SET kdf_salt = $2, kdf_params = $3, auth_hash = $4, public_key = $5, secret_key_enc = $6, \
         totp_enc = NULL, totp_last_step = 0, password_change_required = false WHERE id = $1",
    )
    .bind(user)
    .bind(salt.as_slice())
    .bind(st.cfg.kdf.encode())
    .bind(keys.auth_hash.as_slice())
    .bind(public.as_slice())
    .bind(crypto::encrypt(&keys.kek, &user_secret_aad(user), secret.as_ref()))
    .execute(&mut *tx)
    .await?;
    let companies: Vec<Uuid> =
        sqlx::query_scalar("UPDATE memberships SET wrapped_dek = NULL WHERE user_id = $1 RETURNING company_id")
            .bind(user)
            .fetch_all(&mut *tx)
            .await?;
    // Passkeys wrap the old key; following the emailed link also proves the address.
    sqlx::query("DELETE FROM passkeys WHERE user_id = $1").bind(user).execute(&mut *tx).await?;
    sqlx::query("UPDATE users SET email_verified_at = COALESCE(email_verified_at, now()) WHERE id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(user).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM api_tokens WHERE user_id = $1").bind(user).execute(&mut *tx).await?;
    tx.commit().await?;

    let who = format!("{} <{}>", stored.name, stored.email);
    if companies.is_empty() {
        // Still recorded (and the user alerted) without a company to file it under.
        audit(&st.db, None, Some(user), "user.password_reset", json!({}), &meta.ip).await;
    }
    for cid in &companies {
        audit(&st.db, Some(*cid), Some(user), "user.password_reset", json!({}), &meta.ip).await;
        let admins: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id \
             WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) \
             AND m.role IN ('owner', 'admin') AND m.wrapped_dek IS NOT NULL",
        )
        .bind(cid)
        .fetch_all(&st.db)
        .await?;
        let (subject, body) = crate::mail::access_lost(&who, &format!("{}/c/{cid}/team", st.cfg.public_url));
        crate::mail::send_later(&st, admins, subject, body);
    }
    // Restricted until a new factor is enrolled; company keys wait for an admin re-grant anyway.
    let cookie = create_session(&st, user, &secret, &device_key, &req.device.fingerprint, &meta, false).await?;
    let out = UserOut { id: user, name: stored.name, email: stored.email, totp_enabled: false };
    Ok(with_cookie(StatusCode::OK, cookie, json!({ "user": out })))
}

async fn logout(State(st): State<AppState>, auth: Auth) -> AppResult<Response> {
    sqlx::query("DELETE FROM sessions WHERE id_hash = $1").bind(&auth.id_hash).execute(&st.db).await?;
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(header::SET_COOKIE, session_cookie(&st.cfg, "", 0));
    Ok(res)
}

async fn me(State(st): State<AppState>, auth: Auth) -> AppResult<Json<serde_json::Value>> {
    let (totp_enabled, password_change_required): (bool, bool) =
        sqlx::query_as("SELECT totp_enc IS NOT NULL, password_change_required FROM users WHERE id = $1")
            .bind(auth.user_id)
            .fetch_one(&st.db)
            .await?;
    // Company names are company data: a session without a second factor sees none.
    let companies = if auth.mfa { json!(crate::company::list_for_user(&st, &auth).await?) } else { json!([]) };
    let mut user =
        json!(UserOut { id: auth.user_id, name: auth.name.clone(), email: auth.email.clone(), totp_enabled });
    user["mfa"] = json!(auth.mfa);
    user["password_change_required"] = json!(password_change_required);
    user["email_verified"] = json!(crate::passkeys::email_verified(&st, auth.user_id).await?);
    user["passkeys"] = json!(crate::passkeys::count(&st, auth.user_id).await?);
    Ok(Json(json!({
        "user": user,
        "companies": companies,
        "features": { "email": st.mailer.is_some() },
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PasswordIn {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(st): State<AppState>,
    auth: Auth,
    meta: ReqMeta,
    Input(req): Input<PasswordIn>,
) -> AppResult<StatusCode> {
    st.guard.hit(&format!("password:{}", auth.user_id), 10, 900).await?;
    let mut e = Errors::default();
    password_rules(&mut e, "new_password", &req.new_password, &auth.email);
    e.finish()?;
    let user = load_user(&st, None, Some(auth.user_id)).await?.ok_or_else(AppError::not_found)?;
    let old = verify_password(&st, Some(&user), &req.current_password)
        .await?
        .ok_or_else(|| AppError::field("current_password", "invalid"))?;
    ensure_new_password(&st, &user, "new_password", &req.new_password).await?;
    let salt: [u8; 16] = crypto::random_bytes();
    let new = derive_keys(&st, &req.new_password, &salt, st.cfg.kdf).await?;
    let totp_enc = match &user.totp_enc {
        Some(enc) => {
            let secret = crypto::decrypt(&old.kek, &totp_aad(user.id), enc)?;
            Some(crypto::encrypt(&new.kek, &totp_aad(user.id), &secret))
        }
        None => None,
    };
    let mut tx = crate::db::begin(&st.db).await?;
    remember_password(&mut tx, user.id).await?;
    // Only over what was read: a reset, recovery or TOTP change meanwhile must not get stale keys written back.
    let done = sqlx::query(
        "UPDATE users SET kdf_salt = $2, kdf_params = $3, auth_hash = $4, secret_key_enc = $5, totp_enc = $6, \
         password_change_required = false WHERE id = $1 AND auth_hash = $7 AND totp_enc IS NOT DISTINCT FROM $8",
    )
    .bind(user.id)
    .bind(salt.as_slice())
    .bind(st.cfg.kdf.encode())
    .bind(new.auth_hash.as_slice())
    .bind(crypto::encrypt(&new.kek, &user_secret_aad(user.id), auth.secret.as_ref()))
    .bind(totp_enc)
    .bind(&user.auth_hash)
    .bind(&user.totp_enc)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(account_changed());
    }
    sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND id_hash <> $2")
        .bind(user.id)
        .bind(&auth.id_hash)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(&st.db, None, Some(user.id), "user.password_changed", json!({}), &meta.ip).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_sessions(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Vec<serde_json::Value>>> {
    let rows = sqlx::query(
        "SELECT id_hash, created_at, last_seen_at, ip, user_agent FROM sessions WHERE user_id = $1 ORDER BY last_seen_at DESC LIMIT 100",
    )
    .bind(auth.user_id)
    .fetch_all(&st.db)
    .await?;
    let fmt = |t: OffsetDateTime| t.format(&time::format_description::well_known::Rfc3339).unwrap_or_default();
    Ok(Json(
        rows.iter()
            .map(|r| {
                let id: Vec<u8> = r.get("id_hash");
                json!({
                    "id": crypto::hex(&id[..16]),
                    "created_at": fmt(r.get("created_at")),
                    "last_seen_at": fmt(r.get("last_seen_at")),
                    "ip": r.get::<String, _>("ip"),
                    "user_agent": r.get::<String, _>("user_agent"),
                    "current": id == auth.id_hash,
                })
            })
            .collect(),
    ))
}

async fn revoke_one_session(State(st): State<AppState>, auth: Auth, Path(id): Path<String>) -> AppResult<StatusCode> {
    // The public id is the first 16 bytes of the hash; match on the hex prefix.
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::not_found());
    }
    let done = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND encode(id_hash, 'hex') LIKE $2 || '%'")
        .bind(auth.user_id)
        .bind(id.to_ascii_lowercase())
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 { Err(AppError::not_found()) } else { Ok(StatusCode::NO_CONTENT) }
}

async fn totp_setup(auth: Auth) -> AppResult<Json<serde_json::Value>> {
    let secret = data_encoding::BASE32_NOPAD.encode(&crypto::random_bytes::<20>());
    let label = format!("Fiscenvo:{}", auth.email).replace('@', "%40").replace(' ', "%20");
    let url = format!("otpauth://totp/{label}?secret={secret}&issuer=Fiscenvo&algorithm=SHA1&digits=6&period=30");
    // Rendered here so the browser needs no QR library; it holds nothing the URL does not.
    let qr = qrcode::QrCode::new(url.as_bytes())
        .map_err(|e| AppError::internal(format!("qr: {e}")))?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(200, 200)
        .build();
    Ok(Json(json!({ "secret": secret, "otpauth_url": url, "qr_svg": qr })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TotpIn {
    secret: String,
    code: String,
    password: String,
}

async fn totp_enable(
    State(st): State<AppState>,
    auth: Auth,
    meta: ReqMeta,
    Input(req): Input<TotpIn>,
) -> AppResult<Response> {
    st.guard.hit(&format!("totp:{}", auth.user_id), 10, 900).await?;
    may_enrol(&st.db, &auth).await?;
    let secret = data_encoding::BASE32_NOPAD
        .decode(req.secret.to_ascii_uppercase().as_bytes())
        .ok()
        .filter(|s| s.len() >= 16)
        .ok_or_else(|| AppError::field("secret", "invalid"))?;
    let user = load_user(&st, None, Some(auth.user_id)).await?.ok_or_else(AppError::not_found)?;
    let keys = verify_password(&st, Some(&user), &req.password)
        .await?
        .ok_or_else(|| AppError::field("password", "invalid"))?;
    check_totp(&st, user.id, &secret, &req.code, user.totp_last_step, &session_device(&st, &auth).await?, &meta.ip)
        .await
        .map_err(|_| AppError::field("code", "invalid"))?;
    let mut tx = crate::db::begin(&st.db).await?;
    // Under the user's row lock: the password (so the KEK) is still the one checked, and the first-factor
    // rule still holds.
    let current: bool = sqlx::query_scalar("SELECT auth_hash = $2 FROM users WHERE id = $1 FOR UPDATE")
        .bind(user.id)
        .bind(&user.auth_hash)
        .fetch_one(&mut *tx)
        .await?;
    if !current {
        return Err(account_changed());
    }
    may_enrol(&mut *tx, &auth).await?;
    sqlx::query("UPDATE users SET totp_enc = $2 WHERE id = $1")
        .bind(user.id)
        .bind(crypto::encrypt(&keys.kek, &totp_aad(user.id), &secret))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(&st.db, None, Some(user.id), "user.totp_enabled", json!({}), &meta.ip).await;
    let registration = enrolled_factor(&st, &auth).await?;
    Ok(with_registration(StatusCode::NO_CONTENT.into_response(), registration))
}

async fn totp_disable(
    State(st): State<AppState>,
    auth: Auth,
    meta: ReqMeta,
    Input(req): Input<TotpIn>,
) -> AppResult<StatusCode> {
    st.guard.hit(&format!("totp:{}", auth.user_id), 10, 900).await?;
    let user = load_user(&st, None, Some(auth.user_id)).await?.ok_or_else(AppError::not_found)?;
    let keys = verify_password(&st, Some(&user), &req.password)
        .await?
        .ok_or_else(|| AppError::field("password", "invalid"))?;
    let enc =
        user.totp_enc.as_ref().ok_or_else(|| AppError::bad_request("Two-factor authentication is not enabled"))?;
    let secret = crypto::decrypt(&keys.kek, &totp_aad(user.id), enc)?;
    check_totp(&st, user.id, &secret, &req.code, user.totp_last_step, &session_device(&st, &auth).await?, &meta.ip)
        .await
        .map_err(|_| AppError::field("code", "invalid"))?;
    let mut tx = crate::db::begin(&st.db).await?;
    // The user row lock serialises this with passkey removal, so the last factor cannot go.
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE").bind(user.id).execute(&mut *tx).await?;
    let passkeys: i64 = sqlx::query_scalar("SELECT count(*) FROM passkeys WHERE user_id = $1")
        .bind(user.id)
        .fetch_one(&mut *tx)
        .await?;
    if passkeys == 0 {
        return Err(last_factor());
    }
    sqlx::query("UPDATE users SET totp_enc = NULL, totp_last_step = 0 WHERE id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(&st.db, None, Some(user.id), "user.totp_disabled", json!({}), &meta.ip).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The account's password or keys changed while the request ran (a reset or recovery elsewhere).
pub(crate) fn account_changed() -> AppError {
    AppError::conflict("account_changed", "Your account changed meanwhile. Sign in again and retry.")
}

pub(crate) fn last_factor() -> AppError {
    AppError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "last_factor",
        "This is your last second factor. Add another passkey or an authenticator app first.",
    )
}

/// True when the user has at least one company key (a membership not waiting for a re-grant).
async fn holds_keys(st: &AppState, user: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM memberships WHERE user_id = $1 AND wrapped_dek IS NOT NULL)")
        .bind(user)
        .fetch_one(&st.db)
        .await?)
}

/// A session without a second factor may enrol a first one only: a user who already has a factor must
/// sign in again with it instead of adding another.
pub(crate) async fn may_enrol(db: impl sqlx::PgExecutor<'_>, auth: &Auth) -> AppResult<()> {
    if auth.mfa {
        return Ok(());
    }
    let has_factor: bool = sqlx::query_scalar(
        "SELECT totp_enc IS NOT NULL OR EXISTS (SELECT 1 FROM passkeys WHERE user_id = $1) FROM users WHERE id = $1",
    )
    .bind(auth.user_id)
    .fetch_one(db)
    .await?;
    if has_factor {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "mfa_reauth_required",
            "Sign in again with your passkey or authenticator code",
        ));
    }
    Ok(())
}

/// The session that just enrolled a first factor becomes a full one, which Chrome may then bind to the device (the
/// DBSC registration header for the response).
pub(crate) async fn enrolled_factor(st: &AppState, auth: &Auth) -> AppResult<Option<HeaderValue>> {
    if auth.mfa || auth.token.is_some() {
        return Ok(None);
    }
    sqlx::query("UPDATE sessions SET mfa = true WHERE id_hash = $1").bind(&auth.id_hash).execute(&st.db).await?;
    crate::dbsc::registration(st, &auth.id_hash).await
}

/// The second proof for recovery and for enrolling a first factor on an account that holds company
/// keys: a 6-digit code sent to the account's email. Without `code`, a new one is sent and
/// `email_code_required` returned. A code expires after 10 minutes or 5 wrong attempts.
/// A local install without email shows the code in its own window instead (`local::show_code`,
/// `local_code_required`): being at that computer is the second proof, as it is for the data folder.
async fn email_code(
    st: &AppState,
    user: Uuid,
    email: &str,
    purpose: &str,
    code: Option<&str>,
    meta: &ReqMeta,
) -> AppResult<()> {
    let ip = meta.ip.as_str();
    let window = match (&st.mailer, &st.cfg.local) {
        (Some(_), _) => None,
        // Only a request from this computer itself asks for one (`ReqMeta::here`); a raw TCP relay also looks like
        // one, which is why the code itself is the proof.
        (None, Some(dir)) if meta.here => Some(dir),
        (None, _) => {
            return Err(AppError::new(
                StatusCode::FORBIDDEN,
                "email_code_unavailable",
                "This step needs a code by email, and this server cannot send email. Ask the administrator to set up email.",
            ));
        }
    };
    let hash = |code: &str| crypto::sha256(format!("{user}:{purpose}:{code}").as_bytes());
    let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) else {
        st.guard.hit(&format!("email-code:{user}"), 5, 3600).await?;
        let code = format!("{:06}", u32::from_le_bytes(crypto::random_bytes()) % 1_000_000);
        sqlx::query(
            "INSERT INTO email_codes (user_id, purpose, code_hash, expires_at) \
             VALUES ($1, $2, $3, now() + interval '10 minutes') \
             ON CONFLICT (user_id, purpose) DO UPDATE SET code_hash = EXCLUDED.code_hash, attempts = 0, \
             expires_at = EXCLUDED.expires_at",
        )
        .bind(user)
        .bind(purpose)
        .bind(hash(&code).as_slice())
        .execute(&st.db)
        .await?;
        if let Some(dir) = window {
            crate::local::show_code(dir, email, purpose, &code);
            audit(&st.db, None, Some(user), "user.local_code_shown", json!({ "purpose": purpose }), ip).await;
            return Err(AppError::new(
                StatusCode::UNAUTHORIZED,
                "local_code_required",
                "Enter the code shown in the Fiscenvo window on this computer",
            ));
        }
        let (subject, body) = crate::mail::email_code(&code);
        crate::mail::send_later(st, vec![email.to_string()], subject, body);
        audit(&st.db, None, Some(user), "user.email_code_sent", json!({ "purpose": purpose }), ip).await;
        return Err(AppError::new(StatusCode::UNAUTHORIZED, "email_code_required", "Enter the code we emailed you"));
    };
    // One statement validates and consumes the code, so two concurrent requests cannot both use it.
    let used = sqlx::query(
        "DELETE FROM email_codes WHERE user_id = $1 AND purpose = $2 AND expires_at > now() AND attempts < 5 \
         AND code_hash = $3",
    )
    .bind(user)
    .bind(purpose)
    .bind(hash(code).as_slice())
    .execute(&st.db)
    .await?;
    if used.rows_affected() == 1 {
        return Ok(());
    }
    sqlx::query("UPDATE email_codes SET attempts = attempts + 1 WHERE user_id = $1 AND purpose = $2")
        .bind(user)
        .bind(purpose)
        .execute(&st.db)
        .await?;
    audit(&st.db, None, Some(user), "user.email_code_failed", json!({ "purpose": purpose }), ip).await;
    Err(AppError::new(StatusCode::UNAUTHORIZED, "invalid_email_code", "Wrong or expired code"))
}

/// Re-checks the caller's password for sensitive actions (e.g. new recovery key).
pub async fn confirm_password(st: &AppState, user: Uuid, password: &str) -> AppResult<()> {
    st.guard.hit(&format!("password:{user}"), 10, 900).await?;
    let stored = load_user(st, None, Some(user)).await?.ok_or_else(AppError::not_found)?;
    verify_password(st, Some(&stored), password).await?.ok_or_else(|| AppError::field("password", "invalid"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_count_a_whole_ipv6_network_as_one_address() {
        for (ip, key) in [
            ("203.0.113.7", "203.0.113.7"),
            ("::ffff:203.0.113.7", "::ffff:203.0.113.7"), // `client_ip` writes it as IPv4
            ("2001:db8:1:2::1", "2001:db8:1:2::/64"),
            ("2001:db8:1:2:ffff:ffff:ffff:ffff", "2001:db8:1:2::/64"),
            ("2001:db8:1:3::1", "2001:db8:1:3::/64"),
            ("::1", "::/64"),
            ("", ""),
        ] {
            assert_eq!(network(ip), key, "{ip}");
        }
    }

    #[test]
    fn no_limit_is_counted_by_the_full_address() {
        let mut dirs = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    let found = source.lines().find(|l| l.contains("guard") && l.contains("meta.ip"));
                    assert!(found.is_none_or(|l| l.contains("contains(")), "{}: {found:?}", path.display());
                }
            }
        }
    }

    #[test]
    fn signature_window_handles_boundaries_without_overflow() {
        let now = 1_800_000_000_000i64;
        for timestamp in [now, now - SIGNATURE_WINDOW_MS, now + SIGNATURE_WINDOW_MS] {
            assert!(signature_in_window(now, timestamp), "the five-minute boundary is inclusive");
        }
        for timestamp in [now - SIGNATURE_WINDOW_MS - 1, now + SIGNATURE_WINDOW_MS + 1, i64::MIN, i64::MAX] {
            assert!(!signature_in_window(now, timestamp), "out-of-window timestamps are refused");
        }
        assert!(signature_in_window(i64::MIN, i64::MIN + SIGNATURE_WINDOW_MS));
        assert!(signature_in_window(i64::MAX, i64::MAX - SIGNATURE_WINDOW_MS));
        assert!(!signature_in_window(i64::MIN, i64::MAX));
    }

    #[test]
    fn password_blocklist() {
        let weak = |p: &str| weak_password(p, "aisha.k@falcon.ae");
        for p in ["aaaaaaaaaaaa", "abababababab", "abcdefghijkl", "123456789012", "0987654321098", "QWERTYUIOPAS"] {
            assert!(weak(p), "{p} is repetitive or sequential");
        }
        for p in ["Password2024!", "P@ssw0rd2024!", "Welcome@2026", "!!admin123456", "Fiscenvo12345"] {
            assert!(weak(p), "{p} is a common word");
        }
        assert!(weak("my aisha.k password"), "the email's name part");
        for p in ["correct horse battery staple", "a brand new passphrase", "another long one!", "Tr0ub4dor&3xyz"] {
            assert!(!weak(p), "{p} is fine");
        }
        let mut e = Errors::default();
        password_rules(&mut e, "password", "Password2024!", "a@b.ae");
        assert!(e.finish().is_err());
    }

    /// B160: the breach corpus is checked whole and as base words; a strong passphrase still passes, fast.
    #[test]
    fn breached_passwords_are_refused() {
        let weak = |p: &str| weak_password(p, "aisha.k@falcon.ae");
        assert!(BREACHED.windows(2).all(|w| w[0] < w[1]), "sorted and unique, for the binary search");
        // 50 entries sampled across the list: whole when long enough, else as the base of a longer password.
        let step = BREACHED.len() / 50;
        for word in BREACHED.iter().step_by(step).take(50) {
            let candidate = if word.chars().count() >= 12 { word.to_string() } else { format!("{word}2024!!1990") };
            assert!(weak(&candidate), "{candidate} is in the breach list");
            let mut e = Errors::default();
            password_rules(&mut e, "password", &candidate, "x@falcon.ae");
            assert!(e.finish().is_err(), "{candidate} is refused as too common");
        }
        // The examples the 16-word list let through, and a breached whole password in capitals.
        for p in ["Summer2024!!", "Emirates@2024", "Liverpool1892!", "QWERTYUIOP1234", "Mohammed12345678"] {
            assert!(weak(p), "{p} is a breached word with digits or symbols around it");
        }
        for p in ["violet-anchor-quarry-58", "Tr0ub4dor&3xyz", "2024!!ab#$%^&*99"] {
            assert!(!weak(p), "{p} is fine");
        }
        let random = crate::crypto::b64u(&crate::crypto::random_bytes::<15>());
        assert!(!weak(&random[..20]), "a random 20-character password passes: {random}");
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(weak("violet-anchor-quarry-58"));
        }
        assert!(started.elapsed() < std::time::Duration::from_millis(1000), "under 1 ms a check");
        assert!(include_str!("../assets/passwords/common.txt").len() < 1 << 20, "the binary grows by under 1 MB");
    }

    #[test]
    fn ip_binding_rules() {
        assert!(ip_matches(IpBinding::Subnet, "10.1.2.3", "10.1.2.200"));
        assert!(!ip_matches(IpBinding::Subnet, "10.1.2.3", "10.1.3.3"));
        assert!(!ip_matches(IpBinding::Strict, "10.1.2.3", "10.1.2.4"));
        assert!(ip_matches(IpBinding::Subnet, "2001:db8:1::1", "2001:db8:1:ffff::2"));
        assert!(!ip_matches(IpBinding::Subnet, "2001:db8:1::1", "10.1.2.3"));
        assert!(ip_matches(IpBinding::Off, "1.1.1.1", "8.8.8.8"));
    }
}
