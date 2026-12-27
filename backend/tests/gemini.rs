//! Google Gemini as the AI provider, against a fake `generateContent` server: a PDF receipt read with
//! a JSON schema, an agent turn with a function call (thought signature returned unchanged), voice
//! input and Gemini TTS. `DATABASE_URL_TEST=postgres://… cargo test --test gemini` (skipped when unset).

mod common;

use std::sync::{Arc, Mutex};

use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

/// (model:method, API key header, body) of every call.
type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

fn reply(parts: Value) -> Json<Value> {
    Json(json!({ "candidates": [{ "finishReason": "STOP", "content": { "role": "model", "parts": parts } }],
                 "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 5, "totalTokenCount": 15 } }))
}

fn answer(body: &Value) -> Json<Value> {
    if body["generationConfig"]["responseModalities"][0] == "AUDIO" {
        // Raw 16-bit PCM, as streamed; the server must wrap it in a WAV header.
        let pcm = base64::engine::general_purpose::STANDARD.encode([0u8, 1, 0, 2]);
        return reply(json!([{ "inlineData": { "mimeType": "audio/L16;codec=pcm;rate=24000", "data": pcm } }]));
    }
    if body["contents"][0]["parts"][0]["inlineData"]["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/")) {
        return reply(json!([{ "text": "  Create a draft invoice for Oasis \n" }]));
    }
    if body["generationConfig"]["responseFormat"]["text"]["mimeType"] == "APPLICATION_JSON" {
        let receipt = json!({
            "supplier_name": "Dubai Electricity & Water Authority", "supplier_trn": "100 1112 2233 3003",
            "supplier_country": "AE", "document_number": "DEWA-555", "date": "2026-10-05",
            "description": "Electricity October", "currency": "AED", "net_amount": "1,000.00", "vat_amount": "50.00",
            "total_amount": "1050.00", "treatment": "standard", "category": "utilities", "confidence": "high", "notes": null
        });
        return reply(json!([{ "text": "Reading the bill.", "thought": true }, { "text": receipt.to_string() }]));
    }
    let contents = body["contents"].as_array().unwrap();
    if contents.last().unwrap()["parts"][0].get("functionResponse").is_some() {
        return reply(json!([{ "text": "Added **Gift box** at AED 25." }]));
    }
    reply(json!([{
        "functionCall": { "id": "call-1", "name": "create_item", "args": { "name": "Gift box", "price": "25" } },
        "thoughtSignature": "c2lnLTE="
    }]))
}

async fn fake_gemini() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let s = seen.clone();
    let router = Router::new().route(
        "/v1beta/models/{call}",
        post(move |Path(call): Path<String>, h: HeaderMap, Json(body): Json<Value>| {
            let key = h.get("x-goog-api-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            let out = if call.starts_with("missing-model:") {
                let err = json!({ "error": { "code": 404, "message": "models/missing-model is not found", "status": "NOT_FOUND" } });
                (StatusCode::NOT_FOUND, Json(err))
            } else {
                (StatusCode::OK, answer(&body))
            };
            s.lock().unwrap().push((call, key, body));
            async move { out }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

#[tokio::test]
async fn gemini_reads_documents_runs_tools_and_speaks() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (fake, seen) = fake_gemini().await;
    let mut cfg = test_config(url);
    cfg.ai_google_url = fake;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("gem-{run}@falcon.ae"), "correct horse battery staple").await;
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

    // Gemini with the economy default; auto voice uses it for speech.
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let ai = ceo
        .ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "google", "api_key": "g-key", "consent": true })))
        .await;
    assert_eq!((ai["model"].as_str(), ai["voice"]["engine"].as_str()), (Some("gemini-3.5-flash-lite"), Some("google")));
    assert_eq!(ai["catalog"]["google"][2]["id"], "gemini-4-carbon");
    assert!(!ai.to_string().contains("g-key"), "keys are never returned");

    // A PDF receipt goes to Gemini inline with the JSON schema (nullable fields as type arrays).
    let pdf =
        format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7 bill"));
    let doc = ceo.ok("POST", &format!("{base}/documents"), Some(json!({ "filename": "dewa.pdf", "file": pdf }))).await;
    let parsed = ceo.ok("POST", &format!("{base}/documents/{}/parse", doc["id"].as_str().unwrap()), None).await;
    assert_eq!(parsed["status"], "parsed", "{parsed}");
    assert_eq!(parsed["parsed"]["suggestion"]["supplier_trn"], "100111222333003");
    {
        let calls = seen.lock().unwrap();
        let (call, key, body) = calls.last().unwrap();
        assert_eq!((call.as_str(), key.as_str()), ("gemini-3.5-flash-lite:generateContent", "g-key"));
        assert_eq!(body["contents"][0]["parts"][0]["inlineData"]["mimeType"], "application/pdf");
        assert!(body["systemInstruction"]["parts"][0]["text"].as_str().unwrap().contains("purchase invoices"));
        let schema = &body["generationConfig"]["responseFormat"]["text"]["schema"];
        assert_eq!(schema["properties"]["supplier_trn"]["type"], json!(["string", "null"]), "{schema}");
    }

    // The agent: a function call runs the registry tool, then the model turn goes back unchanged.
    let chat = ceo.ok("POST", &format!("{base}/chats"), Some(json!({ "message": "Add a gift box at 25 AED" }))).await;
    let card = &chat["messages"][1]["actions"][0];
    assert_eq!((card["tool"].as_str(), card["ok"].as_bool()), (Some("create_item"), Some(true)), "{chat}");
    assert_eq!(chat["messages"][1]["text"], "Added **Gift box** at AED 25.");
    assert_eq!(chat["provider"], "google");
    let gift = ceo.ok("GET", &format!("{base}/items?q=gift"), None).await;
    assert_eq!(gift[0]["price"], "25");
    {
        let calls = seen.lock().unwrap();
        let (_, _, first) = &calls[calls.len() - 2];
        let decls = first["tools"][0]["functionDeclarations"].as_array().unwrap();
        assert!(decls.iter().any(|d| d["name"] == "create_item" && d["parametersJsonSchema"]["type"] == "object"));
        let (_, _, second) = calls.last().unwrap();
        let contents = second["contents"].as_array().unwrap();
        let model_turn = &contents[contents.len() - 2];
        assert_eq!(
            (model_turn["role"].as_str(), model_turn["parts"][0]["thoughtSignature"].as_str()),
            (Some("model"), Some("c2lnLTE="))
        );
        let response = &contents.last().unwrap()["parts"][0]["functionResponse"];
        assert_eq!((response["id"].as_str(), response["name"].as_str()), (Some("call-1"), Some("create_item")));
        assert!(response["response"].is_object());
    }

    // Voice: Gemini transcribes inline audio; replies are voiced by Gemini TTS as WAV.
    let webm = format!(
        "data:audio/webm;base64,{}",
        base64::engine::general_purpose::STANDARD.encode([0x1A, 0x45, 0xDF, 0xA3, 1, 2])
    );
    let out =
        ceo.ok("POST", &format!("{base}/voice/transcribe"), Some(json!({ "audio": webm, "language": "ar" }))).await;
    assert_eq!(
        (out["text"].as_str(), out["provider"].as_str()),
        (Some("Create a draft invoice for Oasis"), Some("google"))
    );
    {
        let calls = seen.lock().unwrap();
        let (_, _, body) = calls.last().unwrap();
        assert!(body["contents"][0]["parts"][1]["text"].as_str().unwrap().contains("Arabic"));
    }
    let voice = json!({ "input": "auto", "output": "google", "voice": "eve" });
    let ai = ceo
        .ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "google", "consent": true, "voice": voice })))
        .await;
    assert_eq!(
        (ai["voice"]["speaker"].as_str(), ai["voice"]["voice"].as_str()),
        (Some("google"), Some("Kore")),
        "an xAI voice never reaches Gemini"
    );
    let out = ceo.ok("POST", &format!("{base}/voice/speak"), Some(json!({ "text": "تم", "language": "ar" }))).await;
    let wav = base64::engine::general_purpose::STANDARD
        .decode(out["audio"].as_str().unwrap().strip_prefix("data:audio/wav;base64,").unwrap())
        .unwrap();
    assert!(wav.starts_with(b"RIFF") && wav.ends_with(&[0, 1, 0, 2]));
    {
        let calls = seen.lock().unwrap();
        let (call, _, body) = calls.last().unwrap();
        assert_eq!(call, "gemini-3.8-flash-lite-tts:generateContent");
        assert_eq!(body["generationConfig"]["speechConfig"]["voiceConfig"]["voice"], "Kore");
    }

    // Upstream errors surface as 424 like the other providers.
    let other = json!({ "provider": "google", "consent": true, "model": "missing-model" });
    ceo.ok("PUT", &format!("{base}/ai"), Some(other)).await;
    let (status, err) = ceo.call("POST", &format!("{base}/chats"), Some(json!({ "message": "Hi" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("ai_error")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("is not found"));
    // The model name is a segment of the URL path: one that would leave it is refused before any request.
    let calls = seen.lock().unwrap().len();
    let other = json!({ "provider": "google", "consent": true, "model": "x/../../v1/files?alt=1" });
    ceo.ok("PUT", &format!("{base}/ai"), Some(other)).await;
    let (status, err) = ceo.call("POST", &format!("{base}/chats"), Some(json!({ "message": "Hi" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(seen.lock().unwrap().len(), calls);
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action LIKE 'ai.%' AND details->>'provider' = 'google'")
        .bind(&cid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(audit >= 4, "every Gemini call is audited ({audit})");
}
