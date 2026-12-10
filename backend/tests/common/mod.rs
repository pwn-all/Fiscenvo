//! Shared helpers for the end-to-end tests.
#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use fiscenvo::config::{Config, IpBinding};
use fiscenvo::crypto::{self, KdfParams};
use http_body_util::BodyExt;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use tower::ServiceExt;

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::http::HeaderMap;
use axum::routing::post;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub fn test_config(url: String) -> Config {
    Config {
        database_url: url,
        bind: "127.0.0.1:0".parse().unwrap(),
        web_dir: "/nonexistent".into(),
        cookie_secure: false,
        trust_proxy: false,
        ip_binding: IpBinding::Subnet,
        session_ttl_secs: 3600,
        session_idle_secs: 3600,
        kdf: KdfParams { m_kib: 64, t: 1, p: 1 }, // fast for tests; production default is 64 MiB × 3
        allow_insecure_asp: false,
        public_url: "https://books.test".into(),
        smtp_url: None,
        mail_from: "Fiscenvo <no-reply@books.test>".into(),
        ai_anthropic_url: "http://127.0.0.1:9".into(),
        ai_openai_url: "http://127.0.0.1:9".into(),
        ai_xai_url: "http://127.0.0.1:9".into(),
        ai_google_url: "http://127.0.0.1:9".into(),
        stripe_api_url: "http://127.0.0.1:9".into(),
    }
}

/// A simulated browser: its own device key, fingerprint and cookie jar.
pub struct Browser {
    pub app: Router,
    pub key: SigningKey,
    pub fingerprint: String,
    pub cookie: Option<String>,
}

impl Browser {
    pub fn new(app: &Router) -> Self {
        Self {
            app: app.clone(),
            key: SigningKey::from_slice(&crypto::random_bytes::<32>()).unwrap(),
            fingerprint: crypto::hex(&crypto::random_bytes::<32>()),
            cookie: None,
        }
    }

    pub fn device(&self) -> Value {
        let public = self.key.verifying_key().to_sec1_point(false);
        json!({ "device_key": crypto::b64u(public.as_bytes()), "fingerprint": self.fingerprint })
    }

    pub fn request(&self, method: &str, path: &str, body: &str, signed: bool) -> Request<Body> {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("user-agent", "test-browser/1.0");
        if let Some(c) = &self.cookie {
            req = req.header("cookie", c);
        }
        if signed {
            let ts = unique_ts();
            let msg = format!("{ts}\n{method}\n{path}\n{}", crypto::hex(&crypto::sha256(body.as_bytes())));
            let sig: Signature = self.key.sign(msg.as_bytes());
            req = req
                .header("x-einv-ts", ts.to_string())
                .header("x-einv-fp", &self.fingerprint)
                .header("x-einv-sig", crypto::b64u(&sig.to_bytes()));
        }
        req.body(Body::from(body.to_string())).unwrap()
    }

    pub async fn send(&mut self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.app.clone().oneshot(req).await.unwrap();
        if let Some(c) = res.headers().get("set-cookie") {
            let pair = c.to_str().unwrap().split(';').next().unwrap().to_string();
            self.cookie = (!pair.ends_with('=')).then_some(pair);
        }
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body =
            serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
        (status, body)
    }

    pub async fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let req = self.request(method, path, &body, true);
        self.send(req).await
    }

    pub async fn ok(&mut self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, res) = self.call(method, path, body).await;
        assert!(status.is_success(), "{method} {path} → {status}: {res}");
        res
    }

    pub async fn register(&mut self, name: &str, email: &str, password: &str) {
        let mut body = self.device();
        body["name"] = json!(name);
        body["email"] = json!(email);
        body["password"] = json!(password);
        let (status, res) = self.send(self.request("POST", "/api/auth/register", &body.to_string(), false)).await;
        assert_eq!(status, StatusCode::CREATED, "{res}");
    }

    pub async fn login(&mut self, email: &str, password: &str, totp: Option<&str>) -> (StatusCode, Value) {
        let mut body = self.device();
        body["email"] = json!(email);
        body["password"] = json!(password);
        if let Some(code) = totp {
            body["totp"] = json!(code);
        }
        self.send(self.request("POST", "/api/auth/login", &body.to_string(), false)).await
    }
}

/// Strictly increasing millisecond timestamps. p256 signatures are deterministic (RFC 6979), so two
/// identical requests with the same timestamp would carry the same signature and trip the replay guard.
pub fn unique_ts() -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
    LAST.fetch_max(now, Ordering::SeqCst);
    LAST.fetch_add(1, Ordering::SeqCst) + 1
}

/// Minimal SMTP sink: accepts every message and stores the raw DATA section.
pub async fn fake_smtp() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let inbox = Arc::new(Mutex::new(Vec::new()));
    let store = inbox.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let store = store.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                let (mut in_data, mut data) = (false, String::new());
                while let Ok(Some(line)) = lines.next_line().await {
                    if in_data {
                        if line == "." {
                            in_data = false;
                            store.lock().unwrap().push(std::mem::take(&mut data));
                            w.write_all(b"250 OK\r\n").await.unwrap();
                        } else {
                            data += &line;
                            data += "\n";
                        }
                        continue;
                    }
                    let cmd = line.to_ascii_uppercase();
                    let reply: &[u8] = if cmd.starts_with("EHLO") || cmd.starts_with("HELO") {
                        b"250 fake\r\n"
                    } else if cmd.starts_with("DATA") {
                        in_data = true;
                        b"354 go\r\n"
                    } else if cmd.starts_with("QUIT") {
                        let _ = w.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        b"250 OK\r\n"
                    };
                    w.write_all(reply).await.unwrap();
                }
            });
        }
    });
    (format!("smtp://{addr}"), inbox)
}

/// Fake Anthropic + OpenAI APIs that record requests and answer with schema-shaped JSON.
pub async fn fake_ai() -> (String, Arc<Mutex<Vec<(HeaderMap, Value)>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let answer = |body: &Value| -> Value {
        let system = body["system"].as_str().or(body["messages"][0]["content"].as_str()).unwrap_or_default();
        if system.contains("purchase invoices") {
            json!({
                "supplier_name": "Dubai Electricity & Water Authority", "supplier_trn": "100 1112 2233 3003",
                "supplier_country": "AE", "document_number": "DEWA-555", "date": "2026-10-05",
                "description": "Electricity October", "currency": "AED", "net_amount": "1,000.00", "vat_amount": "50.00",
                "total_amount": "1050.00", "treatment": "standard", "category": "utilities", "confidence": "high", "notes": null
            })
        } else {
            json!({ "findings": [{ "severity": "warning", "title": "Entertainment VAT", "detail": "Check blocked input tax on EXP-ENT." }] })
        }
    };
    let s1 = seen.clone();
    let s2 = seen.clone();
    let router = axum::Router::new()
        .route(
            "/v1/messages",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let reply = answer(&body);
                s1.lock().unwrap().push((headers, body));
                async move {
                    Json(json!({ "model": "claude-opus-5-5", "stop_reason": "end_turn",
                                 "content": [{ "type": "text", "text": reply.to_string() }] }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let reply = answer(&body);
                s2.lock().unwrap().push((headers, body));
                async move {
                    Json(json!({ "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": reply.to_string() } }] }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

/// Returns the decoded text body of a raw message (base64 or quoted-printable transfer encoding).
pub fn decode_mail(raw: &str) -> String {
    let (headers, body) = raw.split_once("\n\n").unwrap_or((raw, ""));
    let lower = headers.to_ascii_lowercase();
    if let Some(at) = lower.find("boundary=") {
        // Multipart: decode each part; an attachment shows only its headers (name and type).
        let boundary = headers[at + 9..].split(['\n', ';']).next().unwrap_or("").trim().trim_matches('"');
        return body.split(&format!("--{boundary}")).map(|p| decode_mail(p.trim_start_matches('\n'))).collect();
    }
    if lower.contains("content-disposition: attachment") {
        return headers.to_string();
    }
    let headers = lower;
    if headers.contains("content-transfer-encoding: base64") {
        use base64::Engine;
        let clean: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(clean).unwrap_or_default())
            .into_owned()
    } else if headers.contains("quoted-printable") {
        qp_decode(body)
    } else {
        body.to_string()
    }
}

pub async fn wait_mail(inbox: &Arc<Mutex<Vec<String>>>, needle: &str) -> String {
    for _ in 0..200 {
        if let Some(m) = inbox.lock().unwrap().iter().map(|m| decode_mail(m)).find(|m| m.contains(needle)) {
            return m;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no email containing {needle:?}; inbox: {:?}", inbox.lock().unwrap());
}

/// Undo quoted-printable soft line breaks and =XX escapes so links can be read back from emails.
pub fn qp_decode(s: &str) -> String {
    let joined = s.replace("=\n", "");
    let mut out = Vec::new();
    let bytes = joined.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&joined[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Confirms `email` through the link in its verification message (SMTP must be on).
pub async fn verify_email(b: &mut Browser, inbox: &Arc<Mutex<Vec<String>>>, email: &str) {
    let mut mail = None;
    for _ in 0..200 {
        mail = inbox.lock().unwrap().iter().rev().find_map(|raw| {
            let (headers, _) = raw.split_once("\n\n").unwrap_or((raw, ""));
            let text = decode_mail(raw);
            (headers.contains(email) && text.contains("/verify-email#")).then_some(text)
        });
        if mail.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let mail = mail.unwrap_or_else(|| panic!("no verification email for {email}"));
    let token = mail.split("/verify-email#").nth(1).unwrap().split_whitespace().next().unwrap();
    let body = json!({ "token": token }).to_string();
    let (status, res) = b.send(b.request("POST", "/api/auth/verify-email", &body, false)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{res}");
}
