//! The chat agent on OpenAI goes through the Responses API, because OpenAI's reasoning models refuse
//! function tools on chat completions. Checks the request shape and the tool round trip.
mod common;

use std::sync::{Arc, Mutex};

use axum::{Json, routing::post};
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

/// Fake OpenAI: the first turn reasons and calls `search_customers`, the second answers in text.
async fn fake_openai() -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let s = seen.clone();
    let router = axum::Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            s.lock().unwrap().push(body.clone());
            async move {
                let answered = body["input"].as_array().unwrap().iter().any(|i| i["type"] == "function_call_output");
                Json(if answered {
                    json!({ "status": "completed", "output": [{ "type": "message", "role": "assistant",
                             "content": [{ "type": "output_text", "text": "Oasis Retail is your customer." }] }] })
                } else {
                    json!({ "status": "completed", "output": [
                        { "type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "opaque" },
                        { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "search_customers",
                          "arguments": "{\"query\":\"oasis\"}" }] })
                })
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

#[tokio::test]
async fn openai_agent_uses_the_responses_api() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (openai_url, openai) = fake_openai().await;
    let mut cfg = test_config(url);
    cfg.ai_openai_url = openai_url;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("oa-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "openai", "api_key": "sk-test", "consent": true })))
        .await;

    let chat = ceo.ok("POST", &format!("{base}/chats"), Some(json!({ "message": "Who is Oasis?" }))).await;
    assert_eq!(chat["messages"][1]["text"], "Oasis Retail is your customer.", "{chat}");

    let reqs = openai.lock().unwrap();
    assert_eq!(reqs.len(), 2, "call → answer");
    let first = &reqs[0];
    assert_eq!((first["model"].as_str(), first["store"].as_bool()), (Some("gpt-6-luna"), Some(false)));
    assert_eq!(first["include"][0], "reasoning.encrypted_content");
    assert!(first["instructions"].as_str().is_some_and(|s| !s.is_empty()));
    let tool = first["tools"].as_array().unwrap().iter().find(|t| t["name"] == "search_customers").unwrap();
    assert_eq!((tool["type"].as_str(), tool["strict"].as_bool()), (Some("function"), Some(false)));
    // The second turn returns the reasoning item and the call unchanged, then the tool output.
    let input = reqs[1]["input"].as_array().unwrap();
    let kinds: Vec<&str> = input.iter().filter_map(|i| i["type"].as_str()).collect();
    assert_eq!(kinds, ["reasoning", "function_call", "function_call_output"], "{input:?}");
    let out = input.iter().find(|i| i["type"] == "function_call_output").unwrap();
    assert_eq!(out["call_id"], "call_1");
    assert!(out["output"].as_str().is_some_and(|o| o.starts_with('{') || o.starts_with('[')), "{out}");
}
