//! Passkeys (WebAuthn) that unlock the user's keys through the PRF extension, and email verification.
//!
//! Key model: the user's X25519 secret is normally wrapped with a password-derived KEK. Each passkey
//! adds one more wrapping with `KEK = HKDF(PRF output, salt = credential id)`. The PRF output is
//! computed inside the authenticator from a secret that never leaves it, after user verification;
//! the browser sends it over TLS at sign-in and the server forgets it with the request. The database
//! holds only the wrapped secret, so a dump cannot unlock anything. Authenticators without PRF are
//! refused: without it a passkey could not open the user's company keys.
//!
//! Ceremonies are verified here (no attestation is requested): clientDataJSON type, single-use
//! challenge and origin; authenticator data RP id hash, user presence + verification flags and the
//! signature counter; ES256 or EdDSA signatures over `authData || SHA-256(clientDataJSON)`.
use std::io::Cursor;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::patch, routing::post};
use ciborium::Value as Cbor;
use p256::ecdsa::signature::Verifier;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::auth::{Auth, DeviceIn, ReqMeta, UserOut, confirm_password, create_session, with_cookie};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};
use crate::{AppState, audit, crypto};

const CHALLENGE_TTL_SECS: f64 = 300.0;
/// PRF input shared by every passkey of this app (the browser domain-separates it again).
pub const PRF_SALT: &[u8] = b"Fiscenvo passkey PRF v1";
const ES256: i64 = -7;
const EDDSA: i64 = -8;
const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/verify-email/resend", post(resend_verification))
        .route("/api/auth/passkeys", get(list).post(register))
        .route("/api/auth/passkeys/options", post(register_options))
        .route("/api/auth/passkeys/{id}", patch(rename).delete(remove))
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/verify-email", post(verify_email))
        .route("/api/auth/passkey/options", post(login_options))
        .route("/api/auth/passkey/login", post(login))
}

// ---------------------------------------------------------------------------
// Email verification
// ---------------------------------------------------------------------------

/// Emails a 48-hour single-use link. Without SMTP there is nothing to verify with, so it is skipped.
pub async fn send_verification(st: &AppState, user: Uuid, email: &str) -> AppResult<()> {
    if st.mailer.is_none() {
        return Ok(());
    }
    let token: [u8; 32] = crypto::random_bytes();
    sqlx::query("DELETE FROM email_verifications WHERE user_id = $1 OR expires_at < now()")
        .bind(user)
        .execute(&st.db)
        .await?;
    sqlx::query(
        "INSERT INTO email_verifications (token_hash, user_id, expires_at) VALUES ($1, $2, now() + interval '48 hours')",
    )
    .bind(crypto::sha256(&token).as_slice())
    .bind(user)
    .execute(&st.db)
    .await?;
    let (subject, body) =
        crate::mail::verify_email(&format!("{}/verify-email#{}", st.cfg.public_url, crypto::b64u(&token)));
    crate::mail::send_later(st, vec![email.to_string()], subject, body);
    Ok(())
}

/// True when the address is verified, or when the server cannot send email (verification is off).
pub async fn email_verified(st: &AppState, user: Uuid) -> AppResult<bool> {
    if st.mailer.is_none() {
        return Ok(true);
    }
    Ok(sqlx::query_scalar("SELECT email_verified_at IS NOT NULL FROM users WHERE id = $1")
        .bind(user)
        .fetch_one(&st.db)
        .await?)
}

/// Creating a company or joining one requires a verified address.
pub async fn require_verified_email(st: &AppState, user: Uuid) -> AppResult<()> {
    if email_verified(st, user).await? {
        Ok(())
    } else {
        Err(AppError::new(
            StatusCode::FORBIDDEN,
            "email_unverified",
            "Confirm your email address first: open the link we sent you",
        ))
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TokenIn {
    token: String,
}

async fn verify_email(State(st): State<AppState>, meta: ReqMeta, Input(req): Input<TokenIn>) -> AppResult<StatusCode> {
    st.guard.hit(&format!("verify-email:{}", meta.network()), 20, 3600).await?;
    let token =
        crypto::b64u_decode(&req.token).filter(|t| t.len() == 32).ok_or_else(|| AppError::field("token", "invalid"))?;
    let user: Uuid = sqlx::query_scalar(
        "DELETE FROM email_verifications WHERE token_hash = $1 AND expires_at > now() RETURNING user_id",
    )
    .bind(crypto::sha256(&token).as_slice())
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::field("token", "invalid"))?;
    sqlx::query("UPDATE users SET email_verified_at = COALESCE(email_verified_at, now()) WHERE id = $1")
        .bind(user)
        .execute(&st.db)
        .await?;
    audit(&st.db, None, Some(user), "user.email_verified", json!({}), &meta.ip).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn resend_verification(State(st): State<AppState>, auth: Auth) -> AppResult<StatusCode> {
    if email_verified(&st, auth.user_id).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    st.guard.hit(&format!("verify-resend:{}", auth.user_id), 3, 3600).await?;
    send_verification(&st, auth.user_id, &auth.email).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// WebAuthn primitives
// ---------------------------------------------------------------------------

struct Rp {
    id: String,
    origin: String,
}

/// The relying party is the public origin of this deployment (PUBLIC_URL).
fn rp(st: &AppState) -> AppResult<Rp> {
    let url = url::Url::parse(&st.cfg.public_url).map_err(|_| AppError::internal("PUBLIC_URL is not a URL"))?;
    let id = url.host_str().ok_or_else(|| AppError::internal("PUBLIC_URL has no host"))?.to_string();
    Ok(Rp { id, origin: url.origin().ascii_serialization() })
}

fn invalid(code: &'static str) -> AppError {
    AppError::new(StatusCode::UNAUTHORIZED, code, "The passkey could not be verified")
}

async fn new_challenge(st: &AppState, kind: &str, user: Option<Uuid>) -> AppResult<String> {
    let challenge: [u8; 32] = crypto::random_bytes();
    sqlx::query("DELETE FROM webauthn_challenges WHERE expires_at < now()").execute(&st.db).await?;
    sqlx::query(
        "INSERT INTO webauthn_challenges (challenge_hash, kind, user_id, expires_at) \
         VALUES ($1, $2, $3, now() + make_interval(secs => $4))",
    )
    .bind(crypto::sha256(&challenge).as_slice())
    .bind(kind)
    .bind(user)
    .bind(CHALLENGE_TTL_SECS)
    .execute(&st.db)
    .await?;
    Ok(crypto::b64u(&challenge))
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default, rename = "crossOrigin")]
    cross_origin: bool,
}

/// Checks clientDataJSON and burns its challenge (single use, even when a later check fails).
async fn check_client_data(st: &AppState, raw: &[u8], kind: &str, user: Option<Uuid>) -> AppResult<()> {
    let cd: ClientData = serde_json::from_slice(raw).map_err(|_| invalid("passkey_invalid"))?;
    let challenge = crypto::b64u_decode(&cd.challenge).ok_or_else(|| invalid("passkey_challenge"))?;
    let ceremony = if kind == "register" { "webauthn.create" } else { "webauthn.get" };
    let taken: Option<i32> = sqlx::query_scalar(
        "DELETE FROM webauthn_challenges WHERE challenge_hash = $1 AND kind = $2 AND user_id IS NOT DISTINCT FROM $3 \
         AND expires_at > now() RETURNING 1",
    )
    .bind(crypto::sha256(&challenge).as_slice())
    .bind(kind)
    .bind(user)
    .fetch_optional(&st.db)
    .await?;
    if taken.is_none() {
        return Err(invalid("passkey_challenge"));
    }
    if cd.kind != ceremony || cd.cross_origin || cd.origin != rp(st)?.origin {
        return Err(invalid("passkey_origin"));
    }
    Ok(())
}

struct AuthData {
    sign_count: u32,
    /// Credential id and COSE public key, present at registration.
    credential: Option<(Vec<u8>, Vec<u8>)>,
}

fn parse_auth_data(d: &[u8], rp_id: &str) -> AppResult<AuthData> {
    let bad = || invalid("passkey_invalid");
    if d.len() < 37 || d[..32] != crypto::sha256(rp_id.as_bytes()) {
        return Err(bad());
    }
    let flags = d[32];
    if flags & FLAG_UP == 0 || flags & FLAG_UV == 0 {
        return Err(invalid("passkey_user_verification"));
    }
    let sign_count = u32::from_be_bytes(d[33..37].try_into().map_err(|_| bad())?);
    let credential = if flags & FLAG_AT != 0 {
        let rest = d.get(37 + 16..).ok_or_else(bad)?; // skip the AAGUID
        let len = u16::from_be_bytes(rest.get(..2).ok_or_else(bad)?.try_into().map_err(|_| bad())?) as usize;
        let id = rest.get(2..2 + len).ok_or_else(bad)?.to_vec();
        let key_and_more = rest.get(2 + len..).ok_or_else(bad)?;
        // The COSE key is one CBOR item; extensions may follow it.
        let mut cursor = Cursor::new(key_and_more);
        let _: Cbor = ciborium::de::from_reader(&mut cursor).map_err(|_| bad())?;
        Some((id, key_and_more[..cursor.position() as usize].to_vec()))
    } else {
        None
    };
    Ok(AuthData { sign_count, credential })
}

enum PublicKey {
    Es256(p256::ecdsa::VerifyingKey),
    Ed25519(ed25519_dalek::VerifyingKey),
}

fn cose_get(map: &[(Cbor, Cbor)], key: i64) -> Option<&Cbor> {
    map.iter().find(|(k, _)| k.as_integer().is_some_and(|i| i128::from(i) == i128::from(key))).map(|(_, v)| v)
}

/// Parses a COSE_Key: ES256 (EC2, P-256) or EdDSA (OKP, Ed25519). RS256 is not supported.
fn parse_cose(bytes: &[u8]) -> AppResult<(i64, PublicKey)> {
    let unsupported =
        || AppError::new(StatusCode::UNPROCESSABLE_ENTITY, "passkey_algorithm", "This passkey type is not supported");
    let value: Cbor = ciborium::de::from_reader(bytes).map_err(|_| invalid("passkey_invalid"))?;
    let map = value.as_map().ok_or_else(unsupported)?;
    let int = |k| cose_get(map, k).and_then(Cbor::as_integer).map(i128::from);
    let bytes_of = |k| cose_get(map, k).and_then(Cbor::as_bytes).cloned();
    match (int(1), int(3)) {
        (Some(2), Some(a)) if a == i128::from(ES256) && int(-1) == Some(1) => {
            let (x, y) = (bytes_of(-2).ok_or_else(unsupported)?, bytes_of(-3).ok_or_else(unsupported)?);
            if x.len() != 32 || y.len() != 32 {
                return Err(unsupported());
            }
            let point = [&[4u8][..], &x, &y].concat();
            let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(&point).map_err(|_| unsupported())?;
            Ok((ES256, PublicKey::Es256(key)))
        }
        (Some(1), Some(a)) if a == i128::from(EDDSA) && int(-1) == Some(6) => {
            let x: [u8; 32] = bytes_of(-2).and_then(|x| x.try_into().ok()).ok_or_else(unsupported)?;
            let key = ed25519_dalek::VerifyingKey::from_bytes(&x).map_err(|_| unsupported())?;
            Ok((EDDSA, PublicKey::Ed25519(key)))
        }
        _ => Err(unsupported()),
    }
}

fn verify_signature(key: &PublicKey, message: &[u8], signature: &[u8]) -> bool {
    match key {
        PublicKey::Es256(k) => {
            p256::ecdsa::Signature::from_der(signature).is_ok_and(|s| k.verify(message, &s.normalize_s()).is_ok())
        }
        PublicKey::Ed25519(k) => {
            ed25519_dalek::Signature::from_slice(signature).is_ok_and(|s| k.verify_strict(message, &s).is_ok())
        }
    }
}

fn passkey_kek(prf: &[u8], credential_id: &[u8]) -> crypto::Secret32 {
    crypto::hkdf32(prf, credential_id, b"einv passkey kek v1")
}

fn passkey_aad(user: Uuid, credential_id: &[u8]) -> Vec<u8> {
    format!("passkey-secret:{user}:{}", crypto::b64u(credential_id)).into_bytes()
}

fn decode_field(e: &mut Errors, field: &str, value: &str) -> Vec<u8> {
    let out = crypto::b64u_decode(value).unwrap_or_default();
    if out.is_empty() {
        e.add(field, "invalid");
    }
    out
}

// ---------------------------------------------------------------------------
// Registration (signed in)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct PasswordIn {
    password: String,
}

/// Creation options after re-checking the password.
async fn register_options(
    State(st): State<AppState>,
    auth: Auth,
    Input(req): Input<PasswordIn>,
) -> AppResult<Json<Value>> {
    st.guard.hit(&format!("passkey-options:{}", auth.user_id), 10, 3600).await?;
    confirm_password(&st, auth.user_id, &req.password).await?;
    crate::auth::may_enrol(&st.db, &auth).await?;
    let rp = rp(&st)?;
    let existing: Vec<Vec<u8>> = sqlx::query_scalar("SELECT credential_id FROM passkeys WHERE user_id = $1")
        .bind(auth.user_id)
        .fetch_all(&st.db)
        .await?;
    let challenge = new_challenge(&st, "register", Some(auth.user_id)).await?;
    Ok(Json(json!({
        "challenge": challenge,
        "rp": { "id": rp.id, "name": "Fiscenvo" },
        "user": { "id": crypto::b64u(auth.user_id.as_bytes()), "name": auth.email, "displayName": auth.name },
        "pubKeyCredParams": [{ "type": "public-key", "alg": ES256 }, { "type": "public-key", "alg": EDDSA }],
        "authenticatorSelection": { "residentKey": "required", "requireResidentKey": true, "userVerification": "required" },
        "attestation": "none",
        "timeout": 300_000,
        "excludeCredentials": existing.iter().map(|id| json!({ "type": "public-key", "id": crypto::b64u(id) })).collect::<Vec<_>>(),
        "prfSalt": crypto::b64u(PRF_SALT),
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RegisterIn {
    name: String,
    credential_id: String,
    client_data_json: String,
    attestation_object: String,
    /// PRF output for `PRF_SALT` (32 bytes).
    prf: Option<String>,
}

async fn register(State(st): State<AppState>, auth: Auth, Input(req): Input<RegisterIn>) -> AppResult<Response> {
    st.guard.hit(&format!("passkey-register:{}", auth.user_id), 10, 3600).await?;
    let mut e = Errors::default();
    let name = req.name.trim();
    e.text("name", name, 1, 60);
    let raw_id = decode_field(&mut e, "credential_id", &req.credential_id);
    let client_data = decode_field(&mut e, "client_data_json", &req.client_data_json);
    let attestation = decode_field(&mut e, "attestation_object", &req.attestation_object);
    e.finish()?;
    let prf = req
        .prf
        .as_deref()
        .and_then(crypto::b64u_decode)
        .filter(|p| p.len() == 32)
        .map(zeroize::Zeroizing::new)
        .ok_or_else(|| {
        AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "passkey_prf_unsupported",
            "This passkey cannot unlock encrypted data (no PRF support). Use another passkey provider.",
        )
    })?;

    check_client_data(&st, &client_data, "register", Some(auth.user_id)).await?;
    let attestation: Cbor =
        ciborium::de::from_reader(attestation.as_slice()).map_err(|_| invalid("passkey_invalid"))?;
    let auth_data = attestation
        .as_map()
        .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("authData")))
        .and_then(|(_, v)| v.as_bytes())
        .ok_or_else(|| invalid("passkey_invalid"))?;
    let parsed = parse_auth_data(auth_data, &rp(&st)?.id)?;
    let (credential_id, cose) = parsed.credential.ok_or_else(|| invalid("passkey_invalid"))?;
    if credential_id != raw_id {
        return Err(invalid("passkey_invalid"));
    }
    let (alg, _) = parse_cose(&cose)?;
    let mut tx = crate::db::begin(&st.db).await?;
    // Under the user's row lock: the key wrapped below is still the account's (no reset meanwhile), and
    // the first-factor rule still holds.
    let current: bool = sqlx::query_scalar("SELECT public_key = $2 FROM users WHERE id = $1 FOR UPDATE")
        .bind(auth.user_id)
        .bind(auth.public_key.as_slice())
        .fetch_one(&mut *tx)
        .await?;
    if !current {
        return Err(crate::auth::account_changed());
    }
    crate::auth::may_enrol(&mut *tx, &auth).await?;

    let id = Uuid::now_v7();
    let wrapped = crypto::encrypt(
        &passkey_kek(&prf, &credential_id),
        &passkey_aad(auth.user_id, &credential_id),
        auth.secret.as_ref(),
    );
    let inserted = sqlx::query(
        "INSERT INTO passkeys (id, user_id, credential_id, cose_key, alg, sign_count, wrapped_secret, name) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (credential_id) DO NOTHING",
    )
    .bind(id)
    .bind(auth.user_id)
    .bind(&credential_id)
    .bind(&cose)
    .bind(alg as i32)
    .bind(i64::from(parsed.sign_count))
    .bind(wrapped)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(AppError::conflict("passkey_exists", "This passkey is already registered"));
    }
    tx.commit().await?;
    audit(&st.db, None, Some(auth.user_id), "user.passkey_added", json!({ "passkey_id": id, "name": name }), &auth.ip)
        .await;
    let registration = crate::auth::enrolled_factor(&st, &auth).await?;
    let res = (StatusCode::CREATED, Json(json!({ "id": id, "name": name }))).into_response();
    Ok(crate::auth::with_registration(res, registration))
}

pub async fn count(st: &AppState, user: Uuid) -> AppResult<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM passkeys WHERE user_id = $1").bind(user).fetch_one(&st.db).await?)
}

async fn list(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Vec<Value>>> {
    let rows =
        sqlx::query("SELECT id, name, created_at, last_used_at FROM passkeys WHERE user_id = $1 ORDER BY created_at")
            .bind(auth.user_id)
            .fetch_all(&st.db)
            .await?;
    Ok(Json(
        rows.iter()
            .map(|r| {
                json!({
                    "id": r.get::<Uuid, _>("id"), "name": r.get::<String, _>("name"),
                    "created_at": crate::rfc3339(r.get("created_at")),
                    "last_used_at": r.get::<Option<time::OffsetDateTime>, _>("last_used_at").map(crate::rfc3339),
                })
            })
            .collect(),
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenameIn {
    name: String,
}

async fn rename(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<Uuid>,
    Input(req): Input<RenameIn>,
) -> AppResult<StatusCode> {
    let mut e = Errors::default();
    e.text("name", req.name.trim(), 1, 60);
    e.finish()?;
    let done = sqlx::query("UPDATE passkeys SET name = $3 WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(auth.user_id)
        .bind(req.name.trim())
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(State(st): State<AppState>, auth: Auth, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    let mut tx = crate::db::begin(&st.db).await?;
    // The user row lock serialises removals with TOTP changes, so the last factor cannot go.
    // Lock first, then count in a separate statement: a subquery in the locking statement would use the
    // snapshot taken before waiting and miss a passkey removed concurrently.
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE").bind(auth.user_id).execute(&mut *tx).await?;
    let other_factor: bool = sqlx::query_scalar(
        "SELECT totp_enc IS NOT NULL OR EXISTS (SELECT 1 FROM passkeys WHERE user_id = $1 AND id <> $2) \
         FROM users WHERE id = $1",
    )
    .bind(auth.user_id)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let done = sqlx::query("DELETE FROM passkeys WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(auth.user_id)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    if !other_factor {
        return Err(crate::auth::last_factor());
    }
    tx.commit().await?;
    audit(&st.db, None, Some(auth.user_id), "user.passkey_removed", json!({ "passkey_id": id }), &auth.ip).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Sign-in (public, usernameless)
// ---------------------------------------------------------------------------

async fn login_options(State(st): State<AppState>, meta: ReqMeta) -> AppResult<Json<Value>> {
    st.guard.hit(&format!("passkey-login-ip:{}", meta.network()), 30, 900).await?;
    let challenge = new_challenge(&st, "login", None).await?;
    Ok(Json(json!({
        "challenge": challenge,
        "rpId": rp(&st)?.id,
        "userVerification": "required",
        "timeout": 300_000,
        "prfSalt": crypto::b64u(PRF_SALT),
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LoginIn {
    credential_id: String,
    client_data_json: String,
    authenticator_data: String,
    signature: String,
    user_handle: Option<String>,
    prf: Option<String>,
    #[serde(flatten)]
    device: DeviceIn,
}

async fn login(State(st): State<AppState>, meta: ReqMeta, Input(req): Input<LoginIn>) -> AppResult<Response> {
    st.guard.hit(&format!("passkey-login-ip:{}", meta.network()), 30, 900).await?;
    let mut e = Errors::default();
    let device_key = req.device.check(&mut e);
    let credential_id = decode_field(&mut e, "credential_id", &req.credential_id);
    let client_data = decode_field(&mut e, "client_data_json", &req.client_data_json);
    let auth_data = decode_field(&mut e, "authenticator_data", &req.authenticator_data);
    let signature = decode_field(&mut e, "signature", &req.signature);
    e.finish()?;

    check_client_data(&st, &client_data, "login", None).await?;
    let row = sqlx::query(
        "SELECT p.id, p.user_id, p.cose_key, p.sign_count, p.wrapped_secret, u.name, u.email, u.public_key, \
                u.totp_enc IS NOT NULL AS totp \
         FROM passkeys p JOIN users u ON u.id = p.user_id WHERE p.credential_id = $1",
    )
    .bind(&credential_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| invalid("passkey_unknown"))?;
    let (passkey_id, user): (Uuid, Uuid) = (row.get("id"), row.get("user_id"));
    if let Some(handle) = req.user_handle.as_deref().filter(|h| !h.is_empty()) {
        if crypto::b64u_decode(handle).as_deref() != Some(user.as_bytes().as_slice()) {
            return Err(invalid("passkey_invalid"));
        }
    }
    let parsed = parse_auth_data(&auth_data, &rp(&st)?.id)?;
    let (_, key) = parse_cose(row.get::<Vec<u8>, _>("cose_key").as_slice())?;
    let message = [auth_data.as_slice(), &crypto::sha256(&client_data)].concat();
    if !verify_signature(&key, &message, &signature) {
        audit(&st.db, None, Some(user), "user.passkey_failed", json!({ "reason": "signature" }), &meta.ip).await;
        return Err(invalid("passkey_invalid"));
    }
    // A counter that does not increase means a cloned authenticator (both zero: counters unused).
    let stored: i64 = row.get("sign_count");
    let count = i64::from(parsed.sign_count);
    if (stored != 0 || count != 0) && count <= stored {
        audit(&st.db, None, Some(user), "user.passkey_failed", json!({ "reason": "counter" }), &meta.ip).await;
        return Err(invalid("passkey_cloned"));
    }
    let prf = req.prf.as_deref().and_then(crypto::b64u_decode).filter(|p| p.len() == 32).map(zeroize::Zeroizing::new);
    let secret = prf
        .and_then(|prf| {
            crypto::decrypt_key(
                &passkey_kek(&prf, &credential_id),
                &passkey_aad(user, &credential_id),
                row.get::<Vec<u8>, _>("wrapped_secret").as_slice(),
            )
            .ok()
        })
        .filter(|s| crypto::public_key(s).as_slice() == row.get::<Vec<u8>, _>("public_key").as_slice())
        .ok_or_else(|| {
            AppError::new(StatusCode::UNAUTHORIZED, "passkey_unlock_failed", "This passkey could not unlock your keys")
        })?;
    // Only over a lower stored counter: of two assertions read against the same counter, one loses here.
    let moved = sqlx::query(
        "UPDATE passkeys SET sign_count = $2, last_used_at = now() \
         WHERE id = $1 AND (sign_count < $2 OR (sign_count = 0 AND $2 = 0))",
    )
    .bind(passkey_id)
    .bind(count)
    .execute(&st.db)
    .await?;
    if moved.rows_affected() == 0 {
        audit(&st.db, None, Some(user), "user.passkey_failed", json!({ "reason": "counter" }), &meta.ip).await;
        return Err(invalid("passkey_cloned"));
    }
    // A passkey with user verification is two factors at once, so TOTP is not asked.
    let cookie = create_session(&st, user, &secret, &device_key, &req.device.fingerprint, &meta, true).await?;
    let details = json!({ "method": "passkey", "passkey_id": passkey_id });
    crate::alerts::signed_in(&st, user, &req.device.fingerprint, &meta.ip, details).await;
    let out = UserOut { id: user, name: row.get("name"), email: row.get("email"), totp_enabled: row.get("totp") };
    Ok(with_cookie(StatusCode::OK, cookie, json!({ "user": out })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cose_es256_round_trip_and_rejects_others() {
        let sk = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let point = sk.verifying_key().to_sec1_point(false);
        let bytes = point.as_bytes();
        let cose = Cbor::Map(vec![
            (Cbor::from(1), Cbor::from(2)),
            (Cbor::from(3), Cbor::from(-7)),
            (Cbor::from(-1), Cbor::from(1)),
            (Cbor::from(-2), Cbor::Bytes(bytes[1..33].to_vec())),
            (Cbor::from(-3), Cbor::Bytes(bytes[33..].to_vec())),
        ]);
        let mut buf = Vec::new();
        ciborium::ser::into_writer(&cose, &mut buf).unwrap();
        let (alg, key) = parse_cose(&buf).unwrap();
        assert_eq!(alg, ES256);
        let sig: p256::ecdsa::Signature = p256::ecdsa::signature::Signer::sign(&sk, b"msg");
        assert!(verify_signature(&key, b"msg", sig.to_der().as_bytes()));
        assert!(!verify_signature(&key, b"other", sig.to_der().as_bytes()));

        let rsa = Cbor::Map(vec![(Cbor::from(1), Cbor::from(3)), (Cbor::from(3), Cbor::from(-257))]);
        let mut buf = Vec::new();
        ciborium::ser::into_writer(&rsa, &mut buf).unwrap();
        assert!(parse_cose(&buf).is_err());
    }

    #[test]
    fn auth_data_requires_rp_hash_and_flags() {
        let mut d = crypto::sha256(b"books.test").to_vec();
        d.push(FLAG_UP | FLAG_UV);
        d.extend_from_slice(&5u32.to_be_bytes());
        assert_eq!(parse_auth_data(&d, "books.test").unwrap().sign_count, 5);
        assert!(parse_auth_data(&d, "evil.test").is_err());
        d[32] = FLAG_UP;
        assert!(parse_auth_data(&d, "books.test").is_err(), "user verification is mandatory");
    }

    /// The authenticator data and COSE key of a login are attacker-controlled (docs/SECURITY-MODEL.md "Security tests").
    #[test]
    fn fuzz_passkey_auth_data() {
        let sk = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let point = sk.verifying_key().to_sec1_point(false);
        let p = point.as_bytes();
        let cose = Cbor::Map(vec![
            (Cbor::from(1), Cbor::from(2)),
            (Cbor::from(3), Cbor::from(-7)),
            (Cbor::from(-1), Cbor::from(1)),
            (Cbor::from(-2), Cbor::Bytes(p[1..33].to_vec())),
            (Cbor::from(-3), Cbor::Bytes(p[33..].to_vec())),
        ]);
        let mut key = Vec::new();
        ciborium::ser::into_writer(&cose, &mut key).unwrap();
        let mut auth = crate::crypto::sha256(b"books.test").to_vec();
        auth.push(0x45);
        auth.extend_from_slice(&5u32.to_be_bytes());
        auth.extend_from_slice(&[0; 16]);
        auth.extend_from_slice(&4u16.to_be_bytes());
        auth.extend_from_slice(b"cred");
        auth.extend_from_slice(&key);
        const D: &[&[u8]] = &[
            b"\x9f",
            b"\xbf",
            b"\xff",
            b"\x5b\xff\xff\xff\xff\xff\xff\xff\xff",
            b"\x9b\xff\xff\xff\xff",
            b"\xa1\x01",
            b"\xd8\x18",
        ];
        let mut corpus = crate::fuzz::nasty_texts();
        corpus.push([&auth[..53], &[0xff, 0xff][..]].concat());
        corpus.push([&auth[..55], &b"\x9f".repeat(100_000)[..]].concat());
        corpus.push([&auth[..55], &b"\x5b\xff\xff\xff\xff\xff\xff\xff\xff"[..]].concat());
        crate::fuzz::fuzz("passkey auth data", vec![auth, key], D, corpus, 3000, |b| {
            let _ = parse_auth_data(b, "books.test");
            let _ = parse_cose(b);
        });
    }
}
