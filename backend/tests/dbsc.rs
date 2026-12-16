//! Device Bound Session Credentials (B163; docs/SECURITY-MODEL.md "Device-bound sessions") with a secure (https)
//! configuration: the registration header on a full sign-in, registration with a proof, the bound cookie required
//! afterwards, refresh by challenge, the previous cookie's minute, a second registration refused, a proof of another key
//! ending the session, sign-out ending the device session, and nothing at all in local http mode.
//! `DATABASE_URL_TEST=postgres://… cargo test --test dbsc`.
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use common::{Browser, test_config, totp_code};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

async fn raw(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A proof: `jwk` on registration, none on refresh.
fn proof(key: &SigningKey, jwk: bool, payload: Value) -> String {
    let mut header = json!({ "typ": "dbsc+jwt", "alg": "ES256" });
    if jwk {
        let point = key.verifying_key().to_sec1_point(false);
        let b = point.as_bytes();
        let b64 = fiscenvo::crypto::b64u;
        header["jwk"] = json!({ "kty": "EC", "crv": "P-256", "x": b64(&b[1..33]), "y": b64(&b[33..65]) });
    }
    let b64 = |v: &Value| fiscenvo::crypto::b64u(v.to_string().as_bytes());
    let (h, p) = (b64(&header), b64(&payload));
    let sig: Signature = key.sign(format!("{h}.{p}").as_bytes());
    format!("{h}.{p}.{}", fiscenvo::crypto::b64u(&sig.to_bytes()))
}

/// A parameter of a structured header (`name="value"`).
fn param(header: &str, name: &str) -> String {
    header.split(';').find_map(|p| p.trim().strip_prefix(&format!("{name}="))).unwrap().trim_matches('"').to_string()
}

/// Signs in with a second factor in a new tab: the tab (session cookie set) and the registration header, if any.
async fn sign_in(app: &Router, email: &str) -> (Browser, Option<String>) {
    let mut tab = Browser::new(app);
    let mut body = tab.device();
    (body["email"], body["password"], body["totp"]) = (json!(email), json!(PW), json!(totp_code(email).await));
    let (status, headers, out) = raw(app, tab.request("POST", "/api/auth/login", &body.to_string(), false)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let cookie = headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    tab.cookie = Some(cookie);
    (tab, headers.get("secure-session-registration").map(|h| h.to_str().unwrap().to_string()))
}

/// A request of `tab` to a DBSC endpoint (unsigned, as Chrome sends them) with extra headers.
fn dbsc(tab: &Browser, path: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut req = tab.request("POST", path, "", false);
    for (k, v) in headers {
        let name = axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap();
        req.headers_mut().insert(name, v.parse().unwrap());
    }
    req
}

fn set_cookie(headers: &HeaderMap) -> (String, String) {
    let c = headers["set-cookie"].to_str().unwrap();
    let (pair, attributes) = c.split_once("; ").unwrap();
    (pair.to_string(), attributes.to_string())
}

#[tokio::test]
async fn device_bound_sessions() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let mut cfg = test_config(url.clone());
    cfg.cookie_secure = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    // A user per sign-in: each has its own authenticator codes, so none waits for the next 30-second step.
    let user = async |n: u32| {
        let email = format!("dbsc-{run}-{n}@falcon.ae");
        Browser::new(&app).register("Aisha", &email, PW).await;
        email
    };
    let email = user(1).await;

    // A full sign-in invites the browser to bind the session; until it does, nothing changes.
    let (mut tab, header) = sign_in(&app, &email).await;
    let header = header.expect("the registration header on a full sign-in");
    assert!(header.starts_with("(ES256);") && param(&header, "path") == "/api/auth/dbsc/register", "{header}");
    assert!(tab.cookie.as_deref().unwrap().starts_with("__Host-einv_sid="));
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::OK, "not registered: as today");

    // Registration: the proof of the challenge with the authorization token and the key.
    let key = SigningKey::from_slice(&fiscenvo::crypto::random_bytes::<32>()).unwrap();
    let (challenge, authorization) = (param(&header, "challenge"), param(&header, "authorization"));
    let wrong = proof(&key, true, json!({ "jti": challenge, "authorization": "not-it" }));
    let (status, ..) = raw(&app, dbsc(&tab, "/api/auth/dbsc/register", &[("secure-session-response", &wrong)])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the authorization token belongs to the challenge");
    let (status, ..) = raw(
        &app,
        dbsc(
            &tab,
            "/api/auth/dbsc/register",
            &[(
                "secure-session-response",
                &proof(&key, true, json!({ "jti": challenge, "authorization": authorization })),
            )],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a challenge is used once, even by a refused proof");
    // A new sign-in gives a fresh challenge.
    let (mut tab, header) = sign_in(&app, &user(2).await).await;
    let header = header.unwrap();
    let good = proof(
        &key,
        true,
        json!({ "jti": param(&header, "challenge"), "authorization": param(&header, "authorization") }),
    );
    let (status, headers, session) =
        raw(&app, dbsc(&tab, "/api/auth/dbsc/register", &[("secure-session-response", &good)])).await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let id = session["session_identifier"].as_str().unwrap().to_string();
    assert_eq!(session["refresh_url"], "/api/auth/dbsc/refresh");
    let (bound, attributes) = set_cookie(&headers);
    assert!(bound.starts_with("__Host-einv_bound="));
    assert_eq!(session["credentials"][0]["attributes"], attributes.as_str(), "the same attributes as the cookie");
    assert_eq!(attributes, "Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=600");
    // The same proof again: the challenge is gone.
    let (status, ..) = raw(&app, dbsc(&tab, "/api/auth/dbsc/register", &[("secure-session-response", &good)])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // From now on the bound cookie is needed too.
    let sid = tab.cookie.clone().unwrap();
    let (status, err) = tab.call("GET", "/api/me", None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("dbsc_refresh_required")));
    tab.cookie = Some(format!("{sid}; {bound}"));
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::OK);

    // Refresh: a challenge first, then the proof of it (no jwk) for a new cookie.
    let refresh = |extra: Vec<(&'static str, String)>| {
        let mut h: Vec<(&str, String)> = vec![("sec-secure-session-id", id.clone())];
        h.extend(extra);
        let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
        dbsc(&tab, "/api/auth/dbsc/refresh", &h)
    };
    let (status, headers, _) = raw(&app, refresh(vec![])).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let c = headers["secure-session-challenge"].to_str().unwrap().to_string();
    assert_eq!(param(&format!("x;{c}"), "id"), id, "{c}");
    let c = c.split(';').next().unwrap().trim_matches('"').to_string();
    let with_jwk = proof(&key, true, json!({ "jti": c }));
    let (status, ..) = raw(&app, refresh(vec![("secure-session-response", with_jwk)])).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a jwk on refresh is no proof: the session ends");
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);

    // Again, properly, on a new session: refresh, the old cookie's minute, a stale challenge.
    let email = user(3).await;
    let (mut tab, header) = sign_in(&app, &email).await;
    let header = header.unwrap();
    let good = proof(
        &key,
        true,
        json!({ "jti": param(&header, "challenge"), "authorization": param(&header, "authorization") }),
    );
    let (_, headers, session) =
        raw(&app, dbsc(&tab, "/api/auth/dbsc/register", &[("secure-session-response", &good)])).await;
    let id = session["session_identifier"].as_str().unwrap().to_string();
    let (old, _) = set_cookie(&headers);
    let sid = tab.cookie.clone().unwrap();
    let ask = |tab: &Browser, proof: Option<String>| {
        let mut h = vec![("sec-secure-session-id", id.clone())];
        if let Some(p) = proof {
            h.push(("secure-session-response", p));
        }
        let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
        dbsc(tab, "/api/auth/dbsc/refresh", &h)
    };
    let (_, headers, _) = raw(&app, ask(&tab, None)).await;
    let c =
        headers["secure-session-challenge"].to_str().unwrap().split(';').next().unwrap().trim_matches('"').to_string();
    let (status, headers, again) = raw(&app, ask(&tab, Some(proof(&key, false, json!({ "jti": c }))))).await;
    assert_eq!((status, again["session_identifier"].as_str()), (StatusCode::OK, Some(id.as_str())));
    let (new, _) = set_cookie(&headers);
    assert_ne!(new, old);
    let (status, ..) = raw(&app, ask(&tab, Some(proof(&key, false, json!({ "jti": c }))))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a used challenge is stale");
    tab.cookie = Some(format!("{sid}; {old}"));
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::OK, "the previous cookie, within its minute");
    sqlx::query("UPDATE sessions SET dbsc_prev_until = now() - interval '1 second' WHERE dbsc_id = $1")
        .bind(&id)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED, "…and not after it");
    tab.cookie = Some(format!("{sid}; {new}"));
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::OK);

    // A second registration of the same session is refused.
    let session_hash: Vec<u8> =
        sqlx::query_scalar("SELECT id_hash FROM sessions WHERE dbsc_id = $1").bind(&id).fetch_one(&db).await.unwrap();
    sqlx::query(
        "INSERT INTO dbsc_challenges (hash, session_hash, authorization_hash, expires_at) VALUES ($1, $2, $3, now() + interval '5 minutes')",
    )
    .bind(fiscenvo::crypto::sha256(b"second").as_slice())
    .bind(&session_hash)
    .bind(fiscenvo::crypto::sha256(b"token").as_slice())
    .execute(&db)
    .await
    .unwrap();
    let other = SigningKey::from_slice(&fiscenvo::crypto::random_bytes::<32>()).unwrap();
    let second = proof(&other, true, json!({ "jti": "second", "authorization": "token" }));
    let (status, _, err) =
        raw(&app, dbsc(&tab, "/api/auth/dbsc/register", &[("secure-session-response", &second)])).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_registered")));

    // A proof made with another key: the session ends, audited.
    let (_, headers, _) = raw(&app, ask(&tab, None)).await;
    let c =
        headers["secure-session-challenge"].to_str().unwrap().split(';').next().unwrap().trim_matches('"').to_string();
    let (status, _, out) = raw(&app, ask(&tab, Some(proof(&other, false, json!({ "jti": c }))))).await;
    assert_eq!((status, out["continue"].as_bool()), (StatusCode::FORBIDDEN, Some(false)));
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    let revoked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log a JOIN users u ON u.id = a.user_id WHERE u.email = $1 \
         AND a.action = 'session.revoked_suspicious' AND a.details->>'reason' = 'dbsc'",
    )
    .bind(&email)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(revoked >= 1);

    // Signed out: the browser is told the device session is over.
    let (mut tab, header) = sign_in(&app, &user(4).await).await;
    let header = header.unwrap();
    let good = proof(
        &key,
        true,
        json!({ "jti": param(&header, "challenge"), "authorization": param(&header, "authorization") }),
    );
    let (_, headers, session) =
        raw(&app, dbsc(&tab, "/api/auth/dbsc/register", &[("secure-session-response", &good)])).await;
    let id = session["session_identifier"].as_str().unwrap().to_string();
    tab.cookie = Some(format!("{}; {}", tab.cookie.clone().unwrap(), set_cookie(&headers).0));
    tab.ok("POST", "/api/auth/logout", None).await;
    let (status, _, out) = raw(&app, dbsc(&tab, "/api/auth/dbsc/refresh", &[("sec-secure-session-id", &id)])).await;
    assert_eq!((status, out), (StatusCode::OK, json!({ "session_identifier": id, "continue": false })));

    // Local http mode: no header at all.
    let plain = fiscenvo::app(AppState::new(db.clone(), test_config(url)));
    let email = format!("dbsc-{run}-5@falcon.ae");
    Browser::new(&plain).register("Aisha", &email, PW).await;
    let (_, header) = sign_in(&plain, &email).await;
    assert!(header.is_none());
}

/// A browser that registered a device-bound session but never renewed the bound cookie (its DBSC refresh does not run)
/// is not signed out when the cookie lapses: the binding is dropped once the device signature proves the key, audited.
/// While the cookie is current, or once the session has renewed, the cookie stays required.
#[tokio::test]
async fn a_binding_never_renewed_is_dropped_not_signed_out() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let mut cfg = test_config(url.clone());
    cfg.cookie_secure = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let key = SigningKey::from_slice(&fiscenvo::crypto::random_bytes::<32>()).unwrap();
    let mut bound_session = async |n: u32| {
        let email = format!("dbsc-lapse-{run}-{n}@falcon.ae");
        Browser::new(&app).register("Aisha", &email, PW).await;
        let (tab, header) = sign_in(&app, &email).await;
        let header = header.unwrap();
        let good = proof(
            &key,
            true,
            json!({ "jti": param(&header, "challenge"), "authorization": param(&header, "authorization") }),
        );
        let (status, _, session) =
            raw(&app, dbsc(&tab, "/api/auth/dbsc/register", &[("secure-session-response", &good)])).await;
        assert_eq!(status, StatusCode::OK, "{session}");
        (tab, email, session["session_identifier"].as_str().unwrap().to_string())
    };

    // Registered, never renewed, the cookie still current: it is required.
    let (mut tab, email, id) = bound_session(1).await;
    let (status, err) = tab.call("GET", "/api/me", None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("dbsc_refresh_required")));
    // …and once it has lapsed without a single renewal, the binding goes and the person stays signed in.
    sqlx::query("UPDATE sessions SET dbsc_until = now() - interval '1 second' WHERE dbsc_id = $1")
        .bind(&id)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::OK);
    assert_eq!(tab.call("GET", "/api/me", None).await.0, StatusCode::OK, "no longer bound");
    let still: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE dbsc_id = $1)")
        .bind(&id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!still, "the binding is gone");
    let dropped: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log a JOIN users u ON u.id = a.user_id WHERE u.email = $1 \
         AND a.action = 'session.dbsc_dropped'",
    )
    .bind(&email)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(dropped, 1);

    // A session that has renewed at least once keeps needing the cookie, even after it lapsed.
    let (mut tab, _, id) = bound_session(2).await;
    sqlx::query(
        "UPDATE sessions SET dbsc_cookie_prev = dbsc_cookie, dbsc_until = now() - interval '1 second', \
         dbsc_prev_until = now() - interval '1 second' WHERE dbsc_id = $1",
    )
    .bind(&id)
    .execute(&db)
    .await
    .unwrap();
    let (status, err) = tab.call("GET", "/api/me", None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("dbsc_refresh_required")));
}
