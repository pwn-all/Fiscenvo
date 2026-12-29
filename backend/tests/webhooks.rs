//! Outbound webhooks: thin signed events, retries with backoff, auto-pause, safe outbox claims across
//! instances, safe targets and roles (docs/WEBHOOKS.md).
mod common;

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, webhooks};
use serde_json::{Value, json};
use uuid::Uuid;

type Seen = Arc<Mutex<Vec<(HeaderMap, String)>>>;

/// Set `steal` and the next send is taken over by "another instance" while it is in flight; `claimed`
/// then holds how many of the company's deliveries were claimed at that moment. `refuses`: the status for
/// `customer.created` alone (0: the same as for the others).
#[derive(Default)]
struct Probe {
    steal: AtomicBool,
    claimed: AtomicI64,
    refuses: AtomicU16,
}

/// A receiver that records every delivery and answers with the status in `code`.
async fn receiver(db: sqlx::PgPool) -> (String, Seen, Arc<AtomicU16>, Arc<Probe>) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let code = Arc::new(AtomicU16::new(200));
    let probe = Arc::new(Probe::default());
    let (s, c, p) = (seen.clone(), code.clone(), probe.clone());
    let router = Router::new().route(
        "/hook",
        post(move |headers: HeaderMap, body: String| {
            let (s, c, p, db) = (s.clone(), c.clone(), p.clone(), db.clone());
            async move {
                if p.steal.swap(false, Ordering::SeqCst) {
                    let event: Uuid = headers["fiscenvo-event-id"].to_str().unwrap().parse().unwrap();
                    let claimed: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM webhook_deliveries d JOIN webhook_events e ON e.id = d.event_id \
                         WHERE d.state = 'delivering' AND e.company_id = (SELECT company_id FROM webhook_events WHERE id = $1)",
                    )
                    .bind(event)
                    .fetch_one(&db)
                    .await
                    .unwrap();
                    p.claimed.store(claimed, Ordering::SeqCst);
                    sqlx::query("UPDATE webhook_deliveries SET attempts = attempts + 1, lease_until = now() + interval '2 minutes' WHERE event_id = $1")
                        .bind(event)
                        .execute(&db)
                        .await
                        .unwrap();
                }
                let own = p.refuses.load(Ordering::SeqCst);
                let status = if own != 0 && body.contains("customer.created") { own } else { c.load(Ordering::SeqCst) };
                s.lock().unwrap().push((headers, body));
                StatusCode::from_u16(status).unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen, code, probe)
}

fn profile() -> Value {
    json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
            "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" } })
}

fn verify(secret: &str, headers: &HeaderMap, body: &str) -> bool {
    let sig = headers["fiscenvo-signature"].to_str().unwrap();
    let ts: i64 = sig.split(',').next().unwrap().trim_start_matches("t=").parse().unwrap();
    webhooks::signature(secret, ts, body) == sig
}

#[tokio::test]
async fn webhooks_deliver_signed_thin_events() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let state = AppState::new(db.clone(), test_config(url.clone()));
    let app = app(state.clone());
    let (hook, seen, code, probe) = receiver(db.clone()).await;
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("wh-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");

    // --- Endpoints: admin-only, the secret is shown once ------------------------------------------
    let (status, err) = ceo
        .call("POST", &format!("{base}/webhooks"), Some(json!({ "url": hook, "events": ["invoice.exploded"] })))
        .await;
    assert_eq!((status, err["fields"]["events"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let events = ["customer.created", "invoice.issued", "invoice.paid", "payment.recorded"];
    let created = ceo
        .ok("POST", &format!("{base}/webhooks"), Some(json!({ "url": hook, "events": events, "description": "n8n" })))
        .await;
    let secret = created["secret"].as_str().unwrap().to_string();
    let endpoint = created["endpoint"]["id"].as_str().unwrap().to_string();
    assert!(secret.starts_with("whsec_"));
    let list = ceo.ok("GET", &format!("{base}/webhooks"), None).await;
    assert_eq!(list["enabled"], true);
    assert!(!list.to_string().contains(&secret), "the secret is never shown again");
    // The address is stored encrypted too; one saved before that is encrypted at start-up and still delivered to.
    let stored = async || -> (Option<String>, Option<Vec<u8>>) {
        sqlx::query_as("SELECT url, url_enc FROM webhook_endpoints WHERE id = $1::uuid")
            .bind(&endpoint)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let (plain, sealed) = stored().await;
    let sealed = sealed.expect("encrypted");
    assert!(plain.is_none() && !sealed.windows(5).any(|w| w == b"/hook"));
    sqlx::query("UPDATE webhook_endpoints SET url = $2, url_enc = NULL WHERE id = $1::uuid")
        .bind(&endpoint)
        .bind(&hook)
        .execute(&db)
        .await
        .unwrap();
    webhooks::seal_urls(&state).await.unwrap();
    let (plain, again) = stored().await;
    assert!(plain.is_none() && again.is_some_and(|a| a != sealed));
    let list = ceo.ok("GET", &format!("{base}/webhooks"), None).await;
    assert_eq!(list["endpoints"][0]["url"], hook.as_str(), "an admin still sees and edits it");

    // --- Events: thin, signed, delivered by the worker ----------------------------------------------
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "1000", "tax_category": "S" }] }),
            ),
        )
        .await;
    let inv = draft["id"].as_str().unwrap().to_string();
    // Pause the delivery insert at its endpoint FK. No reader should yet see
    // an issued invoice, even if the request stops before queuing succeeds.
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM webhook_endpoints WHERE id=$1::uuid FOR UPDATE")
        .bind(&endpoint)
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let (mut tab, path) = (ceo.clone(), format!("{base}/invoices/{inv}/issue"));
    let issue = tokio::spawn(async move { tab.ok("POST", &path, None).await });
    common::wait_behind(&db, holder, 1).await;
    let visible: String =
        sqlx::query_scalar("SELECT status FROM invoices WHERE id=$1::uuid").bind(&inv).fetch_one(&db).await.unwrap();
    hold.commit().await.unwrap();
    issue.await.unwrap();
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv}/payments"),
        Some(json!({ "date": "2026-12-02", "amount": "1050", "method": "30" })),
    )
    .await;
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 4);
    assert_eq!(visible, "draft", "the issue and all its deliveries must commit together");
    {
        let got = seen.lock().unwrap();
        let types: Vec<String> = got
            .iter()
            .map(|(_, b)| serde_json::from_str::<Value>(b).unwrap()["type"].as_str().unwrap().into())
            .collect();
        assert_eq!(types, ["customer.created", "invoice.issued", "payment.recorded", "invoice.paid"]);
        for (headers, body) in got.iter() {
            assert!(verify(&secret, headers, body), "signature checks out");
            assert!(headers.contains_key("fiscenvo-event-id"));
            // Ids, numbers and statuses only: no names, no amounts.
            let told = common::without_ids(body);
            assert!(["Oasis", "1050", "1000"].iter().all(|x| !told.contains(x)), "{body}");
        }
        let paid: Value = serde_json::from_str(&got[3].1).unwrap();
        assert_eq!(
            (paid["data"]["object"].as_str(), paid["data"]["number"].as_str(), paid["data"]["status"].as_str()),
            (Some("invoice"), Some("INV-00001"), Some("paid"))
        );
        assert_eq!(paid["company_id"], cid.as_str());
    }
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 0, "nothing left");

    // --- Failures: backoff, then auto-pause with an alert -------------------------------------------
    code.store(500, Ordering::SeqCst);
    let emit = || async {
        fiscenvo::webhooks::emit(
            &state,
            cid.parse().unwrap(),
            "customer.created",
            json!({ "object": "customer", "id": Uuid::now_v7() }),
        )
        .await
    };
    emit().await;
    webhooks::deliver_due(&state).await.unwrap();
    let (attempts, secs): (i32, f64) = sqlx::query_as(
        "SELECT attempts, extract(epoch FROM next_attempt_at - now())::float8 FROM webhook_deliveries \
         WHERE endpoint_id = $1 AND state = 'pending'",
    )
    .bind(endpoint.parse::<Uuid>().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(attempts, 1);
    assert!((50.0..=61.0).contains(&secs), "first retry after a minute, got {secs}");
    // As if the waits were over: the deliveries' own and the endpoint's.
    let due_now = async || {
        for wait in [
            "UPDATE webhook_deliveries SET next_attempt_at = now() WHERE endpoint_id = $1 AND state = 'pending'",
            "UPDATE webhook_endpoints SET held_until = now() WHERE id = $1",
        ] {
            sqlx::query(wait).bind(endpoint.parse::<Uuid>().unwrap()).execute(&db).await.unwrap();
        }
    };
    due_now().await;
    webhooks::deliver_due(&state).await.unwrap();
    let secs: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM next_attempt_at - now())::float8 FROM webhook_deliveries WHERE endpoint_id = $1 AND state = 'pending'",
    )
    .bind(endpoint.parse::<Uuid>().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(secs > 250.0, "then five minutes, got {secs}");
    // Only days without any success pause the endpoint and alert the admins, however many attempts failed.
    let failing_for = async |hours: i32| {
        sqlx::query("UPDATE webhook_endpoints SET failures = 50, failing_since = now() - make_interval(hours => $2) WHERE id = $1")
            .bind(endpoint.parse::<Uuid>().unwrap())
            .bind(hours)
            .execute(&db)
            .await
            .unwrap();
    };
    failing_for(59).await;
    due_now().await;
    webhooks::deliver_due(&state).await.unwrap();
    assert_eq!(ceo.ok("GET", &format!("{base}/webhooks"), None).await["endpoints"][0]["active"], true);
    failing_for(61).await;
    due_now().await;
    webhooks::deliver_due(&state).await.unwrap();
    let list = ceo.ok("GET", &format!("{base}/webhooks"), None).await;
    assert_eq!(
        (list["endpoints"][0]["active"].as_bool(), list["endpoints"][0]["paused_reason"].as_str()),
        (Some(false), Some("failing"))
    );
    let alerted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1 AND action = 'webhook.paused' AND alert_pending)",
    )
    .bind(cid.parse::<Uuid>().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(alerted);
    // A paused endpoint gets nothing; resuming delivers what waited.
    code.store(200, Ordering::SeqCst);
    let before = seen.lock().unwrap().len();
    due_now().await;
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 0, "paused");
    let resumed = ceo.ok("PUT", &format!("{base}/webhooks/{endpoint}"), Some(json!({ "active": true }))).await;
    assert_eq!((resumed["active"].as_bool(), resumed["failures"].as_i64()), (Some(true), Some(0)));
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 1);
    assert_eq!(seen.lock().unwrap().len(), before + 1);

    // --- Test event and redelivery ----------------------------------------------------------------
    let t = ceo.ok("POST", &format!("{base}/webhooks/{endpoint}/test"), None).await;
    assert_eq!((t["ok"].as_bool(), t["status"].as_i64()), (Some(true), Some(200)));
    assert!(seen.lock().unwrap().last().unwrap().1.contains("webhook.test"));
    let log = ceo.ok("GET", &format!("{base}/webhooks/{endpoint}/deliveries"), None).await;
    let first = log.as_array().unwrap().last().unwrap()["id"].as_str().unwrap().to_string();
    let before = seen.lock().unwrap().len();
    let (status, _) = ceo.call("POST", &format!("{base}/webhooks/{endpoint}/deliveries/{first}/redeliver"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    webhooks::deliver_due(&state).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), before + 1);

    // --- Two instances never deliver the same row twice ---------------------------------------------
    let other = AppState::new(db.clone(), test_config(url.clone()));
    let before = seen.lock().unwrap().len();
    for _ in 0..12 {
        emit().await;
    }
    let (a, b) = tokio::join!(webhooks::deliver_due(&state), webhooks::deliver_due(&other));
    assert_eq!(a.unwrap() + b.unwrap(), 12);
    let (count, ids) = {
        let got = seen.lock().unwrap();
        let ids: std::collections::BTreeSet<String> =
            got[before..].iter().map(|(h, _)| h["fiscenvo-event-id"].to_str().unwrap().to_string()).collect();
        (got.len() - before, ids.len())
    };
    assert_eq!((count, ids), (12, 12), "each event delivered exactly once");

    // --- A row is claimed right before its send, and only that claim settles it ---------------------
    for _ in 0..3 {
        emit().await;
    }
    probe.steal.store(true, Ordering::SeqCst);
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 3);
    assert_eq!(probe.claimed.load(Ordering::SeqCst), 1, "the others were not claimed yet");
    let (taken, attempts, status): (i64, i32, Option<i32>) = sqlx::query_as(
        "SELECT count(*) OVER (), attempts, last_status FROM webhook_deliveries WHERE endpoint_id = $1 AND state = 'delivering'",
    )
    .bind(endpoint.parse::<Uuid>().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((taken, attempts, status), (1, 2, None), "the takeover's claim is left to its new owner");

    // --- Roles: only owners and admins ---------------------------------------------------------------
    let token = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("acct-{run}@falcon.ae"), "role": "accountant" })),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let mut acct = Browser::new(&app);
    acct.register("Omar", &format!("acct-{run}@falcon.ae"), "correct horse battery staple").await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    assert_eq!(acct.call("GET", &format!("{base}/webhooks"), None).await.0, StatusCode::FORBIDDEN);
    let (status, _) =
        acct.call("POST", &format!("{base}/webhooks"), Some(json!({ "url": hook, "events": events }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // --- A burst while the receiver restarts: one attempt finds out, the rest wait, and all 25 arrive -----------------
    sqlx::query("DELETE FROM webhook_deliveries WHERE endpoint_id = $1")
        .bind(endpoint.parse::<Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    code.store(500, Ordering::SeqCst);
    let before = seen.lock().unwrap().len();
    for _ in 0..25 {
        emit().await;
    }
    webhooks::deliver_due(&state).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), before + 1, "the others are held back");
    let now = ceo.ok("GET", &format!("{base}/webhooks"), None).await;
    assert_eq!(
        (now["endpoints"][0]["active"].as_bool(), now["endpoints"][0]["failures"].as_i64()),
        (Some(true), Some(1))
    );
    code.store(200, Ordering::SeqCst);
    due_now().await;
    webhooks::deliver_due(&state).await.unwrap();
    let events: std::collections::BTreeSet<String> = seen.lock().unwrap()[before + 1..]
        .iter()
        .map(|(h, _)| h["fiscenvo-event-id"].to_str().unwrap().to_string())
        .collect();
    assert_eq!(events.len(), 25);

    // --- A receiver that refuses one kind of event takes the others in the same round ---------------------------------
    probe.refuses.store(422, Ordering::SeqCst);
    failing_for(61).await;
    for _ in 0..12 {
        emit().await;
    }
    let issued = json!({ "object": "invoice", "id": Uuid::now_v7() });
    webhooks::emit(&state, cid.parse().unwrap(), "invoice.issued", issued).await;
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 13);
    assert!(seen.lock().unwrap().last().unwrap().1.contains("invoice.issued"));
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries WHERE endpoint_id = $1 AND state = 'pending' AND last_status = 422 \
         AND next_attempt_at > now()",
    )
    .bind(endpoint.parse::<Uuid>().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(waiting, 12, "each refused one waits for its own retry");
    // Its refusals alone never pause it; an address that is gone does, after days without any success.
    let active = async |b: &Browser| {
        b.clone().ok("GET", &format!("{base}/webhooks"), None).await["endpoints"][0]["active"].as_bool().unwrap()
    };
    failing_for(61).await;
    emit().await;
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 1);
    assert!(active(&ceo).await);
    probe.refuses.store(404, Ordering::SeqCst);
    emit().await;
    emit().await;
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 2, "the second did not wait for the first");
    assert!(active(&ceo).await);
    failing_for(61).await;
    emit().await;
    assert_eq!(webhooks::deliver_due(&state).await.unwrap(), 1);
    assert!(!active(&ceo).await);
    probe.refuses.store(0, Ordering::SeqCst);
    sqlx::query("DELETE FROM webhook_deliveries WHERE endpoint_id = $1")
        .bind(endpoint.parse::<Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("PUT", &format!("{base}/webhooks/{endpoint}"), Some(json!({ "active": true }))).await;

    // --- A company whose receivers never answer does not keep another company's waiting -----------------------------
    let hang = Router::new().route("/hang", post(|| async { std::future::pending::<StatusCode>().await }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}/hang", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, hang).await.unwrap() });
    let slow = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    for _ in 0..10 {
        let hook = json!({ "url": silent, "events": ["customer.created"] });
        ceo.ok("POST", &format!("/api/companies/{slow}/webhooks"), Some(hook)).await;
    }
    let slow_id: Uuid = slow.parse().unwrap();
    let one = json!({ "object": "customer", "id": Uuid::now_v7() });
    webhooks::emit(&state, slow_id, "customer.created", one.clone()).await;
    webhooks::emit(&state, slow_id, "customer.created", one).await;
    emit().await;
    let (before, worker) = (seen.lock().unwrap().len(), state.clone());
    let started = std::time::Instant::now();
    let round = tokio::spawn(async move { webhooks::deliver_due(&worker).await });
    while seen.lock().unwrap().len() == before {
        assert!(started.elapsed().as_secs() < 8, "served while the others hang");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // At most one delivery is under way per endpoint, and one company takes at most half of the lanes.
    let (busy, most): (i64, i64) = sqlx::query_as(
        "SELECT count(*), COALESCE(max(n), 0) FROM (SELECT count(*) AS n FROM webhook_deliveries d \
         JOIN webhook_endpoints e ON e.id = d.endpoint_id \
         WHERE d.state = 'delivering' AND e.company_id = $1 GROUP BY e.id) x",
    )
    .bind(slow_id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(busy <= 4 && most <= 1, "{busy} endpoints, {most} at once on one");
    round.abort();

    // --- Two instances looking for work at one moment: of four lanes three are taken, so one of them gets the fourth --
    let taken = "UPDATE webhook_endpoints e SET held_until = NULL, busy_until = CASE WHEN n <= 3 THEN now() + interval '1 hour' END \
         FROM (SELECT id, row_number() OVER (ORDER BY id) AS n FROM webhook_endpoints WHERE company_id = $1) x WHERE x.id = e.id";
    sqlx::query(taken).bind(slow_id).execute(&db).await.unwrap();
    sqlx::query("UPDATE webhook_deliveries d SET state = 'pending', next_attempt_at = now() FROM webhook_endpoints e WHERE e.id = d.endpoint_id AND e.company_id = $1")
        .bind(slow_id)
        .execute(&db)
        .await
        .unwrap();
    let mut held = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *held).await.unwrap();
    common::lock_table(&mut held, "LOCK TABLE webhook_endpoints IN SHARE ROW EXCLUSIVE MODE").await;
    let rounds: Vec<_> = [state.clone(), other.clone()]
        .into_iter()
        .map(|st| tokio::spawn(async move { webhooks::deliver_due(&st).await }))
        .collect();
    common::wait_behind(&db, holder, 2).await;
    held.rollback().await.unwrap();
    let busy = async || -> i64 {
        let sql = "SELECT count(*) FROM webhook_endpoints WHERE company_id = $1 AND busy_until > now()";
        sqlx::query_scalar(sql).bind(slow_id).fetch_one(&db).await.unwrap()
    };
    let started = std::time::Instant::now();
    while busy().await < 4 {
        assert!(started.elapsed().as_secs() < 8, "the free lane is used");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(busy().await, 4);
    rounds.iter().for_each(|r| r.abort());
    sqlx::query("DELETE FROM webhook_endpoints WHERE company_id = $1").bind(slow_id).execute(&db).await.unwrap();

    // --- Delete ---------------------------------------------------------------------------------------
    assert_eq!(ceo.call("DELETE", &format!("{base}/webhooks/{endpoint}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ceo.ok("GET", &format!("{base}/webhooks"), None).await["endpoints"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn webhook_targets_must_be_public_and_the_key_set() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url.clone());
    cfg.webhooks.allow_private = false;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("wh2-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let hooks = format!("/api/companies/{cid}/webhooks");
    for (target, code) in [
        ("http://hooks.example.com/x", "https_required"),
        ("https://127.0.0.1/x", "private_address"),
        ("https://localhost:8443/x", "private_address"),
        ("https://10.0.0.7/x", "private_address"),
        ("not a url", "invalid_url"),
    ] {
        let (status, err) = ceo.call("POST", &hooks, Some(json!({ "url": target, "events": ["invoice.paid"] }))).await;
        assert_eq!((status, err["fields"]["url"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{target}");
    }

    // Without WEBHOOK_KEY the feature is off.
    let mut cfg = test_config(url);
    cfg.webhooks.key = None;
    let keyless = fiscenvo::app(AppState::new(db.clone(), cfg));
    let mut owner = Browser::new(&keyless);
    owner.register("Aisha", &format!("wh3-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let hooks = format!("/api/companies/{cid}/webhooks");
    assert_eq!(owner.ok("GET", &hooks, None).await["enabled"], false);
    let (status, err) = owner
        .call("POST", &hooks, Some(json!({ "url": "https://hooks.example.com/x", "events": ["invoice.paid"] })))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("webhooks_disabled")));
}
