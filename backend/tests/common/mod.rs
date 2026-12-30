//! Shared helpers for the end-to-end tests.
#![allow(dead_code)]

pub mod pades;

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

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use axum::Json;
use axum::http::HeaderMap;
use axum::routing::post;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub fn test_config(url: String) -> Config {
    // The PDF probe re-runs the server binary; a test harness is not one.
    fiscenvo::pdf::set_probe_program(env!("CARGO_BIN_EXE_fiscenvo"));
    Config {
        database_url: url,
        bind: "127.0.0.1:0".parse().unwrap(),
        web_dir: "/nonexistent".into(),
        cookie_secure: false,
        // Each simulated browser sends its own X-Forwarded-For: rate limits are shared in the database
        // by every test (and every instance), so per-IP limits must not collide between tests.
        trust_proxy: true,
        ip_binding: IpBinding::Subnet,
        session_ttl_secs: 3600,
        session_idle_secs: 3600,
        kdf: KdfParams { m_kib: 64, t: 1, p: 1 }, // fast for tests; production default is 64 MiB × 3
        allow_insecure_asp: false,
        public_url: "https://books.test".into(),
        smtp_url: None,
        mail_from: "Fiscenvo <no-reply@books.test>".into(),
        allow_private_smtp: false,
        allow_insecure_smtp: false,
        ai_anthropic_url: "http://127.0.0.1:9".into(),
        ai_openai_url: "http://127.0.0.1:9".into(),
        ai_xai_url: "http://127.0.0.1:9".into(),
        ai_qwen_url: "http://127.0.0.1:9".into(),
        ai_deepseek_url: "http://127.0.0.1:9".into(),
        ai_google_url: "http://127.0.0.1:9".into(),
        stripe_api_url: "http://127.0.0.1:9".into(),
        residency_ae: false,
        residency_hosts: vec![],
        messengers: Default::default(),
        // Any hour: tests that need calling hours set them.
        calls: fiscenvo::calls::CallsConfig { hours: (0, 24), ..Default::default() },
        agent: Default::default(),
        bank_bridge: None,
        bank_budget: fiscenvo::bankfeeds::SYNC_BUDGET,
        dd_days_ahead: 0,
        // Webhooks on (a fixed test key); delivering to the local fake needs allow_private.
        webhooks: fiscenvo::webhooks::WebhookConfig {
            key: Some(zeroize::Zeroizing::new([7u8; 32])),
            allow_private: true,
        },
        migrate: Default::default(),
        // Plugins on, with background work (a fixed test key).
        plugins: fiscenvo::plugins::PluginConfig {
            key: Some(zeroize::Zeroizing::new([9u8; 32])),
            ..Default::default()
        },
        local: None,
        // No live exchange-rate calls: tests that need rates serve them (`fake_fx`).
        fx: fiscenvo::fx::FxConfig { url: Some("http://127.0.0.1:9".into()), ..Default::default() },
        fta_registration: None,
        fta_vendor_name: None,
        clamd: None,
        clamd_fail_open: false,
        dbsc: false,
    }
}

/// Some test companies run through several future tax years to exercise rules
/// with a future effective date. Advance only their tax reporting clock.
pub fn later_filings(mut state: fiscenvo::AppState) -> fiscenvo::AppState {
    state.filing_day = || fiscenvo::filings::today() + time::Duration::days(4 * 365);
    state
}

/// A simulated browser: its own device key, fingerprint and cookie jar. A clone is a second tab of the
/// same session.
#[derive(Clone)]
pub struct Browser {
    pub app: Router,
    pub key: SigningKey,
    pub fingerprint: String,
    pub cookie: Option<String>,
    /// The client address, sent as X-Forwarded-For.
    pub ip: String,
}

/// A random private address, so per-IP rate limits never collide between tests.
pub fn random_ip() -> String {
    let [a, b, c] = crypto::random_bytes::<3>();
    format!("10.{a}.{b}.{}", c.max(1))
}

/// `text` without the random ids in it: an amount found in what is left was written there.
pub fn without_ids(text: &str) -> String {
    let id = |i: &usize| text.get(*i..i + 36).is_some_and(|x| x.parse::<uuid::Uuid>().is_ok());
    let (mut out, mut at) = (String::new(), 0);
    while let Some(i) = (at..text.len()).find(id) {
        out.push_str(&text[at..i]);
        at = i + 36;
    }
    out + &text[at..]
}

/// `url` with a server setting other than the usual one.
pub fn with_option(url: &str, option: &str) -> String {
    let mut url = url::Url::parse(url).unwrap();
    url.query_pairs_mut().append_pair("options", &format!("-c {option}"));
    url.into()
}

/// A `time::Date` left to serde, `[2027,46]` for 15 February 2027: a page cannot read it.
fn raw_date(v: &Value, at: &str) -> Option<String> {
    match v {
        Value::Array(a) => {
            let year = a.first().and_then(Value::as_i64).is_some_and(|y| (1990..=2100).contains(&y));
            let day = a.len() == 2 && a[1].as_i64().is_some_and(|d| (1..=366).contains(&d));
            if year && day { Some(format!("{at} {v}")) } else { a.iter().find_map(|x| raw_date(x, at)) }
        }
        Value::Object(o) => o.iter().find_map(|(k, x)| raw_date(x, &format!("{at}.{k}"))),
        _ => None,
    }
}

impl Browser {
    pub fn new(app: &Router) -> Self {
        Self {
            app: app.clone(),
            key: SigningKey::from_slice(&crypto::random_bytes::<32>()).unwrap(),
            fingerprint: crypto::hex(&crypto::random_bytes::<32>()),
            cookie: None,
            ip: random_ip(),
        }
    }

    /// The same session at another server of the same database.
    pub fn at(&self, app: &Router) -> Self {
        Self { app: app.clone(), ..self.clone() }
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
            .header("user-agent", "test-browser/1.0")
            .header("x-forwarded-for", &self.ip);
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
        let asked = format!("{} {}", req.method(), req.uri());
        let res = self.app.clone().oneshot(req).await.unwrap();
        if let Some(c) = res.headers().get("set-cookie") {
            let pair = c.to_str().unwrap().split(';').next().unwrap().to_string();
            self.cookie = (!pair.ends_with('=')).then_some(pair);
        }
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body =
            serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
        if let Some(date) = raw_date(&body, "") {
            panic!("{asked}: a day goes out as text, not as [year, day of the year]: {date}");
        }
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

    /// Undoes a bank line that created a document (`path`: its `/reset`), answering the question about that one.
    pub async fn undo(&mut self, path: &str, answer: &str) -> Value {
        let (_, asked) = self.call("POST", path, None).await;
        assert_eq!(asked["error"], "created_document", "{path}: {asked}");
        self.ok("POST", path, Some(json!({ "created_document": answer, "document": asked["document"] }))).await
    }

    pub async fn try_approve_payroll(&mut self, path: &str) -> (StatusCode, Value) {
        let run = self.ok("GET", path, None).await;
        self.call("POST", &format!("{path}/approve"), Some(json!({ "updated_at": run["updated_at"] }))).await
    }

    pub async fn approve_payroll(&mut self, path: &str) -> Value {
        let (status, res) = self.try_approve_payroll(path).await;
        assert!(status.is_success(), "Approving {path} → {status}: {res}");
        res
    }

    /// Registers and enrols TOTP, as every user must before reaching company data.
    pub async fn register(&mut self, name: &str, email: &str, password: &str) {
        self.register_raw(name, email, password).await;
        self.enrol_totp(email, password).await;
    }

    /// Registers only: the session stays restricted until a second factor is enrolled.
    pub async fn register_raw(&mut self, name: &str, email: &str, password: &str) {
        let mut body = self.device();
        body["name"] = json!(name);
        body["email"] = json!(email);
        body["password"] = json!(password);
        let (status, res) = self.send(self.request("POST", "/api/auth/register", &body.to_string(), false)).await;
        assert_eq!(status, StatusCode::CREATED, "{res}");
    }

    /// Enrols a new TOTP secret in this session; `login_mfa` and `totp_code` use it afterwards.
    pub async fn enrol_totp(&mut self, email: &str, password: &str) {
        let setup = self.ok("POST", "/api/auth/totp/setup", None).await;
        let secret = data_encoding::BASE32_NOPAD.decode(setup["secret"].as_str().unwrap().as_bytes()).unwrap();
        TOTP.lock().unwrap().insert(email.to_string(), (secret, 0));
        let code = totp_code(email).await;
        self.ok(
            "POST",
            "/api/auth/totp/enable",
            Some(json!({ "secret": setup["secret"], "code": code, "password": password })),
        )
        .await;
    }

    /// Password + TOTP sign-in for a user enrolled by `register`.
    pub async fn login_mfa(&mut self, email: &str, password: &str) -> (StatusCode, Value) {
        let code = totp_code(email).await;
        self.login(email, password, Some(&code)).await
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

/// TOTP secrets enrolled by `Browser::enrol_totp` and the last time step used, by email.
type Enrolled = HashMap<String, (Vec<u8>, u64)>;
static TOTP: LazyLock<Mutex<Enrolled>> = LazyLock::new(Default::default);

/// A TOTP code for `email` that the server has not seen. It accepts each 30-second step once, the next
/// step early, so this waits for the next step when both are used up.
pub async fn totp_code(email: &str) -> String {
    loop {
        let now = time::OffsetDateTime::now_utc().unix_timestamp() as u64;
        let current = now / 30;
        let wait = {
            let mut map = TOTP.lock().unwrap();
            let (secret, last) = map.get_mut(email).unwrap_or_else(|| panic!("no TOTP enrolled for {email}"));
            let step = current.max(*last + 1);
            if step <= current + 1 {
                *last = step;
                let totp = totp_rs::Builder::new().with_secret(secret.clone()).build().unwrap();
                return totp.generate(step * 30).to_string();
            }
            (current + 1) * 30 - now
        };
        tokio::time::sleep(std::time::Duration::from_secs(wait.max(1))).await;
    }
}

/// The last one-time code emailed to `email` (account recovery, first-factor enrolment).
pub async fn emailed_code(inbox: &Arc<Mutex<Vec<String>>>, email: &str) -> String {
    // Codes already handed out per address: mail is sent in the background, so the newest code in the
    // inbox may still be the previous one; wait for a code mail that has not been returned yet.
    static SEEN: Mutex<Option<std::collections::HashMap<String, usize>>> = Mutex::new(None);
    for _ in 0..200 {
        let codes: Vec<String> = inbox
            .lock()
            .unwrap()
            .iter()
            .filter_map(|raw| {
                let (headers, _) = raw.split_once("\n\n").unwrap_or((raw, ""));
                let text = decode_mail(raw);
                let after = text.split("one-time code is ").nth(1)?;
                headers.contains(email).then(|| after[..6].to_string())
            })
            .collect();
        let fresh = {
            let mut map = SEEN.lock().unwrap();
            let seen = map.get_or_insert_with(Default::default).entry(email.to_string()).or_default();
            (codes.len() > *seen).then(|| {
                *seen = codes.len();
                codes.last().unwrap().clone()
            })
        };
        if let Some(code) = fresh {
            return code;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no new code emailed to {email}");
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
/// Messages received by `fake_smtp`.
pub type Inbox = Arc<Mutex<Vec<String>>>;

pub async fn fake_smtp() -> (String, Arc<Mutex<Vec<String>>>) {
    smtp_rejecting(None).await
}

/// `fake_smtp` that answers a message it has taken only while nobody holds the gate for writing.
pub async fn smtp_gated() -> (String, Inbox, Arc<tokio::sync::RwLock<()>>) {
    let gate = Arc::new(tokio::sync::RwLock::new(()));
    let (url, inbox) = smtp(None, gate.clone()).await;
    (url, inbox, gate)
}

/// Temporary SMTP refusal of one recipient, accepting the rest.
pub async fn smtp_rejecting(refuse: Option<String>) -> (String, Inbox) {
    smtp(refuse, Default::default()).await
}

async fn smtp(refuse: Option<String>, gate: Arc<tokio::sync::RwLock<()>>) -> (String, Inbox) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let inbox = Arc::new(Mutex::new(Vec::new()));
    let store = inbox.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let store = store.clone();
            let refuse = refuse.clone();
            let gate = gate.clone();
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
                            drop(gate.read().await);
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
                    } else if cmd.starts_with("RCPT TO")
                        && refuse.as_ref().is_some_and(|s| cmd.contains(&s.to_ascii_uppercase()))
                    {
                        b"451 try later\r\n"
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
        let system = body["system"]
            .as_str()
            .or(body["instructions"].as_str())
            .or(body["messages"][0]["content"].as_str())
            .unwrap_or_default();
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
    let s3 = seen.clone();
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
        )
        .route(
            "/v1/responses",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let reply = answer(&body);
                s3.lock().unwrap().push((headers, body));
                async move {
                    Json(json!({ "status": "completed", "output": [{ "type": "message", "role": "assistant",
                                 "content": [{ "type": "output_text", "text": reply.to_string() }] }] }))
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
/// Resends replace the token and are mailed in the background, so messages can arrive out of order:
/// the newest arrived token is tried first, then older ones.
pub async fn verify_email(b: &mut Browser, inbox: &Arc<Mutex<Vec<String>>>, email: &str) {
    for _ in 0..200 {
        let tokens: Vec<String> = inbox
            .lock()
            .unwrap()
            .iter()
            .rev()
            .filter_map(|raw| {
                let (headers, _) = raw.split_once("\n\n").unwrap_or((raw, ""));
                let text = decode_mail(raw);
                let token = text.split("/verify-email#").nth(1)?.split_whitespace().next()?.to_string();
                headers.contains(email).then_some(token)
            })
            .collect();
        for token in tokens {
            let body = json!({ "token": token }).to_string();
            if b.send(b.request("POST", "/api/auth/verify-email", &body, false)).await.0 == StatusCode::NO_CONTENT {
                return;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no valid verification email for {email}");
}

/// Waits until `n` sessions are blocked on a row lock in a statement containing `needle`: a test holding
/// that lock then releases it exactly while the requests under test are between their read and their write.
pub async fn wait_blocked(db: &sqlx::PgPool, n: i64, needle: &str) {
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' \
             AND strpos(query, $1) > 0",
        )
        .bind(needle)
        .fetch_one(db)
        .await
        .unwrap();
        if waiting >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{n} sessions never blocked on {needle:?}");
}

/// Waits until `n` sessions wait for a lock the session `holder` (its backend pid) holds, directly or queued behind
/// another such waiter: unlike `wait_blocked`, blind to other tests blocked on the same statements. Behind a table lock
/// (`lock_table`) they wait too: `wait_named` counts a test's own.
pub async fn wait_behind(db: &sqlx::PgPool, holder: i32, n: i64) {
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "WITH RECURSIVE behind(pid) AS (SELECT a.pid FROM pg_stat_activity a WHERE $1 = ANY(pg_blocking_pids(a.pid)) \
             UNION SELECT a.pid FROM pg_stat_activity a, behind b WHERE b.pid = ANY(pg_blocking_pids(a.pid))) \
             SELECT count(*) FROM behind",
        )
        .bind(holder)
        .fetch_one(db)
        .await
        .unwrap();
        if waiting >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{n} sessions never waited behind {holder}");
}

/// A pool whose sessions bear `name`, so a test can end just those (`kill_blocked`).
pub async fn named_pool(url: &str, name: &str) -> sqlx::PgPool {
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let db = sqlx::PgPool::connect_with(options.application_name(name)).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    db
}

/// Waits until `n` sessions of `name` (`named_pool`) wait for a lock.
pub async fn wait_named(db: &sqlx::PgPool, name: &str, n: i64) {
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1 \
             AND wait_event_type = 'Lock'",
        )
        .bind(name)
        .fetch_one(db)
        .await
        .unwrap();
        if waiting >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{n} sessions of {name} never waited");
}

/// Ends the sessions of `name` that wait for a lock now; whether there were any.
pub async fn end_blocked(db: &sqlx::PgPool, name: &str) -> bool {
    let killed = sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() \
         AND application_name = $1 AND wait_event_type = 'Lock'",
    );
    !killed.bind(name).fetch_all(db).await.unwrap().is_empty()
}

/// Waits until a session of `name` waits for a lock, and ends it there: what a request leaves behind when its server
/// dies in the middle of it.
pub async fn kill_blocked(db: &sqlx::PgPool, name: &str) {
    for _ in 0..500 {
        if end_blocked(db, name).await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("no session of {name} ever waited for a lock");
}

/// Runs a `LOCK TABLE` statement without joining a deadlock across tests. The tests share one database, and a
/// queued table lock blocks every later reader of that table, including another test's request that its own held
/// transaction waits for. So the lock gives up after a moment and is asked for again.
pub async fn lock_table(tx: &mut sqlx::PgConnection, lock: &'static str) {
    for _ in 0..300 {
        sqlx::query("SAVEPOINT lock_table").execute(&mut *tx).await.unwrap();
        sqlx::query("SELECT set_config('lock_timeout', '200ms', true)").execute(&mut *tx).await.unwrap();
        if sqlx::query(lock).execute(&mut *tx).await.is_ok() {
            sqlx::query("SELECT set_config('lock_timeout', '0', true)").execute(&mut *tx).await.unwrap();
            sqlx::query("RELEASE SAVEPOINT lock_table").execute(&mut *tx).await.unwrap();
            return;
        }
        sqlx::query("ROLLBACK TO SAVEPOINT lock_table").execute(&mut *tx).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("never got {lock}");
}

/// Waits until a session waits on a lock in a statement containing one of `needles`.
pub async fn wait_any_blocked(db: &sqlx::PgPool, needles: &[&str]) {
    for _ in 0..500 {
        for needle in needles {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND strpos(query, $1) > 0",
            )
            .bind(needle)
            .fetch_one(db)
            .await
            .unwrap();
            if waiting > 0 {
                return;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("nothing blocked on {needles:?}");
}

/// Raw messages of a fake IMAP mailbox; a message's UID is its position + 1.
pub type Mails = Arc<Mutex<Vec<Vec<u8>>>>;

/// A minimal IMAP server on loopback (LOGIN checked, SELECT, UID SEARCH, UID FETCH, LOGOUT), for mailboxes the app
/// reads (`allow_insecure_smtp` and `allow_private_smtp` in the config).
pub async fn fake_imap(user: &'static str, pass: &'static str) -> (u16, Mails) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mails: Mails = Arc::default();
    let store = mails.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let store = store.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"* OK fake IMAP ready\r\n").await.unwrap();
                while let Ok(Some(line)) = lines.next_line().await {
                    let (tag, cmd) = line.split_once(' ').unwrap_or((&line, ""));
                    let upper = cmd.to_ascii_uppercase();
                    let mut out = Vec::<u8>::new();
                    if upper.starts_with("LOGIN") {
                        let ok = cmd.contains(&format!("\"{user}\"")) && cmd.contains(&format!("\"{pass}\""));
                        out.extend(format!("{tag} {}\r\n", if ok { "OK LOGIN done" } else { "NO bad login" }).bytes());
                    } else if upper.starts_with("SELECT") {
                        let n = store.lock().unwrap().len();
                        out.extend(
                            format!("* {n} EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n{tag} OK SELECT done\r\n").bytes(),
                        );
                    } else if upper.starts_with("UID SEARCH") {
                        let from: usize = cmd.rsplit(' ').next().unwrap().trim_end_matches(":*").parse().unwrap();
                        let n = store.lock().unwrap().len();
                        let uids: Vec<String> =
                            if n == 0 { vec![] } else { (from.min(n)..=n).map(|u| u.to_string()).collect() };
                        out.extend(format!("* SEARCH {}\r\n{tag} OK SEARCH done\r\n", uids.join(" ")).bytes());
                    } else if upper.starts_with("UID FETCH") {
                        let uid: usize = cmd.split(' ').nth(2).unwrap().parse().unwrap();
                        let raw = store.lock().unwrap()[uid - 1].clone();
                        out.extend(format!("* {uid} FETCH (UID {uid} BODY[] {{{}}}\r\n", raw.len()).bytes());
                        out.extend(raw);
                        out.extend(format!(")\r\n{tag} OK FETCH done\r\n").bytes());
                    } else if upper.starts_with("LOGOUT") {
                        let _ = w.write_all(format!("* BYE\r\n{tag} OK LOGOUT done\r\n").as_bytes()).await;
                        return;
                    } else {
                        out.extend(format!("{tag} BAD unknown\r\n").bytes());
                    }
                    w.write_all(&out).await.unwrap();
                }
            });
        }
    });
    (port, mails)
}

/// A full backup of company `from` restored into the new, empty company `to` by `b`, the owner of both, whose
/// password is `password` (docs/BACKUP.md); returns the finished restore job.
pub async fn backup_into(b: &mut Browser, from: &str, to: &str, password: &str) -> Value {
    use base64::Engine;
    let zip = "Tawny owl over the harbour 2026";
    let done = async |b: &mut Browser, base: &str, id: &str| {
        for _ in 0..600 {
            let j = b.ok("GET", &format!("{base}/backup/jobs/{id}"), None).await;
            if !["running", "checking", "restoring"].contains(&j["status"].as_str().unwrap()) {
                return j;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("backup job {id} did not finish");
    };
    let body = json!({ "password": password, "zip_password": zip, "part_size_mb": 64 });
    let job = b.ok("POST", &format!("{from}/backup/export"), Some(body)).await["id"].as_str().unwrap().to_string();
    let ready = done(b, from, &job).await;
    assert_eq!(ready["status"], "ready", "{ready}");
    let restore = b.ok("POST", &format!("{to}/backup/restore"), None).await["id"].as_str().unwrap().to_string();
    for (i, p) in ready["info"]["parts"].as_array().unwrap().iter().enumerate() {
        let req = b.request("GET", &format!("{from}/backup/jobs/{job}/parts/{}", p["n"]), "", true);
        let res = b.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let part = res.into_body().collect().await.unwrap().to_bytes();
        for (seq, c) in part.chunks(3 << 20).enumerate() {
            let data = base64::engine::general_purpose::STANDARD.encode(c);
            let chunk = json!({ "file": i + 1, "seq": seq, "data": data });
            b.ok("POST", &format!("{to}/backup/jobs/{restore}/chunks"), Some(chunk)).await;
        }
    }
    for dry in [true, false] {
        let run = json!({ "password": zip, "dry_run": dry });
        b.ok("POST", &format!("{to}/backup/jobs/{restore}/run"), Some(run)).await;
        let j = done(b, to, &restore).await;
        assert_eq!(j["status"], if dry { "checked" } else { "restored" }, "{j}");
    }
    done(b, to, &restore).await
}

/// Rewrites one sealed row (`table`, `id`) as an older version of the app wrote it, with the company key its recovery
/// key opens.
pub async fn edit_sealed(
    db: &sqlx::PgPool,
    base: &str,
    recovery: &str,
    table: &str,
    id: &str,
    edit: impl FnOnce(&mut Value),
) {
    let cid: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(db)
        .await
        .unwrap();
    let raw = crypto::parse_recovery_key(recovery).unwrap();
    let dek =
        crypto::open_sealed_key(&crypto::recovery_secret(&raw), &fiscenvo::company::recovery_aad(cid, 1), &wrapped)
            .unwrap();
    let id: uuid::Uuid = id.parse().unwrap();
    let sealed: Vec<u8> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT data FROM {table} WHERE id = $1")))
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap();
    let mut data: Value = fiscenvo::company::open_doc(&dek, table, id, &sealed).unwrap();
    edit(&mut data);
    sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE {table} SET data = $2 WHERE id = $1")))
        .bind(id)
        .bind(fiscenvo::company::seal_doc(&dek, table, id, &data))
        .execute(db)
        .await
        .unwrap();
}

/// Expense claim `claim` as if submitted on `day`: a receipt counts from the day the company gets it.
pub async fn handed_in(db: &sqlx::PgPool, base: &str, recovery: &str, claim: &str, day: &str) {
    edit_sealed(db, base, recovery, "expense_claims", claim, |d| d["submitted_at"] = json!(format!("{day}T08:00:00Z")))
        .await;
}
