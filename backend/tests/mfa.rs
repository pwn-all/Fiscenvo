//! Mandatory multi-factor authentication: no single-factor path reaches company data or keys.
//! Design: docs/SECURITY-MODEL.md, "Multi-factor authentication".
mod common;

use axum::http::StatusCode;
use common::{Browser, emailed_code, fake_smtp, test_config, totp_code, verify_email};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

fn profile() -> Value {
    json!({
        "legal_name": "Two Factor Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": false,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    })
}

/// A password sign-in with extra fields (an emailed code, a TOTP code).
async fn login(b: &mut Browser, email: &str, password: &str, extra: Value) -> (StatusCode, Value) {
    let mut body = b.device();
    body["email"] = json!(email);
    body["password"] = json!(password);
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    b.send(b.request("POST", "/api/auth/login", &body.to_string(), false)).await
}

async fn recover(b: &mut Browser, email: &str, key: &str, extra: Value) -> (StatusCode, Value) {
    let mut body = b.device();
    body["email"] = json!(email);
    body["recovery_key"] = json!(key);
    body["new_password"] = json!("a brand new passphrase");
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    b.send(b.request("POST", "/api/auth/recover", &body.to_string(), false)).await
}

fn assert_err(got: (StatusCode, Value), status: StatusCode, code: &str) {
    assert_eq!((got.0, got.1["error"].as_str()), (status, Some(code)), "{}", got.1);
}

/// Simulates an account from before MFA was mandatory: no TOTP, no passkey.
async fn strip_factors(db: &sqlx::PgPool, email: &str) {
    sqlx::query("UPDATE users SET totp_enc = NULL, totp_last_step = 0 WHERE email = $1")
        .bind(email)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM passkeys WHERE user_id = (SELECT id FROM users WHERE email = $1)")
        .bind(email)
        .execute(db)
        .await
        .unwrap();
}

#[tokio::test]
async fn mfa_is_mandatory() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url.clone());
    let (smtp, inbox) = fake_smtp().await;
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let email = format!("mfa-{run}@falcon.ae");

    // --- A new account is restricted until it enrols a factor ---------------------------------------
    let mut a = Browser::new(&app);
    a.register_raw("Aisha", &email, PW).await;
    verify_email(&mut a, &inbox, &email).await;
    let me = a.ok("GET", "/api/me", None).await;
    assert_eq!((me["user"]["mfa"].as_bool(), me["companies"].clone()), (Some(false), json!([])));
    for (method, path, body) in [
        ("POST", "/api/companies", Some(json!({ "profile": profile() }))),
        ("GET", "/api/auth/sessions", None),
        ("POST", "/api/auth/password", Some(json!({ "current_password": PW, "new_password": "another long one!" }))),
        ("POST", "/api/oauth/authorize", Some(json!({}))),
        ("POST", "/api/invitations/accept", Some(json!({ "token": "x" }))),
    ] {
        assert_err(a.call(method, path, body).await, StatusCode::FORBIDDEN, "mfa_setup_required");
    }
    a.enrol_totp(&email, PW).await;
    assert_eq!(a.ok("GET", "/api/me", None).await["user"]["mfa"], true, "enrolling upgrades this session");
    let created = a.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await;
    let cid = created["company"]["id"].as_str().unwrap().to_string();
    let recovery_key = created["recovery_key"].as_str().unwrap().to_string();
    // API tokens come only from multi-factor sessions (a restricted one was refused above).
    // Tokens are for AI clients: the company must have AI switched on (per-company decision).
    a.ok("PUT", &format!("/api/companies/{cid}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    a.ok("POST", &format!("/api/companies/{cid}/tokens"), Some(json!({ "name": "CLI", "scope": "read" }))).await;

    // --- A password alone is not enough --------------------------------------------------------------
    let mut b = Browser::new(&app);
    assert_err(login(&mut b, &email, PW, json!({})).await, StatusCode::UNAUTHORIZED, "totp_required");
    assert_eq!(b.login_mfa(&email, PW).await.0, StatusCode::OK);
    b.ok("GET", &format!("/api/companies/{cid}"), None).await;

    // --- The last factor cannot be removed -----------------------------------------------------------
    let user: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE email = $1").bind(&email).fetch_one(&db).await.unwrap();
    let passkey = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO passkeys (id, user_id, credential_id, cose_key, alg, sign_count, wrapped_secret, name) \
         VALUES ($1, $2, $3, '\\x00', -7, 0, '\\x00', 'Phone')",
    )
    .bind(passkey)
    .bind(user)
    .bind(crypto::random_bytes::<16>().as_slice())
    .execute(&db)
    .await
    .unwrap();
    let code = totp_code(&email).await;
    a.ok("POST", "/api/auth/totp/disable", Some(json!({ "code": code, "password": PW }))).await;
    assert_err(
        login(&mut Browser::new(&app), &email, PW, json!({})).await,
        StatusCode::UNAUTHORIZED,
        "passkey_required",
    );
    let (status, err) = a.call("DELETE", &format!("/api/auth/passkeys/{passkey}"), None).await;
    assert_err((status, err), StatusCode::UNPROCESSABLE_ENTITY, "last_factor");
    a.enrol_totp(&email, PW).await;
    a.ok("DELETE", &format!("/api/auth/passkeys/{passkey}"), None).await;
    let code = totp_code(&email).await;
    let (status, err) = a.call("POST", "/api/auth/totp/disable", Some(json!({ "code": code, "password": PW }))).await;
    assert_err((status, err), StatusCode::UNPROCESSABLE_ENTITY, "last_factor");

    // --- A session not proven with a factor (e.g. from before the upgrade) cannot enrol around it ------
    sqlx::query("UPDATE sessions SET mfa = false WHERE user_id = $1").bind(user).execute(&db).await.unwrap();
    assert_err(
        b.call("GET", &format!("/api/companies/{cid}"), None).await,
        StatusCode::FORBIDDEN,
        "mfa_setup_required",
    );
    assert_eq!(b.ok("GET", "/api/me", None).await["companies"], json!([]), "no company names either");
    let setup = b.ok("POST", "/api/auth/totp/setup", None).await;
    let (status, err) = b
        .call(
            "POST",
            "/api/auth/totp/enable",
            Some(json!({ "secret": setup["secret"], "code": "000000", "password": PW })),
        )
        .await;
    assert_err((status, err), StatusCode::FORBIDDEN, "mfa_reauth_required");
    let (status, err) = b.call("POST", "/api/auth/passkeys/options", Some(json!({ "password": PW }))).await;
    assert_err((status, err), StatusCode::FORBIDDEN, "mfa_reauth_required");

    // --- An account that holds company keys but has no factor proves its email before enrolling -------
    strip_factors(&db, &email).await;
    let mut c = Browser::new(&app);
    assert_err(login(&mut c, &email, PW, json!({})).await, StatusCode::UNAUTHORIZED, "email_code_required");
    let good = emailed_code(&inbox, &email).await;
    let wrong = if good == "000000" { "111111" } else { "000000" };
    for _ in 0..5 {
        let got = login(&mut c, &email, PW, json!({ "email_code": wrong })).await;
        assert_err(got, StatusCode::UNAUTHORIZED, "invalid_email_code");
    }
    let got = login(&mut c, &email, PW, json!({ "email_code": good })).await;
    assert_err(got, StatusCode::UNAUTHORIZED, "invalid_email_code"); // five wrong attempts burn the code
    assert_err(login(&mut c, &email, PW, json!({})).await, StatusCode::UNAUTHORIZED, "email_code_required");
    let good = emailed_code(&inbox, &email).await;
    assert_eq!(login(&mut c, &email, PW, json!({ "email_code": good })).await.0, StatusCode::OK);
    assert_err(
        c.call("GET", &format!("/api/companies/{cid}"), None).await,
        StatusCode::FORBIDDEN,
        "mfa_setup_required",
    );
    c.enrol_totp(&email, PW).await;
    c.ok("GET", &format!("/api/companies/{cid}"), None).await;

    // --- Without email there is no single-factor fallback --------------------------------------------
    let no_mail = fiscenvo::app(AppState::new(db.clone(), test_config(url)));
    strip_factors(&db, &email).await;
    let got = login(&mut Browser::new(&no_mail), &email, PW, json!({})).await;
    assert_err(got, StatusCode::FORBIDDEN, "email_code_unavailable");
    let got = recover(&mut Browser::new(&no_mail), &email, &recovery_key, json!({})).await;
    assert_err(got, StatusCode::FORBIDDEN, "email_code_unavailable");

    // --- Recovery: the recovery key plus a code sent by email ----------------------------------------
    let mut r = Browser::new(&app);
    let mails = inbox.lock().unwrap().len();
    let bad_key = crypto::format_recovery_key(&crypto::random_bytes::<32>());
    assert_err(recover(&mut r, &email, &bad_key, json!({})).await, StatusCode::UNAUTHORIZED, "invalid_credentials");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(inbox.lock().unwrap().len(), mails, "no code is sent without a valid recovery key");
    assert_err(
        recover(&mut r, &email, &recovery_key, json!({})).await,
        StatusCode::UNAUTHORIZED,
        "email_code_required",
    );
    let good = emailed_code(&inbox, &email).await;
    let wrong = if good == "000000" { "111111" } else { "000000" };
    let got = recover(&mut r, &email, &recovery_key, json!({ "email_code": wrong })).await;
    assert_err(got, StatusCode::UNAUTHORIZED, "invalid_email_code");
    assert_eq!(recover(&mut r, &email, &recovery_key, json!({ "email_code": good })).await.0, StatusCode::OK);
    assert_err(
        r.call("GET", &format!("/api/companies/{cid}"), None).await,
        StatusCode::FORBIDDEN,
        "mfa_setup_required",
    );
    r.enrol_totp(&email, "a brand new passphrase").await;
    r.ok("GET", &format!("/api/companies/{cid}"), None).await;

    // --- A password reset by email link lands in a restricted session too ------------------------------
    let other = format!("mfa-reset-{run}@falcon.ae");
    let mut d = Browser::new(&app);
    d.register("Dana", &other, PW).await;
    let body = json!({ "email": other }).to_string();
    assert_eq!(d.send(d.request("POST", "/api/auth/forgot", &body, false)).await.0, StatusCode::NO_CONTENT);
    let mail = common::wait_mail(&inbox, "/reset#").await;
    let token = mail.split("/reset#").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let mut fresh = Browser::new(&app);
    let mut body = fresh.device();
    body["token"] = json!(token);
    body["new_password"] = json!("a new long passphrase");
    assert_eq!(fresh.send(fresh.request("POST", "/api/auth/reset", &body.to_string(), false)).await.0, StatusCode::OK);
    assert_eq!(fresh.ok("GET", "/api/me", None).await["user"]["mfa"], false);
    assert_err(fresh.call("GET", "/api/auth/sessions", None).await, StatusCode::FORBIDDEN, "mfa_setup_required");
    // Dana belongs to no company: the reset is still recorded, and alerted, at user level.
    let resets: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log a JOIN users u ON u.id = a.user_id WHERE u.email = $1 AND a.action = 'user.password_reset'",
    )
    .bind(&other)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(resets, 1);

    // A User-Agent longer than the 512 characters a session keeps still matches it on the next request.
    let ua = axum::http::HeaderValue::from_str(&format!("Mozilla/5.0 {}", "x".repeat(600))).unwrap();
    let mut u = Browser::new(&app);
    let mut body = u.device();
    (body["name"], body["email"], body["password"]) =
        (json!("Uma"), json!(format!("mfa-ua-{run}@falcon.ae")), json!(PW));
    let mut req = u.request("POST", "/api/auth/register", &body.to_string(), false);
    req.headers_mut().insert("user-agent", ua.clone());
    assert_eq!(u.send(req).await.0, StatusCode::CREATED);
    let mut req = u.request("GET", "/api/me", "", true);
    req.headers_mut().insert("user-agent", ua);
    assert_eq!(u.send(req).await.0, StatusCode::OK, "the session is not revoked as a stolen one");

    // --- Audit trail ------------------------------------------------------------------------------------
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_log WHERE user_id = $1").bind(user).fetch_all(&db).await.unwrap();
    for want in ["user.email_code_sent", "user.email_code_failed", "user.totp_enabled", "user.recovered"] {
        assert!(actions.iter().any(|a| a == want), "missing audit action {want}: {actions:?}");
    }
}

/// A right authenticator code entered a second time is answered `totp_reused` and always recorded. From the browser
/// and address that used it first (a retry after a lost answer) nothing more; from another device or address it is a
/// replay of a password and code someone saw, and the user is alerted.
#[tokio::test]
async fn a_replayed_authenticator_code_is_recorded_and_alerted() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let email = format!("replay-{run}@falcon.ae");
    let mut owner = Browser::new(&app);
    owner.register("Aisha", &email, PW).await;

    let code = totp_code(&email).await;
    assert_eq!(login(&mut owner, &email, PW, json!({ "totp": code })).await.0, StatusCode::OK);
    // The same browser sends it again: a retry.
    assert_err(login(&mut owner, &email, PW, json!({ "totp": code })).await, StatusCode::UNAUTHORIZED, "totp_reused");
    // Another device, then the same browser from another address: replays.
    let mut thief = Browser::new(&app);
    assert_err(login(&mut thief, &email, PW, json!({ "totp": code })).await, StatusCode::UNAUTHORIZED, "totp_reused");
    let first_ip = owner.ip.clone();
    owner.ip = "198.51.100.7".into();
    assert_err(login(&mut owner, &email, PW, json!({ "totp": code })).await, StatusCode::UNAUTHORIZED, "totp_reused");

    let rows: Vec<(String, Option<String>, String, bool)> = sqlx::query_as(
        "SELECT a.action, a.ip, a.details::text, a.alert_pending FROM audit_log a JOIN users u ON u.id = a.user_id \
         WHERE u.email = $1 AND a.action LIKE 'user.totp_re%' ORDER BY a.id",
    )
    .bind(&email)
    .fetch_all(&db)
    .await
    .unwrap();
    let seen: Vec<(&str, Option<&str>, bool)> = rows.iter().map(|r| (r.0.as_str(), r.1.as_deref(), r.3)).collect();
    assert_eq!(
        seen,
        [
            ("user.totp_reused", Some(first_ip.as_str()), false),
            ("user.totp_replayed", Some(thief.ip.as_str()), true),
            ("user.totp_replayed", Some("198.51.100.7"), true),
        ]
    );
    // Who used it first, and who used it again: device identifiers and addresses only.
    let details: Vec<Value> = rows.iter().map(|r| serde_json::from_str(&r.2).unwrap()).collect();
    assert_eq!(details[1]["first_ip"], json!(first_ip), "{}", details[1]);
    assert_ne!(details[1]["device"], details[1]["first_device"], "{}", details[1]);
    assert_eq!(details[2]["device"], details[0]["first_device"], "the owner's own device, from another address");
    assert_eq!(fiscenvo::alerts::find("user.totp_replayed").map(|a| a.to), Some(fiscenvo::alerts::To::User));
}
