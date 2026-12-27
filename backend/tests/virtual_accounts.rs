//! Virtual accounts through a fake bank bridge (`virtual_accounts`, docs/BANK-CONNECTORS.md): opened on request for a
//! customer, printed on its invoices (the e-invoice's payee account) and statements, receipts naming it matched to its
//! invoices, its bank statement kept as evidence; failures, `not_supported`, a bridge that is down, another company's
//! customer, roles, token scopes and the idempotent retry.
mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Json, routing::get, routing::post};
use common::{Browser, random_ip, test_config};
use fiscenvo::bankfeeds::Bridge;
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "bridge-secret";
const IBAN: &str = "AE300330000000012345678";

#[derive(Default)]
struct Fake {
    calls: Vec<Value>,
    /// How the next `create` answers: `""` (opened), `pending`, `unavailable` (the bank got it, the answer is lost),
    /// `lost` (it never reached the bank), `limited` (the bank's limit), `not_supported` or `invalid`.
    mode: String,
    /// Idempotency keys the bank has received.
    received: Vec<String>,
    /// A virtual account another request closes while the bank answers the next statement.
    close_meanwhile: Option<String>,
    /// A filing completes between the bank accepting this close and the customer record being updated.
    interrupt_close: Option<String>,
    /// The references of the next statements' first line, one per statement (then the usual one).
    refs: Vec<&'static str>,
    next_statement: Option<Value>,
}

type Shared = Arc<Mutex<Fake>>;

/// The first key the bank received opens `IBAN`; later ones come with an IBAN whose check digits fail, which the app
/// must not print.
fn opened(f: &Fake, key: &str) -> Value {
    let n = f.received.iter().position(|k| k == key).unwrap_or(f.received.len());
    let (id, iban) =
        if n == 0 { ("000012345678".into(), IBAN) } else { (format!("0010000{n:05}"), "AE990330000000012345678") };
    json!({ "virtual_account": { "id": id, "iban": iban, "currency": "AED", "status": "active" }, "connection": "conn-2" })
}

/// `sandbox`: whether the bridge lists the bank `gulf` as a test environment.
async fn fake_bridge(db: &sqlx::PgPool, sandbox: bool) -> (String, Shared) {
    let fake: Shared = Arc::default();
    let (f1, db) = (fake.clone(), db.clone());
    let router = axum::Router::new()
        .route(
            "/v1/providers",
            get(move || async move {
                Json(json!({ "providers": [
                    { "id": "gulf", "name": "Gulf Test Bank", "country": "AE", "auth": "credentials", "fields": [],
                      "features": ["statements", "virtual_accounts"], "sandbox": sandbox },
                    { "id": "plain", "name": "Plain Bank", "country": "AE", "auth": "credentials", "fields": [],
                      "features": ["statements"] }] }))
            }),
        )
        .route("/v1/connections", post(|| async { Json(json!({ "status": "connected", "connection": "conn-1" })) }))
        .route(
            "/v1/accounts",
            post(|| async { Json(json!({ "accounts": [{ "id": "ext-aed", "name": "Current", "currency": "AED" }] })) }),
        )
        .route(
            "/v1/statements",
            post(|| async {
                let line = |id: &str, amount: &str, text: &str| {
                    json!({ "id": id, "booking_date": fiscenvo::invoices::today().to_string(), "amount": amount,
                            "currency": "AED", "description": text })
                };
                Json(json!({ "lines": [
                    line("t1", "1050.00", "INWARD TT BENE ACCT:000012345678"),
                    line("t2", "315.00", "INWARD TT REF TT2612010000417")] }))
            }),
        )
        .route(
            "/v1/virtual_accounts",
            post(move |Json(b): Json<Value>| {
                let reply = answer(&f1, &b);
                let closing = (b["action"] == "statement").then(|| f1.lock().unwrap().close_meanwhile.take()).flatten();
                let interrupt = (b["action"] == "close").then(|| f1.lock().unwrap().interrupt_close.take()).flatten();
                let db = db.clone();
                async move {
                    if let Some(id) = interrupt {
                        sqlx::query("UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = (SELECT company_id FROM virtual_accounts WHERE id = $1::uuid)")
                          .bind(id).execute(&db).await.unwrap();
                    }
                    if let Some(id) = closing {
                        sqlx::query("UPDATE virtual_accounts SET status = 'closed' WHERE id = $1::uuid")
                            .bind(id)
                            .execute(&db)
                            .await
                            .unwrap();
                    }
                    (StatusCode::from_u16(reply.0).unwrap(), Json(reply.1))
                }
            }),
        )
        .route("/v1/connections/revoke", post(|| async { Json(json!({ "ok": true })) }))
        // An e-invoicing provider on the bridge protocol that refuses every document.
        .route(
            "/asp/documents",
            post(|| async { (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "message": "Buyer unknown" }))) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, fake)
}

/// The bank behind `POST /v1/virtual_accounts`.
fn answer(fake: &Shared, b: &Value) -> (u16, Value) {
    let mut f = fake.lock().unwrap();
    f.calls.push(b.clone());
    let key = b["idempotency_key"].as_str().unwrap_or_default().to_string();
    let (status, body) = match b["action"].as_str().unwrap_or_default() {
        "create" => {
            let mode = f.mode.clone();
            if !matches!(mode.as_str(), "not_supported" | "invalid" | "lost" | "limited") {
                f.received.push(key.clone());
            }
            match mode.as_str() {
                "pending" => (200, json!({ "virtual_account": { "status": "pending" } })),
                "unavailable" | "lost" => (502, json!({ "error": "provider_unavailable", "message": "timeout" })),
                "not_supported" => (501, json!({ "error": "not_supported", "message": "off" })),
                "limited" => (429, json!({ "error": "rate_limited", "message": "limit", "retry_after": 60 })),
                "invalid" => (400, json!({ "error": "invalid_request", "message": "bad" })),
                _ => (200, opened(&f, &key)),
            }
        }
        "status" if f.received.contains(&key) => (200, opened(&f, &key)),
        "status" => (200, json!({ "virtual_account": { "status": "not_found" } })),
        "close" if f.mode == "refused" => (400, json!({"error":"invalid_request","message":"refused"})),
        "close" => (200, json!({ "virtual_account": { "id": b["id"], "status": "closed" } })),
        "statement" if f.next_statement.is_some() => (200, f.next_statement.take().unwrap()),
        "statement" => (
            200,
            json!({ "lines": [
                            { "id": "v1", "booking_date": "2026-12-01", "amount": "315.00", "currency": "AED",
                              "description": "Transfer",
                              "reference": if f.refs.is_empty() { "TT2612010000417" } else { f.refs.remove(0) } }] }),
        ),
        _ => (400, json!({ "error": "invalid_request", "message": "action" })),
    };
    (status, body)
}

async fn member(app: &axum::Router, owner: &mut Browser, base: &str, role: &str, run: &str) -> Browser {
    let email = format!("va-{role}-{run}@falcon.ae");
    let token =
        owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await["token"]
            .as_str()
            .unwrap()
            .to_string();
    let mut b = Browser::new(app);
    b.register(role, &email, "correct horse battery staple").await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    b
}

async fn bearer(app: &axum::Router, token: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", random_ip())
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn company(b: &mut Browser, name: &str) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456", "account_name": "Falcon Trading" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    format!("/api/companies/{cid}")
}

async fn customer(b: &mut Browser, base: &str, name: &str) -> String {
    b.ok(
        "POST",
        &format!("{base}/customers"),
        Some(json!({
            "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": "100765432100003",
            "allow_duplicate": true,
            "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "Abu Dhabi DED",
            "address": { "street": "Khalifa Street", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" }
        })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The payee account of an issued invoice's e-invoice (IBT-084).
async fn payee(b: &mut Browser, base: &str, inv: &Value) -> String {
    let (_, xml) = b.call("GET", &format!("{base}/invoices/{}/xml", inv["id"].as_str().unwrap()), None).await;
    let xml = xml.as_str().unwrap().to_string();
    let at = xml.find("<cac:PayeeFinancialAccount><cbc:ID>").expect("a payee account") + 35;
    xml[at..at + 23].to_string()
}

async fn draft(b: &mut Browser, base: &str, customer: &str, price: &str) -> Value {
    b.ok(
        "POST",
        &format!("{base}/invoices"),
        Some(json!({
            "kind": "invoice", "customer_id": customer, "issue_date": fiscenvo::invoices::today().to_string(),
            "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": price, "tax_category": "S" }]
        })),
    )
    .await
}

async fn invoice(b: &mut Browser, base: &str, customer: &str, price: &str) -> Value {
    let draft = draft(b, base, customer, price).await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await
}

#[tokio::test]
async fn virtual_accounts_through_the_bridge() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge(&db, true).await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url.clone(), token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("va-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo, "Falcon Trading LLC").await;
    let main = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "0" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let oasis = customer(&mut ceo, &base, "Oasis Retail").await;
    let va = format!("{base}/customers/{oasis}/virtual-account");
    let mut viewer = member(&app, &mut ceo, &base, "viewer", &run).await;
    let mut acct = member(&app, &mut ceo, &base, "accountant", &run).await;

    // --- No connection offers them yet: nothing to open ----------------------------------------------------------
    let none = ceo.ok("GET", &va, None).await;
    assert_eq!((none["virtual_account"].is_null(), none["offers"].as_array().map(Vec::len)), (true, Some(0)));
    let feeds = format!("{base}/bank-feeds");
    let feed = ceo.ok("POST", &feeds, Some(json!({ "provider": "gulf" }))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let offered = ceo.ok("GET", &va, None).await;
    assert_eq!(
        offered["offers"],
        json!([{ "bank_account_id": main, "name": "Main", "currency": "AED", "provider": "Gulf Test Bank", "sandbox": true }])
    );

    // --- Roles and token scopes: owners and admins open them, with a full-scope token at most ----------------------
    let open = json!({ "bank_account_id": main });
    assert_eq!(viewer.ok("GET", &va, None).await["offers"], json!([]), "only those who may open one are offered");
    assert_eq!(viewer.call("POST", &va, Some(open.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acct.call("POST", &va, Some(open.clone())).await.0, StatusCode::FORBIDDEN);
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let write = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Bot", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, err) = bearer(&app, &write, "POST", &va, open.clone()).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")));
    assert!(fake.lock().unwrap().calls.is_empty(), "nothing reached the bank");
    let (status, read) = bearer(&app, &write, "GET", &va, Value::Null).await;
    assert_eq!((status, read["virtual_account"].is_null()), (StatusCode::OK, true));

    // --- Opened: the IBAN, the sandbox flag, ids only in the audit log ----------------------------------------------
    let v = ceo.ok("POST", &va, Some(open.clone())).await;
    assert_eq!(
        (v["status"].as_str(), v["number"].as_str(), v["iban"].as_str(), v["sandbox"].as_bool()),
        (Some("active"), Some("000012345678"), Some(IBAN), Some(true)),
        "{v}"
    );
    let sent = fake.lock().unwrap().calls[0].clone();
    assert_eq!(
        (sent["action"].as_str(), sent["account"].as_str(), sent["connection"].as_str()),
        (Some("create"), Some("ext-aed"), Some("conn-1"))
    );
    assert_eq!(sent["idempotency_key"], v["id"], "the virtual account's id is the key");
    assert_eq!(sent["name"], "Oasis Retail LLC");
    let raw: Vec<u8> = sqlx::query_scalar("SELECT data FROM virtual_accounts WHERE id = $1::uuid")
        .bind(v["id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("000012345678"), "sealed");
    let audit: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE action = 'virtual_account.created' AND details->>'customer_id' = $1",
    )
    .bind(&oasis)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(audit.len(), 1);
    assert!(!audit[0].to_string().contains(IBAN) && !audit[0].to_string().contains("Oasis"), "{}", audit[0]);
    let (status, err) = ceo.call("POST", &va, Some(open.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("virtual_account_exists")));
    // Its customer is not deleted while it is open: nothing would be left in the app to close it.
    let (status, err) = acct.call("DELETE", &format!("{base}/customers/{oasis}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("virtual_account_open")));
    assert_eq!(viewer.ok("GET", &va, None).await["virtual_account"]["iban"], IBAN, "everyone who sees sales sees it");

    // --- Another company never reaches this customer ---------------------------------------------------------------
    let mut other = Browser::new(&app);
    other.register("Omar", &format!("va-other-{run}@falcon.ae"), "correct horse battery staple").await;
    let theirs = company(&mut other, "Other Trading LLC").await;
    for (method, path) in [("GET", ""), ("POST", ""), ("DELETE", ""), ("POST", "/refresh"), ("POST", "/statement")] {
        let p = format!("{theirs}/customers/{oasis}/virtual-account{path}");
        let body = json!({ "bank_account_id": main, "from": "2026-12-01", "to": "2026-12-01" });
        assert_eq!(other.call(method, &p, Some(body)).await.0, StatusCode::NOT_FOUND, "{method} {p}");
        let mine = format!("{va}{path}");
        let status = other.call(method, &mine, None).await.0;
        assert!(matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND), "{method} {mine}: {status}");
    }

    // --- Its invoices and statements say to pay into it -------------------------------------------------------------
    let inv = invoice(&mut ceo, &base, &oasis, "1000").await;
    let id = inv["id"].as_str().unwrap();
    assert_eq!(payee(&mut ceo, &base, &inv).await, IBAN);
    let st =
        ceo.ok("GET", &format!("{base}/customers/{oasis}/statement?to={}", fiscenvo::invoices::today()), None).await;
    assert_eq!(st["party"]["pay_to"], json!({ "iban": IBAN, "currency": "AED" }));
    let desert = customer(&mut ceo, &base, "Desert Rose").await;
    let plain = invoice(&mut ceo, &base, &desert, "300").await;
    assert_eq!(
        payee(&mut ceo, &base, &plain).await,
        "AE070331234567890123456",
        "other customers pay the company's account"
    );

    // A reference naming another customer's invoice must not override this virtual account.
    let mixed = format!(
        "Date,Description,Reference,Amount\n{},Paid to {IBAN},{},315.00\n",
        fiscenvo::invoices::today(),
        plain["number"].as_str().unwrap()
    );
    let imported =
        acct.ok("POST", &format!("{base}/bank/accounts/{main}/import"), Some(json!({"content":mixed}))).await;
    assert_eq!(imported["automation"]["invoices"], 0);
    let invoices = format!("{base}/invoices");
    assert_eq!(
        ceo.ok("GET", &format!("{invoices}/{}", plain["id"].as_str().unwrap()), None).await["payment_status"],
        "unpaid"
    );

    // --- A receipt naming it is matched to its invoice; the bank's statement of it names another -------------------
    acct.ok("POST", &format!("{feeds}/{feed}/sync"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{id}"), None).await["payment_status"], "paid");
    let second = invoice(&mut ceo, &base, &oasis, "300").await;
    let txs = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await;
    let t2 = txs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["amount"] == "315.00" && t["description"] != format!("Paid to {IBAN}"))
        .unwrap()["id"]
        .clone();
    let before = ceo.ok("GET", &format!("{base}/bank/transactions/{}/suggestions", t2.as_str().unwrap()), None).await;
    assert!(!before.to_string().contains("virtual_account"), "{before}");
    let statement = format!("{va}/statement");
    assert_eq!(
        viewer.call("POST", &statement, Some(json!({ "from": "2026-12-01", "to": "2026-12-01" }))).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, err) = acct.call("POST", &statement, Some(json!({ "from": "2026-12-02", "to": "2026-12-01" }))).await;
    assert_eq!((status, err["fields"]["to"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let s = acct.ok("POST", &statement, Some(json!({ "from": "2026-12-01", "to": "2026-12-01", "save": true }))).await;
    assert_eq!(s["lines"].as_array().unwrap().len(), 1);
    assert_eq!(s["lines"][0]["reference"], "TT2612010000417");
    let file = s["file_id"].as_str().unwrap();
    let linked = ceo.ok("GET", &format!("{base}/files?link=customer:{oasis}"), None).await;
    assert!(linked.to_string().contains(file), "kept in Files, linked to the customer: {linked}");
    let after = ceo.ok("GET", &format!("{base}/bank/transactions/{}/suggestions", t2.as_str().unwrap()), None).await;
    assert_eq!(
        (after[0]["id"].clone(), after[0]["reasons"].clone()),
        (second["id"].clone(), json!(["amount", "virtual_account"]))
    );

    // --- Closed: no longer printed; a new one can be opened later ----------------------------------------------------
    assert_eq!(acct.call("DELETE", &va, None).await.0, StatusCode::FORBIDDEN);
    fake.lock().unwrap().mode = "refused".into();
    assert_eq!(ceo.call("DELETE", &va, None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(ceo.ok("GET", &va, None).await["virtual_account"]["status"], "active");
    fake.lock().unwrap().mode.clear();
    fake.lock().unwrap().interrupt_close = Some(v["id"].as_str().unwrap().to_string());
    let (status, err) = ceo.call("DELETE", &va, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(ceo.ok("GET", &va, None).await["virtual_account"]["status"], "closing");
    let during = invoice(&mut ceo, &base, &oasis, "20").await;
    assert_eq!(payee(&mut ceo, &base, &during).await, "AE070331234567890123456");
    assert_eq!(payee(&mut ceo, &base, &inv).await, IBAN);
    let closed = ceo.ok("POST", &format!("{va}/refresh"), None).await;
    let closes: Vec<_> = fake
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["action"] == "close")
        .map(|c| c["idempotency_key"].clone())
        .collect();
    assert_eq!(closes.len(), 3);
    // The refused close's key is not used again (the bank would repeat its refusal); the retry keeps the new one.
    assert_ne!(closes[0], closes[1]);
    assert_eq!(closes[1], closes[2]);
    assert_eq!(closed["status"], "closed");
    let close = fake.lock().unwrap().calls.iter().rfind(|c| c["action"] == "close").unwrap().clone();
    assert_eq!(
        (close["id"].as_str(), close["connection"].as_str()),
        (Some("000012345678"), Some("conn-2")),
        "renewed connection used"
    );
    assert_eq!(close["idempotency_key"], format!("{}:close:1", v["id"].as_str().unwrap()));
    let later = invoice(&mut ceo, &base, &oasis, "10").await;
    assert_eq!(payee(&mut ceo, &base, &later).await, "AE070331234567890123456");
    assert_eq!(acct.call("DELETE", &format!("{base}/customers/{oasis}"), None).await.0, StatusCode::NO_CONTENT);

    // --- A lost answer: pending, then the same key at the bank; a bank that never got it gets it again ---------------
    fake.lock().unwrap().mode = "unavailable".into();
    let pending = ceo.ok("POST", &format!("{base}/customers/{desert}/virtual-account"), Some(open.clone())).await;
    assert_eq!((pending["status"].as_str(), pending["reason"].as_str()), (Some("pending"), Some("bank_unavailable")));
    fake.lock().unwrap().mode = String::new();
    let refreshed = ceo.ok("POST", &format!("{base}/customers/{desert}/virtual-account/refresh"), None).await;
    assert_eq!(refreshed["status"], "active", "{refreshed}");
    assert_eq!(refreshed["iban"], Value::Null, "an IBAN whose check digits fail is never printed");
    let keys: Vec<Value> = fake
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["idempotency_key"] == pending["id"])
        .map(|c| c["action"].clone())
        .collect();
    assert_eq!(keys, [json!("create"), json!("status")]);
    // Never reached the bank: `status` answers `not_found` and the same request goes again.
    let gulf = customer(&mut ceo, &base, "Gulf Foods").await;
    let gva = format!("{base}/customers/{gulf}/virtual-account");
    fake.lock().unwrap().mode = "lost".into();
    let p = ceo.ok("POST", &gva, Some(open.clone())).await;
    assert_eq!(p["status"], "pending");
    // Sent again into the bank's limit: refused for now, still pending (not "refused by the bank").
    fake.lock().unwrap().mode = "limited".into();
    let (status, err) = ceo.call("POST", &format!("{gva}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("bank_rate_limited")));
    assert_eq!(ceo.ok("GET", &gva, None).await["virtual_account"]["status"], "pending");
    fake.lock().unwrap().mode = String::new();
    let r = ceo.ok("POST", &format!("{gva}/refresh"), None).await;
    assert_eq!(r["status"], "active");
    let creates = fake
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["idempotency_key"] == p["id"] && c["action"] == "create")
        .count();
    assert_eq!(creates, 3, "sent again with the same key");

    // --- The same bank listed live: a test environment's account is never closed there ------------------------------
    let (live_url, live_fake) = fake_bridge(&db, false).await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: live_url, token: TOKEN.into() });
    let live = fiscenvo::app(AppState::new(db.clone(), cfg));
    let mut again = Browser::new(&live);
    assert_eq!(again.login_mfa(&format!("va-{run}@falcon.ae"), "correct horse battery staple").await.0, StatusCode::OK);
    let (status, err) = again.call("DELETE", &gva, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
    assert!(live_fake.lock().unwrap().calls.is_empty(), "nothing reached the live bank");

    // --- A reference in two customers' statements names neither ---------------------------------------------------
    acct.ok("POST", &format!("{gva}/statement"), Some(json!({ "from": "2026-12-01", "to": "2026-12-01" }))).await;
    let shared = ceo.ok("GET", &format!("{base}/bank/transactions/{}/suggestions", t2.as_str().unwrap()), None).await;
    assert!(!shared.to_string().contains("virtual_account"), "{shared}");

    // --- Closed by another request while the bank answers a statement: it stays closed --------------------------------
    let dva = format!("{base}/customers/{desert}/virtual-account");
    fake.lock().unwrap().close_meanwhile = Some(pending["id"].as_str().unwrap().to_string());
    let (status, err) =
        acct.call("POST", &format!("{dva}/statement"), Some(json!({ "from": "2026-12-01", "to": "2026-12-01" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("virtual_account_changed")));
    assert_eq!(ceo.ok("GET", &dva, None).await["virtual_account"]["status"], "closed");

    // --- Deleted while its virtual account is being opened: the deletion waits and is refused -----------------------
    let palm = customer(&mut ceo, &base, "Palm Stores").await;
    let pva = format!("{base}/customers/{palm}/virtual-account");
    fake.lock().unwrap().mode = "pending".into();
    // Another opening, not committed yet, holds the customer's live slot: this one waits right before its insert.
    let mut held = db.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO virtual_accounts (id, company_id, customer_id, status, data) \
         VALUES ($1, $2::uuid, $3::uuid, 'pending', '\\x00')",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(base.rsplit('/').next().unwrap())
    .bind(&palm)
    .execute(&mut *held)
    .await
    .unwrap();
    let (mut owner, path, body) = (ceo.clone(), pva.clone(), open.clone());
    let opening = tokio::spawn(async move { owner.call("POST", &path, Some(body)).await });
    common::wait_blocked(&db, 1, "INSERT INTO virtual_accounts").await;
    let (mut a, path) = (acct.clone(), format!("{base}/customers/{palm}"));
    let deleting = tokio::spawn(async move { a.call("DELETE", &path, None).await });
    // The deletion is done, or waits for the opening.
    for n in 0.. {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' \
             AND strpos(query, 'UPDATE customers SET deleted_at') > 0",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        if deleting.is_finished() || waiting > 0 {
            break;
        }
        assert!(n < 500, "the deletion neither ended nor waited");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    held.rollback().await.unwrap();
    let ((opened, v), (status, err)) = (opening.await.unwrap(), deleting.await.unwrap());
    assert_eq!((opened, v["status"].as_str()), (StatusCode::OK, Some("pending")), "{v}");
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("virtual_account_open")));
    assert_eq!(ceo.ok("GET", &pva, None).await["virtual_account"]["status"], "pending", "its customer is still there");
    fake.lock().unwrap().mode = String::new();
    // A customer with a closed virtual account is deleted, but never purged (its invoices printed the IBAN); nor is
    // one trashed with its account open all the same (an older deletion).
    ceo.ok("DELETE", &format!("{base}/customers/{desert}"), None).await;
    let both = [palm.as_str(), desert.as_str()];
    sqlx::query("UPDATE customers SET deleted_at = now() - interval '31 days' WHERE id::text = ANY($1)")
        .bind(both)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT customer_id) FROM virtual_accounts WHERE customer_id::text = ANY($1)",
    )
    .bind(both)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(kept, 2, "the customers and their virtual accounts stay");
    sqlx::query("UPDATE customers SET deleted_at = NULL WHERE id::text = ANY($1)")
        .bind(both)
        .execute(&db)
        .await
        .unwrap();

    // --- Refused: nothing is left behind; not supported: hidden for a day ---------------------------------------------
    let rose = customer(&mut ceo, &base, "Rose Cafe").await;
    let rva = format!("{base}/customers/{rose}/virtual-account");
    fake.lock().unwrap().mode = "invalid".into();
    let (status, err) = ceo.call("POST", &rva, Some(open.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bank_invalid_request")));
    assert!(ceo.ok("GET", &rva, None).await["virtual_account"].is_null());
    fake.lock().unwrap().mode = "not_supported".into();
    let (status, err) = ceo.call("POST", &rva, Some(open.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
    assert_eq!(ceo.ok("GET", &rva, None).await["offers"], json!([]), "the feature is hidden for this connection");
    let (status, err) = ceo.call("POST", &rva, Some(open.clone())).await;
    assert_eq!(
        (status, err["fields"]["bank_account_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );

    // --- The bridge is down: nothing is offered, the open one still prints --------------------------------------------
    let mut cfg = test_config(url);
    cfg.bank_bridge = Some(Bridge { url: "http://127.0.0.1:9".into(), token: TOKEN.into() });
    let down = fiscenvo::app(AppState::new(db.clone(), cfg));
    let mut again = Browser::new(&down);
    assert_eq!(again.login_mfa(&format!("va-{run}@falcon.ae"), "correct horse battery staple").await.0, StatusCode::OK);
    let g = again.ok("GET", &gva, None).await;
    assert_eq!(
        (g["virtual_account"]["status"].as_str(), g["offers"].as_array().map(Vec::len)),
        (Some("active"), Some(0))
    );
    let (status, err) = again.call("POST", &format!("{gva}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
}

/// A virtual account whose opening's answer was lost, restored from a backup into another company: asked about (and
/// closed) under the key the bank knows, the row's old id, so the bank never opens a second one.
#[tokio::test]
async fn restored_pending_virtual_account_keeps_its_key() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge(&db, true).await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("va-restore-{run}@falcon.ae"), pw).await;
    let connect = async |ceo: &mut Browser, base: &str, main: &str| {
        let feeds = format!("{base}/bank-feeds");
        let feed =
            ceo.ok("POST", &feeds, Some(json!({ "provider": "gulf" }))).await["id"].as_str().unwrap().to_string();
        ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
        ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    };
    let base = company(&mut ceo, "Falcon Trading LLC").await;
    let main = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "0" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    connect(&mut ceo, &base, &main).await;
    let oasis = customer(&mut ceo, &base, "Oasis Retail").await;
    fake.lock().unwrap().mode = "unavailable".into();
    let pending = ceo
        .ok("POST", &format!("{base}/customers/{oasis}/virtual-account"), Some(json!({ "bank_account_id": main })))
        .await;
    assert_eq!(pending["status"], "pending");
    fake.lock().unwrap().mode = String::new();

    let copy = company(&mut ceo, "Falcon Copy LLC").await;
    common::backup_into(&mut ceo, &base, &copy, pw).await;
    let accounts = ceo.ok("GET", &format!("{copy}/bank/accounts"), None).await;
    let main2 = accounts["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Main").unwrap()["id"].clone();
    connect(&mut ceo, &copy, main2.as_str().unwrap()).await;
    let customers = ceo.ok("GET", &format!("{copy}/customers"), None).await;
    let oasis2 = customers.as_array().unwrap().iter().find(|c| c["name"] == "Oasis Retail").unwrap()["id"].clone();
    let va = format!("{copy}/customers/{}/virtual-account", oasis2.as_str().unwrap());
    let restored = ceo.ok("GET", &va, None).await["virtual_account"].clone();
    assert_ne!(restored["id"], pending["id"], "a new row");
    let open = ceo.ok("POST", &format!("{va}/refresh"), None).await;
    assert_eq!((open["status"].as_str(), open["iban"].as_str()), (Some("active"), Some(IBAN)), "{open}");
    {
        let f = fake.lock().unwrap();
        assert_eq!(f.received, [pending["id"].as_str().unwrap()], "opened once");
        assert_eq!(f.calls.last().unwrap()["idempotency_key"], pending["id"], "asked under the key the bank knows");
    }
    ceo.ok("DELETE", &va, None).await;
    let close = fake.lock().unwrap().calls.last().unwrap().clone();
    assert_eq!(close["idempotency_key"], format!("{}:close", pending["id"].as_str().unwrap()));
}

/// A refused e-invoice corrected and handed over again still names the customer's virtual account as the payee account
/// (IBT-084), as it was issued: the company's own IBAN only for a customer without one.
#[tokio::test]
async fn a_corrected_e_invoice_keeps_the_virtual_account() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, _fake) = fake_bridge(&db, true).await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url.clone(), token: TOKEN.into() });
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("va-correct-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo, "Falcon Trading LLC").await;
    let main = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "0" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let feeds = format!("{base}/bank-feeds");
    let feed = ceo.ok("POST", &feeds, Some(json!({ "provider": "gulf" }))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let oasis = customer(&mut ceo, &base, "Oasis Retail").await;
    let va = ceo
        .ok("POST", &format!("{base}/customers/{oasis}/virtual-account"), Some(json!({ "bank_account_id": main })))
        .await;
    assert_eq!(va["iban"], IBAN);
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    let asp = json!({ "provider": "http", "endpoint_url": format!("{bridge_url}/asp"), "api_key": "k" });
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(asp)).await;

    let inv = invoice(&mut ceo, &base, &oasis, "1000").await;
    let id = inv["id"].as_str().unwrap();
    assert_eq!(payee(&mut ceo, &base, &inv).await, IBAN);
    let refused = ceo.ok("POST", &format!("{base}/invoices/{id}/submit"), None).await;
    assert_eq!(refused["einvoice"]["status"], "rejected", "{refused}");
    let corrected = ceo.ok("POST", &format!("{base}/invoices/{id}/einvoice/correct"), Some(json!({}))).await;
    assert_ne!(corrected["uuid"], inv["uuid"], "corrected and handed over again: {corrected}");
    assert_eq!(payee(&mut ceo, &base, &corrected).await, IBAN, "still the virtual account");

    // Closing after the invoice read the payee but before it can commit cannot freeze the old IBAN.
    let pending = draft(&mut ceo, &base, &oasis, "10").await;
    let path = format!("{base}/invoices/{}/issue", pending["id"].as_str().unwrap());
    let mut tx = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM companies WHERE id = (SELECT company_id FROM virtual_accounts WHERE id = $1::uuid) FOR UPDATE")
        .bind(va["id"].as_str().unwrap()).fetch_one(&mut *tx).await.unwrap();
    let close_during_issue = async {
        common::wait_behind(&db, holder, 1).await;
        sqlx::query("UPDATE virtual_accounts SET status='closing' WHERE id = $1::uuid")
            .bind(va["id"].as_str().unwrap())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    };
    let ((status, err), ()) = tokio::join!(ceo.call("POST", &path, None), close_during_issue);
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("virtual_account_changed")));
    // A definitive refusal at the bank leaves it active.
    sqlx::query("UPDATE virtual_accounts SET status='active' WHERE id = $1::uuid")
        .bind(va["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();

    // Replacing a sandbox connection with a live one leaves issued documents alone, but no
    // further payment instructions may direct funds to the old test number.
    let (live_url, live_fake) = fake_bridge(&db, false).await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: live_url, token: TOKEN.into() });
    let live = fiscenvo::app(AppState::new(db.clone(), cfg));
    let mut again = Browser::new(&live);
    assert_eq!(
        again.login_mfa(&format!("va-correct-{run}@falcon.ae"), "correct horse battery staple").await.0,
        StatusCode::OK
    );
    let new = invoice(&mut again, &base, &oasis, "20").await;
    assert_eq!(payee(&mut again, &base, &new).await, "AE070331234567890123456");
    let path = format!("{base}/customers/{oasis}/statement?to={}", fiscenvo::invoices::today());
    assert!(again.ok("GET", &path, None).await["party"]["pay_to"].is_null());
    let path = format!("{base}/customers/{oasis}/virtual-account");
    assert_eq!(again.ok("GET", &path, None).await["virtual_account"]["sandbox_disconnected"], true);
    assert_eq!(payee(&mut again, &base, &corrected).await, IBAN);
    assert!(live_fake.lock().unwrap().calls.is_empty());
}

async fn statement_account() -> Option<(sqlx::PgPool, Browser, Shared, String, String, String, Value)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge(&db, true).await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("va-refs-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo, "Falcon Trading LLC").await;
    let main = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "0" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let feeds = format!("{base}/bank-feeds");
    let feed = ceo.ok("POST", &feeds, Some(json!({ "provider": "gulf" }))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let oasis = customer(&mut ceo, &base, "Oasis Retail").await;
    let va = format!("{base}/customers/{oasis}/virtual-account");
    let opened = ceo.ok("POST", &va, Some(json!({ "bank_account_id": main }))).await;
    Some((db, ceo, fake, base, main, oasis, opened))
}

#[tokio::test]
async fn virtual_statements_refuse_incomplete_evidence() {
    let Some((_, mut ceo, fake, base, _, oasis, _)) = statement_account().await else { return };
    let path = format!("{base}/customers/{oasis}/virtual-account/statement");
    let range = |save: bool| json!({"from":"2026-12-01","to":"2026-12-01","save":save});
    let records = |n: usize| json!({"lines": (0..n).map(|id| json!({"id":format!("L{id}"),"booking_date":"2026-12-01","amount":"1.00","currency":"AED"})).collect::<Vec<_>>()});
    fake.lock().unwrap().next_statement = Some(records(5000));
    let full = ceo.ok("POST", &path, Some(range(false))).await;
    assert_eq!(full["lines"].as_array().unwrap().len(), 5000);
    for (answer, save) in [
        (records(5001), false),
        (json!({"next_cursor":"more","lines":[]}), true),
        (json!({"lines":[{"id":"bad","currency":"AED"}]}), true),
        (json!({}), true),
    ] {
        fake.lock().unwrap().next_statement = Some(answer);
        let (status, err) = ceo.call("POST", &path, Some(range(save))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("virtual_statement_incomplete")));
    }
    let linked = ceo.ok("GET", &format!("{base}/files?link=customer:{oasis}"), None).await;
    assert!(!linked.to_string().contains("Virtual account"));
}

/// Two statements of one virtual account asked at once, the bank naming another reference in each: both references are
/// kept, so a receipt naming either is suggested for the customer's invoice.
#[tokio::test]
async fn overlapping_statements_keep_both_references() {
    let Some((db, mut ceo, fake, base, main, oasis, opened)) = statement_account().await else { return };
    let va = format!("{base}/customers/{oasis}/virtual-account");
    let invoices = [invoice(&mut ceo, &base, &oasis, "300").await, invoice(&mut ceo, &base, &oasis, "400").await];
    fake.lock().unwrap().refs = vec!["RA0000001", "RB0000002"];
    // Both have the bank's answer before either writes it.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM virtual_accounts WHERE id = $1::uuid FOR UPDATE")
        .bind(opened["id"].as_str().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    // Waits count sessions behind this one only: other tests touch virtual accounts at the same time.
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await.unwrap();
    let (statement, day) = (format!("{va}/statement"), json!({ "from": "2026-12-01", "to": "2026-12-01" }));
    let mut other = ceo.clone();
    // One after the other at the bank (each holds the connection's lease for its call), then both wait to write.
    let (one, two, ()) = tokio::join!(
        ceo.call("POST", &statement, Some(day.clone())),
        async {
            common::wait_behind(&db, holder, 1).await;
            other.call("POST", &statement, Some(day)).await
        },
        async {
            common::wait_behind(&db, holder, 2).await;
            tx.commit().await.unwrap();
        }
    );
    assert!(one.0.is_success() && two.0.is_success(), "{one:?} {two:?}");
    let today = fiscenvo::invoices::today();
    let csv = format!(
        "Date,Description,Amount\n{today},INWARD TT REF RA0000001,315.00\n{today},INWARD TT REF RB0000002,420.00\n"
    );
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{main}/import"),
        Some(json!({ "content": csv, "filename": "s.csv" })),
    )
    .await;
    // Each receipt names the account by a reference of its statement, and its amount: matched to its invoice.
    for inv in &invoices {
        let now = ceo.ok("GET", &format!("{base}/invoices/{}", inv["id"].as_str().unwrap()), None).await;
        assert_eq!(now["payment_status"], "paid", "{}", now["totals"]);
    }
}

/// A statement's new reference written while the account is being closed: the closing changes its status only, so the
/// reference stays and a receipt naming it is still suggested for the customer's invoice.
#[tokio::test]
async fn closing_keeps_a_statements_references() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge(&db, true).await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("va-close-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo, "Falcon Trading LLC").await;
    let main = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "0" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let feeds = format!("{base}/bank-feeds");
    let feed = ceo.ok("POST", &feeds, Some(json!({ "provider": "gulf" }))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let oasis = customer(&mut ceo, &base, "Oasis Retail").await;
    let va = format!("{base}/customers/{oasis}/virtual-account");
    let opened = ceo.ok("POST", &va, Some(json!({ "bank_account_id": main }))).await;
    let inv = invoice(&mut ceo, &base, &oasis, "300").await;
    fake.lock().unwrap().refs = vec!["RC0000003"];
    // The statement has the bank's answer and waits to write it; the close reads the account before that, and writes
    // after it.
    let mut tx = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await.unwrap();
    sqlx::query("SELECT 1 FROM virtual_accounts WHERE id = $1::uuid FOR UPDATE")
        .bind(opened["id"].as_str().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (statement, day) = (format!("{va}/statement"), json!({ "from": "2026-12-01", "to": "2026-12-01" }));
    let mut other = ceo.clone();
    let (stated, closed, ()) = tokio::join!(
        ceo.call("POST", &statement, Some(day)),
        async {
            common::wait_behind(&db, holder, 1).await;
            other.call("DELETE", &va, None).await
        },
        async {
            common::wait_behind(&db, holder, 2).await;
            tx.commit().await.unwrap();
        }
    );
    assert!(stated.0.is_success() && closed.0.is_success(), "{stated:?} {closed:?}");
    assert_eq!(ceo.ok("GET", &va, None).await["virtual_account"]["status"], "closed");
    let today = fiscenvo::invoices::today();
    let csv = format!("Date,Description,Amount\n{today},INWARD TT REF RC0000003,315.00\n");
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{main}/import"),
        Some(json!({ "content": csv, "filename": "s.csv" })),
    )
    .await;
    let now = ceo.ok("GET", &format!("{base}/invoices/{}", inv["id"].as_str().unwrap()), None).await;
    assert_eq!(now["payment_status"], "paid", "{}", now["totals"]);
}
