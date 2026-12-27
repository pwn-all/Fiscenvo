//! AI key health: Settings → AI checks a key with the provider before it is relied on, a refused key
//! (expired, revoked, out of credit) gets its own error code, and one alert per change goes to owners
//! and admins and stays in the settings until the key is checked or replaced.
//!
//! `DATABASE_URL_TEST=postgres://… cargo test --test ai_key` (skipped when unset).
mod common;

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

/// A DeepSeek-like provider that answers by key: `sk-good…` works, `sk-dead…` is revoked, `sk-empty…`
/// has no balance left, `sk-limited…` may use `deepseek-v4-pro` only.
async fn fake_provider() -> String {
    fn by_key(h: &HeaderMap, body: &Value) -> (StatusCode, Value) {
        let auth = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default();
        if auth.starts_with("Bearer sk-limited") && body["model"] != "deepseek-v4-pro" {
            let message = format!("API key {} does not have permission to use this model", &auth[7..]);
            (StatusCode::FORBIDDEN, json!({ "error": { "message": message } }))
        } else if auth.starts_with("Bearer sk-good") || auth.starts_with("Bearer sk-limited") {
            (
                StatusCode::OK,
                json!({ "choices": [{ "finish_reason": "length", "message": { "role": "assistant", "content": "OK" } }] }),
            )
        } else if auth.starts_with("Bearer sk-empty") {
            (StatusCode::PAYMENT_REQUIRED, json!({ "error": { "message": "Insufficient Balance" } }))
        } else {
            (
                StatusCode::UNAUTHORIZED,
                json!({ "error": { "message": "Authentication Fails, Your api key is invalid" } }),
            )
        }
    }
    let router = axum::Router::new()
        .route(
            "/v1/chat/completions",
            post(|h: HeaderMap, Json(body): Json<Value>| async move {
                let (s, v) = by_key(&h, &body);
                (s, Json(v))
            }),
        )
        .route(
            "/user/balance",
            get(|| async {
                Json(json!({ "is_available": true, "balance_infos": [{ "currency": "USD", "total_balance": "1.50" }] }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

#[tokio::test]
async fn key_check_refusals_and_alerts() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.ai_deepseek_url = fake_provider().await;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());

    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("aikey-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ai = format!("/api/companies/{cid}/ai");
    let check = format!("{ai}/check");
    let alerts = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT action FROM audit_log WHERE company_id = $1::uuid AND action IN ('ai.key_rejected', 'ai.no_credit') ORDER BY id",
        )
        .bind(&cid)
        .fetch_all(&db)
        .await
        .unwrap()
    };

    // Checking needs AI switched on.
    let (status, err) = ceo.call("POST", &check, Some(json!({ "provider": "deepseek", "api_key": "sk-good-1" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["error"], "ai_disabled");
    ceo.ok("PUT", &format!("{ai}/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;

    // A typed key is checked without saving; a failed check raises no alert (the admin is looking at it).
    let dead = ceo.ok("POST", &check, Some(json!({ "provider": "deepseek", "api_key": "sk-dead-1" }))).await;
    assert_eq!((dead["ok"].clone(), dead["problem"].clone()), (json!(false), json!("key_rejected")), "{dead}");
    let empty = ceo.ok("POST", &check, Some(json!({ "provider": "deepseek", "api_key": "sk-empty-1" }))).await;
    assert_eq!(empty["problem"], "no_credit", "{empty}");
    let good = ceo.ok("POST", &check, Some(json!({ "provider": "deepseek", "api_key": "sk-good-1" }))).await;
    assert_eq!(good["ok"], true, "{good}");
    assert_eq!(good["model"], "deepseek-flash");
    assert_eq!(good["balance"], json!({ "currency": "USD", "amount": "1.50", "available": true }));
    assert!(alerts().await.is_empty());
    // Without a typed key there must be a stored one for that provider.
    let (status, err) = ceo.call("POST", &check, Some(json!({ "provider": "openai" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");

    // A saved key that runs out of credit: the AI feature fails with its own code, one alert per change.
    ceo.ok(
        "PUT",
        &ai,
        Some(json!({ "provider": "deepseek", "model": "deepseek-flash", "api_key": "sk-empty-1", "consent": true })),
    )
    .await;
    assert_eq!(ceo.ok("GET", &ai, None).await["key_alert"], Value::Null);
    for _ in 0..2 {
        let (status, err) =
            ceo.call("POST", &format!("/api/companies/{cid}/chats"), Some(json!({ "message": "hi" }))).await;
        assert_eq!(status, StatusCode::FAILED_DEPENDENCY, "{err}");
        assert_eq!(err["error"], "ai_no_credit", "{err}");
    }
    assert_eq!(alerts().await, ["ai.no_credit"], "repeated failures alert once");
    let settings = ceo.ok("GET", &ai, None).await;
    assert_eq!(settings["key_alert"]["kind"], "no_credit", "{settings}");
    let flagged: bool = sqlx::query_scalar(
        "SELECT alert_pending FROM audit_log WHERE company_id = $1::uuid AND action = 'ai.no_credit'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(flagged, "the refusal is queued for the admins' alert email");

    // Checking the stored key again (still empty) keeps the alert; replacing the key clears it.
    let again = ceo.ok("POST", &check, Some(json!({ "provider": "deepseek" }))).await;
    assert_eq!(again["problem"], "no_credit");
    assert_eq!(ceo.ok("GET", &ai, None).await["key_alert"]["kind"], "no_credit");
    ceo.ok(
        "PUT",
        &ai,
        Some(json!({ "provider": "deepseek", "model": "deepseek-flash", "api_key": "sk-dead-2", "consent": true })),
    )
    .await;
    assert_eq!(ceo.ok("GET", &ai, None).await["key_alert"], Value::Null);

    // The replacement is revoked: a new kind of refusal is a new alert.
    let (_, err) = ceo.call("POST", &format!("/api/companies/{cid}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_eq!(err["error"], "ai_key_rejected", "{err}");
    assert_eq!(alerts().await, ["ai.no_credit", "ai.key_rejected"]);
    assert_eq!(ceo.ok("GET", &ai, None).await["key_alert"]["kind"], "key_rejected");

    // A refusal of the earlier key (a request still running when it was replaced) is not the new key's.
    ceo.ok(
        "PUT",
        &ai,
        Some(json!({ "provider": "deepseek", "model": "deepseek-flash", "api_key": "sk-good-3", "consent": true })),
    )
    .await;
    let late = |action: &'static str, key: &'static str| {
        use sha2::Digest;
        let fp = fiscenvo::crypto::hex(&sha2::Sha256::digest(key.as_bytes())[..6]);
        sqlx::query("INSERT INTO audit_log (company_id, action, details, ip) VALUES ($1::uuid, $2, $3::jsonb, '')")
            .bind(cid.clone())
            .bind(action)
            .bind(json!({ "provider": "deepseek", "key": fp }).to_string())
            .execute(&db)
    };
    late("ai.key_rejected", "sk-dead-2").await.unwrap();
    assert_eq!(ceo.ok("GET", &ai, None).await["key_alert"], Value::Null);

    // Nor does a check of the earlier key that passed after the new key was saved hide the new key's refusals.
    ceo.ok(
        "PUT",
        &ai,
        Some(json!({ "provider": "deepseek", "model": "deepseek-flash", "api_key": "sk-dead-4", "consent": true })),
    )
    .await;
    late("ai.key_ok", "sk-good-3").await.unwrap();
    let (_, err) = ceo.call("POST", &format!("/api/companies/{cid}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_eq!(err["error"], "ai_key_rejected", "{err}");
    assert_eq!(alerts().await, ["ai.no_credit", "ai.key_rejected", "ai.key_rejected", "ai.key_rejected"]);
    late("ai.key_ok", "sk-good-3").await.unwrap();
    assert_eq!(ceo.ok("GET", &ai, None).await["key_alert"]["kind"], "key_rejected");

    // A good stored key that passes the check clears the alert.
    ceo.ok(
        "PUT",
        &ai,
        Some(json!({ "provider": "deepseek", "model": "deepseek-flash", "api_key": "sk-good-2", "consent": true })),
    )
    .await;
    let (_, err) = ceo.call("POST", &format!("/api/companies/{cid}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_ne!(err["error"], "ai_key_rejected", "{err}");
    assert_eq!(ceo.ok("POST", &check, Some(json!({ "provider": "deepseek" }))).await["ok"], true);
    assert_eq!(ceo.ok("GET", &ai, None).await["key_alert"], Value::Null);

    // A key that may not use a model is not revoked, and the provider's text (it quotes the key) is withheld.
    let limited = ceo.ok("POST", &check, Some(json!({ "provider": "deepseek", "api_key": "sk-limited-1" }))).await;
    assert_eq!((limited["ok"].as_bool(), limited["problem"].as_str()), (Some(false), Some("error")), "{limited}");
    assert!(!limited["message"].as_str().unwrap().contains("sk-limited"), "{limited}");
    // The stored key is checked with the stored model.
    ceo.ok(
        "PUT",
        &ai,
        Some(json!({ "provider": "deepseek", "model": "deepseek-v4-pro", "api_key": "sk-limited-1", "consent": true })),
    )
    .await;
    let saved = ceo.ok("POST", &check, Some(json!({ "provider": "deepseek" }))).await;
    assert_eq!((saved["ok"].as_bool(), saved["model"].as_str()), (Some(true), Some("deepseek-v4-pro")), "{saved}");
}
