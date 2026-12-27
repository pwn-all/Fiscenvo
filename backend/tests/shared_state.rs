//! Several instances on one database behave like one: shared rate limits, signature replay
//! protection and job leases; security alerts are emailed once, whichever instance sends them.
//! Run with DATABASE_URL_TEST (see tests/api_flow.rs).
mod common;

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, alerts, app, try_lock};
use serde_json::json;
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

#[tokio::test]
async fn instances_share_limits_replay_and_locks() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let a = AppState::new(db.clone(), test_config(url.clone()));
    let b = AppState::new(db.clone(), test_config(url));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());

    // Rate limits are counted across instances, reset everywhere and reopen after the window.
    let key = format!("test:{run}");
    for g in [&a.guard, &b.guard, &a.guard] {
        g.hit(&key, 3, 60).await.unwrap();
    }
    assert!(b.guard.hit(&key, 3, 60).await.is_err(), "4th hit on another instance is refused");
    a.guard.reset(&key).await;
    b.guard.hit(&key, 3, 60).await.unwrap();
    let short = format!("short:{run}");
    a.guard.hit(&short, 1, 1).await.unwrap();
    assert!(b.guard.hit(&short, 1, 1).await.is_err());
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    b.guard.hit(&short, 1, 1).await.unwrap();

    // A signed request accepted by instance A cannot be replayed on instance B; B serves the session.
    let (app_a, app_b) = (app(a.clone()), app(b.clone()));
    let mut ceo = Browser::new(&app_a);
    ceo.register("Aisha", &format!("ha-{run}@falcon.ae"), PW).await;
    let req = ceo.request("GET", "/api/me", "", true);
    let mut copy = axum::http::Request::builder().method("GET").uri("/api/me");
    for (k, v) in req.headers() {
        copy = copy.header(k, v);
    }
    assert_eq!(ceo.send(req).await.0, StatusCode::OK);
    let replayed = app_b.clone().oneshot(copy.body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(replayed.status(), StatusCode::UNAUTHORIZED, "replay on the other instance");
    ceo.app = app_b;
    assert_eq!(ceo.ok("GET", "/api/me", None).await["user"]["name"], "Aisha");

    // Background work runs once: the lease is exclusive across instances until released.
    let lock = format!("lock:{run}");
    let held = try_lock(&a.db, &lock).await.unwrap();
    assert!(held.is_some());
    assert!(try_lock(&b.db, &lock).await.unwrap().is_none());
    held.unwrap().release().await;
    assert!(try_lock(&b.db, &lock).await.unwrap().is_some());
    // A holder whose lease expired and was taken over cannot release its successor's lease.
    let slow = format!("slow:{run}");
    let stale = try_lock(&a.db, &slow).await.unwrap().unwrap();
    sqlx::query("UPDATE job_leases SET until = now() - interval '1 second' WHERE key = $1")
        .bind(&slow)
        .execute(&db)
        .await
        .unwrap();
    let successor = try_lock(&b.db, &slow).await.unwrap().expect("an expired lease is taken over");
    stale.release().await;
    assert!(try_lock(&a.db, &slow).await.unwrap().is_none(), "the successor still holds it");
    successor.release().await;
    assert!(try_lock(&a.db, &slow).await.unwrap().is_some());

    // Overhead of the shared state: one round trip per guarded request.
    let n = 200;
    let started = std::time::Instant::now();
    for i in 0..n {
        a.guard.hit(&format!("bench:{run}:{i}"), 10, 60).await.unwrap();
    }
    eprintln!("rate-limit hit: {:?} per call", started.elapsed() / n);
}

#[tokio::test]
async fn security_alerts_are_sent_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let a = AppState::new(db.clone(), cfg.clone());
    let b = AppState::new(db.clone(), cfg);
    let app_a = app(a.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("alert-{run}@falcon.ae");
    let mut ceo = Browser::new(&app_a);
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    // Emails to this user (the address is in the raw headers) whose text contains `needle`.
    let mails = |needle: &str| -> Vec<String> {
        let inbox = inbox.lock().unwrap();
        inbox
            .iter()
            .filter(|raw| raw.contains(&email))
            .map(|raw| common::decode_mail(raw))
            .filter(|m| m.contains(needle))
            .collect()
    };
    let count = |needle: &str| mails(needle).len();

    // The same device again is not news; a new device and network is, and is emailed exactly once
    // even with both instances delivering at the same time.
    assert_eq!(ceo.login_mfa(&email, PW).await.0, StatusCode::OK);
    let mut laptop = Browser::new(&app_a);
    assert_eq!(laptop.login_mfa(&email, PW).await.0, StatusCode::OK);
    let (x, y) = tokio::join!(alerts::deliver_pending(&a), alerts::deliver_pending(&b));
    x.unwrap();
    y.unwrap();
    assert_eq!(count("New sign-in to your account"), 1);

    // Failed sign-ins alert the owner once the threshold is reached, once per window.
    let mut guesser = Browser::new(&app_a);
    for i in 0..alerts::FAILED_LOGINS + 2 {
        assert_eq!(guesser.login(&email, "wrong password!", None).await.0, StatusCode::UNAUTHORIZED);
        alerts::deliver_pending(&b).await.unwrap();
        let expected = usize::from(i + 1 >= alerts::FAILED_LOGINS);
        assert_eq!(count("Several failed sign-in attempts"), expected, "after {} failures", i + 1);
    }

    // Company events go to owners and admins.
    let cid = ceo
        .ok(
            "POST",
            "/api/companies",
            Some(json!({ "profile": {
                "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
                "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
                "bank": { "iban": "AE070331234567890123456" } } })),
        )
        .await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok(
        "POST",
        &format!("/api/companies/{cid}/invitations"),
        Some(json!({ "email": format!("acct-{run}@falcon.ae"), "role": "accountant" })),
    )
    .await;
    alerts::deliver_pending(&a).await.unwrap();
    let invite_alert = mails("A person was invited").pop().expect("owner alerted about the invitation");
    assert!(invite_alert.contains(&format!("/c/{cid}/team")) && invite_alert.contains("راجع الفريق"), "{invite_alert}");

    // A mail server that hangs holds no transaction and no other alert: the next one goes over its own connection.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (stuck, real) = (listener.local_addr().unwrap(), a.cfg.smtp_url.clone().unwrap());
    let (arrived, go) =
        (std::sync::Arc::new(tokio::sync::Notify::new()), std::sync::Arc::new(tokio::sync::Notify::new()));
    let (hung, resume) = (arrived.clone(), go.clone());
    tokio::spawn(async move {
        let (silent, _) = listener.accept().await.unwrap();
        hung.notify_one();
        resume.notified().await;
        drop(silent);
        loop {
            let Ok((mut near, _)) = listener.accept().await else { return };
            let mut far = tokio::net::TcpStream::connect(real.trim_start_matches("smtp://")).await.unwrap();
            tokio::spawn(async move { tokio::io::copy_bidirectional(&mut near, &mut far).await });
        }
    });
    let mut cfg = (*a.cfg).clone();
    cfg.smtp_url = Some(format!("smtp://{stuck}"));
    let slow = AppState::new(db.clone(), cfg);
    let user: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE email = $1").bind(&email).fetch_one(&db).await.unwrap();
    for action in ["user.password_changed", "user.passkey_added"] {
        fiscenvo::audit(&db, None, Some(user), action, json!({}), "10.0.0.1").await;
    }
    let round = tokio::spawn(async move { alerts::deliver_pending(&slow).await });
    arrived.notified().await;
    let free: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT id FROM audit_log WHERE user_id = $1 AND alert_pending FOR UPDATE SKIP LOCKED) x",
    )
    .bind(user)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(free, 2, "no lock is held while a letter is on its way");
    go.notify_one();
    round.await.unwrap().unwrap();
    assert_eq!(count("A passkey was added"), 1, "delivered after the one that hung");

    // The user sees their own security events in Settings → Security.
    let events = ceo.ok("GET", "/api/auth/security-events", None).await;
    let actions: Vec<&str> = events.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    for expected in ["user.registered", "user.login", "user.new_sign_in", "user.login_failed"] {
        assert!(actions.contains(&expected), "{expected} missing from {actions:?}");
    }
    assert!(!actions.contains(&"member.invited"), "company events stay in the company audit log");
}
