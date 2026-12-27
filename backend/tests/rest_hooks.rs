//! REST hooks for Zapier and Make (docs/ZAPIER-MAKE.md): full-scope tokens subscribe, deliveries go
//! through the webhook outbox, and a subscription lives only as long as its token. A binary of its own:
//! `deliver_due` sends every company's due rows, so it must not race the counts in tests/webhooks.rs.
mod common;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, webhooks};
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(HeaderMap, String)>>>;

async fn receiver() -> (String, Seen) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let router = Router::new()
        .route(
            "/hook",
            post(move |headers: HeaderMap, body: String| {
                let s = s.clone();
                async move { s.lock().unwrap().push((headers, body)) }
            }),
        )
        .route("/gone", post(|| async { StatusCode::GONE }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

fn profile() -> Value {
    json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
            "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
}

fn verify(secret: &str, headers: &HeaderMap, body: &str) -> bool {
    let sig = headers["fiscenvo-signature"].to_str().unwrap();
    let ts: i64 = sig.split(',').next().unwrap().trim_start_matches("t=").parse().unwrap();
    webhooks::signature(secret, ts, body) == sig
}

async fn bearer(app: &Router, token: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn mint(b: &mut Browser, base: &str, name: &str, scope: &str) -> Value {
    b.ok("POST", &format!("{base}/tokens"), Some(json!({ "name": name, "scope": scope, "expires_days": 30 }))).await
}

#[tokio::test]
async fn rest_hooks_belong_to_full_scope_tokens() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let state = AppState::new(db.clone(), test_config(url.clone()));
    let app = app(state.clone());
    let (hook, seen) = receiver().await;
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("rh-{run}@falcon.ae"), pw).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let (read, write) = (mint(&mut ceo, &base, "Reader", "read").await, mint(&mut ceo, &base, "Writer", "write").await);
    let (zap, make) = (mint(&mut ceo, &base, "Zapier", "full").await, mint(&mut ceo, &base, "Make", "full").await);
    let t = |v: &Value| v["token"].as_str().unwrap().to_string();
    let (zap_t, make_t) = (t(&zap), t(&make));
    let hooks = format!("{base}/hooks");
    let sub = json!({ "target_url": hook, "event": "customer.created" });
    let customer = json!({ "kind": "individual", "name": "Walk-in", "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let deliveries = || async {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM webhook_deliveries d JOIN webhook_events e ON e.id = d.event_id WHERE e.company_id = $1::uuid",
        )
        .bind(&cid)
        .fetch_one(&db)
        .await
        .unwrap();
        n
    };

    // --- Scope: read and write tokens are refused ----------------------------------------------------
    for weak in [&read, &write] {
        let (status, err) = bearer(&app, &t(weak), "POST", &hooks, Some(sub.clone())).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")), "{weak}");
    }
    let (status, err) =
        bearer(&app, &zap_t, "POST", &hooks, Some(json!({ "target_url": hook, "event": "invoice.exploded" }))).await;
    assert_eq!((status, err["fields"]["event"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    assert_eq!(
        bearer(
            &app,
            &zap_t,
            "POST",
            &format!("{base}/webhooks"),
            Some(json!({ "url": hook, "events": ["customer.created"] }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "Settings endpoints stay session-only"
    );

    // --- Subscribe → event → signed thin delivery ------------------------------------------------------
    let (status, created) = bearer(&app, &zap_t, "POST", &hooks, Some(sub.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        (created["event"].as_str(), created["target_url"].as_str()),
        (Some("customer.created"), Some(hook.as_str()))
    );
    let (hid, secret) = (created["id"].as_str().unwrap().to_string(), created["secret"].as_str().unwrap().to_string());
    let listed = ceo.ok("GET", &format!("{base}/webhooks"), None).await;
    assert_eq!(listed["endpoints"][0]["description"], "REST hook (token: Zapier)", "admins see it in Settings");
    let (status, made) = bearer(&app, &zap_t, "POST", &format!("{base}/customers"), Some(customer.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    webhooks::deliver_due(&state).await.unwrap();
    {
        let got = seen.lock().unwrap();
        assert_eq!(got.len(), 1);
        let (headers, body) = &got[0];
        assert!(verify(&secret, headers, body), "signed with the secret the subscription returned");
        let ev: Value = serde_json::from_str(body).unwrap();
        assert_eq!((ev["type"].as_str(), &ev["data"]["id"]), (Some("customer.created"), &made["id"]));
        assert!(!body.contains("Walk-in"), "thin: {body}");
    }

    // --- A subscription belongs to its token ------------------------------------------------------------
    let (status, _) = bearer(&app, &make_t, "DELETE", &format!("{hooks}/{hid}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another token cannot remove it");
    assert_eq!(bearer(&app, &t(&write), "DELETE", &format!("{hooks}/{hid}"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(bearer(&app, &zap_t, "DELETE", &format!("{hooks}/{hid}"), None).await.0, StatusCode::NO_CONTENT);
    let before = deliveries().await;
    ceo.ok("POST", &format!("{base}/customers"), Some(customer.clone())).await;
    assert_eq!(deliveries().await, before, "unsubscribed");

    // --- Expiry silences it; revoking the token deletes it ------------------------------------------------
    let (_, sub2) = bearer(&app, &make_t, "POST", &hooks, Some(sub.clone())).await;
    ceo.ok("POST", &format!("{base}/customers"), Some(customer.clone())).await;
    assert_eq!(deliveries().await, before + 1, "queued while the token works");
    // Like an OAuth grant whose refresh tokens are gone: over, though its absolute end is months away.
    sqlx::query(
        "UPDATE api_tokens SET expires_at = now() - interval '1 second', refresh_until = now() + interval '300 days' \
         WHERE id = $1::uuid",
    )
    .bind(make["id"].as_str().unwrap())
    .execute(&db)
    .await
    .unwrap();
    ceo.ok("POST", &format!("{base}/customers"), Some(customer.clone())).await;
    assert_eq!(deliveries().await, before + 1, "an expired token's subscription gets nothing");
    webhooks::deliver_due(&state).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1, "not even what was queued before it expired");
    let (_, sub3) = bearer(&app, &zap_t, "POST", &hooks, Some(sub.clone())).await;
    assert_eq!(
        ceo.call("DELETE", &format!("{base}/tokens/{}", zap["id"].as_str().unwrap()), None).await.0,
        StatusCode::NO_CONTENT
    );
    ceo.call("DELETE", &format!("{base}/tokens/{}", make["id"].as_str().unwrap()), None).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_endpoints WHERE id IN ($1::uuid, $2::uuid)")
        .bind(sub2["id"].as_str().unwrap())
        .bind(sub3["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0, "revoking a token deletes its subscriptions");
    ceo.ok("POST", &format!("{base}/customers"), Some(customer.clone())).await;
    assert_eq!(deliveries().await, before);
    webhooks::deliver_due(&state).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1, "nothing else reached the target");

    // --- 410 Gone: the receiver dropped the subscription, so it is deleted -------------------------------
    let gone_token = mint(&mut ceo, &base, "Gone", "full").await;
    let gone = t(&gone_token);
    let target = json!({ "target_url": hook.replace("/hook", "/gone"), "event": "customer.created" });
    let (_, sub4) = bearer(&app, &gone, "POST", &hooks, Some(target)).await;
    ceo.ok("POST", &format!("{base}/customers"), Some(customer.clone())).await;
    webhooks::deliver_due(&state).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_endpoints WHERE id = $1::uuid")
        .bind(sub4["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0, "410 unsubscribes");
    // A 410 from the URL a subscription had before an admin changed it leaves the new target alone.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let old_url = format!("http://{}/moved", listener.local_addr().unwrap());
    let (db2, company, to) = (db.clone(), base.rsplit('/').next().unwrap().to_string(), hook.clone());
    let moved = Router::new().route(
        "/moved",
        post(move || {
            let (db, company, to) = (db2.clone(), company.clone(), to.clone());
            async move {
                sqlx::query(
                    "UPDATE webhook_endpoints SET url = $2, url_enc = NULL WHERE company_id = $1::uuid AND id IN \
                     (SELECT endpoint_id FROM webhook_deliveries WHERE state = 'delivering')",
                )
                .bind(company)
                .bind(to)
                .execute(&db)
                .await
                .unwrap();
                StatusCode::GONE
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, moved).await.unwrap() });
    let target = json!({ "target_url": old_url, "event": "customer.created" });
    let (_, sub5) = bearer(&app, &gone, "POST", &hooks, Some(target)).await;
    ceo.ok("POST", &format!("{base}/customers"), Some(customer.clone())).await;
    webhooks::deliver_due(&state).await.unwrap();
    let listed = ceo.ok("GET", &format!("{base}/webhooks"), None).await;
    let url_now = listed["endpoints"].as_array().unwrap().iter().find(|e| e["id"] == sub5["id"]).map(|e| &e["url"]);
    let (state_now, deleted): (Option<String>, i64) = sqlx::query_as(
        "SELECT (SELECT state FROM webhook_deliveries WHERE endpoint_id = $1::uuid), \
                (SELECT count(*) FROM audit_log WHERE action = 'webhook.deleted' AND details->>'endpoint_id' = $1)",
    )
    .bind(sub5["id"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        (url_now, state_now.as_deref(), deleted),
        (Some(&json!(hook)), Some("pending"), 0),
        "kept, retried at its new URL"
    );
    // Revoking the token deletes the subscription and its retry, which would otherwise come due while
    // tests/webhooks.rs counts what `deliver_due` sends.
    ceo.ok("DELETE", &format!("{base}/tokens/{}", gone_token["id"].as_str().unwrap()), None).await;

    // --- Sessions: owners and admins only -----------------------------------------------------------------
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("rh-acct-{run}@falcon.ae"), "role": "accountant" })),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let mut acct = Browser::new(&app);
    acct.register("Omar", &format!("rh-acct-{run}@falcon.ae"), pw).await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite }))).await;
    assert_eq!(acct.call("POST", &hooks, Some(sub.clone())).await.0, StatusCode::FORBIDDEN);
    let acct_full = mint(&mut acct, &base, "Mine", "full").await;
    assert_eq!(
        bearer(&app, &t(&acct_full), "POST", &hooks, Some(sub.clone())).await.0,
        StatusCode::FORBIDDEN,
        "role still applies"
    );
    let own = ceo.ok("POST", &hooks, Some(sub.clone())).await;
    assert_eq!(
        ceo.call("DELETE", &format!("{hooks}/{}", own["id"].as_str().unwrap()), None).await.0,
        StatusCode::NO_CONTENT
    );

    // --- Targets: https and public addresses only (SSRF) -----------------------------------------------
    let mut cfg = test_config(url);
    cfg.webhooks.allow_private = false;
    let strict = fiscenvo::app(AppState::new(db.clone(), cfg));
    let ops = t(&mint(&mut ceo, &base, "Ops", "full").await);
    for (target, code) in [
        ("http://hooks.example.com/x", "https_required"),
        ("https://127.0.0.1/x", "private_address"),
        ("https://169.254.169.254/latest/meta-data", "private_address"),
        ("https://[::1]/x", "private_address"),
        ("https://[64:ff9b::a9fe:a9fe]/x", "private_address"),
        ("https://localhost/x", "private_address"),
    ] {
        let (status, err) =
            bearer(&strict, &ops, "POST", &hooks, Some(json!({ "target_url": target, "event": "invoice.paid" }))).await;
        assert_eq!(
            (status, err["fields"]["target_url"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{target}"
        );
    }
}

/// A REST hook belongs to its token's grant in the hook's company: once the token loses that company (AI switched
/// off there, the member revoked or asked for a new password), the hook goes with the grant, though the token still
/// works in its other companies.
#[tokio::test]
async fn rest_hooks_stop_with_the_company_grant() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let state = AppState::new(db.clone(), test_config(url.clone()));
    let app = app(state.clone());
    let (hook, _) = receiver().await;
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("rhg-{run}@falcon.ae"), "correct horse battery staple").await;
    let mut company = async || {
        let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        ceo.ok("PUT", &format!("/api/companies/{cid}/ai/enabled"), Some(json!({ "enabled": true, "consent": true })))
            .await;
        cid
    };
    let (a, b) = (company().await, company().await);
    let base = format!("/api/companies/{a}");
    let body = json!({ "name": "Zapier", "scope": "full", "expires_days": 30, "company_ids": [a, b] });
    let zap = ceo.ok("POST", &format!("{base}/tokens"), Some(body)).await["token"].as_str().unwrap().to_string();
    let sub = json!({ "target_url": hook, "event": "customer.created" });
    let (status, created) = bearer(&app, &zap, "POST", &format!("{base}/hooks"), Some(sub)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": false }))).await;
    assert_eq!(bearer(&app, &zap, "GET", &format!("/api/companies/{b}/customers"), None).await.0, StatusCode::OK);
    let customer = json!({ "kind": "individual", "name": "Walk-in", "address": { "street": "x", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await;
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries d JOIN webhook_events e ON e.id = d.event_id WHERE e.company_id = $1::uuid",
    )
    .bind(&a)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(n, 0, "no delivery to a hook whose token lost this company");
    let hooks: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_endpoints WHERE company_id = $1::uuid")
        .bind(&a)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(hooks, 0, "deleted with the grant");
}
