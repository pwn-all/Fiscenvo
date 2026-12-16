//! Device Bound Session Credentials (B163; W3C DBSC Editor's Draft of 9 December 2026; docs/SECURITY-MODEL.md
//! "Device-bound sessions"). Chrome binds a full session to a key in the device's TPM: the response that makes a session
//! full carries `Secure-Session-Registration`, the browser registers its public key here with a signed proof, and from
//! then on every request needs the short-lived bound cookie (`__Host-einv_bound`) next to the session cookie, which the
//! browser keeps fresh by signing a new challenge every few minutes. Malware that copies the browser profile takes the
//! cookies but not the key. Browsers that never register keep working as before (the WebCrypto device signature and the
//! binding stay for everyone); local http mode sends no header (`__Host-` cookies need https).

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;

use crate::AppState;
use crate::auth::ReqMeta;
use crate::crypto;
use crate::error::{AppError, AppResult};

pub const COOKIE: &str = "__Host-einv_bound";
const REGISTER_PATH: &str = "/api/auth/dbsc/register";
const REFRESH_PATH: &str = "/api/auth/dbsc/refresh";
/// The bound cookie lives ten minutes; the browser refreshes it before then.
const COOKIE_SECS: i64 = 600;
/// The value before a refresh still works this long, for requests already on their way.
const PREVIOUS_SECS: i64 = 60;
const CHALLENGE_SECS: i64 = 300;

pub fn routes() -> Router<AppState> {
    // Public: the browser sends these without the app's device signature.
    Router::new().route("/api/auth/dbsc/register", post(register)).route("/api/auth/dbsc/refresh", post(refresh))
}

/// The cookie's attributes, the same in `Set-Cookie` and in the session instructions.
fn attributes() -> String {
    format!("Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={COOKIE_SECS}")
}

/// `Secure-Session-Registration` for a session that just became full (a sign-in with a second factor, a passkey sign-in,
/// a first factor enrolled): a registration challenge and a single-use authorization token, both bound to the session.
/// None in local http mode.
pub async fn registration(st: &AppState, session_hash: &[u8]) -> AppResult<Option<HeaderValue>> {
    if !st.cfg.secure_cookie() {
        return Ok(None);
    }
    let (challenge, authorization) =
        (crypto::b64u(&crypto::random_bytes::<32>()), crypto::b64u(&crypto::random_bytes::<32>()));
    sqlx::query(
        "INSERT INTO dbsc_challenges (hash, session_hash, authorization_hash, expires_at) \
         VALUES ($1, $2, $3, now() + make_interval(secs => $4))",
    )
    .bind(crypto::sha256(challenge.as_bytes()).as_slice())
    .bind(session_hash)
    .bind(crypto::sha256(authorization.as_bytes()).as_slice())
    .bind(CHALLENGE_SECS as f64)
    .execute(&st.db)
    .await?;
    let value = format!("(ES256);path=\"{REGISTER_PATH}\";challenge=\"{challenge}\";authorization=\"{authorization}\"");
    Ok(Some(HeaderValue::from_str(&value).expect("ASCII")))
}

/// A proof of the browser's key: a `dbsc+jwt` signed with ES256 whose `jti` is a challenge. On registration (`key`
/// `None`) the header carries the public key (`jwk`); on refresh it must not, the key registered checks it.
#[derive(Debug)]
pub(crate) struct Proof {
    pub jti: String,
    pub authorization: Option<String>,
    pub key: VerifyingKey,
}

pub(crate) fn proof(jwt: &str, key: Option<&VerifyingKey>) -> Result<Proof, &'static str> {
    let mut parts = jwt.trim().split('.');
    let (Some(h), Some(p), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err("malformed");
    };
    let json = |part: &str| crypto::b64u_decode(part).and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let header = json(h).ok_or("malformed")?;
    if header["typ"] != "dbsc+jwt" {
        return Err("typ");
    }
    if header["alg"] != "ES256" {
        return Err("alg"); // `none` included
    }
    let key = match (key, &header["jwk"]) {
        (None, jwk @ Value::Object(_)) => jwk_key(jwk).ok_or("jwk")?,
        (None, _) => return Err("jwk_missing"),
        (Some(_), Value::Object(_)) => return Err("jwk_unexpected"),
        (Some(k), _) => *k,
    };
    let sig = crypto::b64u_decode(s).and_then(|b| Signature::from_slice(&b).ok()).ok_or("signature")?;
    key.verify(format!("{h}.{p}").as_bytes(), &sig.normalize_s()).map_err(|_| "signature")?;
    let payload = json(p).ok_or("malformed")?;
    let jti = payload["jti"].as_str().filter(|j| !j.is_empty() && j.len() <= 200).ok_or("jti")?;
    Ok(Proof { jti: jti.into(), authorization: payload["authorization"].as_str().map(str::to_string), key })
}

/// A P-256 public key from a JWK (`kty: EC`, `crv: P-256`, `x`, `y`).
fn jwk_key(jwk: &Value) -> Option<VerifyingKey> {
    if jwk["kty"] != "EC" || jwk["crv"] != "P-256" {
        return None;
    }
    let (x, y) = (crypto::b64u_decode(jwk["x"].as_str()?)?, crypto::b64u_decode(jwk["y"].as_str()?)?);
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    VerifyingKey::from_sec1_bytes(&[&[4u8][..], &x, &y].concat()).ok()
}

/// What the browser keeps: the session it refreshes, where, for which requests, and the cookie it holds.
fn instructions(st: &AppState, id: &str) -> Value {
    let host =
        url::Url::parse(&st.cfg.public_url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    json!({
        "session_identifier": id,
        "refresh_url": REFRESH_PATH,
        // Every request of this origin but the refresh and registration themselves: the app's own requests, the
        // `/api/auth/` ones that need a session included, then carry a fresh bound cookie.
        "scope": { "include_site": false, "scope_specification": [
            { "type": "exclude", "domain": host, "path": "/api/auth/dbsc/" }
        ] },
        "credentials": [{ "type": "cookie", "name": COOKIE, "attributes": attributes() }],
    })
}

/// 200 with the instructions and a new bound cookie, whose hash is stored (`value` itself never is).
fn with_cookie(st: &AppState, id: &str, value: &str) -> Response {
    let mut res = (StatusCode::OK, Json(instructions(st, id))).into_response();
    let cookie = HeaderValue::from_str(&format!("{COOKIE}={value}; {}", attributes())).expect("ASCII");
    res.headers_mut().insert(header::SET_COOKIE, cookie);
    res
}

/// The browser stops managing the session (`continue: false`, or any 4xx).
fn ended(id: &str, status: StatusCode) -> Response {
    (status, Json(json!({ "session_identifier": id, "continue": false }))).into_response()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty())
}

/// The bound cookie's value from the request, when it is one of ours (43 characters of base64url).
fn bound_value(headers: &HeaderMap) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).find_map(|cookies| {
        cookies.split(';').find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('=').map(str::to_string))
    })
}

/// Whether a request of a registered session carries its bound cookie: the current value before it expires, or the one
/// before the last refresh for a minute more (`authenticate` answers `401 dbsc_refresh_required` otherwise).
pub(crate) fn bound(headers: &HeaderMap, row: &sqlx::postgres::PgRow, now: OffsetDateTime) -> bool {
    let Some(value) = bound_value(headers) else { return false };
    let hash = crypto::sha256(value.as_bytes());
    let fresh = |col: &str, until: &str| {
        row.get::<Option<Vec<u8>>, _>(col).is_some_and(|h| crypto::ct_eq(&h, &hash))
            && row.get::<Option<OffsetDateTime>, _>(until).is_some_and(|u| now < u)
    };
    fresh("dbsc_cookie", "dbsc_until") || fresh("dbsc_cookie_prev", "dbsc_prev_until")
}

/// Drops a session's device binding: Chrome registered it but never renewed the bound cookie before it lapsed, so the
/// session goes on with the device signature alone (audited as `session.dbsc_dropped`).
pub(crate) async fn unbind(st: &AppState, session_hash: &[u8], user: uuid::Uuid, ip: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE sessions SET dbsc_id = NULL, dbsc_key = NULL, dbsc_cookie = NULL, dbsc_until = NULL, \
         dbsc_cookie_prev = NULL, dbsc_prev_until = NULL WHERE id_hash = $1",
    )
    .bind(session_hash)
    .execute(&st.db)
    .await?;
    crate::audit(&st.db, None, Some(user), "session.dbsc_dropped", serde_json::json!({}), ip).await;
    Ok(())
}

/// The request's address and User-Agent against the session's binding (as `auth::authenticate` checks them).
fn same_client(st: &AppState, meta: &ReqMeta, row: &sqlx::postgres::PgRow) -> bool {
    meta.user_agent == row.get::<String, _>("user_agent")
        && crate::auth::ip_matches(st.cfg.ip_binding, &meta.ip, &row.get::<String, _>("ip"))
}

/// `POST /api/auth/dbsc/register` with `Secure-Session-Response`: the proof of a registration challenge, with the
/// authorization token of the same header. One registration per session.
async fn register(State(st): State<AppState>, meta: ReqMeta, headers: HeaderMap) -> AppResult<Response> {
    st.guard.hit(&format!("dbsc-register:{}", meta.ip), 30, 600).await?;
    let jwt = header_str(&headers, "secure-session-response").ok_or_else(|| AppError::bad_request("No proof"))?;
    let p = proof(jwt, None).map_err(|_| AppError::unauthorized("bad_proof"))?;
    // Single use and at most five minutes old, whatever happens next.
    let row = sqlx::query(
        "DELETE FROM dbsc_challenges WHERE hash = $1 AND authorization_hash IS NOT NULL AND expires_at > now() \
         RETURNING session_hash, authorization_hash",
    )
    .bind(crypto::sha256(p.jti.as_bytes()).as_slice())
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::unauthorized("bad_proof"))?;
    let authorized = p
        .authorization
        .as_deref()
        .is_some_and(|a| crypto::ct_eq(&crypto::sha256(a.as_bytes()), &row.get::<Vec<u8>, _>("authorization_hash")));
    if !authorized {
        return Err(AppError::unauthorized("bad_proof"));
    }
    let session: Vec<u8> = row.get("session_hash");
    let s = sqlx::query("SELECT user_agent, ip FROM sessions WHERE id_hash = $1 AND expires_at > now()")
        .bind(&session)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| AppError::unauthorized("unauthenticated"))?;
    if !same_client(&st, &meta, &s) {
        return Err(AppError::unauthorized("session_binding_mismatch"));
    }
    let (id, value) = (crypto::b64u(&crypto::random_bytes::<16>()), crypto::b64u(&crypto::random_bytes::<32>()));
    let key = p.key.to_sec1_point(false);
    let done = sqlx::query(
        "UPDATE sessions SET dbsc_id = $2, dbsc_key = $3, dbsc_cookie = $4, \
         dbsc_until = now() + make_interval(secs => $5) WHERE id_hash = $1 AND dbsc_id IS NULL",
    )
    .bind(&session)
    .bind(&id)
    .bind(key.as_bytes())
    .bind(crypto::sha256(value.as_bytes()).as_slice())
    .bind(COOKIE_SECS as f64)
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("already_registered", "This session is already bound to a device"));
    }
    Ok(with_cookie(&st, &id, &value))
}

/// `POST /api/auth/dbsc/refresh` with `Sec-Secure-Session-Id`: without a proof, `403` with a new challenge; with the
/// proof of it, a new bound cookie. A proof from another key ends the session as a bad request signature does.
async fn refresh(State(st): State<AppState>, meta: ReqMeta, headers: HeaderMap) -> AppResult<Response> {
    let id = header_str(&headers, "sec-secure-session-id").ok_or_else(|| AppError::bad_request("No session"))?;
    if id.len() > 64 {
        return Err(AppError::bad_request("No session"));
    }
    let Some(s) = sqlx::query(
        "SELECT id_hash, user_id, user_agent, ip, dbsc_key FROM sessions WHERE dbsc_id = $1 AND expires_at > now()",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(ended(id, StatusCode::OK)); // signed out, revoked or expired
    };
    let (session, user, ip): (Vec<u8>, uuid::Uuid, &str) = (s.get("id_hash"), s.get("user_id"), &meta.ip);
    st.guard.hit(&format!("dbsc-refresh:{}", crypto::hex(&session)), 30, 600).await?;
    if !same_client(&st, &meta, &s) {
        crate::auth::revoke_session(&st, &session, user, ip, "dbsc").await;
        return Ok(ended(id, StatusCode::FORBIDDEN));
    }
    let Some(jwt) = header_str(&headers, "secure-session-response") else {
        let challenge = crypto::b64u(&crypto::random_bytes::<32>());
        sqlx::query(
            "INSERT INTO dbsc_challenges (hash, session_hash, expires_at) VALUES ($1, $2, now() + make_interval(secs => $3))",
        )
        .bind(crypto::sha256(challenge.as_bytes()).as_slice())
        .bind(&session)
        .bind(CHALLENGE_SECS as f64)
        .execute(&st.db)
        .await?;
        let mut res = StatusCode::FORBIDDEN.into_response();
        let value = HeaderValue::from_str(&format!("\"{challenge}\";id=\"{id}\"")).expect("ASCII");
        res.headers_mut().insert("secure-session-challenge", value);
        return Ok(res);
    };
    let key = VerifyingKey::from_sec1_bytes(&s.get::<Vec<u8>, _>("dbsc_key"))
        .map_err(|_| AppError::internal("stored DBSC key does not parse"))?;
    let p = match proof(jwt, Some(&key)) {
        Ok(p) => p,
        // Signed with another key (or not at all): the cookies were taken without the device.
        Err(_) => {
            crate::auth::revoke_session(&st, &session, user, ip, "dbsc").await;
            return Ok(ended(id, StatusCode::FORBIDDEN));
        }
    };
    // This session's own refresh challenge, unused and at most five minutes old.
    let fresh = sqlx::query(
        "DELETE FROM dbsc_challenges WHERE hash = $1 AND session_hash = $2 AND authorization_hash IS NULL \
         AND expires_at > now()",
    )
    .bind(crypto::sha256(p.jti.as_bytes()).as_slice())
    .bind(&session)
    .execute(&st.db)
    .await?
    .rows_affected()
        == 1;
    if !fresh {
        return Err(AppError::unauthorized("stale_challenge"));
    }
    let value = crypto::b64u(&crypto::random_bytes::<32>());
    sqlx::query(
        "UPDATE sessions SET dbsc_cookie_prev = dbsc_cookie, dbsc_prev_until = now() + make_interval(secs => $3), \
         dbsc_cookie = $2, dbsc_until = now() + make_interval(secs => $4) WHERE id_hash = $1",
    )
    .bind(&session)
    .bind(crypto::sha256(value.as_bytes()).as_slice())
    .bind(PREVIOUS_SECS as f64)
    .bind(COOKIE_SECS as f64)
    .execute(&st.db)
    .await?;
    Ok(with_cookie(&st, id, &value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;

    fn jwt(key: &SigningKey, header: Value, payload: Value) -> String {
        let (h, p) = (crypto::b64u(header.to_string().as_bytes()), crypto::b64u(payload.to_string().as_bytes()));
        let sig: Signature = key.sign(format!("{h}.{p}").as_bytes());
        format!("{h}.{p}.{}", crypto::b64u(&sig.to_bytes()))
    }

    fn jwk(key: &SigningKey) -> Value {
        let point = key.verifying_key().to_sec1_point(false);
        let b = point.as_bytes();
        json!({ "kty": "EC", "crv": "P-256", "x": crypto::b64u(&b[1..33]), "y": crypto::b64u(&b[33..65]) })
    }

    #[test]
    fn proofs() {
        let key = SigningKey::from_slice(&[7u8; 32]).unwrap();
        let other = SigningKey::from_slice(&[8u8; 32]).unwrap();
        let header = |jwk: Option<Value>| {
            let mut h = json!({ "typ": "dbsc+jwt", "alg": "ES256" });
            if let Some(k) = jwk {
                h["jwk"] = k;
            }
            h
        };
        // Registration: the key comes with the proof.
        let reg = jwt(&key, header(Some(jwk(&key))), json!({ "jti": "c1", "authorization": "t1" }));
        let p = proof(&reg, None).unwrap();
        assert_eq!((p.jti.as_str(), p.authorization.as_deref()), ("c1", Some("t1")));
        assert_eq!(p.key, *key.verifying_key());
        // Refresh: the registered key checks it, and it carries none.
        let vk = *key.verifying_key();
        let refresh = jwt(&key, header(None), json!({ "jti": "c2" }));
        assert_eq!(proof(&refresh, Some(&vk)).unwrap().jti, "c2");
        assert_eq!(proof(&reg, Some(&vk)).unwrap_err(), "jwk_unexpected", "a jwk on refresh");
        assert_eq!(proof(&refresh, None).unwrap_err(), "jwk_missing", "no jwk on registration");
        // Another key, another typ, alg none, no jti, a changed payload.
        assert_eq!(proof(&jwt(&other, header(None), json!({ "jti": "c2" })), Some(&vk)).unwrap_err(), "signature");
        let with_others_key = jwt(&other, header(Some(jwk(&key))), json!({ "jti": "c1" }));
        assert_eq!(proof(&with_others_key, None).unwrap_err(), "signature", "the jwk is not the signer's");
        let typ = jwt(&key, json!({ "typ": "JWT", "alg": "ES256" }), json!({ "jti": "c2" }));
        assert_eq!(proof(&typ, Some(&vk)).unwrap_err(), "typ");
        let none = format!(
            "{}.{}.",
            crypto::b64u(json!({ "typ": "dbsc+jwt", "alg": "none" }).to_string().as_bytes()),
            crypto::b64u(json!({ "jti": "c2" }).to_string().as_bytes())
        );
        assert_eq!(proof(&none, Some(&vk)).unwrap_err(), "alg");
        assert_eq!(proof(&jwt(&key, header(None), json!({ "nonce": "x" })), Some(&vk)).unwrap_err(), "jti");
        let mut parts: Vec<String> = refresh.split('.').map(str::to_string).collect();
        parts[1] = crypto::b64u(json!({ "jti": "c3" }).to_string().as_bytes());
        assert_eq!(proof(&parts.join("."), Some(&vk)).unwrap_err(), "signature", "the payload is signed");
        assert_eq!(proof("a.b", Some(&vk)).unwrap_err(), "malformed");
        assert_eq!(proof(&format!("{refresh}.x"), Some(&vk)).unwrap_err(), "malformed");
    }
}
