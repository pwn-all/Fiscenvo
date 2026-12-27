//! Data residency (`DATA_RESIDENCY=ae`): company data only goes to the in-country hosts the operator
//! lists. Fakes listen on 127.0.0.1, which is allowed; `localhost` reaches the same fakes but is not
//! listed, so it stands for a provider abroad.
//! `DATABASE_URL_TEST=postgres://… cargo test --test residency` (skipped when unset).

mod common;

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::http::StatusCode;
use axum::routing::post;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::json;

/// Records every path it is asked for; answers like Claude (messages) or Stripe (prices, links).
async fn fake() -> (u16, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let (a, b, c, d) = (seen.clone(), seen.clone(), seen.clone(), seen.clone());
    let router = axum::Router::new()
        .route(
            "/v1/messages",
            post(move || async move {
                a.lock().unwrap().push("/v1/messages".into());
                Json(json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Hello from the UAE." }] }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move || async move {
                b.lock().unwrap().push("/v1/chat/completions".into());
                Json(json!({ "choices": [{ "message": { "content": "abroad" }, "finish_reason": "stop" }] }))
            }),
        )
        .route(
            "/v1/prices",
            post(move || async move {
                c.lock().unwrap().push("/v1/prices".into());
                Json(json!({ "id": "price_1" }))
            })
            // The key check when Stripe settings are saved (before residency is switched on).
            .get(|| async { Json(json!({ "data": [] })) }),
        )
        .route(
            "/v1/payment_links",
            post(move || async move {
                d.lock().unwrap().push("/v1/payment_links".into());
                Json(json!({ "id": "plink_1", "url": "https://buy.stripe.com/test_1" }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (port, seen)
}

#[tokio::test]
async fn residency_keeps_company_data_in_country() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (port, seen) = fake().await;
    let (local, abroad) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));

    // Two servers on one database: without residency (to store settings a stricter server refuses)
    // and with it, where only 127.0.0.1 and the ASP host are in-country.
    let mut open = test_config(url.clone());
    open.ai_openai_url = abroad.clone();
    open.stripe_api_url = abroad.clone();
    let open = app(AppState::new(db.clone(), open));
    let mut ae = test_config(url.clone());
    ae.residency_ae = true;
    ae.residency_hosts = vec!["127.0.0.1".into(), "asp.example.ae".into()];
    ae.ai_anthropic_url = local.clone();
    ae.ai_openai_url = abroad.clone();
    ae.ai_xai_url = "https://api.x.ai".into();
    ae.ai_qwen_url = "https://maas.qwencloudapi.com/compatible-mode".into();
    ae.ai_deepseek_url = "https://api.deepseek.com".into();
    ae.ai_google_url = "https://generativelanguage.googleapis.com".into();
    ae.stripe_api_url = abroad.clone();
    let ae = app(AppState::new(db.clone(), ae));

    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&open);
    ceo.register("Aisha", &format!("res-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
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
                          "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                      "unit_price": "1000", "tax_category": "S" }] }),
            ),
        )
        .await;
    let inv = draft["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    // Settings saved before residency was switched on: OpenAI and Stripe, both abroad.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "openai", "api_key": "sk-test", "consent": true })))
        .await;
    ceo.ok(
        "PUT",
        &format!("{base}/payment-settings"),
        Some(json!({ "provider": "stripe", "secret_key": "rk_test_1" })),
    )
    .await;

    ceo.app = ae.clone();
    let health = ceo.ok("GET", "/api/health", None).await["residency"].clone();
    assert_eq!(health["mode"], "ae");
    assert_eq!(
        health["services"],
        json!({ "anthropic": true, "openai": false, "xai": false, "google": false, "qwen": false, "deepseek": false, "stripe": false, "gleif": false })
    );

    // Calls to hosts abroad are refused before any byte leaves.
    let (status, err) = ceo.call("POST", &format!("{base}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("residency_blocked")), "{err}");
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv}/payment-link"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("residency_blocked")), "{err}");
    let (status, err) = ceo.call("GET", "/api/lookup/lei/5299000J2N45DDNE4Y28", None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("residency_blocked")), "{err}");
    assert!(seen.lock().unwrap().is_empty(), "nothing reached the providers abroad");

    // Such providers cannot be chosen any more; voice input in the browser goes to its vendor's cloud.
    for (path, body, field) in [
        ("ai", json!({ "provider": "openai", "api_key": "sk-test", "consent": true }), "provider"),
        ("payment-settings", json!({ "provider": "stripe", "secret_key": "rk_test_1" }), "provider"),
        (
            "ai",
            json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true, "voice": { "input": "browser" } }),
            "voice.input",
        ),
        ("einvoicing", json!({ "provider": "http", "endpoint_url": "https://asp.example.com" }), "endpoint_url"),
        // A native adapter's fixed hosts are checked like any URL.
        (
            "einvoicing",
            json!({ "provider": "acube", "endpoint_url": "https://ae.api.acubeapi.com", "account": "ops@falcon.ae", "api_key": "pw" }),
            "endpoint_url",
        ),
    ] {
        let (status, err) = ceo.call("PUT", &format!("{base}/{path}"), Some(body)).await;
        assert_eq!(
            (status, err["fields"][field].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("residency_blocked")),
            "{path}: {err}"
        );
    }
    ceo.ok(
        "PUT",
        &format!("{base}/einvoicing"),
        Some(json!({ "provider": "http", "endpoint_url": "https://asp.example.ae" })),
    )
    .await;

    // An in-country provider works as usual.
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let chat = ceo.ok("POST", &format!("{base}/chats"), Some(json!({ "message": "hi" }))).await;
    assert!(chat.to_string().contains("Hello from the UAE."), "{chat}");
    assert_eq!(*seen.lock().unwrap(), ["/v1/messages"]);
}
