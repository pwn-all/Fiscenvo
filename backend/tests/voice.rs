//! Voice for the assistant: speech-to-text through OpenAI or xAI (fake servers), spoken replies
//! through xAI, settings rules and the security headers that allow the microphone.
//! `DATABASE_URL_TEST=postgres://… cargo test --test voice` (skipped when unset).

mod common;

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::routing::post;
use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use tower::ServiceExt;

/// (route, authorization, content-type, body) of every call the fake received.
type Seen = Arc<Mutex<Vec<(String, String, String, Vec<u8>)>>>;

fn record(seen: &Seen, route: &str, h: &HeaderMap, body: &Bytes) {
    let get = |n: header::HeaderName| h.get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    seen.lock().unwrap().push((route.into(), get(header::AUTHORIZATION), get(header::CONTENT_TYPE), body.to_vec()));
}

async fn fake_speech() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let (a, b, c) = (seen.clone(), seen.clone(), seen.clone());
    let router = axum::Router::new()
        .route(
            "/v1/audio/transcriptions",
            post(move |h: HeaderMap, body: Bytes| {
                record(&a, "openai-stt", &h, &body);
                async { Json(json!({ "text": "  Create a draft invoice for Oasis  " })) }
            }),
        )
        .route(
            "/v1/stt",
            post(move |h: HeaderMap, body: Bytes| {
                record(&b, "xai-stt", &h, &body);
                async { Json(json!({ "text": "فاتورة جديدة", "language": "ar", "duration": 1.2 })) }
            }),
        )
        .route(
            "/v1/tts",
            post(move |h: HeaderMap, body: Bytes| {
                record(&c, "xai-tts", &h, &body);
                async { ([(header::CONTENT_TYPE, "audio/mpeg")], b"ID3fake-mp3".to_vec()) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn webm(len: usize) -> Vec<u8> {
    let mut b = vec![0x1A, 0x45, 0xDF, 0xA3];
    b.resize(len, 7);
    b
}

#[tokio::test]
async fn voice_input_and_spoken_replies() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (fake, seen) = fake_speech().await;
    let mut cfg = test_config(url);
    cfg.ai_openai_url = fake.clone();
    cfg.ai_xai_url = fake;
    let app = app(AppState::new(db.clone(), cfg));

    // Security headers: the microphone (and the POS barcode camera) for this origin only; audio plays from blob: URLs.
    let res = app.clone().oneshot(Request::get("/api/health").body(Body::empty()).unwrap()).await.unwrap();
    let pp = res.headers()["permissions-policy"].to_str().unwrap();
    assert!(pp.contains("microphone=(self)") && pp.contains("camera=(self)") && pp.contains("geolocation=()"), "{pp}");
    assert!(res.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("media-src 'self' blob:"));

    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), "correct horse battery staple").await;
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
    let transcribe = |audio: String, lang: &str| Some(json!({ "audio": audio, "language": lang }));

    // No AI provider: the browser engine, and nothing to transcribe on the server.
    let ai = ceo.ok("GET", &format!("{base}/ai"), None).await;
    assert_eq!(ai["voice"]["engine"], "browser");
    assert_eq!(ai["voice"]["speaker"], "browser");
    let (status, body) = ceo
        .call("POST", &format!("{base}/voice/transcribe"), transcribe(data_url("audio/webm", &webm(100)), "en"))
        .await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::FORBIDDEN, Some("ai_disabled")));
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let (status, body) = ceo
        .call("POST", &format!("{base}/voice/transcribe"), transcribe(data_url("audio/webm", &webm(100)), "en"))
        .await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("voice_not_configured")));

    // A cloud engine needs consent.
    let (status, body) = ceo
        .call(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "none", "voice": { "input": "openai", "api_key": "sk-v" } })),
        )
        .await;
    assert_eq!((status, body["fields"]["consent"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));

    // OpenAI as the AI provider: voice uses its key and gpt-transcribe, which detects the language itself.
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "openai", "api_key": "sk-openai", "consent": true })),
    )
    .await;
    let ai = ceo.ok("GET", &format!("{base}/ai"), None).await;
    assert_eq!(
        (ai["voice"]["engine"].as_str(), ai["voice"]["model"].as_str()),
        (Some("openai"), Some("gpt-transcribe"))
    );
    let out = ceo
        .ok("POST", &format!("{base}/voice/transcribe"), transcribe(data_url("audio/webm", &webm(2000)), "en"))
        .await;
    assert_eq!(out["text"], "Create a draft invoice for Oasis");
    {
        let calls = seen.lock().unwrap();
        let (route, auth, ctype, body) = calls.last().unwrap();
        assert_eq!((route.as_str(), auth.as_str()), ("openai-stt", "Bearer sk-openai"));
        let boundary = ctype.strip_prefix("multipart/form-data; boundary=").expect("multipart");
        let text = String::from_utf8_lossy(body);
        assert!(text.contains("name=\"model\"\r\n\r\ngpt-transcribe\r\n"), "{text}");
        assert!(!text.contains("name=\"language\""), "gpt-transcribe takes no `language`");
        assert!(text.contains("name=\"file\"; filename=\"speech.webm\"\r\nContent-Type: audio/webm\r\n"));
        assert!(text.ends_with(&format!("\r\n--{boundary}--\r\n")), "the file is the last part");
    }

    // Bad input never reaches the provider.
    let before = seen.lock().unwrap().len();
    let png = b"\x89PNG\r\n\x1a\n0000";
    let (status, body) =
        ceo.call("POST", &format!("{base}/voice/transcribe"), transcribe(data_url("audio/webm", png), "en")).await;
    assert_eq!((status, body["fields"]["audio"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("unsupported")));
    let big = webm(fiscenvo::voice::MAX_AUDIO + 1);
    let (status, body) =
        ceo.call("POST", &format!("{base}/voice/transcribe"), transcribe(data_url("audio/webm", &big), "en")).await;
    assert_eq!((status, body["fields"]["audio"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_large")));
    assert_eq!(seen.lock().unwrap().len(), before);

    // A model that takes a language hint gets it.
    let voice = json!({ "input": "auto", "model": "whisper-1" });
    ceo.ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "openai", "consent": true, "voice": voice }))).await;
    ceo.ok(
        "POST",
        &format!("{base}/voice/transcribe"),
        transcribe(data_url("audio/mp4", b"\0\0\0\x20ftypM4A 0000"), "ar"),
    )
    .await;
    {
        let calls = seen.lock().unwrap();
        let text = String::from_utf8_lossy(&calls.last().unwrap().3).to_string();
        assert!(
            text.contains("name=\"model\"\r\n\r\nwhisper-1\r\n") && text.contains("name=\"language\"\r\n\r\nar\r\n"),
            "{text}"
        );
        assert!(text.contains("filename=\"speech.m4a\"\r\nContent-Type: audio/mp4"));
    }

    // Claude has no speech: an explicit OpenAI engine needs its own key, which is used for voice only.
    let (status, body) = ceo
        .call(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "anthropic", "api_key": "sk-ant", "consent": true, "voice": { "input": "openai" } })),
        )
        .await;
    assert_eq!(
        (status, body["fields"]["voice.api_key"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let voice = json!({ "input": "openai", "api_key": "sk-voice" });
    let ai = ceo
        .ok(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "anthropic", "api_key": "sk-ant", "consent": true, "voice": voice })),
        )
        .await;
    assert_eq!((ai["voice"]["engine"].as_str(), ai["voice"]["has_api_key"].as_bool()), (Some("openai"), Some(true)));
    assert_eq!(ai["voice"]["model"], "whisper-1", "speech still goes to OpenAI, so its model choice stays");
    assert!(ai.to_string().find("sk-voice").is_none(), "keys are never returned");
    ceo.ok("POST", &format!("{base}/voice/transcribe"), transcribe(data_url("audio/ogg", b"OggS0000"), "en")).await;
    assert_eq!(seen.lock().unwrap().last().unwrap().1, "Bearer sk-voice");

    // Spoken replies by xAI need an xAI key.
    let (status, body) = ceo
        .call(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "anthropic", "consent": true, "voice": { "input": "openai", "output": "xai" } })),
        )
        .await;
    assert_eq!(
        (status, body["fields"]["voice.output"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("xai_key_required"))
    );
    let (status, _) =
        ceo.call("POST", &format!("{base}/voice/speak"), Some(json!({ "text": "Hello", "language": "en" }))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Grok: speech-to-text and voiced replies with the AI key; switching provider drops the OpenAI voice key.
    // The settings form re-sends the shown (OpenAI) model when the engine changes: it must not stick to xAI.
    let voice = json!({ "input": "auto", "output": "xai", "voice": "ara", "model": "whisper-1" });
    let ai = ceo
        .ok(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "xai", "api_key": "xai-key", "consent": true, "voice": voice })),
        )
        .await;
    assert_eq!((ai["voice"]["engine"].as_str(), ai["voice"]["speaker"].as_str()), (Some("xai"), Some("xai")));
    assert_eq!(ai["voice"]["has_api_key"], false, "a voice key never moves to another provider");
    assert_eq!(ai["voice"]["model"], "grok-voice-transcribe-2.0", "nor does an OpenAI model id");
    let out =
        ceo.ok("POST", &format!("{base}/voice/transcribe"), transcribe(data_url("audio/webm", &webm(300)), "ar")).await;
    assert_eq!(out["text"], "فاتورة جديدة");
    {
        let calls = seen.lock().unwrap();
        let (route, auth, _, body) = calls.last().unwrap();
        let text = String::from_utf8_lossy(body);
        assert_eq!((route.as_str(), auth.as_str()), ("xai-stt", "Bearer xai-key"));
        assert!(text.contains("grok-voice-transcribe-2.0") && text.contains("name=\"language\"\r\n\r\nar\r\n"));
    }
    let out = ceo
        .ok("POST", &format!("{base}/voice/speak"), Some(json!({ "text": "تم إنشاء الفاتورة", "language": "ar" })))
        .await;
    let audio = out["audio"].as_str().unwrap().strip_prefix("data:audio/mpeg;base64,").unwrap();
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(audio).unwrap(), b"ID3fake-mp3");
    {
        let calls = seen.lock().unwrap();
        let (route, _, _, body) = calls.last().unwrap();
        let req: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(route, "xai-tts");
        assert_eq!((req["voice_id"].as_str(), req["language"].as_str()), (Some("ara"), Some("ar-AE")));
        assert_eq!(req["output_format"]["codec"], "mp3");
    }
    let long = "a".repeat(fiscenvo::voice::MAX_SPEECH_CHARS + 1);
    let (status, _) = ceo.call("POST", &format!("{base}/voice/speak"), Some(json!({ "text": long }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Every call is audited, without the audio or the text.
    let audit: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1::uuid AND action = 'ai.voice' ORDER BY id",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    let audit: Vec<Value> = audit.iter().map(|a| serde_json::from_str(a).unwrap()).collect();
    assert_eq!(audit.len(), 5);
    assert!(audit.iter().all(|a| a.get("text").is_none() && a.get("audio").is_none()));
}
