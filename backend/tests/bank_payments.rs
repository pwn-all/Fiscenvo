//! Supplier payments and utility bills through the bank bridge (docs/BANK-PAYMENTS.md, protocol in
//! docs/BANK-CONNECTORS.md): the owner's switch, roles and token scopes, the sandbox/live confirmation, one
//! instruction per transfer with a stable idempotency key, statuses back on the batch and its bills, a rejected
//! payment reopening its bills, an unanswered send kept from every other way of paying, sent again with the same
//! keys, `not_supported` hiding the feature, a bridge that is down, another company, and the bank line paying the
//! bills as for a file.
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::{Json, Router, routing::get, routing::post};
use common::{Browser, test_config};
use fiscenvo::bankfeeds::Bridge;
use fiscenvo::{AppState, app, crypto};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "bridge-secret";

#[derive(Default)]
struct Fake {
    /// Every call: (path, body).
    calls: Vec<(String, Value)>,
    /// Status of each idempotency key the bank holds (sent and recorded).
    held: HashMap<String, &'static str>,
    /// The next payment request is answered with this error, recorded (`true`) or not.
    fail_next: Option<(&'static str, bool)>,
    /// Bill payments answer `not_supported` (the bank has them off for this client).
    bills_off: bool,
    /// Everything answers 503.
    down: bool,
    /// What the next `POST /v1/events` gives (a bank's pushes, as the bridge queued them).
    events: Vec<Value>,
}

type Shared = Arc<Mutex<Fake>>;

fn reply(code: StatusCode, v: Value) -> (StatusCode, Json<Value>) {
    (code, Json(v))
}

/// The answer to a payments or bill payments request (or a status call): each key as the bank holds it.
fn states(f: &Fake, keys: &[Value]) -> Value {
    let list: Vec<Value> = keys
        .iter()
        .map(|k| {
            let key = k["idempotency_key"].as_str().unwrap();
            match f.held.get(key) {
                Some(s) => {
                    json!({ "idempotency_key": key, "status": s, "reference": format!("REF-{}", &key[key.len() - 1..]),
                                   "reason": (*s == "rejected").then_some("ACCOUNT_CLOSED") })
                }
                None => json!({ "idempotency_key": key, "status": "not_found" }),
            }
        })
        .collect();
    json!({ "payments": list })
}

async fn fake_bridge() -> (String, Shared) {
    let fake: Shared = Arc::default();
    let handle = |f: Shared, path: &'static str| {
        post(move |h: HeaderMap, Json(b): Json<Value>| async move {
            let mut f = f.lock().unwrap();
            f.calls.push((path.into(), b.clone()));
            if h.get("authorization").and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {TOKEN}")) {
                return reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
            }
            if f.down {
                return reply(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({ "error": "provider_unavailable", "message": "down" }),
                );
            }
            let bills = path.starts_with("/v1/bill_payments");
            if bills && f.bills_off {
                return reply(StatusCode::NOT_IMPLEMENTED, json!({ "error": "not_supported", "message": "off" }));
            }
            match path {
                "/v1/connections" => reply(StatusCode::OK, json!({ "status": "connected", "connection": "conn-1" })),
                "/v1/accounts" => reply(
                    StatusCode::OK,
                    json!({ "accounts": [
                    { "id": "ext-aed", "name": "Current", "iban": "AE070331234567890123456", "currency": "AED" }] }),
                ),
                "/v1/bill_payments/billers" => reply(
                    StatusCode::OK,
                    json!({ "billers": [
                    { "id": "POWER", "name": "Power and water", "needs_type": false, "needs_auth_code": false },
                    { "id": "TOLLS", "name": "Road tolls", "needs_type": false, "needs_auth_code": true }] }),
                ),
                "/v1/bill_payments/inquiry" => {
                    if b["consumer_number"] == "0" {
                        return reply(
                            StatusCode::BAD_REQUEST,
                            json!({ "error": "invalid_request", "message": "no bill" }),
                        );
                    }
                    reply(
                        StatusCode::OK,
                        json!({ "amount_due": "315.00", "currency": "AED", "bill_reference": "B-77",
                                                  "customer_name": "Falcon Trading" }),
                    )
                }
                "/v1/payments" | "/v1/bill_payments" => {
                    let keys = b["payments"].as_array().unwrap().clone();
                    if let Some((code, recorded)) = f.fail_next.take() {
                        if recorded {
                            for k in &keys {
                                f.held.insert(k["idempotency_key"].as_str().unwrap().into(), "pending");
                            }
                        }
                        let status = if code == "provider_unavailable" {
                            StatusCode::BAD_GATEWAY
                        } else {
                            StatusCode::BAD_REQUEST
                        };
                        return reply(status, json!({ "error": code, "message": "x" }));
                    }
                    for k in &keys {
                        let key = k["idempotency_key"].as_str().unwrap().to_string();
                        // A key the bank holds is never paid again: the first one's status comes back.
                        let status = if k["amount"] == "13.13" { "rejected" } else { "pending" };
                        f.held.entry(key).or_insert(status);
                    }
                    reply(StatusCode::OK, states(&f, &keys))
                }
                "/v1/events" => {
                    reply(StatusCode::OK, json!({ "events": std::mem::take(&mut f.events), "more": false }))
                }
                // Every IBAN belongs to another holder.
                "/v1/verify_iban" => reply(
                    StatusCode::OK,
                    json!({ "iban": b["iban"], "valid": true, "result": "not_matched", "account_title": "OthXXX",
                            "checked_at": "2026-12-14T10:00:00Z" }),
                ),
                _ => reply(StatusCode::OK, states(&f, b["payments"].as_array().unwrap())),
            }
        })
    };
    let router = Router::new()
        .route(
            "/v1/providers",
            get(|| async {
                Json(json!({ "providers": [
                    { "id": "paybank", "name": "Pay Bank", "country": "AE", "auth": "credentials",
                      "fields": [{ "name": "client_id", "label": "Client id", "secret": false, "required": true }],
                      "features": ["statements", "payments", "bill_payments", "verify_iban", "events"], "sandbox": true },
                    { "id": "plainbank", "name": "Plain Bank", "country": "AE", "auth": "credentials", "fields": [],
                      "features": ["statements"] }] }))
            }),
        )
        .route("/v1/connections", handle(fake.clone(), "/v1/connections"))
        .route("/v1/accounts", handle(fake.clone(), "/v1/accounts"))
        .route("/v1/payments", handle(fake.clone(), "/v1/payments"))
        .route("/v1/payments/status", handle(fake.clone(), "/v1/payments/status"))
        .route("/v1/bill_payments", handle(fake.clone(), "/v1/bill_payments"))
        .route("/v1/bill_payments/status", handle(fake.clone(), "/v1/bill_payments/status"))
        .route("/v1/bill_payments/billers", handle(fake.clone(), "/v1/bill_payments/billers"))
        .route("/v1/bill_payments/inquiry", handle(fake.clone(), "/v1/bill_payments/inquiry"))
        .route("/v1/verify_iban", handle(fake.clone(), "/v1/verify_iban"))
        .route("/v1/events", handle(fake.clone(), "/v1/events"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, fake)
}

async fn member(app: &Router, owner: &mut Browser, base: &str, role: &str, run: &str) -> Browser {
    let email = format!("{role}-pay-{run}@falcon.ae");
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

async fn bearer(app: &Router, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn day(offset: i64) -> String {
    (time::OffsetDateTime::now_utc().date() + time::Duration::days(offset)).to_string()
}

async fn company(b: &mut Browser, name: &str) -> String {
    let profile = json!({
        "legal_name": format!("{name} LLC"), "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn bill(supplier: &str, number: &str, net: &str, vat: &str) -> Value {
    json!({ "date": day(-3), "supplier_name": supplier, "document_number": number, "description": "Supplies",
            "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat,
            "treatment": "standard", "paid_at": day(10), "payment_method": "bank_transfer" })
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn supplier_payments_through_the_bank() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pay-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = company(&mut ceo, "Falcon").await;
    let base = format!("/api/companies/{cid}");
    let mut adm = member(&app, &mut ceo, &base, "admin", &run).await;
    let mut acc = member(&app, &mut ceo, &base, "accountant", &run).await;
    let mut viewer = member(&app, &mut ceo, &base, "viewer", &run).await;
    let batches = format!("{base}/payment-batches");

    // --- The account, its bank connection and the bills -----------------------------------------------------
    let main = id(&ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE950210000000693123456" })),
        )
        .await);
    let feeds = format!("{base}/bank-feeds");
    let options = format!("{batches}/bank?account_id={main}");
    assert_eq!(acc.ok("GET", &options, None).await["payments"], Value::Null, "no connection yet");
    let feed =
        id(&ceo.ok("POST", &feeds, Some(json!({ "provider": "paybank", "credentials": { "client_id": "c" } }))).await);
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let o = acc.ok("GET", &options, None).await;
    assert_eq!(
        (&o["enabled"], &o["payments"]["sandbox"], &o["payments"]["provider_name"]),
        (&json!(false), &json!(true), &json!("Pay Bank")),
        "offered, not allowed yet: {o}"
    );
    assert_eq!(viewer.call("GET", &options, None).await.0, StatusCode::FORBIDDEN);
    let sup = format!("{base}/suppliers");
    acc.ok("POST", &sup, Some(json!({ "name": "Gulf Paper", "iban": "AE580260001015333439201", "bic": "EBILAEAD" })))
        .await;
    let desert =
        id(&acc.ok("POST", &sup, Some(json!({ "name": "Desert Ink", "iban": "AE070331234567890123456" }))).await);
    let exp = format!("{base}/expenses");
    let g1 = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-1", "100", "5"))).await);
    let d1 = id(&ceo.ok("POST", &exp, Some(bill("Desert Ink", "DI-1", "200", "10"))).await);

    // --- The owner's switch and the purpose code ---------------------------------------------------------------
    let settings = format!("{batches}/settings");
    let mut rules = ceo.ok("GET", &settings, None).await;
    assert_eq!(rules["bank_payments"], false, "off until the owner allows it");
    rules["bank_payments"] = json!(true);
    assert_eq!(adm.call("PUT", &settings, Some(rules.clone())).await.0, StatusCode::FORBIDDEN, "the owner's decision");
    let mut purpose = ceo.ok("GET", &settings, None).await;
    purpose["bank_purpose"] = json!("goods");
    let (s, e) = adm.call("PUT", &settings, Some(purpose.clone())).await;
    assert_eq!((s, e["fields"]["bank_purpose"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    purpose["bank_purpose"] = json!(" gdi ");
    assert_eq!(adm.ok("PUT", &settings, Some(purpose)).await["bank_purpose"], "GDI", "an admin sets the code");

    let batch = acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g1, d1] }))).await;
    let (b1, number) = (id(&batch), batch["number"].as_str().unwrap().to_string());
    assert_eq!(batch["status"], "approved");
    let send = format!("{batches}/{b1}/bank-send");
    let (s, e) = adm.call("POST", &send, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_payments_off")));
    let mut rules = ceo.ok("GET", &settings, None).await;
    rules["bank_payments"] = json!(true);
    ceo.ok("PUT", &settings, Some(rules)).await;
    let detail = adm.ok("GET", &format!("{batches}/{b1}"), None).await;
    assert_eq!(
        detail["bank_route"],
        json!({ "provider_name": "Pay Bank", "sandbox": true, "enabled": true, "purpose": "GDI", "iban_warnings": [],
                "file_downloaded": false }),
        "the confirmation step's facts"
    );
    assert!(acc.ok("GET", &format!("{batches}/{b1}"), None).await.get("bank_route").is_none(), "admins only");

    // --- Who may send it ----------------------------------------------------------------------------------------
    for (who, b) in [("accountant", &mut acc), ("viewer", &mut viewer)] {
        assert_eq!(b.call("POST", &send, Some(json!({ "live": false }))).await.0, StatusCode::FORBIDDEN, "{who}");
    }
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = |scope: &str| json!({ "name": format!("Bot {scope}"), "scope": scope, "expires_days": 30 });
    let write =
        ceo.ok("POST", &format!("{base}/tokens"), Some(token("write"))).await["token"].as_str().unwrap().to_string();
    let (s, e) = bearer(&app, &write, &send, json!({ "live": false })).await;
    assert_eq!(
        (s, e["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("insufficient_scope")),
        "money needs the full scope"
    );
    let (s, e) = adm.call("POST", &send, Some(json!({ "live": true }))).await;
    assert_eq!(
        (s, e["error"].as_str()),
        (StatusCode::CONFLICT, Some("bank_mode_changed")),
        "confirmed live, but a sandbox"
    );
    assert!(fake.lock().unwrap().calls.iter().all(|c| !c.0.starts_with("/v1/payments")), "nothing sent so far");

    // --- Sent: one instruction per transfer, keys from the batch --------------------------------------------------
    let sent = adm.ok("POST", &send, Some(json!({ "live": false }))).await;
    assert_eq!(sent["status"], "sent", "{sent}");
    assert_eq!(sent["bank"]["sandbox"], true);
    let statuses: Vec<&str> =
        sent["bank"]["payments"].as_array().unwrap().iter().map(|p| p["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["pending", "pending"]);
    let body = fake.lock().unwrap().calls.iter().rev().find(|c| c.0 == "/v1/payments").unwrap().1.clone();
    assert_eq!((body["provider"].as_str(), body["connection"].as_str()), (Some("paybank"), Some("conn-1")));
    assert_eq!(
        (body["account"].as_str(), body["batch_key"].as_str(), body["purpose"].as_str()),
        (Some("ext-aed"), Some(b1.as_str()), Some("GDI"))
    );
    let p0 = &body["payments"][0];
    assert_eq!(p0["idempotency_key"], format!("{b1}:{number}-1"));
    assert_eq!(
        (
            p0["amount"].as_str(),
            p0["currency"].as_str(),
            p0["creditor_iban"].as_str(),
            p0["creditor_bic"].as_str(),
            p0["remittance"].as_str()
        ),
        (Some("105.00"), Some("AED"), Some("AE580260001015333439201"), Some("EBILAEAD"), Some("GP-1"))
    );
    assert_eq!(body["payments"][1]["amount"], "210.00");
    let due = acc.ok("GET", &format!("{batches}/bills?account_id={main}"), None).await;
    let row = due["bills"].as_array().unwrap().iter().find(|b| b["id"] == g1.as_str()).unwrap().clone();
    assert_eq!((row["state"].as_str(), row["batch"]["bank"].as_str()), (Some("in_progress"), Some("pending")), "{row}");
    let (s, e) = adm.call("POST", &send, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("batch_status")), "never sent twice");
    for path in [format!("{batches}/{b1}/cancel"), format!("{batches}/{b1}/mark-sent")] {
        assert_eq!(acc.call("POST", &path, None).await.0, StatusCode::CONFLICT, "{path}");
    }
    assert_eq!(acc.call("GET", &format!("{batches}/{b1}/file?format=pain001"), None).await.0, StatusCode::CONFLICT);
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let row = audit.as_array().unwrap().iter().find(|a| a["action"] == "payment_batch.bank_sent").unwrap().clone();
    assert_eq!(row["details"], json!({ "batch_id": b1, "payments": 2, "attempt": 1 }), "ids and counts only");

    // --- The bank's answers: one paid, one rejected (its bill is open again) ---------------------------------------
    {
        let mut f = fake.lock().unwrap();
        f.held.insert(format!("{b1}:{number}-1"), "completed");
        f.held.insert(format!("{b1}:{number}-2"), "rejected");
    }
    let checked = acc.ok("POST", &format!("{batches}/{b1}/bank-status"), None).await;
    let pays = checked["bank"]["payments"].as_array().unwrap();
    assert_eq!((pays[0]["status"].as_str(), pays[1]["status"].as_str()), (Some("completed"), Some("rejected")));
    assert_eq!(
        (pays[1]["reason"].as_str(), pays[1]["released"][0]["expense_id"].as_str()),
        (Some("ACCOUNT_CLOSED"), Some(d1.as_str()))
    );
    assert_eq!(
        (checked["status"].as_str(), checked["total"].as_str(), checked["bills"].as_u64()),
        (Some("sent"), Some("105.00"), Some(1))
    );
    let due = acc.ok("GET", &format!("{batches}/bills?account_id={main}"), None).await;
    let row = due["bills"].as_array().unwrap().iter().find(|b| b["id"] == d1.as_str()).unwrap().clone();
    assert_eq!((row["state"].as_str(), &row["batch"]), (Some("unpaid"), &Value::Null), "reopened: {row}");
    let again = acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [d1] }))).await;
    assert_eq!(again["status"], "approved", "the reopened bill is paid in a new batch");
    acc.ok("POST", &format!("{batches}/{}/cancel", id(&again)), None).await;
    // The bank line pays the bill as for a file.
    let statement = format!("Date,Description,Amount\n{},TRANSFER {number}-1,-105.00\n", day(0));
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{main}/import"),
        Some(json!({ "content": statement, "filename": "s.csv" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await;
    let line = id(&lines["items"][0]);
    acc.ok(
        "POST",
        &format!("{base}/bank/transactions/{line}/match"),
        Some(json!({ "links": [{ "kind": "batch", "id": b1 }] })),
    )
    .await;
    assert_eq!(acc.ok("GET", &format!("{batches}/{b1}"), None).await["status"], "paid");

    // --- No answer: the batch is held from every other way of paying, then sent again with the same keys ------------
    let g2 = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-2", "300", "15"))).await);
    let b2 = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g2] }))).await);
    fake.lock().unwrap().fail_next = Some(("provider_unavailable", false));
    let send2 = format!("{batches}/{b2}/bank-send");
    let (s, e) = adm.call("POST", &send2, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("bank_unavailable")));
    let held = acc.ok("GET", &format!("{batches}/{b2}"), None).await;
    assert_eq!(
        (held["status"].as_str(), held["bank"]["payments"][0]["status"].as_str()),
        (Some("approved"), Some("unknown"))
    );
    assert_eq!(held["bank"]["live"], true);
    assert_eq!(
        acc.call("GET", &format!("{batches}/{b2}/file?format=csv"), None).await.0,
        StatusCode::CONFLICT,
        "no file"
    );
    assert_eq!(acc.call("POST", &format!("{batches}/{b2}/mark-sent"), None).await.0, StatusCode::CONFLICT);
    assert_eq!(acc.call("POST", &format!("{batches}/{b2}/cancel"), None).await.0, StatusCode::CONFLICT);
    // Automation asks the bank (statuses only): it has nothing yet, and so soon that stays "unknown".
    let auto = acc.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(auto["bank_payments"]["checked"], 1, "{}", auto["bank_payments"]);
    let held = acc.ok("GET", &format!("{batches}/{b2}"), None).await;
    assert_eq!(held["bank"]["payments"][0]["status"], "unknown");
    assert!(fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/payments").count() == 2, "automation never sends");
    let resent = adm.ok("POST", &send2, Some(json!({ "live": false }))).await;
    assert_eq!((resent["status"].as_str(), resent["bank"]["attempts"].as_array().unwrap().len()), (Some("sent"), 2));
    let keys: Vec<Value> = fake
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c.0 == "/v1/payments")
        .rev()
        .take(2)
        .map(|c| c.1["payments"][0]["idempotency_key"].clone())
        .collect();
    assert_eq!(keys[0], keys[1], "the same key: the bank never pays it twice");
    // A refusal before the bank (here: a rate limit) undoes the attempt: the batch is as it was.
    let g3 = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-3", "40", "2"))).await);
    let b3 = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g3] }))).await);
    fake.lock().unwrap().fail_next = Some(("rate_limited", false));
    let (s, e) = adm.call("POST", &format!("{batches}/{b3}/bank-send"), Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("bank_rate_limited")));
    let undone = acc.ok("GET", &format!("{batches}/{b3}"), None).await;
    assert_eq!((undone["status"].as_str(), &undone["bank"]), (Some("approved"), &Value::Null), "{e}");
    acc.ok("POST", &format!("{batches}/{b3}/cancel"), None).await;
    // Everything rejected: the batch is cancelled and its bills open.
    let g4 = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-4", "12.50", "0.63"))).await);
    let b4 = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g4] }))).await);
    let out = adm.ok("POST", &format!("{batches}/{b4}/bank-send"), Some(json!({ "live": false }))).await;
    assert_eq!(
        (out["status"].as_str(), out["bank"]["payments"][0]["status"].as_str()),
        (Some("cancelled"), Some("rejected"))
    );

    // --- A bank file downloaded: never sent through the bank as well (it could be paid twice) --------------------
    let sent_before = fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/payments").count();
    let d2 = id(&ceo.ok("POST", &exp, Some(bill("Desert Ink", "DI-2", "40", "2"))).await);
    let b5 = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [d2] }))).await);
    assert_eq!(acc.call("GET", &format!("{batches}/{b5}/file?format=csv"), None).await.0, StatusCode::OK);
    let held = adm.ok("GET", &format!("{batches}/{b5}"), None).await;
    assert!(held["file_at"].is_string() && held["bank_route"]["file_downloaded"] == true, "{held}");
    // The file as it left is kept in Tax archive → Bank files, linked to its batch (owners and admins open it).
    let kept = adm.ok("GET", &format!("{base}/files?link=payment_batch:{b5}"), None).await;
    let kept = kept.as_array().unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0]["folder"], "Tax archive / Bank files", "{kept:?}");
    let until = format!("{}-12-31", fiscenvo::invoices::today().year() + 7);
    assert_eq!(kept[0]["keep_until"], until.as_str(), "a payment file supports the Corporate Tax return: 7 years");
    assert!(kept[0]["name"].as_str().unwrap().ends_with(".csv"));
    assert_eq!(
        acc.ok("GET", &format!("{base}/files?link=payment_batch:{b5}"), None).await,
        json!([]),
        "the archive is closed to an accountant"
    );
    let (s, e) = adm.call("POST", &format!("{batches}/{b5}/bank-send"), Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("batch_file_downloaded")));
    acc.ok("POST", &format!("{batches}/{b5}/cancel"), None).await;
    // A batch whose file left before the batch kept that record: the audit log tells.
    let b6 = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [d2] }))).await);
    sqlx::query(
        "INSERT INTO audit_log (company_id, action, details) \
         VALUES ($1::uuid, 'payment_batch.exported', jsonb_build_object('batch_id', $2::text, 'format', 'csv'))",
    )
    .bind(&cid)
    .bind(&b6)
    .execute(&db)
    .await
    .unwrap();
    let (s, e) = adm.call("POST", &format!("{batches}/{b6}/bank-send"), Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("batch_file_downloaded")));
    acc.ok("POST", &format!("{batches}/{b6}/cancel"), None).await;
    assert_eq!(fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/payments").count(), sent_before);

    // --- A supplier whose IBAN the bank did not confirm: the owner or admin confirms before it goes -------------
    let checked = acc.ok("POST", &format!("{base}/suppliers/{desert}/iban-check"), None).await;
    assert_eq!(checked["result"], "not_matched");
    let b7 = id(&acc.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [d2] }))).await);
    let route = adm.ok("GET", &format!("{batches}/{b7}"), None).await["bank_route"].clone();
    assert_eq!(
        route["iban_warnings"],
        json!([{ "supplier_id": desert, "name": "Desert Ink", "result": "not_matched", "valid": true }]),
        "{route}"
    );
    let send7 = format!("{batches}/{b7}/bank-send");
    let (s, e) = adm.call("POST", &send7, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("iban_unconfirmed")));
    assert_eq!(fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/payments").count(), sent_before);
    let sent7 = adm.ok("POST", &send7, Some(json!({ "live": false, "ibans_confirmed": true }))).await;
    assert_eq!(sent7["status"], "sent", "{sent7}");
    let audit: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1::uuid \
         AND action = 'payment_batch.iban_warnings_confirmed'",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(audit.len(), 1);
    assert!(audit[0].contains(&b7) && audit[0].contains(&desert) && !audit[0].contains("AE07"), "ids only: {audit:?}");
    assert_eq!(acc.call("GET", &format!("{batches}/{b7}/file?format=csv"), None).await.0, StatusCode::CONFLICT);

    // --- The bridge is down; bill payments off at the bank; another company ------------------------------------
    fake.lock().unwrap().down = true;
    let (s, e) = acc.call("POST", &format!("{batches}/{b2}/bank-status"), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("bank_unavailable")));
    fake.lock().unwrap().down = false;
    fake.lock().unwrap().bills_off = true;
    let q = json!({ "account_id": main, "biller": "POWER", "consumer_number": "2001234567" });
    let (s, e) = acc.call("POST", &format!("{batches}/bill-inquiry"), Some(q.clone())).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
    assert_eq!(acc.ok("GET", &options, None).await["bill_payments"], Value::Null, "hidden for this connection now");
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await; // loading the accounts asks again
    fake.lock().unwrap().bills_off = false;
    let mut other = Browser::new(&app);
    other.register("Omar", &format!("pay-other-{run}@falcon.ae"), "correct horse battery staple").await;
    let other_cid = company(&mut other, "Other").await;
    let theirs = format!("/api/companies/{other_cid}/payment-batches");
    assert_eq!(other.call("GET", &format!("{batches}/{b2}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        other.call("POST", &format!("{theirs}/{b2}/bank-send"), Some(json!({ "live": false }))).await.0,
        StatusCode::NOT_FOUND
    );
    let o = other.ok("GET", &format!("{theirs}/bank?account_id={main}"), None).await;
    assert_eq!(
        (&o["payments"], &o["bill_payments"]),
        (&Value::Null, &Value::Null),
        "another company's account and connection"
    );
    let (s, _) = other.call("POST", &format!("{theirs}/bill-inquiry"), Some(q.clone())).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // --- A utility bill: inquiry, a batch of method `biller`, the second approval, through the bank ---------------
    let o = acc.ok("GET", &options, None).await;
    assert_eq!(
        o["bill_payments"]["billers"][1],
        json!({ "id": "TOLLS", "name": "Road tolls", "needs_type": false, "needs_auth_code": true })
    );
    let due = acc.ok("POST", &format!("{batches}/bill-inquiry"), Some(q)).await;
    assert_eq!(
        due,
        json!({ "amount_due": "315.00", "currency": "AED", "bill_reference": "B-77", "customer_name": "Falcon Trading" })
    );
    let (s, e) = acc
        .call(
            "POST",
            &format!("{batches}/bill-inquiry"),
            Some(json!({ "account_id": main, "biller": "POWER", "consumer_number": "12; DROP" })),
        )
        .await;
    assert_eq!(
        (s, e["fields"]["biller.consumer_number"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let mut threshold = ceo.ok("GET", &settings, None).await;
    threshold["approval_threshold_aed"] = json!("100");
    ceo.ok("PUT", &settings, Some(threshold)).await;
    let power = id(&ceo.ok("POST", &exp, Some(bill("Power Authority", "P-12", "300", "15"))).await);
    let utility = json!({ "account_id": main, "expense_ids": [power], "method": "biller",
                          "biller": { "biller": "TOLLS", "name": "Road tolls", "consumer_number": "50123", "auth_code": "4321", "amount_due": "315.00" } });
    let ub = acc.ok("POST", &batches, Some(utility)).await;
    let ubid = id(&ub);
    assert_eq!(
        (ub["status"].as_str(), ub["method"].as_str()),
        (Some("pending"), Some("biller")),
        "above the owner's amount"
    );
    assert_eq!(
        (ub["biller"]["has_auth_code"].as_bool(), ub["biller"].get("auth_code")),
        (Some(true), None),
        "the code is never shown"
    );
    let usend = format!("{batches}/{ubid}/bank-send");
    let (s, e) = adm.call("POST", &usend, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("batch_status")), "after its approval only");
    assert_eq!(acc.call("GET", &format!("{batches}/{ubid}/file?format=pain001"), None).await.0, StatusCode::CONFLICT);
    adm.ok("POST", &format!("{batches}/{ubid}/approve"), None).await;
    let paid = ceo.ok("POST", &usend, Some(json!({ "live": false }))).await;
    assert_eq!(paid["status"], "sent", "{paid}");
    let body = fake.lock().unwrap().calls.iter().rev().find(|c| c.0 == "/v1/bill_payments").unwrap().1.clone();
    assert_eq!(
        body["payments"][0],
        json!({ "idempotency_key": format!("{ubid}:{}-1", ub["number"].as_str().unwrap()), "biller": "TOLLS", "consumer_number": "50123",
                "bill_type": null, "auth_code": "4321", "amount": "315.00", "currency": "AED", "amount_due": "315.00" })
    );
    assert!(body.get("purpose").is_none());
    fake.lock().unwrap().held.insert(format!("{ubid}:{}-1", ub["number"].as_str().unwrap()), "completed");
    let done = acc.ok("POST", &format!("{batches}/{ubid}/bank-status"), None).await;
    assert_eq!(done["bank"]["payments"][0]["status"], "completed");
    let calls = fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/bill_payments/status").count();
    assert_eq!(calls, 1);
    // Nothing open: asking again does not call the bank.
    acc.ok("POST", &format!("{batches}/{ubid}/bank-status"), None).await;
    assert_eq!(fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/bill_payments/status").count(), calls);
    // A biller batch is only for an account whose connection pays bills.
    let other_account = id(&ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Savings" }))).await);
    let p2 = id(&ceo.ok("POST", &exp, Some(bill("Power Authority", "P-13", "10", "0.5"))).await);
    let (s, e) = acc
        .call(
            "POST",
            &batches,
            Some(json!({ "account_id": other_account, "expense_ids": [p2], "method": "biller",
                                              "biller": { "biller": "POWER", "consumer_number": "1" } })),
        )
        .await;
    assert_eq!((s, e["fields"]["method"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bank_unavailable")));
}

/// A company whose current account is connected to the fake bank, payments through it allowed by the owner:
/// (owner, base, account id, recovery key).
async fn connected(app: &Router, run: &str) -> (Browser, String, String, String) {
    let mut ceo = Browser::new(app);
    ceo.register("Aisha", &format!("retry-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let main = id(&ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE950210000000693123456" })),
        )
        .await);
    connect(&mut ceo, &base, &main).await;
    let settings = format!("{base}/payment-batches/settings");
    let mut rules = ceo.ok("GET", &settings, None).await;
    rules["bank_payments"] = json!(true);
    ceo.ok("PUT", &settings, Some(rules)).await;
    (ceo, base, main, made["recovery_key"].as_str().unwrap().to_string())
}

/// Connects the fake bank and maps its account to `main`.
async fn connect(ceo: &mut Browser, base: &str, main: &str) {
    let feeds = format!("{base}/bank-feeds");
    let feed =
        id(&ceo.ok("POST", &feeds, Some(json!({ "provider": "paybank", "credentials": { "client_id": "c" } }))).await);
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
}

/// Rewrites a batch's sealed data with the company key its recovery key opens: what the app wrote a while ago.
async fn edit_batch(db: &sqlx::PgPool, base: &str, recovery: &str, batch: &str, edit: impl FnOnce(&mut Value)) {
    let cid: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(db)
        .await
        .unwrap();
    let raw = crypto::parse_recovery_key(recovery).unwrap();
    let aad = fiscenvo::company::recovery_aad(cid, 1);
    let dek = crypto::open_sealed_key(&crypto::recovery_secret(&raw), &aad, &wrapped).unwrap();
    let id: uuid::Uuid = batch.parse().unwrap();
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM payment_batches WHERE id = $1").bind(id).fetch_one(db).await.unwrap();
    let mut data: Value = fiscenvo::company::open_doc(&dek, "payment_batches", id, &sealed).unwrap();
    edit(&mut data);
    sqlx::query("UPDATE payment_batches SET data = $2 WHERE id = $1")
        .bind(id)
        .bind(fiscenvo::company::seal_doc(&dek, "payment_batches", id, &data))
        .execute(db)
        .await
        .unwrap();
}

/// The fake bank and a connected company with two suppliers: (database, bank, owner, base, account, recovery key).
async fn bank_company() -> Option<(sqlx::PgPool, Shared, Browser, String, String, String)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let (mut ceo, base, main, recovery) = connected(&app, &run).await;
    for (name, iban) in [("Gulf Paper", "AE580260001015333439201"), ("Desert Ink", "AE070331234567890123456")] {
        ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": name, "iban": iban }))).await;
    }
    Some((db, fake, ceo, base, main, recovery))
}

#[tokio::test]
async fn retry_checks_only_outstanding_supplier_transfers() {
    let Some((db, fake, mut ceo, base, main, recovery)) = bank_company().await else { return };
    let (batches, exp) = (format!("{base}/payment-batches"), format!("{base}/expenses"));
    let first = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-1", "100", "5"))).await);
    let next = |net: &str, vat: &str| bill("Desert Ink", "DI-1", net, vat);
    let second = id(&ceo.ok("POST", &exp, Some(next("1000", "50"))).await);
    let batch = id(&ceo.ok("POST", &batches, Some(json!({"account_id":main,"expense_ids":[first,second]}))).await);
    let send = format!("{batches}/{batch}/bank-send");
    let confirm = || Some(json!({"live":false}));
    fake.lock().unwrap().fail_next = Some(("provider_unavailable", false));
    assert_eq!(ceo.call("POST", &send, confirm()).await.0, StatusCode::BAD_GATEWAY);
    // Only the first transfer made it to the bank.
    {
        let mut f = fake.lock().unwrap();
        let body = &f.calls.iter().rfind(|c| c.0 == "/v1/payments").unwrap().1;
        let paid = body["payments"].as_array().unwrap().iter().find(|p| p["amount"] == "105.00").unwrap();
        let id = paid["idempotency_key"].as_str().unwrap().to_string();
        f.held.insert(id, "completed");
    }
    edit_batch(&db, &base, &recovery, &batch, |d| d["bank"]["attempts"] = json!(["2026-01-01T00:00:00Z"])).await;
    let asked = ceo.ok("POST", &format!("{batches}/{batch}/bank-status"), None).await;
    assert!(asked["bank"]["payments"].as_array().unwrap().iter().any(|p| p["status"] == "not_sent"));
    let import = format!("{base}/bank/accounts/{main}/import");
    let csv = format!("Date,Description,Amount\n{},TRANSFER GULF PAPER,-105.00\n", day(0));
    ceo.ok("POST", &import, Some(json!({"content":csv}))).await;
    let line = id(&ceo.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await["items"][0]);
    ceo.ok(
        "POST",
        &format!("{base}/bank/transactions/{line}/match"),
        Some(json!({"links":[{"kind":"expense","id":first}]})),
    )
    .await;
    // The second bill changed. No retry may send its old amount.
    let path = format!("{exp}/{second}");
    ceo.ok("PUT", &path, Some(next("100", "5"))).await;
    let (status, err) = ceo.call("POST", &send, confirm()).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("batch_changed")));
    let sent = || fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/payments").count();
    assert_eq!(sent(), 1);
    // Restoring the terms permits retry even though the first bill now owes zero.
    ceo.ok("PUT", &path, Some(next("1000", "50"))).await;
    ceo.ok("POST", &send, confirm()).await;
    assert_eq!(sent(), 2);
    let f = fake.lock().unwrap();
    let instructions = f.calls.iter().rfind(|c| c.0 == "/v1/payments").unwrap().1["payments"].as_array().unwrap();
    assert_eq!(instructions.len(), 1);
    assert_eq!(instructions[0]["amount"], "1050.00");
}

/// A transfer the bank had nothing of (`not_sent`) sent again: `unknown` until the bank answers, so a lost answer
/// leaves it held from a cancel and asked about.
#[tokio::test]
async fn bank_retry_after_not_sent() {
    let Some((db, fake, mut ceo, base, main, recovery)) = bank_company().await else { return };
    let batches = format!("{base}/payment-batches");
    let g = id(&ceo.ok("POST", &format!("{base}/expenses"), Some(bill("Gulf Paper", "GP-1", "100", "5"))).await);
    let b = id(&ceo.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g] }))).await);
    let send = format!("{batches}/{b}/bank-send");
    fake.lock().unwrap().fail_next = Some(("provider_unavailable", false));
    assert_eq!(ceo.call("POST", &send, Some(json!({ "live": false }))).await.0, StatusCode::BAD_GATEWAY);
    edit_batch(&db, &base, &recovery, &b, |d| d["bank"]["attempts"] = json!(["2026-01-01T00:00:00Z"])).await;
    let asked = ceo.ok("POST", &format!("{batches}/{b}/bank-status"), None).await;
    assert_eq!(asked["bank"]["payments"][0]["status"], "not_sent", "{asked}");
    // The bank takes the copy; its answer is lost.
    fake.lock().unwrap().fail_next = Some(("provider_unavailable", true));
    assert_eq!(ceo.call("POST", &send, Some(json!({ "live": false }))).await.0, StatusCode::BAD_GATEWAY);
    let held = ceo.ok("GET", &format!("{batches}/{b}"), None).await;
    assert_eq!(
        (held["bank"]["payments"][0]["status"].as_str(), held["bank"]["live"].as_bool()),
        (Some("unknown"), Some(true)),
        "{held}"
    );
    let (s, e) = ceo.call("POST", &format!("{batches}/{b}/cancel"), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_batch")), "the bank may pay it");
    let asked = ceo.ok("POST", &format!("{batches}/{b}/bank-status"), None).await;
    assert_eq!(
        (asked["status"].as_str(), asked["bank"]["payments"][0]["status"].as_str()),
        (Some("sent"), Some("pending"))
    );
    // "Send again" went under the same batch key and instruction keys (docs/BANK-PAYMENTS.md): the bank holds one.
    let f = fake.lock().unwrap();
    let sends: Vec<&Value> = f.calls.iter().filter(|c| c.0 == "/v1/payments").map(|c| &c.1).collect();
    let keys = |v: &Value| (v["batch_key"].clone(), v["payments"][0]["idempotency_key"].clone());
    assert_eq!(sends.len(), 2);
    assert_eq!(keys(sends[0]), keys(sends[1]));
    assert_eq!(f.held.len(), 1, "one payment at the bank");
}

/// Every payment rejected while a transfer its credit notes cover is left: that one is set off and the batch paid,
/// never left approved with nothing to do.
#[tokio::test]
async fn all_payments_rejected_with_a_covered_transfer() {
    let Some((_db, _fake, mut ceo, base, main, _)) = bank_company().await else { return };
    let (batches, exp) = (format!("{base}/payment-batches"), format!("{base}/expenses"));
    let g = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-2", "200", "10"))).await);
    let mut credit = bill("Gulf Paper", "GP-C1", "200", "10");
    credit["credit_note"] = json!(true);
    let c = id(&ceo.ok("POST", &exp, Some(credit)).await);
    let d = id(&ceo.ok("POST", &exp, Some(bill("Desert Ink", "DI-1", "12.50", "0.63"))).await);
    let mixed = ceo.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g, d] }))).await;
    assert_eq!((mixed["total"].as_str(), mixed["credit_notes"].as_u64()), (Some("13.13"), Some(1)), "{mixed}");
    let out = ceo.ok("POST", &format!("{batches}/{}/bank-send", id(&mixed)), Some(json!({ "live": false }))).await;
    assert_eq!(out["bank"]["payments"][0]["status"], "rejected", "{out}");
    assert_eq!(out["status"], "paid", "the covered transfer is settled: {out}");
    for e in [&g, &c] {
        assert_eq!(ceo.ok("GET", &format!("{exp}/{e}"), None).await["open_balance"], "0.00", "set off");
    }
    assert_eq!(ceo.ok("GET", &format!("{exp}/{d}"), None).await["open_balance"], "13.13", "open again");
}

/// A batch restored from a backup without a record of its file (one downloaded before batches kept it: only the old
/// server's audit log tells, and it stays there) is never sent through the bank: it may have been paid with the file.
/// A batch made after the restore is.
#[tokio::test]
async fn restored_batch_without_its_file_record() {
    let Some((db, _fake, mut ceo, base, main, _)) = bank_company().await else { return };
    let g = id(&ceo.ok("POST", &format!("{base}/expenses"), Some(bill("Gulf Paper", "GP-1", "100", "5"))).await);
    let old = ceo
        .ok("POST", &format!("{base}/payment-batches"), Some(json!({ "account_id": main, "expense_ids": [g] })))
        .await;
    sqlx::query(
        "INSERT INTO audit_log (company_id, action, details) \
         VALUES ($1::uuid, 'payment_batch.exported', jsonb_build_object('batch_id', $2::text, 'format', 'csv'))",
    )
    .bind(base.rsplit('/').next().unwrap())
    .bind(id(&old))
    .execute(&db)
    .await
    .unwrap();

    let profile = json!({ "legal_name": "Falcon Copy LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let copy = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let copy = format!("/api/companies/{}", copy["company"]["id"].as_str().unwrap());
    common::backup_into(&mut ceo, &base, &copy, "correct horse battery staple").await;
    let accounts = ceo.ok("GET", &format!("{copy}/bank/accounts"), None).await;
    let main2 = id(accounts["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Current").unwrap());
    connect(&mut ceo, &copy, &main2).await;
    let batches = format!("{copy}/payment-batches");
    let list = ceo.ok("GET", &batches, None).await;
    let restored = list["batches"].as_array().unwrap().iter().find(|b| b["number"] == old["number"]).unwrap().clone();
    assert_eq!(restored["status"], "approved");
    let detail = ceo.ok("GET", &format!("{batches}/{}", id(&restored)), None).await;
    assert_eq!(detail["bank_route"]["file_downloaded"], true, "{detail}");
    let (s, e) =
        ceo.call("POST", &format!("{batches}/{}/bank-send", id(&restored)), Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("batch_file_downloaded")));
    // Cancelled, its bill goes in a new batch, which the bank pays.
    ceo.ok("POST", &format!("{batches}/{}/cancel", id(&restored)), None).await;
    let bill2 =
        ceo.ok("GET", &format!("{copy}/payment-batches/bills?account_id={main2}"), None).await["bills"][0]["id"]
            .clone();
    let fresh = ceo.ok("POST", &batches, Some(json!({ "account_id": main2, "expense_ids": [bill2] }))).await;
    let sent = ceo.ok("POST", &format!("{batches}/{}/bank-send", id(&fresh)), Some(json!({ "live": false }))).await;
    assert_eq!(sent["status"], "sent", "{sent}");
}

/// A batch's first file download and its first send through the bank at the same moment, both having read it approved
/// with nothing downloaded or sent: one goes through, the other is refused, so it is never paid both ways.
#[tokio::test]
async fn first_download_and_first_bank_send_at_once() {
    let Some((db, fake, mut ceo, base, main, _)) = bank_company().await else { return };
    let batches = format!("{base}/payment-batches");
    let g = id(&ceo.ok("POST", &format!("{base}/expenses"), Some(bill("Gulf Paper", "GP-1", "100", "5"))).await);
    let b = id(&ceo.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g] }))).await);
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM payment_batches WHERE id = $1::uuid FOR UPDATE")
        .bind(&b)
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut other = ceo.clone();
    let (file, send) = (format!("{batches}/{b}/file?format=csv"), format!("{batches}/{b}/bank-send"));
    let (downloaded, sent, ()) =
        tokio::join!(other.call("GET", &file, None), ceo.call("POST", &send, Some(json!({ "live": false }))), async {
            common::wait_blocked(&db, 2, "SELECT updated_at FROM payment_batches WHERE id = $1").await;
            tx.commit().await.unwrap();
        });
    assert!(downloaded.0.is_success() != sent.0.is_success(), "exactly one: {downloaded:?} {sent:?}");
    let refused = if sent.0.is_success() { &downloaded } else { &sent };
    assert_eq!(refused.0, StatusCode::CONFLICT, "{refused:?}");
    let at_bank = fake.lock().unwrap().calls.iter().any(|c| c.0 == "/v1/payments");
    assert_eq!(at_bank, sent.0.is_success());
    // Whichever won, the other way stays closed.
    let detail = ceo.ok("GET", &format!("{batches}/{b}"), None).await;
    if sent.0.is_success() {
        assert_eq!(ceo.call("GET", &file, None).await.0, StatusCode::CONFLICT, "{detail}");
    } else {
        assert!(detail["file_at"].is_string(), "{detail}");
        let (s, e) = ceo.call("POST", &send, Some(json!({ "live": false }))).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("batch_file_downloaded")));
    }
}

/// The bank rejects one transfer of a sent batch while the bank line of the other is being matched: the rejected bill
/// is open again, the matched one paid, and the batch, nothing of it left unpaid, is paid.
#[tokio::test]
async fn a_rejection_arriving_while_the_other_transfer_is_matched() {
    let Some((db, fake, mut ceo, base, main, _)) = bank_company().await else { return };
    let (batches, exp) = (format!("{base}/payment-batches"), format!("{base}/expenses"));
    let g = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-1", "100", "5"))).await);
    let d = id(&ceo.ok("POST", &exp, Some(bill("Desert Ink", "DI-1", "200", "10"))).await);
    let b = id(&ceo.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g, d] }))).await);
    let sent = ceo.ok("POST", &format!("{batches}/{b}/bank-send"), Some(json!({ "live": false }))).await;
    assert_eq!(sent["status"], "sent", "{sent}");
    {
        let mut f = fake.lock().unwrap();
        let paid = f.calls.iter().rfind(|c| c.0 == "/v1/payments").unwrap().1["payments"].clone();
        for p in paid.as_array().unwrap() {
            let status = if p["amount"] == "105.00" { "completed" } else { "rejected" };
            f.held.insert(p["idempotency_key"].as_str().unwrap().into(), status);
        }
    }
    let statement = format!("Date,Description,Amount\n{},TRANSFER GULF PAPER,-105.00\n", day(0));
    let import = json!({ "content": statement, "filename": "s.csv" });
    ceo.ok("POST", &format!("{base}/bank/accounts/{main}/import"), Some(import)).await;
    let line = id(&ceo.ok("GET", &format!("{base}/bank/transactions?account_id={main}"), None).await["items"][0]);
    // The bank's answer waits for the batch, and so does the match, which changes the batch with its bill.
    let mut tx = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM payment_batches WHERE id = $1::uuid FOR UPDATE")
        .bind(&b)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let mut other = ceo.clone();
    let status = format!("{batches}/{b}/bank-status");
    let matching = format!("{base}/bank/transactions/{line}/match");
    let links = json!({ "links": [{ "kind": "expense", "id": g }] });
    let (asked, _, ()) = tokio::join!(
        other.call("POST", &status, None),
        async {
            common::wait_behind(&db, holder, 1).await;
            ceo.ok("POST", &matching, Some(links)).await
        },
        async {
            common::wait_behind(&db, holder, 2).await;
            tx.commit().await.unwrap();
        }
    );
    assert!(asked.0.is_success(), "{asked:?}");
    let batch = ceo.ok("GET", &format!("{batches}/{b}"), None).await;
    assert_eq!(batch["status"], "paid", "{batch}");
    assert_eq!(ceo.ok("GET", &format!("{exp}/{g}"), None).await["open_balance"], "0.00");
    assert_eq!(ceo.ok("GET", &format!("{exp}/{d}"), None).await["open_balance"], "210.00", "open again");
}

/// A payment status the bank pushed reaches the app only as an event of its pull, and is counted, never applied: the
/// batch follows the app's own status query, which the bridge answers from the bank's enquiry. Here the events say
/// rejected and completed while the bank holds the payment pending: no bill is released to be paid again, nothing is
/// settled.
#[tokio::test]
async fn pushed_payment_statuses_change_nothing() {
    let Some((db, fake, mut ceo, base, main, _)) = bank_company().await else { return };
    let (batches, exp) = (format!("{base}/payment-batches"), format!("{base}/expenses"));
    let g = id(&ceo.ok("POST", &exp, Some(bill("Gulf Paper", "GP-9", "300", "15"))).await);
    let b = id(&ceo.ok("POST", &batches, Some(json!({ "account_id": main, "expense_ids": [g] }))).await);
    let sent = ceo.ok("POST", &format!("{batches}/{b}/bank-send"), Some(json!({ "live": false }))).await;
    assert_eq!(sent["bank"]["payments"][0]["status"], "pending", "{sent}");
    let key = fake.lock().unwrap().held.keys().next().unwrap().clone();
    let at = "2026-12-15T06:25:30Z";
    fake.lock().unwrap().events = vec![
        json!({ "id": "p1", "at": at, "kind": "payment_status", "status": "rejected", "reference": key }),
        json!({ "id": "p2", "at": at, "kind": "payment_status", "status": "completed", "reference": key }),
    ];
    // Not due for a statement: the run only takes the connection's events.
    sqlx::query("UPDATE bank_feeds SET last_sync_at = now() WHERE company_id = $1::uuid")
        .bind(base.rsplit('/').next().unwrap())
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert!(fake.lock().unwrap().events.is_empty(), "the events were pulled");
    let held = ceo.ok("GET", &format!("{batches}/{b}"), None).await;
    assert_eq!(
        (
            held["status"].as_str(),
            held["bank"]["payments"][0]["status"].as_str(),
            held["items"].as_array().map(Vec::len)
        ),
        (Some("sent"), Some("pending"), Some(1)),
        "{held}"
    );
    let bills = ceo.ok("GET", &format!("{batches}/bills?account_id={main}"), None).await;
    let row = bills["bills"].as_array().unwrap().iter().find(|r| r["id"] == g.as_str()).cloned();
    assert!(row.as_ref().is_none_or(|r| r["state"] != "unpaid"), "not released to pay again: {row:?}");
    // The app's own query: what the bank says.
    let asked = ceo.ok("POST", &format!("{batches}/{b}/bank-status"), None).await;
    assert_eq!(asked["bank"]["payments"][0]["status"], "pending", "{asked}");
}
