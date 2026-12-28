//! AI phone calls against fakes: Twilio (REST, signed callbacks and a Media Streams client playing the
//! phone line), OpenAI Realtime and Gemini Live. A full call runs tools and leaves a sealed transcript,
//! a summary, a CRM entry and no token behind; the UAE rules, roles, barge-in and the time limit hold.
//! `live_*` tests call the real realtime models (ignored by default).
mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Path;
use axum::extract::ws::{Message as WsMsg, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use common::{Browser, Inbox, fake_smtp, test_config, verify_email};
use fiscenvo::calls::{audio, twilio_signature};
use fiscenvo::config::Config;
use fiscenvo::{AppState, app};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;
use uuid::Uuid;

const PW: &str = "correct horse battery staple";
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
/// "END!": the fake model's last audio chunk. The fake phone line hangs up when it arrives.
const END: &str = "RU5EIQ==";
const PHONE: &str = "+971501234567";
/// The fake Twilio refuses to call this number.
const REFUSED: &str = "+971502220400";
/// Its gateway times out when this number is called: whether it rang is not known.
const TIMED_OUT: &str = "+971502220504";
/// A company's own Twilio account, set in Settings (the operator's is AC0001).
const OWN_SID: &str = concat!("AC", "0123456789abcdef0123456789abcdef");
const OWN_TOKEN: &str = "f00dfeedf00dfeedf00dfeedf00dfeed";
type Seen = Arc<Mutex<Vec<Value>>>;

struct Fakes {
    url: String,
    twilio: Seen,
    model: Seen,
}

fn form(body: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body.as_bytes()).into_owned().collect()
}

fn text(v: Value) -> WsMsg {
    WsMsg::Text(v.to_string().into())
}

/// The OpenAI Realtime side. The goal in the instructions picks the scenario: a full conversation with
/// tools, `[barge-in]` (the caller talks over the assistant), `[pay-link]` (the caller asks for a payment link)
/// or `[silent]` (nothing happens).
async fn openai(mut ws: WebSocket, seen: Seen) {
    let (mut scenario, mut started) = ("full", false);
    let delta = |audio: &str| json!({ "type": "response.output_audio.delta", "delta": audio });
    let said = |t: &str| json!({ "type": "response.output_audio_transcript.done", "transcript": t });
    let call = |name: &str, id: &str, args: Value| json!({ "type": "response.function_call_arguments.done", "name": name, "call_id": id, "arguments": args.to_string() });
    while let Some(Ok(WsMsg::Text(t))) = ws.recv().await {
        let v: Value = serde_json::from_str(&t).unwrap();
        let kind = v["type"].as_str().unwrap_or_default().to_string();
        if kind == "input_audio_buffer.append" && started {
            continue;
        }
        seen.lock().unwrap().push(v.clone());
        let mut out = Vec::new();
        match kind.as_str() {
            "session.update" => {
                let rules = v["session"]["instructions"].as_str().unwrap_or_default();
                scenario = if rules.contains("[barge-in]") {
                    "barge-in"
                } else if rules.contains("[silent]") {
                    "silent"
                } else if rules.contains("[pay-link]") {
                    "pay-link"
                } else {
                    "full"
                };
                out.push(json!({ "type": "session.updated" }));
            }
            "input_audio_buffer.append" => {
                started = true;
                match scenario {
                    "full" => out.extend([
                        json!({ "type": "input_audio_buffer.speech_started" }),
                        json!({ "type": "conversation.item.input_audio_transcription.completed", "transcript": "How much do I owe?" }),
                        json!({ "type": "response.created" }),
                        call("get_account", "c1", json!({})),
                    ]),
                    "pay-link" => out.extend([
                        json!({ "type": "conversation.item.input_audio_transcription.completed", "transcript": "Email me the link" }),
                        json!({ "type": "response.created" }),
                        call("send_payment_link", "p1", json!({ "invoice": "INV-00001" })),
                    ]),
                    "barge-in" => out.extend([
                        json!({ "type": "response.created" }),
                        delta(&B64.encode([0x7fu8; 160])),
                        json!({ "type": "input_audio_buffer.speech_started" }),
                    ]),
                    _ => {}
                }
            }
            "conversation.item.create" => match v["item"]["call_id"].as_str() {
                Some("c1") => out.extend([
                    delta(&B64.encode([0x7fu8; 160])),
                    said("You have one open invoice, INV-00001, for AED 1,050."),
                    call(
                        "record_promise_to_pay",
                        "c2",
                        json!({ "date": "2026-12-20", "amount": "1050", "invoice": "INV-00001" }),
                    ),
                ]),
                Some("c2") => out.push(call("log_outcome", "c3", json!({ "outcome": "promise_to_pay" }))),
                Some("c3") => out.extend([said("Thank you, goodbye."), json!({ "type": "response.done" }), delta(END)]),
                Some("p1") => {
                    out.extend([said("I could not send it."), json!({ "type": "response.done" }), delta(END)])
                }
                _ => {}
            },
            "response.cancel" => out.extend([json!({ "type": "response.done" }), delta(END)]),
            _ => {}
        }
        for o in out {
            // Real APIs announce a function call twice: arguments done, then the output item.
            let again = (o["type"] == "response.function_call_arguments.done").then(|| {
                json!({ "type": "response.output_item.done", "item": { "type": "function_call",
                        "name": o["name"], "call_id": o["call_id"], "arguments": o["arguments"] } })
            });
            for m in std::iter::once(o).chain(again) {
                if ws.send(text(m)).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// The Gemini Live side (binary frames, like the real one): the caller asks, the model reads the
/// account and answers in 24 kHz PCM.
async fn gemini(mut ws: WebSocket, seen: Seen) {
    let mut started = false;
    while let Some(Ok(msg)) = ws.recv().await {
        let t = match msg {
            WsMsg::Text(t) => t.to_string(),
            WsMsg::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
            _ => continue,
        };
        let v: Value = serde_json::from_str(&t).unwrap();
        if v.get("realtimeInput").is_some() && started {
            continue;
        }
        seen.lock().unwrap().push(v.clone());
        let mut out = Vec::new();
        if v.get("setup").is_some() {
            out.push(json!({ "setupComplete": {} }));
        } else if v.get("realtimeInput").is_some() {
            started = true;
            out.push(json!({ "serverContent": { "inputTranscription": { "text": "How much do I owe?" } } }));
            out.push(json!({ "toolCall": { "functionCalls": [{ "id": "g1", "name": "get_account", "args": {} }] } }));
        } else if v.get("toolResponse").is_some() {
            let pcm = audio::pcm_bytes(&[1000i16; 480]); // 20 ms at 24 kHz
            out.push(json!({ "serverContent": {
                "modelTurn": { "parts": [{ "inlineData": { "mimeType": "audio/pcm;rate=24000", "data": B64.encode(pcm) } }] },
                "outputTranscription": { "text": "You owe AED 1,050." } } }));
            out.push(json!({ "serverContent": { "turnComplete": true } }));
        }
        for o in out {
            if ws.send(WsMsg::Binary(o.to_string().into_bytes().into())).await.is_err() {
                return;
            }
        }
    }
}

const SUMMARY: &str = r#"{"outcome":"promise_to_pay","summary":"The customer promised to pay AED 1,050 by 20 December.","next_step":"Check the payment on 20 December."}"#;

async fn fakes() -> Fakes {
    let (twilio, model): (Seen, Seen) = Default::default();
    let (t1, t2, m1, m2, m3, m4, m5) =
        (twilio.clone(), twilio.clone(), model.clone(), model.clone(), model.clone(), model.clone(), model.clone());
    let router = Router::new()
        .route(
            "/2010-04-01/Accounts/{sid}/Calls.json",
            post(move |Path(sid): Path<String>, body: String| {
                let form = form(&body);
                let to = |number: &str| form.iter().any(|(k, v)| k == "To" && v == number);
                let (refused, timed_out) = (to(REFUSED), to(TIMED_OUT));
                t1.lock().unwrap().push(json!({ "create": sid, "form": form }));
                async move {
                    if refused {
                        let e = json!({ "code": 21215, "message": "Account not authorized to call +97150" });
                        return (StatusCode::BAD_REQUEST, Json(e));
                    }
                    if timed_out {
                        return (StatusCode::GATEWAY_TIMEOUT, Json(json!({ "message": "upstream timed out" })));
                    }
                    (StatusCode::OK, Json(json!({ "sid": "CA0001", "status": "queued" })))
                }
            }),
        )
        .route(
            "/2010-04-01/Accounts/{sid}/Calls/{call}",
            post(move |Path((sid, call)): Path<(String, String)>, body: String| {
                t2.lock().unwrap().push(json!({ "update": call, "account": sid, "form": form(&body) }));
                async { Json(json!({ "sid": "CA0001" })) }
            }),
        )
        .route(
            "/2010-04-01/Accounts/{sid}",
            get(|Path(sid): Path<String>, h: HeaderMap| async move {
                let sid = sid.trim_end_matches(".json").to_string();
                let auth = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                let basic = |t: &str| format!("Basic {}", B64.encode(format!("{sid}:{t}")));
                if auth == basic(OWN_TOKEN) || auth == basic("twilio-auth-token") {
                    (StatusCode::OK, Json(json!({ "sid": sid, "status": "active" })))
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Authenticate" })))
                }
            }),
        )
        .route(
            "/v1/realtime",
            get(move |ws: WebSocketUpgrade| async move { ws.on_upgrade(move |s| openai(s, m1)) }),
        )
        .route(
            "/v1/responses",
            post(move |Json(_): Json<Value>| {
                m2.lock().unwrap().push(json!({ "summary": "openai" }));
                async {
                    Json(json!({ "status": "completed", "output": [{ "type": "message", "role": "assistant",
                                 "content": [{ "type": "output_text", "text": SUMMARY }] }] }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(_): Json<Value>| {
                m5.lock().unwrap().push(json!({ "summary": "chat" }));
                async { Json(json!({ "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": SUMMARY } }] })) }
            }),
        )
        .route(
            "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
            get(move |ws: WebSocketUpgrade| async move { ws.on_upgrade(move |s| gemini(s, m3)) }),
        )
        .route(
            "/v1beta/models/{call}",
            post(move |Path(call): Path<String>, Json(_): Json<Value>| {
                m4.lock().unwrap().push(json!({ "summary": call }));
                async {
                    Json(json!({ "candidates": [{ "finishReason": "STOP", "content": { "role": "model", "parts": [{ "text": SUMMARY }] } }] }))
                }
            }),
        )
        .route("/hook", post(|| async { StatusCode::OK }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Fakes { url, twilio, model }
}

/// Serves the app on a real port (the media stream is a WebSocket).
async fn serve(app: &Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = app.clone().into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, svc).await.unwrap() });
    addr
}

/// Plays the phone line of a Media Stream: `connected`, `start` with the token, then 20 ms of silence
/// every 20 ms. Hangs up (`stop`) when the model's last chunk arrives or, for a browser test call, on
/// the assistant's first line. Returns everything the server sent.
async fn phone_line(addr: SocketAddr, path: &str, token: &str, browser: bool) -> Vec<Value> {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{path}")).await.unwrap();
    let msg = |v: Value| Message::Text(v.to_string().into());
    ws.send(msg(json!({ "event": "connected", "protocol": "Call", "version": "1.0.0" }))).await.unwrap();
    let start = json!({ "event": "start", "streamSid": "MZ0001", "start": { "streamSid": "MZ0001", "callSid": "CA0001",
        "customParameters": { "t": token }, "mediaFormat": { "encoding": "audio/x-mulaw", "sampleRate": 8000, "channels": 1 } } });
    ws.send(msg(start)).await.unwrap();
    let silence = B64.encode([0xffu8; 160]);
    let (mut got, mut tick) = (Vec::new(), tokio::time::interval(Duration::from_millis(20)));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        assert!(tokio::time::Instant::now() < deadline, "the call did not end: {got:?}");
        tokio::select! {
            m = ws.next() => match m {
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let done = v["media"]["payload"] == END || (browser && v["event"] == "transcript" && v["who"] == "assistant");
                    got.push(v);
                    if done {
                        let _ = ws.send(msg(json!({ "event": "stop", "streamSid": "MZ0001" }))).await;
                    }
                }
                Some(Ok(_)) => {}
                _ => break,
            },
            _ = tick.tick() => {
                let media = json!({ "event": "media", "streamSid": "MZ0001", "media": { "track": "inbound", "payload": silence } });
                if ws.send(msg(media)).await.is_err() { break; }
            }
        }
    }
    got
}

/// The stream URL and token from the TwiML sent to Twilio.
fn stream_of(twiml: &str) -> (String, String) {
    let attr = |name: &str| {
        let at = twiml.find(&format!("{name}=\"")).unwrap() + name.len() + 2;
        twiml[at..at + twiml[at..].find('"').unwrap()].to_string()
    };
    (attr("url").replace("wss://books.test", ""), attr("value"))
}

fn field(form: &Value, key: &str) -> Vec<String> {
    form.as_array().unwrap().iter().filter(|p| p[0] == key).map(|p| p[1].as_str().unwrap().to_string()).collect()
}

/// Waits for the call's wrap-up to finish: ended, and `call.ended` audited (its last step).
async fn wait_ended(db: &sqlx::PgPool, id: Uuid) {
    // Up to a minute: after a live call the summary and its translation come from a real model.
    for _ in 0..600 {
        let ended: Option<bool> = sqlx::query_scalar(
            "SELECT ended_at IS NOT NULL AND EXISTS (SELECT 1 FROM audit_log WHERE action = 'call.ended' \
             AND details->>'call_id' = $1::text) FROM calls WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(db)
        .await
        .unwrap();
        if ended == Some(true) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("call {id} did not end");
}

async fn token_exists(db: &sqlx::PgPool, token: &str) -> bool {
    let id: Uuid = token.split('.').next().unwrap().parse().unwrap();
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM api_tokens WHERE id = $1)").bind(id).fetch_one(db).await.unwrap()
}

/// A Twilio callback, signed with `token` (None: unsigned) over `signed` (default: Twilio's form, the URL
/// without credentials), with Basic `auth` (`user:key`). Returns the status and any `WWW-Authenticate`.
async fn callback_as(
    app: &Router,
    path: &str,
    params: &[(&str, &str)],
    token: Option<&str>,
    auth: Option<&str>,
    signed: Option<&str>,
) -> (StatusCode, Option<String>) {
    let map: BTreeMap<String, String> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params).finish();
    let mut req = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("x-forwarded-for", common::random_ip());
    if let Some(t) = token {
        let url = signed.map_or_else(|| format!("https://books.test{path}"), str::to_string);
        req = req.header("x-twilio-signature", twilio_signature(t, &url, &map));
    }
    if let Some(a) = auth {
        req = req.header("authorization", format!("Basic {}", B64.encode(a)));
    }
    let res = app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
    let challenge = res.headers().get("www-authenticate").map(|v| v.to_str().unwrap().to_string());
    (res.status(), challenge)
}

async fn callback(app: &Router, path: &str, params: &[(&str, &str)], token: Option<&str>) -> StatusCode {
    callback_as(app, path, params, token, None, None).await.0
}

/// A callback URL Twilio was given: its path and its Basic credentials (`user:key`), which Twilio sends
/// in `Authorization` after a 401.
fn callback_parts(url: &str) -> (String, String) {
    let u = url::Url::parse(url).unwrap();
    assert_eq!(u.query(), None, "no secret in the request line: {url}");
    (u.path().to_string(), format!("{}:{}", u.username(), u.password().unwrap()))
}

/// Twilio's answering-machine verdict for a placed call (`form`: what was sent to Twilio), signed, with
/// the URL's credentials.
async fn amd(app: &Router, form: &Value, answered_by: &str) -> StatusCode {
    let (path, auth) = callback_parts(&field(form, "AsyncAmdStatusCallback")[0]);
    let params = [("CallSid", "CA0001"), ("AnsweredBy", answered_by)];
    callback_as(app, &path, &params, Some("twilio-auth-token"), Some(&auth), None).await.0
}

async fn member(app: &Router, owner: &mut Browser, base: &str, inbox: &Inbox, role: &str) -> Browser {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("{role}-{run}@falcon.ae");
    let invite = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register(role, &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    b
}

struct Setup {
    db: sqlx::PgPool,
    app: Router,
    addr: SocketAddr,
    fakes: Fakes,
    ceo: Browser,
    base: String,
    customer: String,
    inbox: Inbox,
    cfg: Config,
}

async fn setup(tweak: impl FnOnce(&mut Config)) -> Option<Setup> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let fakes = fakes().await;
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    cfg.ai_openai_url = fakes.url.clone();
    cfg.ai_google_url = fakes.url.clone();
    cfg.ai_xai_url = fakes.url.clone();
    cfg.calls.twilio = Some(fiscenvo::calls::Twilio {
        sid: "AC0001".into(),
        token: "twilio-auth-token".into(),
        from: vec!["+97140000000".into()],
    });
    cfg.calls.api = fakes.url.clone();
    tweak(&mut cfg);
    let app = app(AppState::new(db.clone(), cfg.clone()));
    let addr = serve(&app).await;
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("calls-{run}@falcon.ae"), PW).await;
    verify_email(&mut ceo, &inbox, &format!("calls-{run}@falcon.ae")).await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "Sheikh Zayed Road", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC",
                         "trn": "100765432100003", "phone": "+971 50 123 4567", "email": "ap@oasis.ae",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-10-01", "due_date": "2026-10-31",
                         "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "1000", "tax_category": "S" }] })),
        )
        .await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "openai", "api_key": "sk-test", "consent": true })))
        .await;
    Some(Setup { db, app, addr, fakes, ceo, base, customer, inbox, cfg })
}

fn take(seen: &Seen) -> Vec<Value> {
    std::mem::take(&mut *seen.lock().unwrap())
}

#[tokio::test]
async fn a_phone_call_runs_tools_and_leaves_a_sealed_record() {
    let Some(mut s) = setup(|_| {}).await else { return };
    let (base, customer) = (s.base.clone(), s.customer.clone());
    let hook = s
        .ceo
        .ok(
            "POST",
            &format!("{base}/webhooks"),
            Some(json!({ "url": format!("{}/hook", s.fakes.url), "events": ["call.ended"] })),
        )
        .await["endpoint"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Place the call: Twilio gets the number, inline TwiML with the stream and its token, callbacks, AMD.
    let goal = "Remind them of the overdue invoice and agree a payment date";
    let id =
        s.ceo.ok("POST", &format!("{base}/calls"), Some(json!({ "customer_id": customer, "goal": goal }))).await["id"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap();
    let created = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(created["create"], "AC0001");
    let f = &created["form"];
    assert_eq!((field(f, "To"), field(f, "From")), (vec![PHONE.to_string()], vec!["+97140000000".to_string()]));
    let (status_cb, auth) = callback_parts(&field(f, "StatusCallback")[0]);
    assert_eq!(status_cb, format!("/api/calls/status/{id}"));
    assert!(auth.starts_with("calls:") && auth.len() == 6 + 64, "the call's key as the Basic password: {auth}");
    assert_eq!(field(f, "MachineDetection"), vec!["Enable"]);
    assert_eq!(field(f, "StatusCallbackEvent").len(), 4);
    let twiml = &field(f, "Twiml")[0];
    assert!(twiml.contains(&format!("<Stream url=\"wss://books.test/api/calls/stream/{id}\">")), "{twiml}");
    let (path, token) = stream_of(twiml);
    assert!(token_exists(&s.db, &token).await);
    let listed = s.ceo.ok("GET", &format!("{base}/calls?customer_id={customer}"), None).await;
    assert_eq!((listed[0]["status"].as_str(), listed[0]["provider"].as_str()), (Some("ringing"), Some("twilio")));

    // A stream with a wrong token is refused and does not start the call.
    let got = phone_line(s.addr, &path, &format!("{}.AAAA", token.split('.').next().unwrap()), false).await;
    assert!(got.iter().all(|v| v["event"] != "media"), "{got:?}");

    // The conversation: a person answers, asks, the model reads the account, records a promise, logs the outcome.
    assert_eq!(amd(&s.app, f, "human").await, StatusCode::NO_CONTENT);
    let got = phone_line(s.addr, &path, &token, false).await;
    assert!(got.iter().any(|v| v["event"] == "media" && v["streamSid"] == "MZ0001" && v["media"]["payload"] != END));
    wait_ended(&s.db, id).await;
    let model = take(&s.fakes.model);
    let session = &model[0]["session"];
    assert_eq!(session["audio"]["input"]["format"]["type"], "audio/pcmu", "telephone audio goes through unchanged");
    let rules = session["instructions"].as_str().unwrap();
    assert!(rules.contains("AI assistant") && rules.contains("Falcon Trading") && rules.contains(goal), "{rules}");
    let tools: Vec<&str> = session["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(tools.contains(&"get_account") && !tools.iter().any(|t| t.contains("issue") || t.contains("delete")));
    let output = |id: &str| {
        model
            .iter()
            .find(|v| v["item"]["call_id"] == id)
            .map(|v| v["item"]["output"].as_str().unwrap().to_string())
            .unwrap()
    };
    let account = output("c1");
    assert!(account.contains("INV-00001") && account.contains("1050.00"), "{account}");
    assert!(output("c2").contains("recorded"), "{}", output("c2"));
    assert!(model.iter().any(|v| v["summary"] == "openai"), "the summary comes from the company's model");

    // The record: transcript and summary sealed, outcome stored, token gone, a CRM entry and a task.
    let row = sqlx::query_as::<_, (String, Option<String>, Option<Uuid>, Vec<u8>)>(
        "SELECT status, outcome, token_id, transcript_enc FROM calls WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&s.db)
    .await
    .unwrap();
    assert_eq!((row.0.as_str(), row.1.as_deref(), row.2), ("completed", Some("promise_to_pay"), None));
    assert!(!String::from_utf8_lossy(&row.3).contains("owe"), "the transcript is sealed");
    assert!(!token_exists(&s.db, &token).await, "the call token is deleted after the call");
    let detail = s.ceo.ok("GET", &format!("{base}/calls/{id}"), None).await;
    assert_eq!(detail["transcript"][0], json!({ "who": "customer", "text": "How much do I owe?" }));
    assert_eq!(detail["transcript"][1]["who"], "assistant");
    assert!(detail["summary"].as_str().unwrap().contains("promised to pay"), "{detail}");
    assert_eq!(detail["promised_date"], "2026-12-20", "the agreed date, for the campaign's follow-up");
    assert_eq!((detail["phone"].as_str(), detail["outcome"].as_str()), (Some(PHONE), Some("promise_to_pay")));
    let timeline = s.ceo.ok("GET", &format!("{base}/customers/{customer}/timeline"), None).await;
    let notes: Vec<String> = timeline
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "call")
        .map(|e| e["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(notes.iter().any(|n| n.starts_with("AI call: promise to pay")), "{timeline}");
    assert!(notes.iter().any(|n| n.contains("Promise to pay AED 1050")), "{timeline}");
    let tasks = s.ceo.ok("GET", &format!("{base}/crm/tasks"), None).await;
    assert!(tasks.to_string().contains("Check payment promised for INV-00001"), "{tasks}");
    let audit: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, details::text FROM audit_log WHERE action LIKE 'call.%' AND details->>'call_id' = $1 ORDER BY id",
    )
    .bind(id.to_string())
    .fetch_all(&s.db)
    .await
    .unwrap();
    assert_eq!(audit.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), ["call.placed", "call.ended"]);
    assert!(audit.iter().all(|a| !a.1.contains("501234567") && !a.1.contains("owe")), "{audit:?}");
    let event: String =
        sqlx::query_scalar("SELECT data::text FROM webhook_events WHERE type = 'call.ended' AND data->>'id' = $1")
            .bind(id.to_string())
            .fetch_one(&s.db)
            .await
            .unwrap();
    assert!(event.contains("promise_to_pay") && !event.contains("501234567"), "{event}");
    // The stream of an ended call cannot be reopened.
    let got = phone_line(s.addr, &path, &token, false).await;
    assert!(got.is_empty(), "{got:?}");

    // UAE rules: one call per number per day, the do-not-call list, E.164.
    let again = json!({ "customer_id": customer, "goal": goal });
    let (status, err) = s.ceo.call("POST", &format!("{base}/calls"), Some(again)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("attempt_limit")));
    s.ceo.ok("POST", &format!("{base}/do-not-call"), Some(json!({ "phone": "+971 50 999 0000" }))).await;
    let blocked = json!({ "customer_id": customer, "goal": goal, "phone": "00971509990000" });
    let (status, err) = s.ceo.call("POST", &format!("{base}/calls"), Some(blocked)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("do_not_call")));
    let dnc = s.ceo.ok("GET", &format!("{base}/do-not-call"), None).await;
    assert_eq!(dnc[0]["phone"], "+971509990000");
    let (status, err) = s
        .ceo
        .call(
            "POST",
            &format!("{base}/calls"),
            Some(json!({ "customer_id": customer, "goal": goal, "phone": "050 1" })),
        )
        .await;
    assert_eq!((status, err["fields"]["phone"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_phone")));

    // Roles: a viewer cannot call, an accountant can.
    let mut viewer = member(&s.app, &mut s.ceo, &base, &s.inbox, "viewer").await;
    let other = json!({ "customer_id": customer, "goal": goal, "phone": "+971 50 111 2222" });
    let (status, _) = viewer.call("POST", &format!("{base}/calls"), Some(other.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = viewer.call("POST", &format!("{base}/calls/test"), Some(other.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = viewer.call("GET", &format!("{base}/calls/{id}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "transcripts are for accountants and up");
    let mut accountant = member(&s.app, &mut s.ceo, &base, &s.inbox, "accountant").await;
    let second = accountant.ok("POST", &format!("{base}/calls"), Some(other)).await["id"].as_str().unwrap().to_string();
    let placed2 = take(&s.fakes.twilio).remove(0);
    let (_, token2) = stream_of(&field(&placed2["form"], "Twiml")[0]);

    // Signed status callbacks: unsigned or wrongly signed ones are refused; no answer ends the call.
    // On the operator's account with no voicemail nothing is sealed under the call's key: the signature
    // alone checks the callback.
    let (status_path, _) = callback_parts(&field(&placed2["form"], "StatusCallback")[0]);
    let params = [("CallSid", "CA0001"), ("CallStatus", "no-answer"), ("AccountSid", "AC0001")];
    assert_eq!(callback(&s.app, &status_path, &params, None).await, StatusCode::FORBIDDEN);
    assert_eq!(callback(&s.app, &status_path, &params, Some("wrong-token")).await, StatusCode::FORBIDDEN);
    let forged = [("CallSid", "CA0001"), ("CallStatus", "completed"), ("AccountSid", "AC0001")];
    let sig_for_other = {
        let map: BTreeMap<String, String> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        twilio_signature("twilio-auth-token", &format!("https://books.test{status_path}"), &map)
    };
    let req = Request::builder()
        .method("POST")
        .uri(&status_path)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("x-twilio-signature", sig_for_other)
        .body(Body::from(url::form_urlencoded::Serializer::new(String::new()).extend_pairs(forged).finish()))
        .unwrap();
    assert_eq!(
        s.app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN,
        "the signature covers the fields"
    );
    assert_eq!(callback(&s.app, &status_path, &params, Some("twilio-auth-token")).await, StatusCode::NO_CONTENT);
    let d = s.ceo.ok("GET", &format!("{base}/calls/{second}"), None).await;
    assert_eq!((d["status"].as_str(), d["outcome"].as_str()), (Some("no_answer"), Some("no_answer")));
    assert!(!token_exists(&s.db, &token2).await);
    // An unanswered call ends once: a repeated callback records nothing more.
    assert_eq!(callback(&s.app, &status_path, &params, Some("twilio-auth-token")).await, StatusCode::NO_CONTENT);
    let ended: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_log WHERE action = 'call.ended' AND details->>'call_id' = $1 \
         UNION ALL SELECT type FROM webhook_events WHERE type = 'call.ended' AND data->>'id' = $1",
    )
    .bind(&second)
    .fetch_all(&s.db)
    .await
    .unwrap();
    assert_eq!(ended, ["call.ended", "call.ended"], "one audit entry and one webhook event");
    // Its delivery would outlive this test's fake receiver (other tests deliver everything due).
    s.ceo.ok("DELETE", &format!("{base}/webhooks/{hook}"), None).await;

    // Answering machine: the prepared voicemail is left after the beep.
    let vm = json!({ "customer_id": customer, "goal": goal, "phone": "+971 50 333 4444",
                     "voicemail": "Please call Falcon Trading back about invoice INV-00001." });
    let third = s.ceo.ok("POST", &format!("{base}/calls"), Some(vm)).await["id"].as_str().unwrap().to_string();
    let placed = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(field(&placed["form"], "MachineDetection"), vec!["DetectMessageEnd"]);
    let stored: Vec<u8> = sqlx::query_scalar("SELECT voicemail FROM calls WHERE id = $1::uuid")
        .bind(&third)
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&stored).contains("INV-00001"), "the voicemail is sealed");
    let machine = [("CallSid", "CA0001"), ("AnsweredBy", "machine_end_beep")];
    let (amd_path, amd_auth) = callback_parts(&field(&placed["form"], "AsyncAmdStatusCallback")[0]);
    let asked = callback_as(&s.app, &amd_path, &machine, Some("twilio-auth-token"), None, None).await;
    assert_eq!(asked.0, StatusCode::UNAUTHORIZED, "a voicemail waits: Twilio is asked for the URL's credentials");
    let unsigned = callback_as(&s.app, &amd_path, &machine, None, Some(&amd_auth), None).await;
    assert_eq!(unsigned.0, StatusCode::FORBIDDEN);
    assert!(take(&s.fakes.twilio).is_empty());
    assert_eq!(amd(&s.app, &placed["form"], "machine_end_beep").await, StatusCode::NO_CONTENT);
    let update = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(update["update"], "CA0001.json");
    let say = &field(&update["form"], "Twiml")[0];
    assert!(say.contains("<Say>Please call Falcon Trading back") && say.contains("<Hangup/>"), "{say}");

    // Providers without a realtime voice model are refused.
    s.ceo
        .ok(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "anthropic", "api_key": "sk-ant-test", "consent": true })),
        )
        .await;
    let (status, err) = s
        .ceo
        .call(
            "POST",
            &format!("{base}/calls"),
            Some(json!({ "customer_id": customer, "goal": goal, "phone": "+971 50 555 6666" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("realtime_unsupported")));
}

/// The provider refuses to place a call, twice on one day: the number never rang, so its one attempt a day and two a week
/// are still there. A call that was placed uses them up.
#[tokio::test]
async fn a_call_the_provider_refused_is_no_attempt() {
    let Some(mut s) = setup(|_| {}).await else { return };
    let path = format!("{}/calls", s.base);
    let call = json!({ "customer_id": s.customer, "goal": "Say hello", "phone": REFUSED });
    for _ in 0..3 {
        let (status, err) = s.ceo.call("POST", &path, Some(call.clone())).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("telephony_failed")), "{err}");
    }
    // As placed after all, or without the provider's answer: the phone may have rung.
    let company: Uuid = s.base.rsplit('/').next().unwrap().parse().unwrap();
    let done = sqlx::query(
        "UPDATE calls SET provider_ref = 'unanswered' WHERE id = (SELECT max(id::text)::uuid FROM calls WHERE company_id = $1)",
    )
    .bind(company)
    .execute(&s.db)
    .await
    .unwrap();
    assert_eq!(done.rows_affected(), 1);
    let (status, err) = s.ceo.call("POST", &path, Some(call)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("attempt_limit")), "{err}");
}

/// A gateway's 504 says nothing about the call Twilio may have taken: it counts, and is not placed a second time at once.
#[tokio::test]
async fn a_call_behind_a_gateway_error_is_an_attempt() {
    let Some(mut s) = setup(|_| {}).await else { return };
    let path = format!("{}/calls", s.base);
    let call = json!({ "customer_id": s.customer, "goal": "Say hello", "phone": TIMED_OUT });
    let (status, err) = s.ceo.call("POST", &path, Some(call.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("telephony_unavailable")), "{err}");
    let (status, err) = s.ceo.call("POST", &path, Some(call)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("attempt_limit")), "{err}");
}

/// An accountant whose sales access is `sales` (CRM stays full).
async fn sales_member(s: &mut Setup, sales: &str) -> Browser {
    let mut b = member(&s.app, &mut s.ceo, &s.base, &s.inbox, "accountant").await;
    let id = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    s.ceo.ok("PUT", &format!("{}/members/{id}/access", s.base), Some(json!({ "access": { "sales": sales } }))).await;
    b
}

/// Calls read the customer's open invoices and send payment links for them: a member restricted in sales neither
/// calls nor reads a call, and one who only views sales gets no payment link from the assistant.
#[tokio::test]
async fn calls_and_campaigns_need_the_sales_area() {
    let Some(mut s) = setup(|c| c.calls.twilio = None).await else { return };
    let (base, customer) = (s.base.clone(), s.customer.clone());
    let goal = json!({ "customer_id": customer, "goal": "[pay-link] Send the payment link" });
    let test = s.ceo.ok("POST", &format!("{base}/calls/test"), Some(goal.clone())).await;
    let owners = test["id"].as_str().unwrap().to_string();

    let mut crm_only = sales_member(&mut s, "none").await;
    for (method, path, body) in [
        ("POST", format!("{base}/calls/test"), Some(goal.clone())),
        ("POST", format!("{base}/calls"), Some(json!({ "customer_id": customer, "goal": "Hi", "phone": PHONE }))),
        ("GET", format!("{base}/calls?customer_id={customer}"), None),
        ("GET", format!("{base}/calls/{owners}"), None),
        ("GET", format!("{base}/outreach/campaigns"), None),
        ("POST", format!("{base}/outreach/campaigns"), Some(json!({ "name": "Overdue", "goal": "collect_overdue" }))),
        ("GET", format!("{base}/outreach/approvals"), None),
    ] {
        let (status, err) = crm_only.call(method, &path, body).await;
        assert_eq!(
            (status, err["error"].as_str()),
            (StatusCode::FORBIDDEN, Some("area_restricted")),
            "{method} {path}"
        );
    }
    // The do-not-call list holds no sales records.
    crm_only.ok("GET", &format!("{base}/do-not-call"), None).await;

    // A view of sales: the assistant reads the account but makes no payment link.
    let mut viewer = sales_member(&mut s, "view").await;
    let test = viewer.ok("POST", &format!("{base}/calls/test"), Some(goal)).await;
    let id: Uuid = test["id"].as_str().unwrap().parse().unwrap();
    phone_line(s.addr, test["stream"].as_str().unwrap(), test["token"].as_str().unwrap(), true).await;
    wait_ended(&s.db, id).await;
    let model = take(&s.fakes.model);
    let output = model
        .iter()
        .find(|v| v["item"]["type"] == "function_call_output" && v["item"]["call_id"] == "p1")
        .unwrap_or_else(|| panic!("no tool output: {model:?}"));
    let output: Value = serde_json::from_str(output["item"]["output"].as_str().unwrap()).unwrap();
    assert!(output["error"].as_str().unwrap().contains("restricted"), "{output}");
}

#[tokio::test]
async fn barge_in_quiet_hours_and_the_time_limit() {
    // Outside calling hours nothing is dialled.
    let Some(mut s) = setup(|c| c.calls.hours = (0, 0)).await else { return };
    let goal = json!({ "customer_id": s.customer, "goal": "Say hello" });
    let (status, err) = s.ceo.call("POST", &format!("{}/calls", s.base), Some(goal)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("quiet_hours")));
    assert!(take(&s.fakes.twilio).is_empty());

    // Barge-in: the caller talks over the assistant, whose audio is cleared and response cancelled.
    let Some(mut s) = setup(|_| {}).await else { return };
    let goal = json!({ "customer_id": s.customer, "goal": "[barge-in] Say hello" });
    let id: Uuid =
        s.ceo.ok("POST", &format!("{}/calls", s.base), Some(goal)).await["id"].as_str().unwrap().parse().unwrap();
    let placed = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(amd(&s.app, &placed["form"], "human").await, StatusCode::NO_CONTENT);
    let (path, token) = stream_of(&field(&placed["form"], "Twiml")[0]);
    let got = phone_line(s.addr, &path, &token, false).await;
    let first_clear = got.iter().position(|v| v["event"] == "clear").expect("audio cleared");
    assert!(got[..first_clear].iter().any(|v| v["event"] == "media"), "{got:?}");
    assert_eq!(got[first_clear]["streamSid"], "MZ0001");
    wait_ended(&s.db, id).await;
    assert!(take(&s.fakes.model).iter().any(|v| v["type"] == "response.cancel"), "the response is cancelled");

    // The time limit ends a call where nothing happens (and Twilio is told to hang up).
    let Some(mut s) = setup(|c| c.calls.max_seconds = 2).await else { return };
    let goal = json!({ "customer_id": s.customer, "goal": "[silent] Say hello" });
    let id: Uuid =
        s.ceo.ok("POST", &format!("{}/calls", s.base), Some(goal)).await["id"].as_str().unwrap().parse().unwrap();
    let created = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(field(&created["form"], "TimeLimit"), vec!["2"]);
    let (path, token) = stream_of(&field(&created["form"], "Twiml")[0]);
    let started = std::time::Instant::now();
    phone_line(s.addr, &path, &token, false).await;
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(2) && took < Duration::from_secs(6), "{took:?}");
    wait_ended(&s.db, id).await;
    let d = s.ceo.ok("GET", &format!("{}/calls/{id}", s.base), None).await;
    assert_eq!((d["status"].as_str(), d["outcome"].as_str()), (Some("completed"), Some("no_conversation")));
    assert!(!token_exists(&s.db, &token).await);
    assert!(take(&s.fakes.twilio).iter().any(|v| field(&v["form"], "Status") == ["completed"]), "hung up");
    let model = take(&s.fakes.model);
    assert!(
        !model.iter().any(|v| v["type"] == "input_audio_buffer.append" || v["type"] == "response.create"),
        "before answering-machine detection says a person answered, the model hears and says nothing: {model:?}"
    );
}

#[tokio::test]
async fn contact_restrictions_and_one_attempt_at_a_time() {
    let Some(s) = setup(|_| {}).await else { return };
    let (base, customer) = (s.base.clone(), s.customer.clone());
    let company: Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let customer_id: Uuid = customer.parse().unwrap();
    let call = |phone: &str| json!({ "customer_id": customer, "goal": "Say hello", "phone": phone });

    // The customer's contact restrictions stop every call, a manual one included.
    let flags = [
        ("do_not_contact", "do_not_contact"),
        ("dncr", "dncr"),
        ("call_rejected", "call_rejected"),
        ("email_opt_out", "opted_out"),
    ];
    for (flag, code) in flags {
        sqlx::query(
            "INSERT INTO outreach_contacts (company_id, customer_id, do_not_contact, dncr, call_rejected, email_opt_out) \
             VALUES ($1, $2, $3 = 'do_not_contact', $3 = 'dncr', $3 = 'call_rejected', $3 = 'email_opt_out') \
             ON CONFLICT (company_id, customer_id) DO UPDATE SET do_not_contact = EXCLUDED.do_not_contact, \
             dncr = EXCLUDED.dncr, call_rejected = EXCLUDED.call_rejected, email_opt_out = EXCLUDED.email_opt_out",
        )
        .bind(company)
        .bind(customer_id)
        .bind(flag)
        .execute(&s.db)
        .await
        .unwrap();
        let (status, err) = s.ceo.clone().call("POST", &format!("{base}/calls"), Some(call("+971 50 777 0000"))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some(code)), "{flag}");
    }
    assert!(take(&s.fakes.twilio).is_empty(), "nothing was dialled");
    sqlx::query("DELETE FROM outreach_contacts WHERE company_id = $1").bind(company).execute(&s.db).await.unwrap();

    // Two requests for one number at once: the attempt limit (one a day) lets exactly one through.
    let (mut a, mut b) = (s.ceo.clone(), s.ceo.clone());
    let path = format!("{base}/calls");
    let (one, two) = tokio::join!(
        a.call("POST", &path, Some(call("+971 50 888 0000"))),
        b.call("POST", &path, Some(call("00971508880000")))
    );
    let mut codes = [one.0.as_u16(), two.0.as_u16()];
    codes.sort();
    assert_eq!(codes, [201, 409], "{one:?} {two:?}");
    assert_eq!(take(&s.fakes.twilio).len(), 1, "one call dialled");

    // The rules run on the locked transaction, not on a second connection: one connection is enough.
    let small = fiscenvo::db::connect_with(&std::env::var("DATABASE_URL_TEST").unwrap(), 1).await.unwrap();
    let small = app(AppState::new(small, s.cfg.clone()));
    let (mut a, mut b) = (s.ceo.clone(), s.ceo.clone());
    (a.app, b.app) = (small.clone(), small);
    let (one, two) = tokio::join!(
        a.call("POST", &path, Some(call("+971 50 999 0000"))),
        b.call("POST", &path, Some(call("+971509990000")))
    );
    let mut codes = [one.0.as_u16(), two.0.as_u16()];
    codes.sort();
    assert_eq!(codes, [201, 409], "{one:?} {two:?}");
}

#[tokio::test]
async fn a_browser_test_call_with_gemini_live() {
    let Some(mut s) = setup(|c| c.calls.twilio = None).await else { return };
    let base = s.base.clone();
    s.ceo
        .ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "google", "api_key": "g-key", "consent": true })))
        .await;
    let info = s.ceo.ok("GET", &format!("{base}/calls/info"), None).await;
    assert_eq!((info["phone"].as_bool(), info["realtime"].as_bool()), (Some(false), Some(true)));
    assert!(info["languages"].as_array().unwrap().len() > 70, "Gemini 3.8 Live holds calls in ~80 languages");
    let (status, err) = s
        .ceo
        .call("POST", &format!("{base}/calls"), Some(json!({ "customer_id": s.customer, "goal": "Say hello" })))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("calls_not_configured")));

    let test = s
        .ceo
        .ok(
            "POST",
            &format!("{base}/calls/test"),
            Some(json!({ "customer_id": s.customer, "goal": "Ask about the balance" })),
        )
        .await;
    let (id, token) =
        (test["id"].as_str().unwrap().parse::<Uuid>().unwrap(), test["token"].as_str().unwrap().to_string());
    let got = phone_line(s.addr, test["stream"].as_str().unwrap(), &token, true).await;
    // Model audio: 24 kHz PCM becomes 8 kHz µ-law (480 samples → 160 bytes).
    let media: Vec<Vec<u8>> = got
        .iter()
        .filter(|v| v["event"] == "media")
        .map(|v| B64.decode(v["media"]["payload"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(media.len(), 1, "{got:?}");
    assert_eq!(media[0].len(), 160);
    assert!(media[0].iter().all(|&u| (audio::ulaw_to_pcm(u) - 1000).abs() < 70), "{:?}", &media[0][..8]);
    let lines: Vec<(&str, &str)> = got
        .iter()
        .filter(|v| v["event"] == "transcript")
        .map(|v| (v["who"].as_str().unwrap(), v["text"].as_str().unwrap()))
        .collect();
    assert_eq!(lines, [("customer", "How much do I owe?"), ("assistant", "You owe AED 1,050.")]);
    assert!(got.iter().any(|v| v["event"] == "tool" && v["name"] == "get_account"), "the browser sees the tool");
    wait_ended(&s.db, id).await;

    let model = take(&s.fakes.model);
    let setup = &model[0]["setup"];
    assert_eq!(setup["model"], "models/gemini-3.8-live");
    assert_eq!(setup["generationConfig"]["responseModalities"], json!(["AUDIO"]));
    assert!(setup["tools"][0]["functionDeclarations"].as_array().unwrap().iter().any(|d| d["name"] == "get_account"));
    // Caller audio: 8 kHz µ-law becomes 16 kHz PCM (160 bytes → 320 samples → 640 bytes).
    let input = &model[1]["realtimeInput"]["audio"];
    assert_eq!(input["mimeType"], "audio/pcm;rate=16000");
    assert_eq!(B64.decode(input["data"].as_str().unwrap()).unwrap().len(), 640);
    let response = &model[2]["toolResponse"]["functionResponses"][0];
    assert_eq!((response["id"].as_str(), response["name"].as_str()), (Some("g1"), Some("get_account")));
    assert!(response["response"].to_string().contains("INV-00001"));
    assert!(model.iter().any(|v| v["summary"].as_str().is_some_and(|c| c.ends_with(":generateContent"))));

    let d = s.ceo.ok("GET", &format!("{base}/calls/{id}"), None).await;
    assert_eq!((d["provider"].as_str(), d["status"].as_str()), (Some("browser"), Some("completed")));
    assert!(d["summary"].as_str().unwrap().contains("promised"));
    assert!(!token_exists(&s.db, &token).await);
    let timeline = s.ceo.ok("GET", &format!("{base}/customers/{}/timeline", s.customer), None).await;
    assert!(!timeline.to_string().contains("AI call"), "a test call stays off the customer's timeline");
}

#[tokio::test]
async fn a_browser_test_call_with_grok_voice() {
    let Some(mut s) = setup(|c| c.calls.twilio = None).await else { return };
    let base = s.base.clone();
    s.ceo
        .ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "xai", "api_key": "xai-key", "consent": true })))
        .await;
    let info = s.ceo.ok("GET", &format!("{base}/calls/info"), None).await;
    assert_eq!(info["realtime"], true);
    // Grok Voice's documented languages: Russian yes, Tamil no.
    let langs = info["languages"].as_array().unwrap();
    assert!(langs.contains(&json!("ru")) && !langs.contains(&json!("ta")), "{langs:?}");
    let tamil = json!({ "customer_id": s.customer, "goal": "Ask about the balance", "language": "ta" });
    let (status, err) = s.ceo.call("POST", &format!("{base}/calls/test"), Some(tamil)).await;
    assert_eq!((status, err["fields"]["language"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("unsupported")));
    let russian =
        json!({ "customer_id": s.customer, "goal": "Ask about the balance", "language": "ru", "ui_language": "ru" });
    let test = s.ceo.ok("POST", &format!("{base}/calls/test"), Some(russian)).await;
    let (id, token) =
        (test["id"].as_str().unwrap().parse::<Uuid>().unwrap(), test["token"].as_str().unwrap().to_string());
    let got = phone_line(s.addr, test["stream"].as_str().unwrap(), &token, true).await;
    // µ-law passes through unchanged, as with OpenAI.
    assert!(got.iter().any(|v| v["event"] == "media" && v["media"]["payload"] == B64.encode([0x7fu8; 160])), "{got:?}");
    assert!(got.iter().any(|v| v["event"] == "tool" && v["name"] == "get_account"));
    wait_ended(&s.db, id).await;

    let model = take(&s.fakes.model);
    let session = &model[0]["session"];
    assert!(
        session["instructions"].as_str().unwrap().contains("Start in Russian"),
        "the chosen language opens the call"
    );
    assert_eq!(
        (session["voice"].as_str(), session["turn_detection"]["type"].as_str()),
        (Some("eve"), Some("server_vad"))
    );
    assert_eq!(session["audio"]["input"]["format"]["type"], "audio/pcmu");
    assert_eq!(session["audio"]["output"]["format"]["type"], "audio/pcmu");
    assert_eq!(session["audio"]["input"]["transcription"]["model"], "grok-transcribe");
    assert!(session["tools"].as_array().unwrap().iter().any(|t| t["name"] == "get_account"));
    // The call was announced twice and ran once.
    let outputs =
        model.iter().filter(|v| v["item"]["type"] == "function_call_output" && v["item"]["call_id"] == "c1").count();
    assert_eq!(outputs, 1, "{model:?}");
    assert!(model.iter().any(|v| v["summary"] == "chat"), "the summary uses xAI chat completions");
    let d = s.ceo.ok("GET", &format!("{base}/calls/{id}"), None).await;
    assert_eq!((d["provider"].as_str(), d["status"].as_str()), (Some("browser"), Some("completed")));
    assert!(d["summary"].as_str().unwrap().contains("promised"));
}

// ---------------------------------------------------------------------------
// Live: the real realtime models, with a synthesised customer voice
// ---------------------------------------------------------------------------

/// AED 1,050 in any way a voice model may write it.
fn says_amount(t: &str) -> bool {
    let t = t.to_lowercase();
    t.contains("1,050")
        || t.contains("1050")
        || t.contains("1 050")
        || t.contains("thousand")
        || t.contains("ألف")
        || t.contains("тысяч")
}

/// A simulated phone call against the real OpenAI Realtime, Grok Voice and Gemini Live models. The customer's
/// question is synthesised with Gemini TTS, converted to 8 kHz µ-law and played into the media stream;
/// the test checks that the model read the account (a tool call), spoke, and left a transcript.
///
/// ```sh
/// LIVE_OPENAI_KEY=… LIVE_XAI_KEY=… LIVE_GOOGLE_KEY=… DATABASE_URL_TEST=… cargo test --test calls live_ -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "calls real realtime models: set LIVE_OPENAI_KEY and/or LIVE_GOOGLE_KEY (and LIVE_GOOGLE_KEY for the voice)"]
async fn live_simulated_call() {
    let google = std::env::var("LIVE_GOOGLE_KEY").ok();
    let openai = std::env::var("LIVE_OPENAI_KEY").ok();
    let Some(google) = google else {
        eprintln!("LIVE_GOOGLE_KEY is required (the customer's voice is synthesised with Gemini TTS)");
        return;
    };
    let Some(mut s) = setup(|c| {
        c.ai_openai_url = "https://api.openai.com".into();
        c.ai_google_url = "https://generativelanguage.googleapis.com".into();
        c.ai_xai_url = "https://api.x.ai".into();
    })
    .await
    else {
        return;
    };
    let base = s.base.clone();
    // The customer's voice: Gemini TTS (24 kHz PCM) → 8 kHz µ-law, as a phone line would carry it.
    s.ceo
        .ok(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "google", "api_key": google, "consent": true,
                         "voice": { "input": "google", "output": "google" } })),
        )
        .await;
    // The customer asks for Russian: the assistant switches and answers in Russian.
    let question =
        "Hello, this is Oasis Retail. Do you speak Russian? How much do we owe you right now, and which invoice is it?";
    let spoken =
        s.ceo.ok("POST", &format!("{base}/voice/speak"), Some(json!({ "text": question, "language": "en" }))).await;
    // A data URL ("data:audio/wav;base64,…"): decode the part after the comma.
    let data_url = spoken["audio"].as_str().unwrap();
    let wav = B64.decode(data_url.split_once(',').map_or(data_url, |(_, b)| b)).unwrap();
    let rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
    let pcm = audio::pcm_from_bytes(&wav[44..]);
    let mut voice = audio::encode(&audio::resample(&pcm, rate, 8000));
    voice.extend([0xffu8; 8000 * 2]); // two seconds of silence so the model hears the end of the turn

    let mut engines = vec![("google", google.clone())];
    if let Some(k) = openai {
        engines.insert(0, ("openai", k));
    }
    if let Ok(k) = std::env::var("LIVE_XAI_KEY") {
        engines.insert(0, ("xai", k));
    }
    let mut all_ok = true;
    for (provider, key) in engines {
        s.ceo
            .ok(
                "PUT",
                &format!("{base}/ai"),
                Some(json!({ "provider": provider, "api_key": key, "consent": true,
                             "voice": { "input": "auto", "output": "browser" } })),
            )
            .await;
        let test = s
            .ceo
            .ok(
                "POST",
                &format!("{base}/calls/test"),
                Some(json!({ "customer_id": s.customer, "goal": "Answer the customer's questions about their account",
                             "ui_language": "ru" })),
            )
            .await;
        let id: Uuid = test["id"].as_str().unwrap().parse().unwrap();
        let (mut ws, _) =
            tokio_tungstenite::connect_async(format!("ws://{}{}", s.addr, test["stream"].as_str().unwrap()))
                .await
                .unwrap();
        let msg = |v: Value| Message::Text(v.to_string().into());
        let start = json!({ "event": "start", "start": { "streamSid": "MZ-live", "customParameters": { "t": test["token"] } } });
        ws.send(msg(start)).await.unwrap();
        let began = std::time::Instant::now();
        let (mut sent, mut first_audio, mut heard, mut tools) = (0usize, None, 0usize, Vec::new());
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        // Wait a moment for the session, then speak; keep the line open with silence afterwards.
        let speak_at = Duration::from_millis(1500);
        let mut spoke_at = None;
        loop {
            if began.elapsed() > Duration::from_secs(45) {
                break;
            }
            tokio::select! {
                m = ws.next() => match m {
                    Some(Ok(Message::Text(t))) => {
                        let v: Value = serde_json::from_str(&t).unwrap();
                        if v["event"] == "media" {
                            if spoke_at.is_some() && first_audio.is_none() {
                                first_audio = Some(began.elapsed());
                            }
                            heard += B64.decode(v["media"]["payload"].as_str().unwrap()).unwrap().len();
                        }
                        if v["event"] == "tool" {
                            println!("  [{provider} {:>5.1}s] tool: {}", began.elapsed().as_secs_f32(), v["name"]);
                            tools.push(v["name"].as_str().unwrap_or_default().to_string());
                        }
                        if v["event"] == "transcript" {
                            println!("  [{provider} {:>5.1}s] {}: {}", began.elapsed().as_secs_f32(), v["who"], v["text"]);
                            if v["who"] == "assistant" && says_amount(v["text"].as_str().unwrap_or_default()) {
                                let _ = ws.send(msg(json!({ "event": "stop" }))).await;
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                },
                _ = tick.tick() => {
                    let chunk = if began.elapsed() >= speak_at && sent < voice.len() {
                        spoke_at.get_or_insert(began.elapsed());
                        let c = &voice[sent..(sent + 160).min(voice.len())];
                        sent += c.len();
                        c.to_vec()
                    } else {
                        vec![0xffu8; 160]
                    };
                    let media = json!({ "event": "media", "media": { "payload": B64.encode(chunk) } });
                    if ws.send(msg(media)).await.is_err() { break; }
                }
            }
        }
        let spoke_end = spoke_at.map(|t| t + Duration::from_millis((voice.len() as u64 - 16_000) / 8));
        wait_ended(&s.db, id).await;
        let d = s.ceo.ok("GET", &format!("{base}/calls/{id}"), None).await;
        let lines = d["transcript"].as_array().cloned().unwrap_or_default();
        let answered =
            lines.iter().any(|l| l["who"] == "assistant" && says_amount(l["text"].as_str().unwrap_or_default()));
        // The caller's app is in Russian: a Russian summary and a Russian line for every line said.
        let cyrillic = |t: &str| t.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
        let translated = d["translation"]
            .as_array()
            .is_some_and(|t| t.len() == lines.len() && t.iter().all(|x| cyrillic(x.as_str().unwrap_or_default())));
        println!("  [{provider}] summary: {} | translation: {}", d["summary"], d["translation"]);
        let switched = lines.iter().any(|l| {
            l["who"] == "assistant"
                && cyrillic(l["text"].as_str().unwrap_or_default())
                && says_amount(l["text"].as_str().unwrap_or_default())
        });
        let ok = tools.iter().any(|t| t == "get_account")
            && heard > 8000
            && answered
            && switched
            && cyrillic(d["summary"].as_str().unwrap_or_default())
            && translated;
        println!(
            "[{}] {provider}: tools {tools:?}, {:.1} s of audio heard, first audio {:?} after the question started (question lasts {:?}), outcome {}, summary: {}",
            if ok { "PASS" } else { "FAIL" },
            heard as f32 / 8000.0,
            first_audio.zip(spoke_at).map(|(a, b)| a - b),
            spoke_end.zip(spoke_at).map(|(a, b)| a - b),
            d["outcome"],
            d["summary"]
        );
        all_ok &= ok;
    }
    assert!(all_ok, "a live call failed");
}

#[tokio::test]
async fn a_company_twilio_account_set_in_the_panel() {
    let Some(mut s) = setup(|_| {}).await else { return };
    let (base, customer) = (s.base.clone(), s.customer.clone());
    let settings = format!("{base}/calls/settings");
    let info = format!("{base}/calls/info");

    // Owners and admins only; without settings the operator's account and limits apply.
    let mut accountant = member(&s.app, &mut s.ceo, &base, &s.inbox, "accountant").await;
    let own = json!({ "account_sid": OWN_SID, "auth_token": OWN_TOKEN,
                      "from_numbers": ["+1 415 555 0100", "+97143000000"], "max_minutes": 30 });
    assert_eq!(accountant.call("GET", &settings, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(accountant.call("PUT", &settings, Some(own.clone())).await.0, StatusCode::FORBIDDEN);
    let start = s.ceo.ok("GET", &settings, None).await;
    assert_eq!((start["own"].as_bool(), start["instance"]["phone"].as_bool()), (Some(false), Some(true)));
    // On the operator's account the operator's limit is a ceiling.
    s.ceo.ok("PUT", &settings, Some(json!({ "max_minutes": 30 }))).await;
    assert_eq!(s.ceo.ok("GET", &info, None).await["max_minutes"], 10);
    let bad = json!({ "account_sid": "AC1", "from_numbers": ["050 123 4567"], "hours": { "start": 18, "end": 9 } });
    let (status, err) = s.ceo.call("PUT", &settings, Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (
            &err["fields"]["account_sid"],
            &err["fields"]["auth_token"],
            &err["fields"]["from_numbers"],
            &err["fields"]["hours"]
        ),
        (&json!("invalid"), &json!("required"), &json!("invalid_phone"), &json!("invalid"))
    );

    // The company's own account. The auth token is write-only, and kept when not entered again.
    let saved = s.ceo.ok("PUT", &settings, Some(own)).await;
    assert_eq!((saved["own"].as_bool(), saved["has_token"].as_bool()), (Some(true), Some(true)));
    assert_eq!(saved["from_numbers"], json!(["+14155550100", "+97143000000"]));
    assert!(!s.ceo.ok("GET", &settings, None).await.to_string().contains(OWN_TOKEN));
    s.ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(s.ceo.ok("GET", &settings, None).await["account_sid"], OWN_SID, "re-sealed by key rotation");
    assert_eq!(s.ceo.ok("GET", &info, None).await["max_minutes"], 30, "its own account, its own limit");
    assert_eq!(s.ceo.ok("POST", &format!("{settings}/test"), None).await["status"], "active");
    let keep = json!({ "account_sid": OWN_SID, "from_numbers": ["+14155550100", "+97143000000"], "max_minutes": 30 });
    s.ceo.ok("PUT", &settings, Some(keep)).await;
    assert_eq!(s.ceo.ok("POST", &format!("{settings}/test"), None).await["status"], "active", "the token was kept");

    // A call goes out on the company's account, from its number sharing the destination's prefix.
    let call = json!({ "customer_id": customer, "goal": "Remind them", "voicemail": "Please call Falcon back." });
    let id = s.ceo.ok("POST", &format!("{base}/calls"), Some(call)).await["id"].as_str().unwrap().to_string();
    let created = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(created["create"], OWN_SID);
    let f = &created["form"];
    assert_eq!((field(f, "From"), field(f, "TimeLimit")), (vec!["+97143000000".to_string()], vec!["1800".to_string()]));
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT account_sealed FROM calls WHERE id = $1::uuid")
        .bind(&id)
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains(OWN_TOKEN), "the call's copy is sealed");

    // Callbacks arrive with no company key: the call's copy, opened with the key in their URL, verifies them
    // with the company's token.
    // The key is the Basic password of the callback URLs: Twilio calls without it first, gets a 401
    // challenge, then sends it in `Authorization`. The signature is over the URL without credentials.
    let (status_path, auth) = callback_parts(&field(f, "StatusCallback")[0]);
    let ringing = [("CallSid", "CA0001"), ("CallStatus", "ringing"), ("AccountSid", OWN_SID)];
    let first = callback_as(&s.app, &status_path, &ringing, Some(OWN_TOKEN), None, None).await;
    assert_eq!(first, (StatusCode::UNAUTHORIZED, Some("Basic realm=\"fiscenvo-calls\"".to_string())));
    let as_operator = callback_as(&s.app, &status_path, &ringing, Some("twilio-auth-token"), Some(&auth), None).await;
    assert_eq!(as_operator.0, StatusCode::FORBIDDEN, "the operator's token does not sign for the company's account");
    let wrong_key = format!("calls:{}", fiscenvo::crypto::hex(&[7u8; 32]));
    let wrong = callback_as(&s.app, &status_path, &ringing, Some(OWN_TOKEN), Some(&wrong_key), None).await;
    assert_eq!(wrong.0, StatusCode::FORBIDDEN, "another key does not open the copy");
    let with_userinfo = format!("https://{auth}@books.test{status_path}");
    let undocumented =
        callback_as(&s.app, &status_path, &ringing, Some(OWN_TOKEN), Some(&auth), Some(&with_userinfo)).await;
    assert_eq!(undocumented.0, StatusCode::FORBIDDEN, "Twilio signs the URL without its credentials");
    assert_eq!(callback_as(&s.app, &status_path, &ringing, None, Some(&auth), None).await.0, StatusCode::FORBIDDEN);
    let ok = callback_as(&s.app, &status_path, &ringing, Some(OWN_TOKEN), Some(&auth), None).await;
    assert_eq!(ok.0, StatusCode::NO_CONTENT);
    // Transition: calls placed before Basic auth carry the key (base64url) in `?k=`, signed with it.
    let key = data_encoding::HEXLOWER_PERMISSIVE.decode(&auth.as_bytes()["calls:".len()..]).unwrap();
    let old = format!("{status_path}?k={}", fiscenvo::crypto::b64u(&key));
    assert_eq!(callback(&s.app, &old, &ringing, Some(OWN_TOKEN)).await, StatusCode::NO_CONTENT);
    let (amd_path, amd_auth) = callback_parts(&field(f, "AsyncAmdStatusCallback")[0]);
    assert_eq!(amd_auth, auth, "one key per call");
    let machine = [("CallSid", "CA0001"), ("AnsweredBy", "machine_end_beep")];
    let left = callback_as(&s.app, &amd_path, &machine, Some(OWN_TOKEN), Some(&auth), None).await;
    assert_eq!(left.0, StatusCode::NO_CONTENT);
    let voicemail = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(voicemail["account"], OWN_SID, "the voicemail goes through the company's account");
    s.ceo.ok("POST", &format!("{base}/calls/{id}/hangup"), None).await;
    assert_eq!(take(&s.fakes.twilio).pop().unwrap()["account"], OWN_SID, "and so does hanging up");
    let completed = [("CallSid", "CA0001"), ("CallStatus", "completed"), ("AccountSid", OWN_SID)];
    let done = callback_as(&s.app, &status_path, &completed, Some(OWN_TOKEN), Some(&auth), None).await;
    assert_eq!(done.0, StatusCode::NO_CONTENT);

    // A wrong token fails the test; removing the settings brings the operator's account back.
    let wrong = json!({ "account_sid": OWN_SID, "auth_token": "ffffffffffffffffffffffffffffffff", "from_numbers": ["+97143000000"] });
    s.ceo.ok("PUT", &settings, Some(wrong)).await;
    let (status, err) = s.ceo.call("POST", &format!("{settings}/test"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("telephony_failed")));
    s.ceo.ok("DELETE", &settings, None).await;
    let other = json!({ "customer_id": customer, "goal": "Remind them", "phone": "+971 50 777 8888" });
    let second = s.ceo.ok("POST", &format!("{base}/calls"), Some(other)).await["id"].as_str().unwrap().to_string();
    let created = take(&s.fakes.twilio).pop().unwrap();
    assert_eq!(
        (created["create"].as_str(), field(&created["form"], "From")),
        (Some("AC0001"), vec!["+97140000000".to_string()])
    );
    let copy: Option<Vec<u8>> = sqlx::query_scalar("SELECT account_sealed FROM calls WHERE id = $1::uuid")
        .bind(&second)
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert!(copy.is_none(), "the operator's token is never copied into a call");

    // Audited with identifiers only.
    let audited: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = (SELECT company_id FROM calls WHERE id = $1::uuid) \
         AND action LIKE 'call.settings_%'",
    )
    .bind(&id)
    .fetch_all(&s.db)
    .await
    .unwrap();
    assert_eq!(audited.len(), 5);
    assert!(audited.iter().all(|d| !d.contains(OWN_TOKEN) && !d.contains(OWN_SID)), "{audited:?}");
}
