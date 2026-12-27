//! Local mode's API: the welcome screen, who may open the install, and the session cookie on
//! http://localhost (docs/OPERATIONS.md "Local mode"). Runs on a fresh database of its own, because the install's
//! first account matters.

mod common;

use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::local::{Access, LocalConfig, RESTART};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

/// Signs up with `invitation` (its token) or none; the session is the new account's.
async fn sign_up(b: &mut Browser, email: &str, invitation: Option<&str>) -> (StatusCode, serde_json::Value) {
    let mut body = b.device();
    body["name"] = json!("Omar");
    body["email"] = json!(email);
    body["password"] = json!(PW);
    body["invitation"] = json!(invitation);
    b.send(b.request("POST", "/api/auth/register", &body.to_string(), false)).await
}

#[tokio::test]
async fn local_mode_access_setting() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());

    // A server answers 404 on every local-mode endpoint.
    fiscenvo::db::migrate(&url).await.unwrap();
    let shared = fiscenvo::db::connect(&url).await.unwrap();
    let server = app(AppState::new(shared.clone(), test_config(url.clone())));
    let mut someone = Browser::new(&server);
    someone.register("Omar", &format!("local-srv-{run}@falcon.ae"), PW).await;
    let (status, body) = someone.call("GET", "/api/local", None).await;
    assert_eq!((status, &body["first_run"]), (StatusCode::OK, &json!(false)), "a server has no welcome screen");
    assert_eq!(someone.call("GET", "/api/local/access", None).await.0, StatusCode::NOT_FOUND);
    let body = json!({ "access": "internet", "public_url": "https://books.example.ae", "password": PW });
    assert_eq!(someone.call("PUT", "/api/local/access", Some(body)).await.0, StatusCode::NOT_FOUND);

    // A fresh database next to the test database (dropped at the end): this install has no account yet.
    let mut fresh = url::Url::parse(&url).unwrap();
    let name = format!("{}_local_{run}", fresh.path().trim_start_matches('/'));
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\""))).execute(&shared).await.unwrap();
    fresh.set_path(&name);
    fiscenvo::db::migrate(fresh.as_str()).await.unwrap();
    let db = fiscenvo::db::connect(fresh.as_str()).await.unwrap();

    let dir = std::env::temp_dir().join(format!("einv-local-api-{run}"));
    fiscenvo::local::create_private_dir(&dir).unwrap();
    let local = LocalConfig::generate(23_456, 24_567);
    local.save(&dir).unwrap();
    let mut cfg = test_config(fresh.to_string());
    cfg.cookie_secure = true; // as in local mode
    local.apply(&mut cfg, &dir, None);
    let app = app(AppState::new(db.clone(), cfg));

    let mut owner = Browser::new(&app);
    assert_eq!(owner.call("GET", "/api/local", None).await.1["first_run"], true);

    // The session cookie on http://localhost: no `Secure` (Safari drops it there), still HttpOnly and strict.
    let mut body = owner.device();
    body["name"] = json!("Aisha");
    body["email"] = json!(format!("local-{run}@falcon.ae"));
    body["password"] = json!(PW);
    let res = owner.app.clone().oneshot(owner.request("POST", "/api/auth/register", &body.to_string(), false)).await;
    let res = res.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let cookie = res.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(cookie.starts_with("einv_sid=") && cookie.contains("; HttpOnly; SameSite=Strict"), "{cookie}");
    assert!(!cookie.contains("Secure"), "{cookie}");
    owner.cookie = Some(cookie.split(';').next().unwrap().to_string());
    owner.enrol_totp(&format!("local-{run}@falcon.ae"), PW).await;
    assert_eq!(owner.call("GET", "/api/local", None).await.1["first_run"], false);

    let seen = owner.ok("GET", "/api/local/access", None).await;
    assert_eq!(seen["access"], "local");
    assert_eq!(seen["url"], "http://localhost:23456");
    assert_eq!(seen["can_change"], true);
    assert_eq!(seen["totp"], true);
    assert_eq!(seen["data_dir"], dir.display().to_string());
    // The CA is made only when the owner looks at the network option; then the address and the CA to install.
    assert_eq!(seen["network"], json!(null));
    assert!(!dir.join("lan").exists());
    let seen = owner.ok("GET", "/api/local/access?network=true", None).await;
    if fiscenvo::local::lan::Lan::detect().is_some() {
        let fp = seen["network"]["fingerprint"].as_str().unwrap();
        assert_eq!(fp.len(), 32 * 3 - 1, "{fp}");
        assert!(seen["network"]["url"].as_str().unwrap().starts_with("https://"));
        assert!(seen["network"]["page_qr_svg"].as_str().unwrap().starts_with("<?xml"));
        let req = owner.request("GET", "/api/local/ca.crt", "", true);
        let res = owner.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.headers()["content-type"], "application/x-x509-ca-cert");
        let der = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
        assert_eq!(fiscenvo::local::lan::fingerprint(&der), fp);
    }

    // After the first account, only someone invited to one of its companies signs up, with the invitation sent to
    // their own address.
    let email2 = format!("local-2-{run}@falcon.ae");
    let mut member = Browser::new(&app);
    let (status, err) = sign_up(&mut member, &email2, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("invitation_required")), "{err}");
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": false,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let created = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let cid = created["company"]["id"].as_str().unwrap();
    let invite = json!({ "email": email2, "role": "accountant" });
    let token = owner.ok("POST", &format!("/api/companies/{cid}/invitations"), Some(invite)).await["token"].clone();
    let token = token.as_str().unwrap();
    for (email, invitation) in
        [(format!("local-3-{run}@falcon.ae"), token), (email2.clone(), "bm90IGFuIGludml0YXRpb24")]
    {
        let (status, err) = sign_up(&mut member, &email, Some(invitation)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("invitation_required")), "{email}");
    }
    let (status, err) = sign_up(&mut member, &email2, Some(token)).await;
    assert_eq!(status, StatusCode::CREATED, "{err}");
    member.enrol_totp(&email2, PW).await;
    member.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;

    // A later account sees the setting but cannot change it, nor where the data lives.
    let theirs = member.ok("GET", "/api/local/access?network=true", None).await;
    assert_eq!((theirs["can_change"].clone(), theirs["data_dir"].clone()), (json!(false), json!(null)));
    assert_eq!(theirs["network"], json!(null), "not open to the network");
    assert_eq!(member.call("GET", "/api/local/ca.crt", None).await.0, StatusCode::FORBIDDEN, "nor the CA");
    let open = json!({ "access": "internet", "public_url": "https://books.example.ae", "password": PW });
    assert_eq!(member.call("PUT", "/api/local/access", Some(open.clone())).await.0, StatusCode::FORBIDDEN);

    // Beyond this computer only over https, at a domain name; the password confirms it.
    for (public_url, code) in
        [("http://books.example.ae", "https_required"), ("https://192.168.1.20", "domain_required")]
    {
        let body = json!({ "access": "internet", "public_url": public_url, "password": PW });
        let (status, res) = owner.call("PUT", "/api/local/access", Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");
        assert_eq!(res["fields"]["public_url"], code);
    }
    let wrong = json!({ "access": "internet", "public_url": "https://books.example.ae", "password": "not it at all" });
    let (status, res) = owner.call("PUT", "/api/local/access", Some(wrong)).await;
    assert_eq!((status, res["fields"]["password"].clone()), (StatusCode::UNPROCESSABLE_ENTITY, json!("invalid")));

    // A passkey belongs to its address: without the authenticator app the owner could not sign in at the new one.
    let email = format!("local-{run}@falcon.ae");
    let totp: Vec<u8> =
        sqlx::query_scalar("SELECT totp_enc FROM users WHERE email = $1").bind(&email).fetch_one(&db).await.unwrap();
    sqlx::query("UPDATE users SET totp_enc = NULL WHERE email = $1").bind(&email).execute(&db).await.unwrap();
    let (status, res) = owner.call("PUT", "/api/local/access", Some(open.clone())).await;
    assert_eq!((status, res["error"].clone()), (StatusCode::CONFLICT, json!("totp_first")));
    sqlx::query("UPDATE users SET totp_enc = $2 WHERE email = $1").bind(&email).bind(&totp).execute(&db).await.unwrap();
    assert_eq!(LocalConfig::load(&dir).unwrap().unwrap().access, Access::Local, "nothing saved yet");

    // The change is saved, audited and served again with the new address.
    let restarted = RESTART.notified();
    assert_eq!(owner.ok("PUT", "/api/local/access", Some(open)).await["url"], "https://books.example.ae");
    tokio::time::timeout(std::time::Duration::from_secs(5), restarted).await.expect("asked to serve again");
    let saved = LocalConfig::load(&dir).unwrap().unwrap();
    assert_eq!((saved.access, saved.public_url.as_deref()), (Access::Internet, Some("https://books.example.ae")));
    assert_eq!((saved.port, &saved.plugin_key), (local.port, &local.plugin_key), "ports and keys stay");
    let audited: String = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE action = 'install.access_changed' ORDER BY id DESC",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&audited).unwrap(), json!({ "access": "internet" }));
    let mut next = test_config(fresh.to_string());
    next.cookie_secure = true;
    saved.apply(&mut next, &dir, None);
    assert_eq!(next.public_url, "https://books.example.ae");
    assert!(next.trust_proxy && next.cookie_name() == "__Host-einv_sid", "behind https: the server's cookie");

    // Other devices on the network: https at this computer's name with the install's CA, no address to enter.
    if let Some(lan) = fiscenvo::local::lan::Lan::detect() {
        let body = json!({ "access": "network", "password": PW });
        let restarted = RESTART.notified();
        assert_eq!(owner.ok("PUT", "/api/local/access", Some(body)).await["url"], lan.url(23_456));
        tokio::time::timeout(std::time::Duration::from_secs(5), restarted).await.expect("asked to serve again");
        let saved = LocalConfig::load(&dir).unwrap().unwrap();
        assert_eq!(saved.access, Access::Network);
        let mut next = test_config(fresh.to_string());
        saved.apply(&mut next, &dir, Some(&lan));
        assert_eq!(next.bind, "0.0.0.0:23456".parse().unwrap());
        assert!(!next.trust_proxy);
        let res = member.app.clone().oneshot(member.request("GET", "/api/local/ca.crt", "", true)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "open to the network: everyone may hand the CA on");
    }

    // Without email, the company recovery key works on this computer alone, with the code Fiscenvo shows in its own
    // window (and data folder): being at the computer is the second proof.
    let mut lost = Browser::new(&app);
    let mut body = lost.device();
    body["email"] = json!(email);
    body["recovery_key"] = created["recovery_key"].clone();
    body["new_password"] = json!("a brand new passphrase");
    // As a browser on this computer sends it: from loopback, to localhost, through no proxy.
    let from = |lost: &Browser, body: &Value, ip: [u8; 4], host: &str, header: Option<(&'static str, &str)>| {
        let mut req = lost.request("POST", "/api/auth/recover", &body.to_string(), false);
        req.extensions_mut().insert(ConnectInfo(SocketAddr::from((ip, 50_000))));
        req.headers_mut().remove("x-forwarded-for");
        req.headers_mut().insert("host", host.parse().unwrap());
        if let Some((k, v)) = header {
            req.headers_mut().insert(k, v.parse().unwrap());
        }
        req
    };
    // Another computer; or a tunnel the owner runs on this one, which connects from loopback but forwards the public
    // name or adds its headers.
    let here = |lost: &Browser, body: &Value| from(lost, body, [127, 0, 0, 1], "localhost:23456", None);
    for req in [
        from(&lost, &body, [192, 168, 1, 20], "localhost:23456", None),
        from(&lost, &body, [127, 0, 0, 1], "books.example.ae", None),
        from(&lost, &body, [127, 0, 0, 1], "localhost:23456", Some(("cf-connecting-ip", "203.0.113.9"))),
        from(&lost, &body, [127, 0, 0, 1], "localhost:23456", Some(("x-forwarded-for", "203.0.113.9"))),
        from(&lost, &body, [127, 0, 0, 1], "localhost:23456", Some(("forwarded", "for=203.0.113.9"))),
    ] {
        let (status, err) = lost.send(req).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("email_code_unavailable")), "{err}");
    }
    // A raw TCP relay (ngrok tcp, ssh -R) sends exactly what a browser here sends: the code is what it cannot get.
    assert!(!dir.join(fiscenvo::local::CODE_FILE).exists());
    let (status, err) = lost.send(here(&lost, &body)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("local_code_required")), "{err}");
    let shown = std::fs::read_to_string(dir.join(fiscenvo::local::CODE_FILE)).unwrap();
    let code = shown.split(": ").nth(1).unwrap().get(..6).unwrap().to_string();
    assert!(shown.contains(&email) && code.bytes().all(|b| b.is_ascii_digit()), "{shown}");
    assert!(!err.to_string().contains(&code), "never in the answer");
    body["email_code"] = json!("000000");
    let (status, err) = lost.send(here(&lost, &body)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_email_code")), "{err}");
    body["email_code"] = json!(code);
    let (status, res) = lost.send(here(&lost, &body)).await;
    assert_eq!((status, res["user"]["email"].as_str()), (StatusCode::OK, Some(email.as_str())), "{res}");
    let shown: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'user.local_code_shown'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(shown, 1);

    db.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE \"{name}\" WITH (FORCE)"))).execute(&shared).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// Two first sign-ups at once on a fresh local install: one is its first account, the other needs an invitation like
/// everyone after it (the check is made again under a lock once the keys are derived).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_first_sign_ups_at_once_make_one_account() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let shared = fiscenvo::db::connect(&url).await.unwrap();
    let mut fresh = url::Url::parse(&url).unwrap();
    let name = format!("{}_first_{run}", fresh.path().trim_start_matches('/'));
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\""))).execute(&shared).await.unwrap();
    fresh.set_path(&name);
    fiscenvo::db::migrate(fresh.as_str()).await.unwrap();
    let db = fiscenvo::db::connect(fresh.as_str()).await.unwrap();
    let dir = std::env::temp_dir().join(format!("einv-local-first-{run}"));
    fiscenvo::local::create_private_dir(&dir).unwrap();
    let local = LocalConfig::generate(23_457, 24_568);
    local.save(&dir).unwrap();
    let mut cfg = test_config(fresh.to_string());
    cfg.cookie_secure = true;
    // A key derivation that takes a while, as a real one does, between the first check and the account.
    cfg.kdf = fiscenvo::crypto::KdfParams { m_kib: 19_456, t: 2, p: 1 };
    local.apply(&mut cfg, &dir, None);
    let app = app(AppState::new(db.clone(), cfg));

    let attempts = (0..4).map(|i| {
        let mut b = Browser::new(&app);
        let email = format!("first-{i}-{run}@falcon.ae");
        tokio::spawn(async move { sign_up(&mut b, &email, None).await })
    });
    let mut codes = Vec::new();
    for a in attempts.collect::<Vec<_>>() {
        let (status, body) = a.await.unwrap();
        codes.push((status, body["error"].as_str().map(str::to_string)));
    }
    codes.sort_by_key(|c| c.0);
    let refused = (StatusCode::FORBIDDEN, Some("invitation_required".to_string()));
    assert_eq!(codes, [(StatusCode::CREATED, None), refused.clone(), refused.clone(), refused], "{codes:?}");
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users").fetch_one(&db).await.unwrap();
    assert_eq!(users, 1);

    db.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE \"{name}\" WITH (FORCE)"))).execute(&shared).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
