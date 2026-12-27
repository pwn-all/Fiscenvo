//! The assistant in Telegram and WhatsApp: company opt-in, linking with one-time codes, webhook checks,
//! the agent behind a chat (text and voice), confirmations from the same chat only, and links going
//! away when AI, the messenger switch or the membership does. Fakes stand in for the Bot API, the
//! WhatsApp Cloud API, the AI model and speech-to-text.
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{Browser, test_config};
use fiscenvo::messengers::{MessengerConfig, Telegram, WhatsApp};
use fiscenvo::{AppState, app};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use tower::ServiceExt;

type Seen = Arc<Mutex<Vec<(String, Value)>>>;
const SECRET: &str = "tg-webhook-secret";
const APP_SECRET: &str = "wa-app-secret";
/// A company's own Telegram bot (the operator's is `TESTTOKEN`).
const OWN_TG: &str = "4242:own-token_ABC";

/// The text of the last user turn, or `None` when the last message carries a tool result.
fn last_user_text(body: &Value) -> Option<String> {
    let last = body["messages"].as_array()?.last()?;
    match &last["content"] {
        Value::String(s) => Some(s.clone()),
        Value::Array(blocks) if blocks.iter().any(|b| b["type"] == "tool_result") => None,
        Value::Array(blocks) => blocks.iter().find_map(|b| b["text"].as_str().map(str::to_string)),
        _ => None,
    }
}

/// One server for every outside party. The fake model calls `search_customers` for "customers",
/// `issue_invoice` for "issue draft <id>", and otherwise answers in text.
async fn fakes(resume: Arc<tokio::sync::Notify>) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let rec = |seen: &Seen, route: &str, body: Value| seen.lock().unwrap().push((route.to_string(), body));
    let (s1, s2, s3, s4, s5, s6) = (seen.clone(), seen.clone(), seen.clone(), seen.clone(), seen.clone(), seen.clone());
    let router = Router::new()
        .route(
            "/v1/messages",
            post(move |Json(body): Json<Value>| {
                rec(&s1, "ai", body.clone());
                let resume=resume.clone();
                async move {
                    if last_user_text(&body).is_some_and(|s|s.contains("long request")) {
                        resume.notified().await;
                    }
                    let tool = |id: &str, name: &str, input: Value| {
                        json!({ "stop_reason": "tool_use", "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] })
                    };
                    Json(match last_user_text(&body) {
                        None => json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "**All done.** Anything else?" }] }),
                        Some(t) if t.contains("customers") => tool("t1", "search_customers", json!({ "query": "" })),
                        Some(t) if t.starts_with("issue draft ") => {
                            tool("t2", "issue_invoice", json!({ "invoice": t.trim_start_matches("issue draft ") }))
                        }
                        Some(t) => json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": format!("You said: {t}") }] }),
                    })
                }
            }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(move |_: Bytes| {
                rec(&s2, "stt", json!({}));
                async { Json(json!({ "text": "How much do customers owe us" })) }
            }),
        )
        .route(
            "/tg/{bot}/{method}",
            post(move |axum::extract::Path((bot, method)): axum::extract::Path<(String, String)>, Json(body): Json<Value>| {
                // The operator's bot records as `tg:`, a company's own as `own:`.
                let who = if bot == "botTESTTOKEN" { "tg" } else { "own" };
                rec(&s3, &format!("{who}:{method}"), body);
                async move {
                    Json(match method.as_str() {
                        "getFile" => json!({ "ok": true, "result": { "file_id": "F1", "file_size": 12, "file_path": "voice/f1.oga" } }),
                        "getMe" => json!({ "ok": true, "result": { "id": 4242, "is_bot": true, "username": "falcon_books_bot" } }),
                        _ => json!({ "ok": true, "result": { "message_id": 1 } }),
                    })
                }
            }),
        )
        .route(
            "/tg/file/botTESTTOKEN/voice/f1.oga",
            get(move || {
                rec(&s4, "tg:file", json!({}));
                async { b"OggS-fake-opus".to_vec() }
            }),
        )
        .route(
            "/wa/{phone}/messages",
            post(move |axum::extract::Path(phone): axum::extract::Path<String>, Json(body): Json<Value>| {
                rec(&s5, if phone == "PHONEID" { "wa:messages" } else { "own-wa:messages" }, body);
                async { Json(json!({ "messages": [{ "id": "wamid.out" }] })) }
            }),
        )
        .route(
            "/wa/media/blob",
            get(move || {
                rec(&s6, "wa:media", json!({}));
                async { b"OggS-fake-opus".to_vec() }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let media = format!("{url}/wa/media/blob");
    // Registered after the address is known: the media lookup points back at this server.
    let router = router.route(
        "/wa/{media}",
        get(move || {
            let media = media.clone();
            // A media lookup, or a phone number ID's details (`fields=display_phone_number`).
            async move {
                Json(json!({ "url": media, "mime_type": "audio/ogg", "file_size": 14, "display_phone_number": "+971 50 999 0000" }))
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

fn calls(seen: &Seen, route: &str) -> Vec<Value> {
    seen.lock().unwrap().iter().filter(|(r, _)| r == route).map(|(_, b)| b.clone()).collect()
}

/// Waits until `route` has been called more than `before` times (replies are sent in the background).
async fn after(seen: &Seen, route: &str, before: usize) -> Vec<Value> {
    for _ in 0..200 {
        let all = calls(seen, route);
        if all.len() > before {
            tokio::time::sleep(Duration::from_millis(150)).await; // a turn can send several messages
            return calls(seen, route)[before..].to_vec();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no {route} call");
}

async fn telegram(app: &Router, secret: &str, update: Value) -> StatusCode {
    telegram_at(app, "/api/messengers/telegram", secret, update).await
}

async fn telegram_at(app: &Router, path: &str, secret: &str, update: Value) -> StatusCode {
    let req = Request::post(path)
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", secret)
        .body(Body::from(update.to_string()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

fn tg_text(update: i64, chat: i64, text: &str) -> Value {
    json!({ "update_id": update, "message": { "message_id": update, "chat": { "id": chat, "type": "private" },
                                               "from": { "id": chat }, "text": text } })
}

/// Sends a Telegram update and returns the bot's sendMessage calls it caused.
async fn tg_say(app: &Router, seen: &Seen, update: Value) -> Vec<Value> {
    let before = calls(seen, "tg:sendMessage").len();
    assert_eq!(telegram(app, SECRET, update).await, StatusCode::OK);
    after(seen, "tg:sendMessage", before).await
}

fn texts(msgs: &[Value]) -> String {
    msgs.iter().filter_map(|m| m["text"].as_str()).collect::<Vec<_>>().join(" | ")
}

async fn whatsapp(app: &Router, body: &Value, secret: &str) -> StatusCode {
    whatsapp_at(app, "/api/messengers/whatsapp", body, secret).await
}

async fn whatsapp_at(app: &Router, path: &str, body: &Value, secret: &str) -> StatusCode {
    let raw = body.to_string();
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(raw.as_bytes());
    let sig = format!("sha256={}", fiscenvo::crypto::hex(&mac.finalize().into_bytes()));
    let req = Request::post(path)
        .header("content-type", "application/json")
        .header("x-hub-signature-256", sig)
        .body(Body::from(raw))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

fn wa_text(id: &str, from: &str, text: &str) -> Value {
    wa_to("PHONEID", json!({ "from": from, "id": id, "type": "text", "text": { "body": text } }))
}

/// A webhook delivery of `message` to the business number `phone_id`.
fn wa_to(phone_id: &str, message: Value) -> Value {
    json!({ "object": "whatsapp_business_account", "entry": [{ "changes": [{ "field": "messages", "value": {
        "messaging_product": "whatsapp", "metadata": { "phone_number_id": phone_id },
        "messages": [message] } }] }] })
}

async fn key_version(db: &sqlx::PgPool, cid: &str) -> i32 {
    sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1")
        .bind(uuid::Uuid::parse_str(cid).unwrap())
        .fetch_one(db)
        .await
        .unwrap()
}

async fn links(db: &sqlx::PgPool, cid: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM messenger_links WHERE company_id = $1 AND chat_hash IS NOT NULL")
        .bind(uuid::Uuid::parse_str(cid).unwrap())
        .fetch_one(db)
        .await
        .unwrap()
}

/// Creates a link in the app and returns its one-time code.
async fn link_code(b: &mut Browser, base: &str, platform: &str) -> String {
    let l = b.ok("POST", &format!("{base}/messengers/links"), Some(json!({ "platform": platform }))).await;
    assert!(l["qr_svg"].as_str().is_some_and(|q| q.contains("<svg")));
    l["code"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn messenger_assistant() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let resume = Arc::new(tokio::sync::Notify::new());
    let (fake, seen) = fakes(resume.clone()).await;
    let mut cfg = test_config(url.clone());
    (cfg.ai_anthropic_url, cfg.ai_openai_url) = (fake.clone(), fake.clone());
    cfg.messengers = MessengerConfig {
        key: Some(zeroize::Zeroizing::new([9u8; 32])),
        telegram: Some(Telegram {
            token: "TESTTOKEN".into(),
            username: "fiscenvo_test_bot".into(),
            secret: SECRET.into(),
            api: format!("{fake}/tg"),
        }),
        whatsapp: Some(WhatsApp {
            token: "WATOKEN".into(),
            phone_id: "PHONEID".into(),
            app_secret: APP_SECRET.into(),
            verify_token: "verify-me".into(),
            number: "971500000000".into(),
            api: format!("{fake}/wa"),
        }),
        telegram_api: format!("{fake}/tg"),
        whatsapp_api: format!("{fake}/wa"),
    };
    let state = AppState::new(db.clone(), cfg);
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("msg-{run}@falcon.ae"), pw).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    // Chats from many test runs share one database: ids unique to this run.
    let chat = |n: i64| -> i64 { i64::from_str_radix(&run, 16).unwrap() * 1000 + n };
    let upd = |n: i64| -> i64 { chat(n) };

    // --- Company opt-in: AI first, then an owner or admin with consent ------------------------------
    let switch = format!("{base}/messengers/enabled");
    let (status, err) = ceo.call("PUT", &switch, Some(json!({ "enabled": true, "consent": true }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("ai_disabled")), "AI must be on first");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-ant", "consent": true,
                     "voice": { "input": "openai", "api_key": "sk-voice" } })),
    )
    .await;
    let (status, err) = ceo.call("PUT", &switch, Some(json!({ "enabled": true }))).await;
    assert_eq!((status, err["fields"]["consent"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let acct_email = format!("msg-acct-{run}@falcon.ae");
    let invite = ceo
        .ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acct_email, "role": "accountant" })))
        .await;
    let mut acct = Browser::new(&app);
    acct.register("Omar", &acct_email, pw).await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (status, _) = acct.call("PUT", &switch, Some(json!({ "enabled": true, "consent": true }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "accountants cannot switch it on");
    let (status, err) =
        acct.call("POST", &format!("{base}/messengers/links"), Some(json!({ "platform": "telegram" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("messenger_disabled")));
    let on = ceo.ok("PUT", &switch, Some(json!({ "enabled": true, "consent": true }))).await;
    assert_eq!((on["enabled"].as_bool(), on["enabled_by"].as_str()), (Some(true), Some("Aisha")));
    assert_eq!(on["platforms"][0], json!({ "id": "telegram", "configured": true, "own": false, "allowed": true }));

    // --- Webhook checks ------------------------------------------------------------------------------
    assert_eq!(telegram(&app, "wrong", tg_text(upd(1), chat(1), "hi")).await, StatusCode::UNAUTHORIZED);
    let sent = tg_say(&app, &seen, tg_text(upd(2), chat(1), "hello")).await;
    assert!(texts(&sent).contains("not linked"), "{sent:?}");
    assert_eq!(sent[0]["chat_id"], chat(1));
    // Group chats are ignored: company data never goes to a group.
    let group = json!({ "update_id": upd(3), "message": { "chat": { "id": -5, "type": "group" }, "text": "hello" } });
    let before = calls(&seen, "tg:sendMessage").len();
    assert_eq!(telegram(&app, SECRET, group).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(calls(&seen, "tg:sendMessage").len(), before);
    // A voice note from a chat that is not linked costs nothing: no download, no speech-to-text.
    let stranger = json!({ "update_id": upd(30), "message": { "chat": { "id": chat(9), "type": "private" },
                                                              "voice": { "file_id": "F1", "duration": 2 } } });
    let sent = tg_say(&app, &seen, stranger).await;
    assert!(texts(&sent).contains("not linked"), "{sent:?}");
    assert_eq!((calls(&seen, "tg:getFile").len(), calls(&seen, "tg:file").len(), calls(&seen, "stt").len()), (0, 0, 0));

    // --- Linking with a one-time code ------------------------------------------------------------------
    let l = ceo.ok("POST", &format!("{base}/messengers/links"), Some(json!({ "platform": "telegram" }))).await;
    let code = l["code"].as_str().unwrap().to_string();
    assert_eq!(l["url"], format!("https://t.me/fiscenvo_test_bot?start={code}"));
    let sent = tg_say(&app, &seen, tg_text(upd(4), chat(1), &format!("/start {code}"))).await;
    assert!(texts(&sent).contains("Connected to <b>Falcon Trading LLC</b> as Aisha (owner)"), "{sent:?}");
    let sent = tg_say(&app, &seen, tg_text(upd(5), chat(2), &format!("/start {code}"))).await;
    assert!(texts(&sent).contains("invalid or has expired"), "a code works once: {sent:?}");
    let expired = link_code(&mut ceo, &base, "telegram").await;
    sqlx::query("UPDATE messenger_links SET code_expires_at = now() - interval '1 minute' WHERE code_hash = $1")
        .bind(fiscenvo::crypto::sha256(expired.as_bytes()).as_slice())
        .execute(&db)
        .await
        .unwrap();
    let sent = tg_say(&app, &seen, tg_text(upd(6), chat(2), &format!("/start {expired}"))).await;
    assert!(texts(&sent).contains("invalid or has expired"), "{sent:?}");
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT chat_hash FROM messenger_links WHERE company_id = $1 AND chat_hash IS NOT NULL")
            .bind(uuid::Uuid::parse_str(&cid).unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains(&chat(1).to_string()), "only a keyed hash of the chat is stored");
    // A code nobody has used: its grant opens with the code, not with the server key; it is removed,
    // token and grant included, once it expires.
    let unused = link_code(&mut ceo, &base, "telegram").await;
    let (pending, wrapped): (uuid::Uuid, Vec<u8>) =
        sqlx::query_as("SELECT id, wrapped_secret FROM messenger_links WHERE code_hash = $1")
            .bind(fiscenvo::crypto::sha256(unused.as_bytes()).as_slice())
            .fetch_one(&db)
            .await
            .unwrap();
    let aad = format!("messenger-link:{pending}");
    let server = fiscenvo::crypto::hkdf32(&[9u8; 32], pending.as_bytes(), b"fiscenvo messenger link");
    assert!(fiscenvo::crypto::decrypt_key(&server, aad.as_bytes(), &wrapped).is_err(), "the server key opens nothing");
    let by_code = fiscenvo::crypto::hkdf32(unused.as_bytes(), pending.as_bytes(), b"fiscenvo messenger code");
    assert!(fiscenvo::crypto::decrypt_key(&by_code, aad.as_bytes(), &wrapped).is_ok());
    sqlx::query("UPDATE messenger_links SET code_expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(pending)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::messengers::work_round(&state).await.unwrap();
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM api_tokens WHERE id = $1) + (SELECT count(*) FROM token_company_keys WHERE token_id = $1)",
    )
    .bind(pending)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(left, 0, "an expired code takes its token and grant with it");
    let mine = ceo.ok("GET", &format!("{base}/messengers"), None).await;
    assert_eq!(
        (mine["links"][0]["platform"].as_str(), mine["links"][0]["mine"].as_bool()),
        (Some("telegram"), Some(true))
    );
    // Link tokens are not API tokens: not listed there.
    assert_eq!(ceo.ok("GET", &format!("{base}/tokens"), None).await, json!([]));

    // --- The assistant behind the chat ----------------------------------------------------------------
    let sent = tg_say(&app, &seen, tg_text(upd(7), chat(1), "show my customers")).await;
    assert_eq!(texts(&sent), "<b>All done.</b> Anything else?", "markdown bold becomes Telegram HTML");
    assert_eq!(sent[0]["parse_mode"], "HTML");
    let ai = calls(&seen, "ai");
    assert!(ai.iter().any(|b| b["tools"].as_array().is_some_and(|t| t.iter().any(|t| t["name"] == "issue_invoice"))));
    let history = ceo.ok("GET", &format!("{base}/chats"), None).await;
    assert_eq!(history.as_array().unwrap().len(), 1, "the conversation is a normal, encrypted chat of the user");
    // A delivery Telegram retries is handled once.
    let before = calls(&seen, "tg:sendMessage").len();
    assert_eq!(telegram(&app, SECRET, tg_text(upd(7), chat(1), "show my customers")).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(calls(&seen, "tg:sendMessage").len(), before, "duplicate update ignored");

    // --- Critical actions wait for a Confirm from the same chat ----------------------------------------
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
                         "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "1000", "tax_category": "S" }] }),
            ),
        )
        .await;
    let draft_id = draft["id"].as_str().unwrap().to_string();
    // The company setting "act without asking" does not reach messengers: a person confirms there.
    ceo.ok("PUT", &format!("{base}/ai/autonomy"), Some(json!({ "autonomy": "auto" }))).await;
    let sent = tg_say(&app, &seen, tg_text(upd(8), chat(1), &format!("issue draft {draft_id}"))).await;
    let keyboard = sent.iter().find(|m| m["reply_markup"].is_object()).expect("a Confirm button");
    let confirm = keyboard["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap().to_string();
    assert!(confirm.starts_with("c:"));
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{draft_id}"), None).await["status"], "draft");
    // Another chat of the same person cannot press this chat's button.
    let other = link_code(&mut ceo, &base, "telegram").await;
    tg_say(&app, &seen, tg_text(upd(9), chat(3), &format!("/start {other}"))).await;
    let cb = |n: i64, chat: i64, data: &str| {
        json!({ "update_id": n, "callback_query": { "id": format!("cb{n}"), "data": data,
                                                   "message": { "chat": { "id": chat, "type": "private" } } } })
    };
    let sent = tg_say(&app, &seen, cb(upd(10), chat(3), &confirm)).await;
    assert!(texts(&sent).contains("not available in this chat"), "{sent:?}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{draft_id}"), None).await["status"], "draft");
    let sent = tg_say(&app, &seen, cb(upd(11), chat(1), &confirm)).await;
    assert!(texts(&sent).starts_with("✅"), "{sent:?}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{draft_id}"), None).await["status"], "issued");
    let sent = tg_say(&app, &seen, cb(upd(12), chat(1), &confirm)).await;
    assert!(texts(&sent).contains("already confirmed"), "{sent:?}");
    assert!(!calls(&seen, "tg:answerCallbackQuery").is_empty());
    ceo.ok("PUT", &format!("{base}/ai/autonomy"), Some(json!({ "autonomy": "ask" }))).await;

    // --- A voice note ---------------------------------------------------------------------------------
    let voice = json!({ "update_id": upd(13), "message": { "chat": { "id": chat(1), "type": "private" },
                                                           "voice": { "file_id": "F1", "duration": 2 } } });
    let sent = tg_say(&app, &seen, voice).await;
    let all = texts(&sent);
    assert!(all.starts_with("🎤 How much do customers owe us"), "{all}");
    assert!(all.contains("All done"), "the transcript goes to the assistant: {all}");
    assert_eq!((calls(&seen, "tg:file").len(), calls(&seen, "stt").len()), (1, 1));

    // --- Key rotation re-seals the link; /stop unlinks ------------------------------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let sent = tg_say(&app, &seen, tg_text(upd(14), chat(1), "still there?")).await;
    assert_eq!(texts(&sent), "You said: still there?");

    // --- Stored work: a delivery saved but not handled (the instance stopped after acknowledging it) is
    // picked up by the worker; one interrupted mid-turn is not run again, the chat is told -------------
    use fiscenvo::messengers::{accept, work_round};
    // Let a request keep running while the lease renewal comes due.
    let slow = upd(35).to_string();
    let message = tg_text(upd(35), chat(1), "long request");
    let requests = calls(&seen, "ai").len();
    let replies = calls(&seen, "tg:sendMessage").len();
    assert!(accept(&state, "telegram", None, &slow, &chat(1).to_string(), &message).await.unwrap());
    work_round(&state).await.unwrap();
    after(&seen, "ai", requests).await;
    sqlx::query("UPDATE messenger_updates SET lease_until=now()+interval '30 seconds' WHERE platform='telegram' AND update_key=$1")
        .bind(&slow).execute(&db).await.unwrap();
    let link: String = sqlx::query_scalar(
        "UPDATE job_leases j SET until=now()+interval '30 seconds' FROM messenger_links l \
        WHERE l.company_id=$1::uuid AND j.key='msg-link:'||l.id::text RETURNING j.key",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    let mut extended = false;
    for _ in 0..100 {
        extended = sqlx::query_scalar(
            "SELECT u.lease_until>now()+interval '4 minutes' AND j.until>now()+interval '9 minutes' \
            FROM messenger_updates u,job_leases j WHERE u.platform='telegram' AND u.update_key=$1 AND j.key=$2",
        )
        .bind(&slow)
        .bind(&link)
        .fetch_one(&db)
        .await
        .unwrap();
        if extended {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    work_round(&state).await.unwrap();
    resume.notify_one();
    assert_eq!(texts(&after(&seen, "tg:sendMessage", replies).await), "You said: long request");
    assert!(extended, "both leases must be renewed during the live turn");
    let queued = upd(31).to_string();
    let update = tg_text(upd(31), chat(1), "from the queue");
    assert!(accept(&state, "telegram", None, &queued, &chat(1).to_string(), &update).await.unwrap());
    assert!(!accept(&state, "telegram", None, &queued, &chat(1).to_string(), &update).await.unwrap(), "stored once");
    let before = calls(&seen, "tg:sendMessage").len();
    work_round(&state).await.unwrap();
    assert_eq!(texts(&after(&seen, "tg:sendMessage", before).await), "You said: from the queue");
    let stale = upd(32).to_string();
    assert!(
        accept(&state, "telegram", None, &stale, &chat(1).to_string(), &tg_text(upd(32), chat(1), "half done"))
            .await
            .unwrap()
    );
    sqlx::query(
        "UPDATE messenger_updates SET state = 'processing', attempts = 1, lease_until = now() - interval '1 minute' \
         WHERE platform = 'telegram' AND update_key = $1",
    )
    .bind(&stale)
    .execute(&db)
    .await
    .unwrap();
    let before = calls(&seen, "tg:sendMessage").len();
    work_round(&state).await.unwrap();
    let sent = after(&seen, "tg:sendMessage", before).await;
    assert!(texts(&sent).contains("interrupted"), "{sent:?}");
    assert!(!texts(&sent).contains("half done"), "not run again: its actions may already be done");
    let (state_now, payload): (String, Option<Vec<u8>>) =
        sqlx::query_as("SELECT state, payload FROM messenger_updates WHERE platform = 'telegram' AND update_key = $1")
            .bind(&stale)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((state_now.as_str(), payload), ("done", None), "the message text is dropped once handled");
    let sent = tg_say(&app, &seen, tg_text(upd(15), chat(3), "/stop")).await;
    assert!(texts(&sent).starts_with("Disconnected"), "{sent:?}");
    let sent = tg_say(&app, &seen, tg_text(upd(16), chat(3), "hello")).await;
    assert!(texts(&sent).contains("not linked"), "{sent:?}");

    // --- A removed member's link stops working ---------------------------------------------------------
    let code = link_code(&mut acct, &base, "telegram").await;
    let sent = tg_say(&app, &seen, tg_text(upd(17), chat(4), &format!("/start {code}"))).await;
    assert!(texts(&sent).contains("as Omar (accountant)"), "{sent:?}");
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let acct_id =
        members["members"].as_array().unwrap().iter().find(|m| m["email"] == acct_email.as_str()).unwrap()["user_id"]
            .clone();
    ceo.ok("DELETE", &format!("{base}/members/{}", acct_id.as_str().unwrap()), None).await;
    let sent = tg_say(&app, &seen, tg_text(upd(18), chat(4), "show my customers")).await;
    assert!(texts(&sent).contains("not linked"), "{sent:?}");

    // --- WhatsApp ----------------------------------------------------------------------------------------
    let verify = |token: &str| {
        Request::get(format!(
            "/api/messengers/whatsapp?hub.mode=subscribe&hub.verify_token={token}&hub.challenge=12345"
        ))
        .body(Body::empty())
        .unwrap()
    };
    let res = app.clone().oneshot(verify("verify-me")).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(&axum::body::to_bytes(res.into_body(), 1024).await.unwrap()[..], b"12345");
    assert_eq!(app.clone().oneshot(verify("nope")).await.unwrap().status(), StatusCode::FORBIDDEN);
    let phone = format!("97150{}", run[..6].bytes().map(|b| (b % 10).to_string()).collect::<String>());
    let wa_code = link_code(&mut ceo, &base, "whatsapp").await;
    assert_eq!(
        whatsapp(&app, &wa_text(&format!("wamid.{run}.1"), &phone, &format!("link {wa_code}")), "forged").await,
        StatusCode::UNAUTHORIZED
    );
    let before = calls(&seen, "wa:messages").len();
    let link_msg = wa_text(&format!("wamid.{run}.1"), &phone, &format!("link {wa_code}"));
    assert_eq!(whatsapp(&app, &link_msg, APP_SECRET).await, StatusCode::OK);
    let sent = after(&seen, "wa:messages", before).await;
    assert_eq!(sent[0]["to"], phone.as_str());
    assert!(sent[0]["text"]["body"].as_str().unwrap().contains("Connected to *Falcon Trading LLC*"), "{sent:?}");
    let before = calls(&seen, "wa:messages").len();
    assert_eq!(
        whatsapp(&app, &wa_text(&format!("wamid.{run}.2"), &phone, "hello there"), APP_SECRET).await,
        StatusCode::OK
    );
    let sent = after(&seen, "wa:messages", before).await;
    assert_eq!(sent[0]["text"]["body"], "You said: hello there");
    let audio = wa_to(
        "PHONEID",
        json!({ "from": phone, "id": format!("wamid.{run}.3"), "type": "audio", "audio": { "id": "777", "mime_type": "audio/ogg" } }),
    );
    let before = calls(&seen, "wa:messages").len();
    assert_eq!(whatsapp(&app, &audio, APP_SECRET).await, StatusCode::OK);
    let sent = after(&seen, "wa:messages", before).await;
    assert!(sent[0]["text"]["body"].as_str().unwrap().starts_with("🎤"), "{sent:?}");
    assert_eq!(calls(&seen, "wa:media").len(), 1);
    // The Meta app may serve other business numbers: their messages are not ours to answer.
    let elsewhere = format!("wamid.{run}.4");
    let other =
        wa_to("OTHERNUMBER", json!({ "from": phone, "id": elsewhere, "type": "text", "text": { "body": "hi" } }));
    let before = calls(&seen, "wa:messages").len();
    assert_eq!(whatsapp(&app, &other, APP_SECRET).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(calls(&seen, "wa:messages").len(), before, "a message to another business number is ignored");
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM messenger_updates WHERE update_key = $1")
        .bind(&elsewhere)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored, 0);

    // --- A company's own bots: owners and admins set them in the panel; wrapped under MESSENGER_KEY;
    // each has its own webhook URL and secret, and its chats are other chats than the operator bot's ---
    let bots = format!("{base}/messengers/bots");
    let clerk_email = format!("msg-clerk-{run}@falcon.ae");
    let invite = ceo
        .ok("POST", &format!("{base}/invitations"), Some(json!({ "email": clerk_email, "role": "accountant" })))
        .await;
    let mut clerk = Browser::new(&app);
    clerk.register("Sara", &clerk_email, pw).await;
    clerk.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(clerk.call("GET", &bots, None).await.0, StatusCode::FORBIDDEN);
    let (status, _) = clerk.call("PUT", &format!("{bots}/telegram"), Some(json!({ "token": OWN_TG }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "owners and admins only");
    let (status, err) = ceo.call("PUT", &format!("{bots}/telegram"), Some(json!({ "token": "no token" }))).await;
    assert_eq!((status, err["fields"]["token"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let saved = ceo.ok("PUT", &format!("{bots}/telegram"), Some(json!({ "token": OWN_TG }))).await;
    let own = &saved["telegram"];
    let hook = format!("/api/messengers/telegram/{}", own["id"].as_str().unwrap());
    assert_eq!((own["username"].as_str(), own["usable"].as_bool()), (Some("falcon_books_bot"), Some(true)));
    assert_eq!(own["webhook_url"], format!("https://books.test{hook}"));
    let registered = calls(&seen, "own:setWebhook").pop().unwrap();
    assert_eq!(registered["url"], own["webhook_url"]);
    let own_secret = registered["secret_token"].as_str().unwrap().to_string();
    let shown = ceo.ok("GET", &bots, None).await.to_string();
    assert!(!shown.contains(OWN_TG) && !shown.contains(&own_secret), "secrets are never returned: {shown}");
    assert_eq!(ceo.ok("GET", &format!("{base}/messengers"), None).await["platforms"][0]["own"], true);
    let l = ceo.ok("POST", &format!("{base}/messengers/links"), Some(json!({ "platform": "telegram" }))).await;
    assert!(l["url"].as_str().unwrap().starts_with("https://t.me/falcon_books_bot?start="), "{l}");
    let code = l["code"].as_str().unwrap().to_string();
    let sent = tg_say(&app, &seen, tg_text(upd(40), chat(6), &format!("/start {code}"))).await;
    assert!(texts(&sent).contains("invalid or has expired"), "a code works only on its own bot: {sent:?}");
    let own_say = async |update: Value| {
        let before = calls(&seen, "own:sendMessage").len();
        assert_eq!(telegram_at(&app, &hook, &own_secret, update).await, StatusCode::OK);
        after(&seen, "own:sendMessage", before).await
    };
    let sent = own_say(tg_text(upd(41), chat(6), &format!("/start {code}"))).await;
    assert!(texts(&sent).contains("Connected to"), "{sent:?}");
    let status = telegram_at(&app, &hook, SECRET, tg_text(upd(42), chat(6), "hi")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the operator bot's secret does not open a company bot");
    assert_eq!(texts(&own_say(tg_text(upd(43), chat(6), "hello own bot")).await), "You said: hello own bot");
    let sent = tg_say(&app, &seen, tg_text(upd(44), chat(6), "hello")).await;
    assert!(texts(&sent).contains("not linked"), "the operator's bot is another chat: {sent:?}");
    // Test connection: checks the token and points the webhook here again.
    let before = calls(&seen, "own:setWebhook").len();
    assert_eq!(ceo.ok("POST", &format!("{bots}/telegram/test"), None).await["ok"], true);
    assert_eq!(calls(&seen, "own:setWebhook").len(), before + 1);
    // WhatsApp: the number comes from Meta; the access token and app secret are kept for the same number.
    let wa_in = json!({ "phone_number_id": "5550002", "access_token": "OWN-WA-TOKEN", "app_secret": "own-wa-secret" });
    let wa = ceo.ok("PUT", &format!("{bots}/whatsapp"), Some(wa_in)).await["whatsapp"].clone();
    assert_eq!(wa["number"], "971509990000");
    let verify = wa["verify_token"].as_str().unwrap().to_string();
    let wa_hook = format!("/api/messengers/whatsapp/{}", wa["id"].as_str().unwrap());
    let kept = ceo.ok("PUT", &format!("{bots}/whatsapp"), Some(json!({ "phone_number_id": "5550002" }))).await;
    assert_eq!(kept["whatsapp"]["verify_token"].as_str(), Some(verify.as_str()));
    assert!(!kept.to_string().contains("OWN-WA-TOKEN") && !kept.to_string().contains("own-wa-secret"));
    let (status, err) =
        ceo.call("PUT", &format!("{bots}/whatsapp"), Some(json!({ "phone_number_id": "5550003" }))).await;
    assert_eq!((status, err["fields"]["access_token"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let check = Request::get(format!("{wa_hook}?hub.mode=subscribe&hub.verify_token={verify}&hub.challenge=c0ffee"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(check).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "Meta's subscription check at the company's URL");
    let to_own = wa_to(
        "5550002",
        json!({ "from": "971500000077", "id": format!("wamid.{run}.own"), "type": "text", "text": { "body": "hi" } }),
    );
    assert_eq!(whatsapp_at(&app, &wa_hook, &to_own, APP_SECRET).await, StatusCode::UNAUTHORIZED);
    let before = calls(&seen, "own-wa:messages").len();
    assert_eq!(whatsapp_at(&app, &wa_hook, &to_own, "own-wa-secret").await, StatusCode::OK);
    let sent = after(&seen, "own-wa:messages", before).await;
    assert!(sent[0]["text"]["body"].as_str().unwrap().contains("not linked"), "{sent:?}");
    // A company's customer mail uses its own number, never the operator's.
    let bad = json!({"phone_number_id":"5550002","templates":{"reminder_en":"Bad Name"}});
    assert_eq!(ceo.call("PUT", &format!("{bots}/whatsapp"), Some(bad)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let config = json!({"phone_number_id":"5550002","templates":{"reminder_ar":"late_ar","statement_ar":"monthly_ar"}});
    assert_eq!(clerk.call("PUT", &format!("{bots}/whatsapp"), Some(config.clone())).await.0, StatusCode::FORBIDDEN);
    ceo.ok("PUT", &format!("{bots}/whatsapp"), Some(config)).await;
    let mut contact = json!({"kind":"individual","name":"Customer","phone":"+971500000055","address":{"street":"Street","city":"Dubai","country":"AE","emirate":"DXB"}});
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(contact.clone())).await;
    let customer_url = format!("{base}/customers/{}", customer["id"].as_str().unwrap());
    let sale = json!({"kind":"invoice","issue_date":"2026-10-01","due_date":"2026-10-10","customer_id":customer["id"],"currency":"AED","payment_means":"30","transaction_flags":"00000000","lines":[{"description":"Order","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"100","tax_category":"S"}]});
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(sale)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let settings =
        json!({"reminders":{"enabled":true,"offsets":[7]},"statements":{"enabled":true,"day":1,"filter":"balance"}});
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(settings)).await;
    let automation = format!("{base}/automation/run");
    let count = calls(&seen, "own-wa:messages").len();
    ceo.ok("POST", &automation, None).await;
    assert_eq!(calls(&seen, "own-wa:messages").len(), count);
    contact["whatsapp_consent"] = json!({"phone":"+971500000066","date":"2026-10-01","language":"ar"});
    assert_eq!(ceo.call("PUT", &customer_url, Some(contact.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    contact["whatsapp_consent"]["phone"] = contact["phone"].clone();
    contact["whatsapp_consent"]["date"] = json!("2199-12-31");
    assert_eq!(ceo.call("PUT", &customer_url, Some(contact.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    contact["whatsapp_consent"]["date"] = json!("2026-10-01");
    ceo.ok("PUT", &customer_url, Some(contact)).await;
    let ran = ceo.ok("POST", &automation, None).await;
    assert_eq!(ran["sales"]["reminders"]["sent"], 1);
    assert_eq!(ran["sales"]["statements"]["sent"], 1);
    ceo.ok("POST", &automation, None).await;
    let messages = calls(&seen, "own-wa:messages");
    assert_eq!(messages.len(), count + 2);
    for (m, name) in messages[count..].iter().zip(["late_ar", "monthly_ar"]) {
        assert_eq!(m["type"], "template");
        assert_eq!(m["to"], "971500000055");
        assert_eq!(m["template"]["name"], name);
        assert_eq!(m["template"]["language"]["code"], "ar");
        assert!(
            m["template"]["components"][0]["parameters"][0]["text"]
                .as_str()
                .is_some_and(|url| url.contains("/f/") && url.contains('#'))
        );
    }
    let status = |phone: &str, value: &str| json!({"entry":[{"changes":[{"value":{"metadata":{"phone_number_id":phone},"statuses":[{"id":"wamid.out","status":value}]}}]}]});
    for (phone, value, expected) in [
        ("5550003", "read", "accepted"),
        ("5550002", "delivered", "delivered"),
        ("5550002", "sent", "delivered"),
        ("5550002", "read", "read"),
    ] {
        assert_eq!(whatsapp_at(&app, &wa_hook, &status(phone, value), "own-wa-secret").await, StatusCode::OK);
        let timeline = ceo.ok("GET", &format!("{customer_url}/timeline"), None).await;
        assert!(timeline.as_array().unwrap().iter().any(|e| e["type"] == "sent_whatsapp" && e["delivery"] == expected));
    }
    // Removing the bot disconnects its chats; its webhook is gone.
    assert_eq!(clerk.call("DELETE", &format!("{bots}/telegram"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(links(&db, &cid).await, 3);
    assert_eq!(ceo.call("DELETE", &format!("{bots}/telegram"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(calls(&seen, "own:deleteWebhook").len(), 1);
    assert_eq!(telegram_at(&app, &hook, &own_secret, tg_text(upd(45), chat(6), "hi")).await, StatusCode::NOT_FOUND);
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1 AND action IN ('messenger.bot_saved', 'messenger.bot_removed')",
    )
    .bind(uuid::Uuid::parse_str(&cid).unwrap())
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(audited.len(), 5);
    assert!(audited.iter().all(|d| !d.contains("own-token") && !d.contains("OWN-WA")), "{audited:?}");

    // --- Switching the messenger assistant off, or AI off, disconnects every chat and rotates ----------
    assert_eq!(links(&db, &cid).await, 2, "Telegram chat 1 and the WhatsApp number");
    let waiting = link_code(&mut ceo, &base, "telegram").await;
    let v = key_version(&db, &cid).await;
    let off = ceo.ok("PUT", &switch, Some(json!({ "enabled": false }))).await;
    assert_eq!((off["enabled"].as_bool(), links(&db, &cid).await), (Some(false), 0));
    assert_eq!(key_version(&db, &cid).await, v + 1, "the key is rotated");
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api_tokens t JOIN token_company_keys k ON k.token_id = t.id \
         WHERE t.kind = 'messenger' AND k.company_id = $1",
    )
    .bind(uuid::Uuid::parse_str(&cid).unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(grants, 0, "a code waiting to be used is revoked too");
    let sent = tg_say(&app, &seen, tg_text(upd(33), chat(5), &format!("/start {waiting}"))).await;
    assert!(texts(&sent).contains("invalid or has expired"), "{sent:?}");
    let sent = tg_say(&app, &seen, tg_text(upd(19), chat(1), "hello")).await;
    assert!(texts(&sent).contains("not linked"), "{sent:?}");
    ceo.ok("PUT", &switch, Some(json!({ "enabled": true, "consent": true }))).await;
    let code = link_code(&mut ceo, &base, "telegram").await;
    tg_say(&app, &seen, tg_text(upd(20), chat(1), &format!("/start {code}"))).await;
    assert_eq!(links(&db, &cid).await, 1);
    let v = key_version(&db, &cid).await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": false }))).await;
    assert_eq!(links(&db, &cid).await, 0, "AI off revokes the links too");
    assert_eq!(key_version(&db, &cid).await, v + 1);
    assert_eq!(ceo.ok("GET", &format!("{base}/messengers"), None).await["enabled"], false, "and switches it off");

    // --- Replacing MESSENGER_KEY revokes every link at start-up; the company key rotates at the next
    // owner or admin visit (the server cannot rotate a key it does not hold) --------------------------
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &switch, Some(json!({ "enabled": true, "consent": true }))).await;
    let code = link_code(&mut ceo, &base, "telegram").await;
    tg_say(&app, &seen, tg_text(upd(34), chat(1), &format!("/start {code}"))).await;
    assert_eq!(links(&db, &cid).await, 1);
    // Without MESSENGER_KEY a company cannot add its own bot: the panel says the operator must set it.
    let mut keyless = ceo.clone();
    keyless.app = fiscenvo::app(AppState::new(db.clone(), test_config(url.clone())));
    assert_eq!(keyless.ok("GET", &bots, None).await["server_key"], false);
    let (status, err) = keyless.call("PUT", &format!("{bots}/telegram"), Some(json!({ "token": OWN_TG }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("messenger_key_missing")));
    let mut replaced = test_config(url);
    replaced.messengers = MessengerConfig { key: Some(zeroize::Zeroizing::new([8u8; 32])), ..Default::default() };
    let restarted = AppState::new(db.clone(), replaced);
    assert!(fiscenvo::messengers::revoke_stale_links(&restarted).await.unwrap() >= 1);
    assert_eq!(links(&db, &cid).await, 0, "links of the old key are gone");
    let mut after_restart = ceo.clone();
    after_restart.app = fiscenvo::app(restarted.clone());
    let shown = after_restart.ok("GET", &bots, None).await;
    assert_eq!(shown["whatsapp"]["usable"], false, "a bot of the old key must be entered again: {shown}");
    let flagged = async || -> bool {
        sqlx::query_scalar("SELECT rotate_requested FROM companies WHERE id = $1")
            .bind(uuid::Uuid::parse_str(&cid).unwrap())
            .fetch_one(&db)
            .await
            .unwrap()
    };
    assert!(flagged().await);
    let v = key_version(&db, &cid).await;
    let run = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!((run["rotated"].as_bool(), key_version(&db, &cid).await), (Some(true), v + 1));
    assert!(!flagged().await, "rotated once");
    let run = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert!(run.get("rotated").is_none() && key_version(&db, &cid).await == v + 1, "{run}");
}
