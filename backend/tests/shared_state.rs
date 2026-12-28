//! Several instances on one database behave like one: shared rate limits, signature replay
//! protection and job leases; security alerts are emailed once, whichever instance sends them.
//! Run with DATABASE_URL_TEST (see tests/api_flow.rs).
mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, alerts, app, try_lock};
use serde_json::{Value, json};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

#[tokio::test]
async fn instances_share_limits_replay_and_locks() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    assert_eq!(replayed.status(), StatusCode::CONFLICT, "replay on the other instance");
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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

    // A server that stops after it took an alert up and before the letter went: the next one sends it, once.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = (*a.cfg).clone();
    cfg.smtp_url = Some(format!("smtp://{}", listener.local_addr().unwrap()));
    let dying = AppState::new(db.clone(), cfg);
    fiscenvo::audit(&db, None, Some(user), "user.recovered", json!({}), "10.0.0.1").await;
    let round = tokio::spawn(async move { alerts::deliver_pending(&dying).await });
    let _taken = listener.accept().await.unwrap();
    round.abort();
    assert!(round.await.unwrap_err().is_cancelled());
    sqlx::query("DELETE FROM job_leases WHERE key = 'security-alerts'").execute(&db).await.unwrap(); // ten minutes later
    for _ in 0..2 {
        alerts::deliver_pending(&b).await.unwrap();
        assert_eq!(count("Your account was recovered"), 1);
    }

    // The user sees their own security events in Settings → Security.
    let events = ceo.ok("GET", "/api/auth/security-events", None).await;
    let actions: Vec<&str> = events.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    for expected in ["user.registered", "user.login", "user.new_sign_in", "user.login_failed"] {
        assert!(actions.contains(&expected), "{expected} missing from {actions:?}");
    }
    assert!(!actions.contains(&"member.invited"), "company events stay in the company audit log");
}

/// `n` drafts of a new company and its bank account, made through `app`: `(owner, base, drafts, account)`.
async fn trader(app: &axum::Router, who: &str, n: usize) -> (Browser, String, Vec<String>, String) {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(app);
    b.register("Aisha", &format!("{who}-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "bank": { "iban": "AE070331234567890123456" },
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let base = format!(
        "/api/companies/{}",
        id(&b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"])
    );
    let oasis = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = id(&b.ok("POST", &format!("{base}/customers"), Some(oasis)).await);
    let mut drafts = Vec::new();
    for _ in 0..n {
        let line = json!({ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" });
        let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "AED",
                            "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
        drafts.push(id(&b.ok("POST", &format!("{base}/invoices"), Some(draft)).await));
    }
    let account = id(&b.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main" }))).await);
    (b, base, drafts, account)
}

/// All `writes` of one company at once; meanwhile `other` lists its invoices again and again, each time within a second.
async fn at_once(
    b: &Browser,
    writes: Vec<(String, Value)>,
    other: &mut Browser,
    list: &str,
) -> Vec<(StatusCode, Value)> {
    let mut done = tokio::task::JoinSet::new();
    for (path, body) in writes {
        let mut tab = b.clone();
        done.spawn(async move { tab.call("POST", &path, Some(body)).await });
    }
    let mut answers = Vec::new();
    while !done.is_empty() {
        let started = Instant::now();
        other.ok("GET", list, None).await;
        assert!(started.elapsed() < Duration::from_secs(1), "another company waited {:?}", started.elapsed());
        while let Some(answer) = done.try_join_next() {
            answers.push(answer.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    answers
}

/// A request that posts holds a connection and asks for more. Twelve at once with four connections: all are done, one
/// after another, and another company does not notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_of_one_company_leaves_connections_for_the_others() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect_with(&url, 4).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut busy, base, drafts, account) = trader(&app, "busy", 12).await;
    let (mut other, theirs, ..) = trader(&app, "other", 1).await;
    let list = format!("{theirs}/invoices");

    let issues = drafts.iter().map(|id| (format!("{base}/invoices/{id}/issue"), json!({}))).collect();
    let mut numbers = Vec::new();
    for (status, invoice) in at_once(&busy, issues, &mut other, &list).await {
        assert_eq!(status, StatusCode::OK, "{invoice}");
        numbers.push(invoice["number"].as_str().unwrap().to_string());
    }
    numbers.sort();
    assert_eq!(numbers, (1..=12).map(|n| format!("INV-{n:05}")).collect::<Vec<_>>());

    let lines: String = (0..12).map(|n| format!("05/12/2026;PART {n};R{n};;5.00\n")).collect();
    let content = format!("Date;Description;Reference;Debit;Credit\n{lines}");
    busy.ok("POST", &format!("{base}/bank/accounts/{account}/import"), Some(json!({ "content": content }))).await;
    let page = busy.ok("GET", &format!("{base}/bank/transactions?account_id={account}&limit=500"), None).await;
    let matches = page["items"].as_array().unwrap().iter().zip(&drafts).map(|(line, id)| {
        let path = format!("{base}/bank/transactions/{}/match", line["id"].as_str().unwrap());
        (path, json!({ "links": [{ "kind": "invoice", "id": id, "amount": "5" }] }))
    });
    let matched = at_once(&busy, matches.collect(), &mut other, &list).await;
    assert_eq!(matched.len(), 12);
    for (status, line) in matched {
        assert_eq!(status, StatusCode::OK, "{line}");
    }
    for id in &drafts {
        let invoice = busy.ok("GET", &format!("{base}/invoices/{id}"), None).await;
        assert_eq!(invoice["payments"].as_array().unwrap().len(), 1, "{invoice}");
    }
}

/// `url` with a server setting other than the usual one.
fn with_option(url: &str, option: &str) -> String {
    let mut url = url::Url::parse(url).unwrap();
    url.query_pairs_mut().append_pair("options", &format!("-c {option}"));
    url.into()
}

/// Another server holds a company's row and says nothing (frozen, or gone without a word): the company is told to try
/// again, everybody else works, and PostgreSQL ends that session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_session_blocks_nobody_for_long() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&with_option(&url, "lock_timeout=2s")).await.unwrap();
    let limits: (String, String, String) = sqlx::query_as(
        "SELECT current_setting('lock_timeout'), current_setting('idle_in_transaction_session_timeout'), \
         (SELECT reset_val FROM pg_settings WHERE name = 'statement_timeout')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(limits, ("2s".into(), "1min".into(), "0".into()));
    let app = app(AppState::new(db, test_config(url.clone())));
    let (mut ours, base, drafts, _) = trader(&app, "held", 1).await;
    let (mut other, theirs, others, _) = trader(&app, "free", 1).await;
    let cid: uuid::Uuid = base["/api/companies/".len()..].parse().unwrap();
    let issue = format!("{base}/invoices/{}/issue", drafts[0]);

    let hold = async |pool: &sqlx::PgPool| {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(cid).execute(&mut *tx).await.unwrap();
        tx
    };
    let patient = fiscenvo::db::connect(&url).await.unwrap();
    let held = hold(&patient).await;
    let theirs = format!("{theirs}/invoices/{}/issue", others[0]);
    let (refused, _) = tokio::join!(ours.call("POST", &issue, None), other.ok("POST", &theirs, None));
    assert_eq!((refused.0, refused.1["error"].as_str()), (StatusCode::CONFLICT, Some("busy")));
    held.rollback().await.unwrap();

    // The silent session is ended by the database, half a second after its last word here instead of a minute.
    let frozen = fiscenvo::db::connect(&with_option(&url, "idle_in_transaction_session_timeout=500ms")).await.unwrap();
    let _held = hold(&frozen).await;
    assert_eq!(ours.ok("POST", &issue, None).await["number"], "INV-00001");
}

/// A way to the database that can fall silent as one whose host is gone does: nothing is answered and nothing closed.
async fn way_to_database(url: &str) -> (String, tokio::sync::watch::Sender<bool>) {
    let mut through = url::Url::parse(url).unwrap();
    let to = (through.host_str().unwrap().to_string(), through.port().unwrap_or(5432));
    let way = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    through.set_host(Some("127.0.0.1")).unwrap();
    through.set_port(Some(way.local_addr().unwrap().port())).unwrap();
    let (silent, heard) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        while let Ok((mut near, _)) = way.accept().await {
            let (to, mut heard) = (to.clone(), heard.clone());
            tokio::spawn(async move {
                if !*heard.borrow() {
                    let mut far = tokio::net::TcpStream::connect(to).await.unwrap();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut near, &mut far) => return,
                        _ = heard.wait_for(|silent| *silent) => {}
                    }
                }
                // Open and silent for good, whatever comes later.
                std::future::pending::<()>().await
            });
        }
    });
    (through.into(), silent)
}

/// The database's address moves while a write is under way: the write ends within its limit, the health check says so
/// meanwhile, and once the address answers again the next requests are served, without a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_that_falls_silent_ends_requests_and_frees_their_connections() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    fiscenvo::version::info().await; // the checksum of this large program, once: the health check states it
    let direct = fiscenvo::db::connect(&url).await.unwrap();
    let (address, silent) = way_to_database(&url).await;
    let pool = fiscenvo::db::connect_with(&address, 4).await.unwrap();
    let mut state = AppState::new(pool.clone(), test_config(url));
    state.time_limit = |_| Duration::from_secs(4);
    let app = app(state);
    let (mut b, base, drafts, _) = trader(&app, "silent", 1).await;
    let health = async || {
        let mut anyone = Browser::new(&app);
        anyone.send(anyone.request("GET", "/api/health", "", false)).await
    };
    let (status, body) = health().await;
    assert_eq!((status, &body["ok"]), (StatusCode::OK, &json!(true)));

    let mut hold = direct.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    let cid: uuid::Uuid = base["/api/companies/".len()..].parse().unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(cid).execute(&mut *hold).await.unwrap();
    let issue = format!("{base}/invoices/{}/issue", drafts[0]);
    let (mut tab, path) = (b.clone(), issue.clone());
    let started = Instant::now();
    let write = tokio::spawn(async move { tab.call("POST", &path, None).await });
    common::wait_behind(&direct, holder, 1).await;
    silent.send_replace(true);
    hold.rollback().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await; // the last good answer is kept for a second
    let (status, body) = health().await;
    assert_eq!((status, &body["ok"]), (StatusCode::SERVICE_UNAVAILABLE, &json!(false)));
    let (status, body) = write.await.unwrap();
    let stopped = (StatusCode::SERVICE_UNAVAILABLE, Some("request_interrupted"));
    assert_eq!((status, body["error"].as_str()), stopped);
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());

    silent.send_replace(false);
    let mut tries = 0;
    while health().await.0 != StatusCode::OK {
        tries += 1;
        assert!(tries < 10, "the pool does not recover: {pool:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(b.ok("POST", &issue, None).await["number"], "INV-00001");
}
