//! A chat turn that is still waiting for the model must not undo a decision made meanwhile: the
//! confirmed action stays confirmed and cannot run twice.
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::response::IntoResponse;
use axum::{Json, http::StatusCode, routing::post};
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

/// Fake Claude: "trash it" prepares delete_customer; any other message is answered after a delay.
async fn fake_claude() -> String {
    let seen = Arc::new(Mutex::new(0usize));
    let router = axum::Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            let seen = seen.clone();
            async move {
                *seen.lock().unwrap() += 1;
                let last = body["messages"].as_array().unwrap().last().unwrap().clone();
                let text = last["content"].as_str().map(str::to_string).unwrap_or_default();
                let after_tool =
                    last["content"].as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"));
                if let Some(invoice) = text.strip_prefix("payment ") {
                    let call = |id: &str| {
                        json!({"type":"tool_use","id":id,"name":"record_payment",
                        "input":{"invoice":invoice,"amount":"100","method":"30"}})
                    };
                    let mut numeric = call("p3");
                    numeric["input"]["amount"] = json!(100);
                    return Json(json!({"stop_reason":"tool_use","content":[call("p1"),call("p2"),numeric]}));
                }
                if text.contains("trash it") && !after_tool {
                    let call = |id: &str| {
                        json!({"type":"tool_use","id":id,"name":"delete_customer",
                        "input":{"customer_id":text.split_whitespace().last().unwrap()}})
                    };
                    return Json(json!({"stop_reason":"tool_use","content":[call("t1"),call("t2")]}));
                }
                if !after_tool {
                    tokio::time::sleep(Duration::from_millis(1500)).await; // a slow model
                }
                Json(json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Done." }] }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

#[tokio::test]
async fn a_slow_turn_does_not_undo_a_confirmation() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = fake_claude().await;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("race-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "bank": { "iban": "AE070331234567890123456" },
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Repeated copies of a successful receipt in one turn produce one entry and one action card.
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(json!({
        "kind":"invoice","customer_id":customer,"issue_date":"2026-01-01","currency":"AED","payment_means":"30","transaction_flags":"00000000",
        "lines":[{"item_type":"S","description":"Hours","quantity":"1","unit_code":"C62","unit_price":"1000","tax_category":"S"}]
    }))).await;
    let id = d["id"].as_str().unwrap();
    let path = format!("{base}/invoices/{id}");
    ceo.ok("POST", &format!("{path}/issue"), None).await;
    for due in ["950.00", "850.00"] {
        let chat = ceo.ok("POST", &format!("{base}/chats"), Some(json!({"message":format!("payment {id}")}))).await;
        assert_eq!(ceo.ok("GET", &path, None).await["totals"]["due"], due);
        assert_eq!(chat["messages"][1]["actions"].as_array().unwrap().len(), 1);
    }

    // A critical action waits for Confirm.
    let chat =
        ceo.ok("POST", &format!("{base}/chats"), Some(json!({ "message": format!("trash it {customer}") }))).await;
    let chat_id = chat["id"].as_str().unwrap().to_string();
    assert_eq!(chat["messages"][1]["pending"].as_array().unwrap().len(), 1);
    let action = chat["messages"][1]["pending"][0]["id"].as_str().unwrap().to_string();

    // A slow turn starts first; the Confirm lands while it waits for the model.
    let mut talker = ceo.clone();
    let turn_path = format!("{base}/chats/{chat_id}/messages");
    let turn =
        tokio::spawn(async move { talker.ok("POST", &turn_path, Some(json!({ "message": "anything else?" }))).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let decide = format!("{base}/chats/{chat_id}/actions/{action}");
    ceo.ok("POST", &decide, Some(json!({ "confirm": true }))).await;
    let after = turn.await.unwrap();

    // The turn kept the decision, and a second Confirm is refused.
    let states: Vec<&str> = after["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["pending"].as_array().into_iter().flatten())
        .filter_map(|p| p["state"].as_str())
        .collect();
    assert_eq!(states, ["confirmed"], "{after}");
    let (status, err) = ceo.call("POST", &decide, Some(json!({ "confirm": true }))).await;
    assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("already_decided")));
    assert_eq!(ceo.ok("GET", &format!("{base}/customers"), None).await.as_array().unwrap().len(), 0, "trashed once");
}

/// Fake Claude: "pay <invoice>" calls `record_payment`, "trash <customer>" prepares `delete_customer`; what comes after a
/// tool, and any other message, is refused as over the limit.
async fn exhausted_claude() -> String {
    let router = axum::Router::new().route(
        "/v1/messages",
        post(|Json(body): Json<Value>| async move {
            let last = body["messages"].as_array().unwrap().last().unwrap()["content"].clone();
            let (word, id) = last.as_str().and_then(|t| t.split_once(' ')).unwrap_or_default();
            let (tool, input) = match word {
                "pay" => ("record_payment", json!({ "invoice": id, "amount": "200", "method": "30" })),
                "trash" => ("delete_customer", json!({ "customer_id": id })),
                _ => {
                    let limit = json!({ "error": { "type": "rate_limit_error", "message": "Rate limited" } });
                    return (StatusCode::TOO_MANY_REQUESTS, Json(limit)).into_response();
                }
            };
            Json(json!({ "stop_reason": "tool_use",
                         "content": [{ "type": "tool_use", "id": "t1", "name": tool, "input": input }] }))
            .into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

/// A provider that fails in the middle of a turn: what was done or prepared is shown and kept. AED 1,050 less one
/// payment of 200 leaves 850.
#[tokio::test]
async fn a_turn_the_provider_breaks_off_keeps_what_it_did() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = exhausted_claude().await;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("cut-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "bank": { "iban": "AE070331234567890123456" },
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let ai = json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true });
    ceo.ok("PUT", &format!("{base}/ai"), Some(ai)).await;
    let buyer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let buyer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    let buyer = buyer["id"].as_str().unwrap();
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-01-01", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "item_type": "S", "description": "Hours", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;

    // Nothing was done: an error, and no chat is left behind.
    let chats = format!("{base}/chats");
    let (status, err) = ceo.call("POST", &chats, Some(json!({ "message": "hello there" }))).await;
    assert!(!status.is_success(), "{err}");
    assert_eq!(ceo.ok("GET", &chats, None).await, json!([]));

    let (status, chat) = ceo.call("POST", &chats, Some(json!({ "message": format!("pay {inv}") }))).await;
    assert_eq!(status, StatusCode::CREATED, "{chat}");
    let turn = &chat["messages"][1];
    assert_eq!(
        (turn["actions"][0]["tool"].as_str(), turn["actions"][0]["ok"].as_bool()),
        (Some("record_payment"), Some(true))
    );
    assert!(turn["text"].as_str().unwrap().contains("stopped answering after these steps"), "{turn}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await["totals"]["due"], "850.00");

    // The kept chat goes on: a prepared action waits for Confirm there, and a turn that did nothing leaves no message.
    let chat = format!("{chats}/{}", chat["id"].as_str().unwrap());
    let next = ceo.ok("POST", &format!("{chat}/messages"), Some(json!({ "message": format!("trash {buyer}") }))).await;
    assert_eq!(next["messages"][3]["pending"][0]["state"], "pending", "{next}");
    let (status, _) = ceo.call("POST", &format!("{chat}/messages"), Some(json!({ "message": "hello again" }))).await;
    assert!(!status.is_success());
    assert_eq!(ceo.ok("GET", &chat, None).await["messages"], next["messages"]);
    assert_eq!(ceo.ok("GET", &chats, None).await.as_array().unwrap().len(), 1);
}
