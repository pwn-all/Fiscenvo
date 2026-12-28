//! Direct debits through the bank bridge (docs/DIRECT-DEBITS.md, protocol in docs/BANK-CONNECTORS.md): the settings,
//! a customer's mandate registered and approved by the payer's bank, an invoice collected in instalments after the
//! approval rule, the sandbox/live confirmation, one idempotency key per instalment, the paid one recorded on the
//! invoice, a debit returned unpaid letting the reminders go on, an unanswered send, `not_supported` hiding the
//! feature, a bridge that is down, roles, token scopes and another company.
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::{Json, Router, routing::get, routing::post};
use common::{Browser, test_config, wait_any_blocked};
use fiscenvo::bankfeeds::Bridge;
use fiscenvo::{AppState, app, crypto};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "bridge-secret";
const IBAN: &str = "AE070331234567890123456";
const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

#[derive(Default)]
struct Fake {
    /// Every call: (path, body).
    calls: Vec<(String, Value)>,
    /// Registrations: key → status at the bank.
    mandates: HashMap<String, &'static str>,
    /// Collections the bank holds: key → status.
    held: HashMap<String, &'static str>,
    /// The next collection is answered with this error, the bank keeping it (`true`) or not.
    fail_next: Option<(&'static str, bool)>,
    /// Direct debits answer `not_supported` (the bank has them off for this client).
    off: bool,
    /// Another request's work, done while the bank answers the next call of this path.
    meanwhile: Option<(&'static str, Meanwhile)>,
}

type Meanwhile = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

fn meanwhile(fake: &Shared, path: &'static str, work: impl std::future::Future<Output = ()> + Send + 'static) {
    fake.lock().unwrap().meanwhile = Some((path, Box::pin(work)));
}

type Shared = Arc<Mutex<Fake>>;

fn reply(code: StatusCode, v: Value) -> (StatusCode, Json<Value>) {
    (code, Json(v))
}

fn collection(key: &str, status: &str) -> Value {
    json!({ "idempotency_key": key, "status": status, "reference": format!("COL-{}", &key[..6]),
            "reason": (status == "bounced").then_some("INSUFFICIENT_FUNDS"),
            "processed_on": matches!(status, "paid" | "bounced").then(|| day(0)) })
}

async fn fake_bridge() -> (String, Shared) {
    let fake: Shared = Arc::default();
    let handle = |f: Shared, path: &'static str| {
        post(move |h: HeaderMap, Json(b): Json<Value>| async move {
            let work = {
                let mut f = f.lock().unwrap();
                f.meanwhile.take_if(|m| m.0 == path).map(|m| m.1)
            };
            if let Some(work) = work {
                work.await;
            }
            let mut f = f.lock().unwrap();
            f.calls.push((path.into(), b.clone()));
            if h.get("authorization").and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {TOKEN}")) {
                return reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
            }
            if path.starts_with("/v1/direct_debits") && f.off {
                return reply(StatusCode::NOT_IMPLEMENTED, json!({ "error": "not_supported", "message": "off" }));
            }
            match path {
                "/v1/connections" => reply(StatusCode::OK, json!({ "status": "connected", "connection": "conn-1" })),
                "/v1/accounts" => reply(
                    StatusCode::OK,
                    json!({ "accounts": [{ "id": "ext-aed", "name": "Current", "iban": IBAN, "currency": "AED" },
                                         { "id": "ext-usd", "name": "Dollar", "currency": "USD" }] }),
                ),
                "/v1/direct_debits/mandates" => {
                    let key = b["idempotency_key"].as_str().unwrap().to_string();
                    if b["payer"]["iban"] == "AE580260001015333439201" {
                        return reply(StatusCode::BAD_REQUEST, json!({ "error": "invalid_request", "message": "no" }));
                    }
                    if b["payer"]["iban"] == "AE500331234567890123458" {
                        return reply(
                            StatusCode::BAD_GATEWAY,
                            json!({ "error": "provider_unavailable", "message": "x" }),
                        );
                    }
                    let status = *f.mandates.entry(key.clone()).or_insert("pending");
                    reply(StatusCode::OK, json!({ "status": status, "reference": format!("REG-{}", &key[..6]) }))
                }
                "/v1/direct_debits/mandates/status" => {
                    let r = b["reference"].as_str().unwrap();
                    let status = f.mandates.iter().find(|(k, _)| r.ends_with(&k[..6])).map(|(_, s)| *s);
                    match status {
                        Some(s) => reply(
                            StatusCode::OK,
                            json!({ "status": s, "reference": r, "mandate_reference": (s == "active").then_some("MDT-0001") }),
                        ),
                        None => reply(StatusCode::OK, json!({ "status": "not_found", "reference": r })),
                    }
                }
                "/v1/direct_debits/collections" => {
                    let key = b["idempotency_key"].as_str().unwrap().to_string();
                    if let Some((code, recorded)) = f.fail_next.take() {
                        if recorded {
                            f.held.insert(key, "pending");
                        }
                        let status = if code == "provider_unavailable" {
                            StatusCode::BAD_GATEWAY
                        } else {
                            StatusCode::BAD_REQUEST
                        };
                        return reply(status, json!({ "error": code, "message": "x" }));
                    }
                    // A key the bank holds is never collected again: the first one's status comes back.
                    let status = *f.held.entry(key.clone()).or_insert(if b["amount"] == "13.13" {
                        "rejected"
                    } else {
                        "pending"
                    });
                    reply(StatusCode::OK, collection(&key, status))
                }
                _ => {
                    let key = b["idempotency_key"].as_str().unwrap();
                    let status = f.held.get(key).copied().unwrap_or("not_found");
                    reply(StatusCode::OK, collection(key, status))
                }
            }
        })
    };
    let router = Router::new()
        .route(
            "/v1/providers",
            get(|| async {
                Json(json!({ "providers": [
                    { "id": "ddbank", "name": "DD Bank", "country": "AE", "auth": "credentials",
                      "fields": [{ "name": "client_id", "label": "Client id", "secret": false, "required": true }],
                      "features": ["statements", "direct_debits"], "sandbox": true },
                    { "id": "ddlive", "name": "Live Bank", "country": "AE", "auth": "credentials",
                      "fields": [{ "name": "client_id", "label": "Client id", "secret": false, "required": true }],
                      "features": ["statements", "direct_debits"], "sandbox": false }] }))
            }),
        )
        .route("/v1/connections", handle(fake.clone(), "/v1/connections"))
        .route("/v1/accounts", handle(fake.clone(), "/v1/accounts"))
        .route("/v1/direct_debits/mandates", handle(fake.clone(), "/v1/direct_debits/mandates"))
        .route("/v1/direct_debits/mandates/status", handle(fake.clone(), "/v1/direct_debits/mandates/status"))
        .route("/v1/direct_debits/collections", handle(fake.clone(), "/v1/direct_debits/collections"))
        .route("/v1/direct_debits/collections/status", handle(fake.clone(), "/v1/direct_debits/collections/status"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, fake)
}

async fn member(app: &Router, owner: &mut Browser, base: &str, role: &str, run: &str) -> Browser {
    let email = format!("{role}-dd-{run}@falcon.ae");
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

/// A UAE day from today.
fn day(offset: i64) -> String {
    (time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date() + time::Duration::days(offset))
        .to_string()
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

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

/// An issued invoice of `net` plus 5% VAT.
async fn invoice(b: &mut Browser, base: &str, customer: &str, net: &str) -> String {
    let draft = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({
            "kind": "invoice", "customer_id": customer, "issue_date": day(0), "currency": "AED",
            "payment_means": "49", "transaction_flags": "00000000",
            "lines": [{ "description": "Maintenance", "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": net, "tax_category": "S" }] })),
        )
        .await;
    let inv = id(&draft);
    b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    inv
}

fn confirm(instalment: usize, amount: &str) -> Value {
    json!({ "live":false, "instalment":instalment, "amount":amount })
}

fn mandate(customer: &str, iban: &str) -> Value {
    json!({ "customer_id": customer, "currency": "AED", "start_date": day(0), "expiry_date": day(400),
            "amount_type": "variable", "max_amount": "2000", "min_amount": "10", "frequency": "monthly",
            "purpose": "Maintenance contract",
            "payer": { "name": "Oasis Retail LLC", "iban": iban, "type": "business", "id_type": "trade_licence",
                       "id_number": "CN-1234567", "reference": "C-0001", "mobile": "+971501234567",
                       "email": "ap@oasis.ae" } })
}

/// A new mandate of `customer`, active: a monthly mandate takes one debit a month, so each send scenario has its own.
async fn active_mandate(adm: &mut Browser, fake: &Shared, mandates: &str, customer: &str) -> String {
    let m = id(&adm.ok("POST", mandates, Some(mandate(customer, IBAN))).await);
    let key = last(fake, "/v1/direct_debits/mandates")["idempotency_key"].as_str().unwrap().to_string();
    fake.lock().unwrap().mandates.insert(key, "active");
    assert_eq!(adm.ok("POST", &format!("{mandates}/{m}/status"), None).await["status"], "active");
    m
}

fn last(fake: &Shared, path: &str) -> Value {
    fake.lock().unwrap().calls.iter().rev().find(|c| c.0 == path).unwrap().1.clone()
}

#[tokio::test]
async fn direct_debits_through_the_bank() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (bridge_url, fake) = fake_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url.clone(), token: TOKEN.into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("dd-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = company(&mut ceo, "Falcon").await;
    let base = format!("/api/companies/{cid}");
    let mut adm = member(&app, &mut ceo, &base, "admin", &run).await;
    let mut acc = member(&app, &mut ceo, &base, "accountant", &run).await;
    let mut viewer = member(&app, &mut ceo, &base, "viewer", &run).await;
    let dd = format!("{base}/direct-debits");

    // --- The collection account and its bank connection --------------------------------------------------------
    let main =
        id(&ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Current", "iban": IBAN }))).await);
    let other = id(&ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Savings" }))).await);
    assert_eq!(acc.ok("GET", &dd, None).await["accounts"], json!([]), "no connection yet");
    let feeds = format!("{base}/bank-feeds");
    let feed =
        id(&ceo.ok("POST", &feeds, Some(json!({ "provider": "ddbank", "credentials": { "client_id": "c" } }))).await);
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
    let o = viewer.ok("GET", &dd, None).await;
    assert_eq!(o["settings"], json!({ "enabled": false, "account_id": null }));
    assert_eq!(
        (o["accounts"][0]["id"].as_str(), &o["accounts"][0]["sandbox"], o["accounts"].as_array().unwrap().len()),
        (Some(main.as_str()), &json!(true), 1),
        "only the account whose bank offers direct debits: {o}"
    );

    // --- Settings: owners and admins --------------------------------------------------------------------------------
    let settings = format!("{dd}/settings");
    let on = json!({ "enabled": true, "account_id": main });
    assert_eq!(acc.call("PUT", &settings, Some(on.clone())).await.0, StatusCode::FORBIDDEN);
    let (s, e) = adm.call("PUT", &settings, Some(json!({ "enabled": true, "account_id": other }))).await;
    assert_eq!((s, e["fields"]["account_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let (s, e) = adm.call("PUT", &settings, Some(json!({ "enabled": true }))).await;
    assert_eq!((s, e["fields"]["account_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    assert_eq!(adm.ok("PUT", &settings, Some(on)).await["route"]["provider_name"], "DD Bank");

    // --- The customer's mandate --------------------------------------------------------------------------------------
    let customer = id(&ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({
            "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
            "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "Abu Dhabi DED",
            "address": { "street": "Khalifa Street", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await);
    let mandates = format!("{dd}/mandates");
    assert_eq!(
        acc.call("POST", &mandates, Some(mandate(&customer, IBAN))).await.0,
        StatusCode::FORBIDDEN,
        "admins only"
    );
    let (s, e) = adm.call("POST", &mandates, Some(mandate(&customer, "AE070331234567890123457"))).await;
    assert_eq!((s, e["fields"]["payer.iban"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let mut yesterday = mandate(&customer, IBAN);
    yesterday["start_date"] = json!(day(-1));
    let (s, e) = adm.call("POST", &mandates, Some(yesterday)).await;
    assert_eq!((s, e["fields"]["start_date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    // Refused by the bank: nothing is kept.
    let (s, e) = adm.call("POST", &mandates, Some(mandate(&customer, "AE580260001015333439201"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bank_invalid_request")));
    assert_eq!(viewer.ok("GET", &mandates, None).await, json!([]));
    // The Central Bank's system debits UAE accounts only; an Emirates ID is 15 digits from 784.
    let (s, e) = adm.call("POST", &mandates, Some(mandate(&customer, "GB82WEST12345698765432"))).await;
    assert_eq!((s, e["fields"]["payer.iban"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let mut eid = mandate(&customer, IBAN);
    eid["payer"]["id_type"] = json!("emirates_id");
    let (s, e) = adm.call("POST", &mandates, Some(eid.clone())).await;
    assert_eq!((s, e["fields"]["payer.id_number"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    // No answer: kept `unknown` (sent again under the same key), and an owner or admin may give it up.
    let (s, e) = adm.call("POST", &mandates, Some(mandate(&customer, "AE500331234567890123458"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("bank_unavailable")));
    let lost = viewer.ok("GET", &mandates, None).await;
    assert_eq!(lost[0]["status"], "unknown", "{lost}");
    let lost = id(&lost[0]);
    assert_eq!(adm.ok("POST", &format!("{mandates}/{lost}/cancel"), None).await["status"], "cancelled", "never stuck");
    let m = adm.ok("POST", &mandates, Some(mandate(&customer, IBAN))).await;
    assert_eq!((m["status"].as_str(), m["sandbox"].as_bool()), (Some("pending"), Some(true)), "{m}");
    let mid = id(&m);
    let sent = last(&fake, "/v1/direct_debits/mandates");
    let key = sent["idempotency_key"].as_str().unwrap().to_string();
    assert!(key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()), "a random key, not an id: {key}");
    assert_eq!(
        (
            sent["payer"]["iban"].as_str(),
            sent["max_amount"].as_str(),
            sent["min_amount"].as_str(),
            sent["frequency"].as_str()
        ),
        (Some(IBAN), Some("2000.00"), Some("10.00"), Some("monthly"))
    );
    let listed = viewer.ok("GET", &format!("{mandates}?customer_id={customer}"), None).await;
    assert_eq!(listed[0]["payer"]["iban"], "AE07…3456", "masked: {listed}");
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM dd_mandates WHERE id = $1::uuid").bind(&mid).fetch_one(&db).await.unwrap();
    assert!(
        !String::from_utf8_lossy(&raw).contains(IBAN) && !String::from_utf8_lossy(&raw).contains("Oasis"),
        "sealed"
    );
    // The payer's bank approves it: Check status (accountants up).
    fake.lock().unwrap().mandates.insert(key.clone(), "active");
    let mstatus = format!("{mandates}/{mid}/status");
    assert_eq!(viewer.call("POST", &mstatus, None).await.0, StatusCode::FORBIDDEN);
    let m = acc.ok("POST", &mstatus, None).await;
    assert_eq!((m["status"].as_str(), m["mandate_reference"].as_str()), (Some("active"), Some("MDT-0001")), "{m}");

    // --- A collection in two instalments, after the approval rule ---------------------------------------------------
    let mut rules = ceo.ok("GET", &format!("{base}/approvals"), None).await["settings"].clone();
    rules["direct_debits"] = json!({ "enabled": true, "threshold_aed": null });
    ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(rules)).await;
    let inv = invoice(&mut ceo, &base, &customer, "1000").await;
    let collections = format!("{dd}/collections");
    let plan = |a: &str, b: &str| json!({ "invoice_id": inv, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": a }, { "date": day(31), "amount": b }] });
    assert_eq!(viewer.call("POST", &collections, Some(plan("500", "550"))).await.0, StatusCode::FORBIDDEN);
    let (s, e) = acc.call("POST", &collections, Some(plan("500", "550.01"))).await;
    assert_eq!(
        (s, e["fields"]["instalments"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("above_due")),
        "a cent over"
    );
    let (s, e) = acc.call("POST", &collections, Some(plan("500", "2000.01"))).await;
    assert_eq!(e["fields"]["instalments.1.amount"], "out_of_range", "above the mandate's limit: {s}");
    // Two amounts a decimal holds alone but not together: refused, not added up first (it overflowed).
    let half = "50000000000000000000000000000";
    let (s, e) = acc.call("POST", &collections, Some(plan(half, half))).await;
    assert_eq!(
        (s, e["fields"]["instalments.1.amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let c = acc.ok("POST", &collections, Some(plan("500", "550"))).await;
    let c1 = id(&c);
    assert_eq!((c["status"].as_str(), c["approval"]["status"].as_str()), (Some("pending_approval"), Some("pending")));
    let (s, e) = acc.call("POST", &collections, Some(plan("100", "100"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("collection_open")), "one at a time per invoice");
    let queue = adm.ok("GET", &format!("{base}/approvals"), None).await;
    let r = queue["requests"].as_array().unwrap().iter().find(|r| r["kind"] == "dd_collection").unwrap().clone();
    let num = |v: &Value| v.as_str().and_then(|a| a.parse::<f64>().ok());
    assert_eq!(
        (r["record_id"].as_str(), num(&r["amount_aed"]), r["parent_id"].as_str()),
        (Some(c1.as_str()), Some(1050.0), Some(inv.as_str()))
    );
    let send = format!("{collections}/{c1}/send");
    let (s, e) = adm.call("POST", &send, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("collection_status")), "not approved yet");
    assert_eq!(
        acc.call("POST", &format!("{collections}/{c1}/approve"), Some(json!({}))).await.0,
        StatusCode::FORBIDDEN
    );
    let approved = adm.ok("POST", &format!("{collections}/{c1}/approve"), Some(json!({}))).await;
    assert_eq!((approved["status"].as_str(), approved["can_send"].as_bool()), (Some("approved"), Some(true)));

    // --- Who may send it, and the confirmation of sandbox or live -----------------------------------------------------
    for (who, b) in [("accountant", &mut acc), ("viewer", &mut viewer)] {
        assert_eq!(b.call("POST", &send, Some(json!({ "live": false }))).await.0, StatusCode::FORBIDDEN, "{who}");
    }
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = |scope: &str| json!({ "name": format!("Bot {scope}"), "scope": scope, "expires_days": 30 });
    let write =
        ceo.ok("POST", &format!("{base}/tokens"), Some(token("write"))).await["token"].as_str().unwrap().to_string();
    for path in [send.clone(), mandates.clone(), format!("{collections}/{c1}/status")] {
        let (s, e) = bearer(&app, &write, &path, json!({ "live": false })).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")), "{path}");
    }
    let (s, e) = adm.call("POST", &send, Some(json!({}))).await;
    assert_eq!((s, e["fields"]["live"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let (s, e) = adm.call("POST", &send, Some(json!({ "live": true }))).await;
    assert_eq!(
        (s, e["error"].as_str()),
        (StatusCode::CONFLICT, Some("bank_mode_changed")),
        "confirmed live, but a sandbox"
    );
    assert!(fake.lock().unwrap().calls.iter().all(|c| c.0 != "/v1/direct_debits/collections"), "nothing sent so far");

    // --- Sent: today's instalment only, under its own key ----------------------------------------------------------------
    let c = adm.ok("POST", &send, Some(confirm(1, "500"))).await;
    let st: Vec<&str> = c["instalments"].as_array().unwrap().iter().map(|i| i["status"].as_str().unwrap()).collect();
    assert_eq!(st, ["pending", "scheduled"], "{c}");
    let body = last(&fake, "/v1/direct_debits/collections");
    assert_eq!(
        (body["provider"].as_str(), body["account"].as_str(), body["mandate"].as_str(), body["amount"].as_str()),
        (Some("ddbank"), Some("ext-aed"), Some("MDT-0001"), Some("500.00"))
    );
    assert_eq!((body["payer_iban"].as_str(), body["currency"].as_str()), (Some(IBAN), Some("AED")));
    let k1 = body["idempotency_key"].as_str().unwrap().to_string();
    assert!(k1.len() == 32 && k1 != key);
    let (s, e) = adm.call("POST", &send, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("no_instalment_due")), "never sent twice");
    let (s, e) = acc.call("POST", &format!("{collections}/{c1}/cancel"), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("collection_at_bank")));
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert!(
        doc["dunning_pause"]["reason"].as_str().unwrap().starts_with("Direct debit in progress"),
        "no reminders while the bank collects"
    );
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let row = audit.as_array().unwrap().iter().find(|a| a["action"] == "direct_debit.sent").unwrap().clone();
    assert_eq!(row["details"], json!({ "collection_id": c1, "instalments": 1 }), "ids and counts only");

    // --- Paid: recorded on the invoice, into the collection account -----------------------------------------------------
    fake.lock().unwrap().held.insert(k1.clone(), "paid");
    let c = acc.ok("POST", &format!("{collections}/{c1}/status"), None).await;
    assert_eq!((c["instalments"][0]["status"].as_str(), c["status"].as_str()), (Some("paid"), Some("approved")), "{c}");
    let pid = c["instalments"][0]["payment_id"].as_str().unwrap().to_string();
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    let pay = doc["payments"].as_array().unwrap().iter().find(|p| p["id"] == pid.as_str()).unwrap().clone();
    assert_eq!(
        (num(&pay["amount"]), pay["method"].as_str(), pay["date"].as_str()),
        (Some(500.0), Some("49"), Some(day(0).as_str())),
        "{pay}"
    );
    assert_eq!(pay["reference"], format!("DD COL-{}", &k1[..6]));
    assert_eq!((doc["totals"]["due"].as_str(), doc["payment_status"].as_str()), (Some("550.00"), Some("partial")));
    acc.ok("POST", &format!("{collections}/{c1}/status"), None).await;
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!(doc["payments"].as_array().unwrap().len(), 1, "recorded once");

    // --- One debit a month under the mandate, whichever invoice it collects ------------------------------------------------
    let dues =
        |c: &Value| -> Vec<bool> { c["instalments"].as_array().unwrap().iter().map(|i| i["due"] == true).collect() };
    let sent = || fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/direct_debits/collections").count();
    let inv_m = invoice(&mut ceo, &base, &customer, "100").await;
    let same = json!({ "invoice_id": inv_m, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": "105" }] });
    let c = ceo.ok("POST", &collections, Some(same)).await;
    assert_eq!((dues(&c), &c["can_send"]), (vec![false], &json!(false)), "debited today already: {c}");
    let (s, e) = ceo.call("POST", &format!("{collections}/{}/send", id(&c)), Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("no_instalment_due")), "{e}");
    acc.ok("POST", &format!("{collections}/{}/cancel", id(&c)), None).await;
    // Two collections of one mandate sent at once through two connections of the bank: the first is held after it
    // read the mandate's debits, before it reserved its own; the second is refused meanwhile, and exactly one goes.
    let m2 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let connect = json!({ "provider": "ddbank", "credentials": { "client_id": "c2" } });
    let feed2 = id(&ceo.ok("POST", &feeds, Some(connect)).await);
    ceo.ok("POST", &format!("{feeds}/{feed2}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed2}/mapping"), Some(json!({ "mapping": { "ext-aed": other } }))).await;
    let (inv_x, inv_y) =
        (invoice(&mut ceo, &base, &customer, "100").await, invoice(&mut ceo, &base, &customer, "100").await);
    let one = |inv: &str| json!({ "invoice_id": inv, "mandate_id": m2, "instalments": [{ "date": day(0), "amount": "105" }] });
    let x = id(&ceo.ok("POST", &collections, Some(one(&inv_x))).await);
    adm.ok("PUT", &settings, Some(json!({ "enabled": true, "account_id": other }))).await;
    let y = id(&ceo.ok("POST", &collections, Some(one(&inv_y))).await);
    adm.ok("PUT", &settings, Some(json!({ "enabled": true, "account_id": main }))).await;
    let before = sent();
    let mut held = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM dd_collections WHERE id = $1::uuid FOR UPDATE")
        .bind(&x)
        .execute(&mut *held)
        .await
        .unwrap();
    let (mut a, path) = (adm.clone(), format!("{collections}/{x}/send"));
    let sending = tokio::spawn(async move { a.call("POST", &path, Some(confirm(1, "105"))).await });
    common::wait_blocked(&db, 1, "UPDATE dd_collections SET status").await;
    let (s, e) = ceo.call("POST", &format!("{collections}/{y}/send"), Some(confirm(1, "105"))).await;
    held.commit().await.unwrap();
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("sync_running")), "{e}");
    let (s, c) = sending.await.unwrap();
    assert_eq!((s, c["instalments"][0]["status"].as_str()), (StatusCode::OK, Some("pending")), "{c}");
    assert_eq!(sent() - before, 1, "exactly one");
    let (s, e) = ceo.call("POST", &format!("{collections}/{y}/send"), Some(confirm(1, "105"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("no_instalment_due")), "{e}");
    let c = acc.ok("GET", &format!("{collections}?invoice_id={inv_y}"), None).await[0].clone();
    assert_eq!((dues(&c), &c["can_send"]), (vec![false], &json!(false)), "{c}");
    let kx = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    fake.lock().unwrap().held.insert(kx, "paid");
    assert_eq!(acc.ok("POST", &format!("{collections}/{x}/status"), None).await["status"], "done");
    acc.ok("POST", &format!("{collections}/{y}/cancel"), None).await;
    assert_eq!(ceo.call("DELETE", &format!("{feeds}/{feed2}"), None).await.0, StatusCode::NO_CONTENT);

    // --- A second invoice by the owner: no approval; returned unpaid, its reminders go on ---------------------------------
    let inv2 = invoice(&mut ceo, &base, &customer, "200").await;
    let own2 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let c = ceo
        .ok(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv2, "mandate_id": own2, "instalments": [{ "date": day(0), "amount": "210" }] }),
            ),
        )
        .await;
    let c2 = id(&c);
    assert_eq!(c["status"], "approved", "the owner's own request");
    ceo.ok("POST", &format!("{collections}/{c2}/send"), Some(confirm(1, "210"))).await;
    let k2 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    fake.lock().unwrap().held.insert(k2, "bounced");
    let c = acc.ok("POST", &format!("{collections}/{c2}/status"), None).await;
    assert_eq!(
        (c["instalments"][0]["status"].as_str(), c["instalments"][0]["reason"].as_str(), c["status"].as_str()),
        (Some("bounced"), Some("INSUFFICIENT_FUNDS"), Some("done"))
    );
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv2}"), None).await;
    assert_eq!(
        (&doc["dunning_pause"], doc["totals"]["due"].as_str()),
        (&Value::Null, Some("210.00")),
        "open again: {doc}"
    );
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    assert!(audit.as_array().unwrap().iter().any(|a| a["action"] == "direct_debit.unpaid"
        && a["details"] == json!({ "collection_id": c2, "instalment": 1, "status": "bounced" })));

    // --- No answer: kept `unknown`, never due again until the bank has nothing under its key a while after --------------
    let inv3 = invoice(&mut ceo, &base, &customer, "100").await;
    let own3 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let c3 = id(&ceo
        .ok(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv3, "mandate_id": own3, "instalments": [{ "date": day(0), "amount": "105" }] }),
            ),
        )
        .await);
    fake.lock().unwrap().fail_next = Some(("provider_unavailable", false));
    let send3 = format!("{collections}/{c3}/send");
    let (s, e) = ceo.call("POST", &send3, Some(confirm(1, "105"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("bank_unavailable")));
    let k3 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    let list = acc.ok("GET", &format!("{collections}?invoice_id={inv3}"), None).await;
    assert_eq!(
        (list[0]["instalments"][0]["status"].as_str(), list[0]["can_cancel"].as_bool()),
        (Some("unknown"), Some(false))
    );
    let (s, e) = ceo.call("POST", &send3, Some(confirm(1, "105"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("no_instalment_due")), "not again at once");
    // Automation asks the bank (statuses only): nothing there yet, and so soon that stays `unknown`.
    let sends = fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/direct_debits/collections").count();
    let auto = acc.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(auto["direct_debits"]["checked"], 1, "{}", auto["direct_debits"]);
    assert_eq!(last(&fake, "/v1/direct_debits/collections/status")["idempotency_key"], k3.as_str());
    assert_eq!(
        fake.lock().unwrap().calls.iter().filter(|c| c.0 == "/v1/direct_debits/collections").count(),
        sends,
        "never sends"
    );
    let list = acc.ok("GET", &format!("{collections}?invoice_id={inv3}"), None).await;
    assert_eq!(list[0]["instalments"][0]["status"], "unknown");
    // The bank had it after all: its status comes back, the same key.
    fake.lock().unwrap().held.insert(k3.clone(), "pending");
    let c = acc.ok("POST", &format!("{collections}/{c3}/status"), None).await;
    assert_eq!(c["instalments"][0]["status"], "pending");
    // Refused before it reached the bank: undone, and sent later under the same key.
    let inv4 = invoice(&mut ceo, &base, &customer, "100").await;
    let own4 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let c4 = id(&ceo
        .ok(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv4, "mandate_id": own4, "instalments": [{ "date": day(0), "amount": "105" }] }),
            ),
        )
        .await);
    fake.lock().unwrap().fail_next = Some(("rate_limited", false));
    let (s, e) = ceo.call("POST", &format!("{collections}/{c4}/send"), Some(confirm(1, "105"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("bank_rate_limited")), "{e}");
    let list = acc.ok("GET", &format!("{collections}?invoice_id={inv4}"), None).await;
    assert_eq!(list[0]["instalments"][0]["status"], "scheduled", "nothing left");
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv4}"), None).await;
    assert_eq!(doc["dunning_pause"], Value::Null, "nothing at the bank: its reminders go on");
    let k4 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    let c = ceo.ok("POST", &format!("{collections}/{c4}/send"), Some(confirm(1, "105"))).await;
    assert_eq!(c["instalments"][0]["status"], "pending");
    assert_eq!(last(&fake, "/v1/direct_debits/collections")["idempotency_key"], k4.as_str(), "the same key");
    // Its bank line matched to the invoice by hand before the bank's answer: not recorded a second time.
    acc.ok(
        "POST",
        &format!("{base}/invoices/{inv4}/payments"),
        Some(json!({ "date": day(0), "amount": "105", "method": "30" })),
    )
    .await;
    fake.lock().unwrap().held.insert(k4.clone(), "paid");
    let c = acc.ok("POST", &format!("{collections}/{c4}/status"), None).await;
    assert_eq!(
        (c["instalments"][0]["status"].as_str(), c["instalments"][0]["not_recorded"].as_str()),
        (Some("paid"), Some("already_recorded"))
    );
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv4}"), None).await;
    assert_eq!(doc["payments"].as_array().unwrap().len(), 1, "once: {doc}");
    // The same, its bank line naming the debit ("DD COL-…", the line's id after it, as a match records it): a bank
    // line all the same, not another instalment's payment, so the first of two is not recorded a second time.
    let inv12 = invoice(&mut ceo, &base, &customer, "200").await;
    let own12 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let two = json!({ "invoice_id": inv12, "mandate_id": own12,
                      "instalments": [{ "date": day(0), "amount": "105" }, { "date": day(31), "amount": "105" }] });
    let c12 = id(&ceo.ok("POST", &collections, Some(two)).await);
    ceo.ok("POST", &format!("{collections}/{c12}/send"), Some(confirm(1, "105"))).await;
    let k12 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    let line = format!("DD COL-{} · 0193b4c2-0000-7000-8000-000000000012", &k12[..6]);
    let by_hand = json!({ "date": day(0), "amount": "105", "method": "30", "reference": line });
    acc.ok("POST", &format!("{base}/invoices/{inv12}/payments"), Some(by_hand)).await;
    fake.lock().unwrap().held.insert(k12, "paid");
    let c = acc.ok("POST", &format!("{collections}/{c12}/status"), None).await;
    assert_eq!(
        (c["instalments"][0]["status"].as_str(), c["instalments"][0]["not_recorded"].as_str()),
        (Some("paid"), Some("already_recorded")),
        "{c}"
    );
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv12}"), None).await;
    assert_eq!(
        (doc["payments"].as_array().unwrap().len(), doc["totals"]["due"].as_str()),
        (1, Some("105.00")),
        "once: {doc}"
    );
    // Cancelled before anything left.
    let inv5 = invoice(&mut ceo, &base, &customer, "100").await;
    let c5 = id(&acc
        .ok(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv5, "mandate_id": mid, "instalments": [{ "date": day(5), "amount": "105" }] }),
            ),
        )
        .await);
    let c = acc.ok("POST", &format!("{collections}/{c5}/cancel"), None).await;
    assert_eq!((c["status"].as_str(), c["instalments"][0]["status"].as_str()), (Some("cancelled"), Some("cancelled")));
    let queue = adm.ok("GET", &format!("{base}/approvals"), None).await;
    assert!(!queue["requests"].as_array().unwrap().iter().any(|r| r["record_id"] == c5.as_str()), "out of the queue");

    // --- Two instalments due at once (the first not sent on its day): one debit per cycle of the monthly mandate, the
    // first marked sent just before it leaves; the second waits a month after it, as the payer's bank requires ---------
    // A month apart, as the monthly mandate allows; sent a month later (a server whose instalments fall due then).
    let days_later = |from: &Browser, days: i64, budget: std::time::Duration| {
        let mut cfg = test_config(url.clone());
        cfg.bank_bridge = Some(Bridge { url: bridge_url.clone(), token: TOKEN.into() });
        (cfg.dd_days_ahead, cfg.bank_budget) = (days, budget);
        let mut b = from.clone();
        b.app = fiscenvo::app(AppState::new(db.clone(), cfg));
        b
    };
    let mut later = days_later(&ceo, 31, fiscenvo::bankfeeds::SYNC_BUDGET);
    let inv7 = invoice(&mut ceo, &base, &customer, "200").await;
    let both = json!({ "invoice_id": inv7, "mandate_id": mid,
                       "instalments": [{ "date": day(0), "amount": "100" }, { "date": day(31), "amount": "110" }] });
    let (s, e) = ceo
        .call(
            "POST",
            &collections,
            Some(json!({ "invoice_id": inv7, "mandate_id": mid,
        "instalments": [{ "date": day(0), "amount": "100" }, { "date": day(0), "amount": "110" }] })),
        )
        .await;
    assert_eq!(
        (s, e["fields"]["instalments.1.date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("too_frequent"))
    );
    let c7 = id(&ceo.ok("POST", &collections, Some(both)).await);
    let seen: Arc<Mutex<Value>> = Arc::default();
    let (mut v, into, list) = (viewer.clone(), seen.clone(), format!("{collections}?invoice_id={inv7}"));
    meanwhile(&fake, "/v1/direct_debits/collections", async move {
        let now = v.ok("GET", &list, None).await[0]["instalments"].clone();
        *into.lock().unwrap() = now;
    });
    let c = later.ok("POST", &format!("{collections}/{c7}/send"), Some(confirm(1, "100"))).await;
    let statuses = |l: &Value| -> Vec<String> {
        l.as_array().unwrap().iter().map(|i| i["status"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(statuses(&seen.lock().unwrap()), ["unknown", "scheduled"], "the second waits while the first leaves");
    assert_eq!(statuses(&c["instalments"]), ["pending", "scheduled"], "one debit now: {c}");
    assert_eq!((dues(&c), &c["can_send"]), (vec![false, false], &json!(false)), "{c}");
    let (s, e) = later.call("POST", &format!("{collections}/{c7}/send"), Some(confirm(1, "100"))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("no_instalment_due")), "not in the same month");
    // A month after the first went (a server two months on): the second goes, alone.
    let mut next_month = days_later(&ceo, 62, fiscenvo::bankfeeds::SYNC_BUDGET);
    let c = next_month.ok("GET", &format!("{collections}?invoice_id={inv7}"), None).await[0].clone();
    assert_eq!((dues(&c), &c["can_send"]), (vec![false, true], &json!(true)), "{c}");
    let path = format!("{collections}/{c7}/send");
    let before = sent();
    for field in ["instalment", "amount"] {
        let mut missing = confirm(2, "110");
        missing.as_object_mut().unwrap().remove(field);
        let (s, err) = next_month.call("POST", &path, Some(missing)).await;
        assert_eq!((s, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    }
    for stale in [confirm(1, "100"), confirm(1, "110"), confirm(2, "110.01")] {
        let (s, e) = next_month.call("POST", &path, Some(stale)).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("instalment_changed")));
    }
    assert_eq!(sent(), before, "the current instalment needs its own confirmation");
    let c = next_month.ok("POST", &path, Some(confirm(2, "110"))).await;
    assert_eq!(statuses(&c["instalments"]), ["pending", "pending"]);

    // --- Restored from a backup into another company, the bank connected again: the instalments are asked about under
    // the keys the bank knows, and what it paid is recorded once on the restored invoice ---------------------------------
    let keys7: Vec<String> = fake
        .lock()
        .unwrap()
        .calls
        .iter()
        .rev()
        .filter(|c| c.0 == "/v1/direct_debits/collections")
        .take(2)
        .map(|c| c.1["idempotency_key"].as_str().unwrap().to_string())
        .collect();
    let copy = format!("/api/companies/{}", company(&mut ceo, "Falcon Copy").await);
    common::backup_into(&mut ceo, &base, &copy, "correct horse battery staple").await;
    let accounts = ceo.ok("GET", &format!("{copy}/bank/accounts"), None).await;
    let main2 = id(accounts["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Current").unwrap());
    let connect = json!({ "provider": "ddbank", "credentials": { "client_id": "c" } });
    let feed2 = id(&ceo.ok("POST", &format!("{copy}/bank-feeds"), Some(connect)).await);
    ceo.ok("POST", &format!("{copy}/bank-feeds/{feed2}/accounts"), None).await;
    ceo.ok("PUT", &format!("{copy}/bank-feeds/{feed2}/mapping"), Some(json!({ "mapping": { "ext-aed": main2 } })))
        .await;
    ceo.ok("PUT", &format!("{copy}/direct-debits/settings"), Some(json!({ "enabled": true, "account_id": main2 })))
        .await;
    let listed = ceo.ok("GET", &format!("{copy}/direct-debits/collections"), None).await;
    let restored = listed.as_array().unwrap().iter().find(|x| x["total"] == c["total"] && x["status"] == "approved");
    let restored = restored.unwrap_or_else(|| panic!("{listed}")).clone();
    for k in &keys7 {
        fake.lock().unwrap().held.insert(k.clone(), "paid");
    }
    let after = ceo.ok("POST", &format!("{copy}/direct-debits/collections/{}/status", id(&restored)), None).await;
    assert_eq!(statuses(&after["instalments"]), ["paid", "paid"], "{after}");
    let asked: Vec<String> = fake
        .lock()
        .unwrap()
        .calls
        .iter()
        .rev()
        .filter(|c| c.0 == "/v1/direct_debits/collections/status")
        .take(2)
        .map(|c| c.1["idempotency_key"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        asked.iter().collect::<std::collections::HashSet<_>>(),
        keys7.iter().collect(),
        "the keys the bank knows"
    );
    let doc = ceo.ok("GET", &format!("{copy}/invoices/{}", restored["invoice_id"].as_str().unwrap()), None).await;
    assert_eq!((doc["payments"].as_array().unwrap().len(), doc["totals"]["due"].as_str()), (2, Some("0.00")), "{doc}");
    ceo.ok("POST", &format!("{copy}/direct-debits/collections/{}/status", id(&restored)), None).await;
    let doc = ceo.ok("GET", &format!("{copy}/invoices/{}", restored["invoice_id"].as_str().unwrap()), None).await;
    assert_eq!(doc["payments"].as_array().unwrap().len(), 2, "once");

    // Out of time (the connection's lease would end before an answer): no call starts after the run's budget, and what
    // did not go stays due for the next send (a budget already spent: a send now takes one debit at most).
    let mut late = days_later(&ceo, 31, std::time::Duration::ZERO);
    let inv = invoice(&mut ceo, &base, &customer, "200").await;
    let own = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let both = json!({ "invoice_id": inv, "mandate_id": own,
                       "instalments": [{ "date": day(0), "amount": "100" }, { "date": day(31), "amount": "110" }] });
    let c = id(&ceo.ok("POST", &collections, Some(both)).await);
    let before = sent();
    let c = late.ok("POST", &format!("{collections}/{c}/send"), Some(confirm(1, "100"))).await;
    assert_eq!(statuses(&c["instalments"]), ["scheduled", "scheduled"], "{c}");
    assert_eq!((sent() - before, dues(&c), &c["can_send"]), (0, vec![true, false], &json!(true)), "{c}");

    // --- Its bank line matched by hand while the bank's "paid" is being recorded: recorded once ---------------------------
    let inv8 = invoice(&mut ceo, &base, &customer, "1000").await;
    let own8 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let plan8 = json!({ "invoice_id": inv8, "mandate_id": own8,
                        "instalments": [{ "date": day(0), "amount": "500" }, { "date": day(31), "amount": "550" }] });
    let c8 = id(&ceo.ok("POST", &collections, Some(plan8)).await);
    ceo.ok("POST", &format!("{collections}/{c8}/send"), Some(confirm(1, "500"))).await;
    let k8 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    fake.lock().unwrap().held.insert(k8, "paid");
    // The status check is held between its read of the invoice and its payment (the bank accounts locked).
    let hold: Arc<tokio::sync::Mutex<Option<sqlx::Transaction<'static, sqlx::Postgres>>>> = Arc::default();
    let (into, pool) = (hold.clone(), db.clone());
    meanwhile(&fake, "/v1/direct_debits/collections/status", async move {
        let mut t = pool.begin().await.unwrap();
        common::lock_table(&mut t, "LOCK TABLE bank_accounts IN ACCESS EXCLUSIVE MODE").await;
        *into.lock().await = Some(t);
    });
    let (mut a, path) = (acc.clone(), format!("{collections}/{c8}/status"));
    let checking = tokio::spawn(async move { a.call("POST", &path, None).await });
    common::wait_blocked(&db, 1, "FROM bank_accounts WHERE id").await;
    let (by_hand, pay8) =
        (json!({ "date": day(0), "amount": "500", "method": "30" }), format!("{base}/invoices/{inv8}/payments"));
    let paying = acc.call("POST", &pay8, Some(by_hand));
    let (s, e) = tokio::time::timeout(std::time::Duration::from_secs(30), paying).await.expect("not held");
    assert_eq!(s, StatusCode::OK, "{e}");
    hold.lock().await.take().unwrap().rollback().await.unwrap();
    let (s, c) = checking.await.unwrap();
    assert_eq!(
        (s, c["instalments"][0]["status"].as_str(), c["instalments"][0]["not_recorded"].as_str()),
        (StatusCode::OK, Some("paid"), Some("already_recorded")),
        "{c}"
    );
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv8}"), None).await;
    assert_eq!(
        (doc["payments"].as_array().unwrap().len(), doc["totals"]["due"].as_str()),
        (1, Some("550.00")),
        "once: {doc}"
    );

    // --- The payment recorded, the collection's own save lost: the bank's same "paid" again records nothing more -------
    let inv10 = invoice(&mut ceo, &base, &customer, "100").await;
    let own10 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let one = json!({ "invoice_id": inv10, "mandate_id": own10, "instalments": [{ "date": day(0), "amount": "105" }] });
    let c10 = id(&ceo.ok("POST", &collections, Some(one)).await);
    ceo.ok("POST", &format!("{collections}/{c10}/send"), Some(confirm(1, "105"))).await;
    let k10 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    fake.lock().unwrap().held.insert(k10, "paid");
    // Another write lands on the collection while the bank answers: the status check's save after the payment fails.
    let (pool, written) = (db.clone(), c10.clone());
    meanwhile(&fake, "/v1/direct_debits/collections/status", async move {
        sqlx::query("UPDATE dd_collections SET updated_at = updated_at + interval '1 second' WHERE id = $1::uuid")
            .bind(&written)
            .execute(&pool)
            .await
            .unwrap();
    });
    let status10 = format!("{collections}/{c10}/status");
    let (s, e) = acc.call("POST", &status10, None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("changed")), "{e}");
    let paid = acc.ok("GET", &format!("{base}/invoices/{inv10}"), None).await["payments"].clone();
    assert_eq!(paid.as_array().unwrap().len(), 1, "the payment stands: {paid}");
    let listed = acc.ok("GET", &format!("{collections}?invoice_id={inv10}"), None).await;
    assert_eq!(listed[0]["instalments"][0]["payment_id"], Value::Null, "{listed}");
    let c = acc.ok("POST", &status10, None).await;
    assert_eq!((&c["instalments"][0]["status"], &c["instalments"][0]["payment_id"]), (&json!("paid"), &paid[0]["id"]));
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv10}"), None).await;
    assert_eq!((doc["payments"].as_array().unwrap().len(), doc["totals"]["due"].as_str()), (1, Some("0.00")), "{doc}");

    // --- Approved and cancelled at once: one of them wins, and the approval request agrees with the collection ----------
    let inv11 = invoice(&mut ceo, &base, &customer, "100").await;
    let one = json!({ "invoice_id": inv11, "mandate_id": mid, "instalments": [{ "date": day(5), "amount": "105" }] });
    let c11 = id(&acc.ok("POST", &collections, Some(one)).await);
    let mut held = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM dd_collections WHERE id = $1::uuid FOR UPDATE")
        .bind(&c11)
        .execute(&mut *held)
        .await
        .unwrap();
    let (mut a, mut b) = (adm.clone(), acc.clone());
    let (approving, cancelling) = (format!("{collections}/{c11}/approve"), format!("{collections}/{c11}/cancel"));
    let (approved, cancelled, ()) =
        tokio::join!(a.call("POST", &approving, Some(json!({}))), b.call("POST", &cancelling, None), async {
            common::wait_blocked(&db, 2, "UPDATE dd_collections SET status").await;
            held.commit().await.unwrap();
        });
    assert!(approved.0.is_success() != cancelled.0.is_success(), "{approved:?} {cancelled:?}");
    let c = acc.ok("GET", &format!("{collections}?invoice_id={inv11}"), None).await[0].clone();
    let queue = adm.ok("GET", &format!("{base}/approvals"), None).await;
    let queued = queue["requests"].as_array().unwrap().iter().any(|r| r["record_id"] == c11.as_str());
    if approved.0.is_success() {
        assert_eq!((c["status"].as_str(), c["approval"]["status"].as_str()), (Some("approved"), Some("approved")));
        assert!(!queued);
    } else {
        assert_eq!((c["status"].as_str(), queued), (Some("cancelled"), false), "{c}");
        let (s, _) = adm.call("POST", &format!("{collections}/{c11}/approve"), Some(json!({}))).await;
        assert_eq!(s, StatusCode::CONFLICT, "nothing left to approve");
    }

    // --- The company key rotated while the bank answers: the answer is not sealed with the old key -------------------------
    let inv9 = invoice(&mut ceo, &base, &customer, "100").await;
    let own9 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let one = json!({ "invoice_id": inv9, "mandate_id": own9, "instalments": [{ "date": day(0), "amount": "105" }] });
    let c9 = id(&ceo.ok("POST", &collections, Some(one)).await);
    ceo.ok("POST", &format!("{collections}/{c9}/send"), Some(confirm(1, "105"))).await;
    let (mut owner, rotate) = (ceo.clone(), format!("{base}/rotate-key"));
    meanwhile(&fake, "/v1/direct_debits/collections/status", async move {
        owner.call("POST", &rotate, None).await;
    });
    let (s, e) = acc.call("POST", &format!("{collections}/{c9}/status"), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("key_rotated")), "{e}");
    let list = acc.ok("GET", &format!("{collections}?invoice_id={inv9}"), None).await;
    assert_eq!(list[0]["instalments"][0]["status"], "pending", "readable, as it was: {list}");
    let c = acc.ok("POST", &format!("{collections}/{c9}/status"), None).await;
    assert_eq!(c["instalments"][0]["status"], "pending", "asked again");
    // Rotated while the bank answers a send: the answer is not kept, yet the collection knows it paused the invoice's
    // reminders, and they go on once the debit comes back unpaid.
    let inv13 = invoice(&mut ceo, &base, &customer, "100").await;
    let own13 = active_mandate(&mut adm, &fake, &mandates, &customer).await;
    let one = json!({ "invoice_id": inv13, "mandate_id": own13, "instalments": [{ "date": day(0), "amount": "105" }] });
    let c13 = id(&ceo.ok("POST", &collections, Some(one)).await);
    let (mut owner, rotate) = (ceo.clone(), format!("{base}/rotate-key"));
    meanwhile(&fake, "/v1/direct_debits/collections", async move {
        assert_eq!(owner.call("POST", &rotate, None).await.0, StatusCode::OK);
    });
    ceo.call("POST", &format!("{collections}/{c13}/send"), Some(confirm(1, "105"))).await;
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv13}"), None).await;
    assert!(doc["dunning_pause"]["reason"].as_str().unwrap().starts_with("Direct debit in progress"), "{doc}");
    let k13 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    fake.lock().unwrap().held.insert(k13, "bounced");
    let c = acc.ok("POST", &format!("{collections}/{c13}/status"), None).await;
    assert_eq!(c["instalments"][0]["status"], "bounced", "{c}");
    let doc = acc.ok("GET", &format!("{base}/invoices/{inv13}"), None).await;
    assert_eq!(doc["dunning_pause"], Value::Null, "its reminders go on: {doc}");
    // A mandate's answer written while a rotation re-seals it: refused once the rotation commits, never sealed with
    // the old key over the new one.
    let form = ceo.ok("POST", &format!("{base}/files"), Some(json!({ "filename": "mandate.png", "file": PNG }))).await;
    eid["payer"]["id_number"] = json!("784-1990-1234567-1");
    eid["form_file_id"] = form["id"].clone();
    let mid2 = id(&adm.ok("POST", &mandates, Some(eid)).await);
    let sent = last(&fake, "/v1/direct_debits/mandates");
    assert_eq!(
        (sent["payer"]["id_number"].as_str(), sent["form"]["file_name"].as_str()),
        (Some("784199012345671"), Some("mandate.png"))
    );
    let key2 = sent["idempotency_key"].as_str().unwrap().to_string();
    let mut held = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM dd_mandates WHERE id = $1::uuid FOR UPDATE")
        .bind(&mid2)
        .execute(&mut *held)
        .await
        .unwrap();
    let (mut owner, rotate) = (ceo.clone(), format!("{base}/rotate-key"));
    let rotation = tokio::spawn(async move { owner.call("POST", &rotate, None).await.0 });
    common::wait_blocked(&db, 1, "UPDATE dd_mandates SET data").await;
    let (mut a, path) = (acc.clone(), format!("{mandates}/{mid2}/status"));
    let checking = tokio::spawn(async move { a.call("POST", &path, None).await });
    // Its write waits: behind the held row and the rotation, or for the rotation's company lock.
    wait_any_blocked(&db, &["UPDATE dd_mandates SET status", "FROM companies WHERE id = $1 FOR KEY SHARE"]).await;
    held.commit().await.unwrap();
    assert_eq!(rotation.await.unwrap(), StatusCode::OK);
    let (s, e) = checking.await.unwrap();
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("key_rotated")), "{e}");
    let listed = viewer.ok("GET", &mandates, None).await;
    let m2 = listed.as_array().unwrap().iter().find(|m| m["id"] == mid2.as_str()).unwrap().clone();
    assert_eq!(m2["status"], "pending", "readable: {m2}");

    // --- Cancelled while the bank answers a status check: the late answer does not bring it back ------------------------
    fake.lock().unwrap().mandates.insert(key2, "active");
    let (mut admin, cancel2) = (adm.clone(), format!("{mandates}/{mid2}/cancel"));
    meanwhile(&fake, "/v1/direct_debits/mandates/status", async move {
        admin.call("POST", &cancel2, None).await;
    });
    let m = acc.ok("POST", &format!("{mandates}/{mid2}/status"), None).await;
    assert_eq!((m["status"].as_str(), m["mandate_reference"].as_str()), (Some("cancelled"), None), "{m}");
    // Its signed form stays in Files, as the payer's authorisation.
    let (s, e) = ceo.call("DELETE", &format!("{base}/files/{}", id(&form)), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("file_in_use")));
    // A form trashed before that refusal existed is not purged either. A mandate recorded before its form was kept
    // beside it holds the company's whole trash until a member's visit reads it.
    let spare = ceo.ok("POST", &format!("{base}/files"), Some(json!({ "filename": "spare.png", "file": PNG }))).await;
    assert_eq!(ceo.call("DELETE", &format!("{base}/files/{}", id(&spare)), None).await.0, StatusCode::NO_CONTENT);
    for f in [id(&form), id(&spare)] {
        sqlx::query("UPDATE files SET deleted_at = now() - interval '31 days' WHERE id = $1::uuid")
            .bind(f)
            .execute(&db)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE dd_mandates SET form_file_id = NULL, form_indexed = false WHERE id = $1::uuid")
        .bind(&mid2)
        .execute(&db)
        .await
        .unwrap();
    let left = |db: sqlx::PgPool, f: String| async move {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM files WHERE id = $1::uuid)")
            .bind(f)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    fiscenvo::trash::purge(&db).await.unwrap();
    assert!(left(db.clone(), id(&form)).await && left(db.clone(), id(&spare)).await, "the form is not known yet");
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    fiscenvo::trash::purge(&db).await.unwrap();
    assert!(left(db.clone(), id(&form)).await, "the payer's signed form stays");
    assert!(!left(db.clone(), id(&spare)).await, "the rest of the trash goes");

    // --- The bank turns direct debits off for this client: hidden until the accounts are loaded again ---------------------
    fake.lock().unwrap().off = true;
    let (s, e) = acc.call("POST", &format!("{collections}/{c3}/status"), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
    assert_eq!(acc.ok("GET", &dd, None).await["accounts"], json!([]), "hidden");
    let (s, e) = ceo.call("POST", &format!("{collections}/{c3}/status"), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("direct_debits_unavailable")));
    fake.lock().unwrap().off = false;
    ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
    assert_eq!(acc.ok("GET", &dd, None).await["accounts"].as_array().unwrap().len(), 1, "offered again");

    // --- The collection account moved to another bank's connection: the mandates registered with this one are not
    // offered for a collection, nor taken -------------------------------------------------------------------------------
    let connect = json!({ "provider": "ddlive", "credentials": { "client_id": "c3" } });
    let feed3 = id(&ceo.ok("POST", &feeds, Some(connect)).await);
    ceo.ok("POST", &format!("{feeds}/{feed3}/accounts"), None).await;
    ceo.ok("PUT", &format!("{feeds}/{feed3}/mapping"), Some(json!({ "mapping": { "ext-aed": other } }))).await;
    let collectable = async |b: &mut Browser| -> Value {
        let list = b.ok("GET", &format!("{mandates}?customer_id={customer}"), None).await;
        list.as_array().unwrap().iter().find(|m| m["id"] == mid.as_str()).unwrap()["collectable"].clone()
    };
    assert_eq!(collectable(&mut acc).await, json!(true));
    adm.ok("PUT", &settings, Some(json!({ "enabled": true, "account_id": other }))).await;
    assert_eq!(collectable(&mut acc).await, json!(false), "registered with another bank");
    let inv14 = invoice(&mut ceo, &base, &customer, "100").await;
    let elsewhere =
        json!({ "invoice_id": inv14, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": "105" }] });
    let (s, e) = acc.call("POST", &collections, Some(elsewhere)).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("mandate_not_active")), "{e}");
    adm.ok("PUT", &settings, Some(json!({ "enabled": true, "account_id": main }))).await;
    assert_eq!(ceo.call("DELETE", &format!("{feeds}/{feed3}"), None).await.0, StatusCode::NO_CONTENT);

    // --- Another company sees none of it --------------------------------------------------------------------------------
    let mut eve = Browser::new(&app);
    eve.register("Eve", &format!("eve-dd-{run}@other.ae"), "correct horse battery staple").await;
    let other_cid = company(&mut eve, "Other").await;
    let theirs = format!("/api/companies/{other_cid}/direct-debits");
    assert_eq!(eve.ok("GET", &format!("{theirs}/mandates"), None).await, json!([]));
    assert_eq!(eve.ok("GET", &format!("{theirs}/collections"), None).await, json!([]));
    for path in [
        format!("{theirs}/mandates/{mid}/status"),
        format!("{theirs}/collections/{c1}/status"),
        format!("{theirs}/collections/{c1}/cancel"),
    ] {
        assert_eq!(eve.call("POST", &path, None).await.0, StatusCode::NOT_FOUND, "{path}");
    }
    let (s, _) = eve.call("POST", &format!("{theirs}/collections/{c1}/send"), Some(json!({ "live": false }))).await;
    assert!(matches!(s, StatusCode::NOT_FOUND | StatusCode::CONFLICT), "{s}");
    let (s, _) = eve.call("GET", &format!("{dd}/mandates"), None).await;
    assert!(matches!(s, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN), "not a member: {s}");

    // --- The mandate cancelled: nothing more goes under it ----------------------------------------------------------------
    assert_eq!(acc.call("POST", &format!("{mandates}/{mid}/cancel"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(adm.ok("POST", &format!("{mandates}/{mid}/cancel"), None).await["status"], "cancelled");
    let inv6 = invoice(&mut ceo, &base, &customer, "100").await;
    let (s, e) = ceo
        .call(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv6, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": "105" }] }),
            ),
        )
        .await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("mandate_not_active")));

    // --- The customer purged from the trash: what banks were told stays ---------------------------------------------------
    assert_eq!(ceo.call("DELETE", &format!("{base}/customers/{customer}"), None).await.0, StatusCode::NO_CONTENT);
    sqlx::query("UPDATE customers SET deleted_at = now() - interval '31 days' WHERE id = $1::uuid")
        .bind(&customer)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM dd_collections WHERE mandate_id = $1::uuid")
        .bind(&mid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(kept, 5, "the mandate and its collections outlive the purge");
}

/// A company collecting by direct debit through the fake bank: its owner, an admin and an accountant, the collection
/// account, a business customer.
struct Dd {
    db: sqlx::PgPool,
    url: String,
    bridge: String,
    email: String,
    fake: Shared,
    ceo: Browser,
    adm: Browser,
    acc: Browser,
    base: String,
    main: String,
    feed: String,
    customer: String,
}

impl Dd {
    async fn new(tag: &str) -> Option<Self> {
        let url = std::env::var("DATABASE_URL_TEST").ok()?;
        fiscenvo::db::migrate(&url).await.unwrap();
        let db = fiscenvo::db::connect(&url).await.unwrap();
        let (bridge, fake) = fake_bridge().await;
        let mut cfg = test_config(url.clone());
        cfg.bank_bridge = Some(Bridge { url: bridge.clone(), token: TOKEN.into() });
        let app = app(AppState::new(db.clone(), cfg));
        let run = crypto::hex(&crypto::random_bytes::<4>());
        let mut ceo = Browser::new(&app);
        let email = format!("{tag}-{run}@falcon.ae");
        ceo.register("Aisha", &email, "correct horse battery staple").await;
        let base = format!("/api/companies/{}", company(&mut ceo, "Falcon").await);
        let mut adm = member(&app, &mut ceo, &base, "admin", &run).await;
        let acc = member(&app, &mut ceo, &base, "accountant", &run).await;
        let main = id(&ceo
            .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Current", "iban": IBAN })))
            .await);
        let feeds = format!("{base}/bank-feeds");
        let connect = json!({ "provider": "ddbank", "credentials": { "client_id": "c" } });
        let feed = id(&ceo.ok("POST", &feeds, Some(connect)).await);
        ceo.ok("POST", &format!("{feeds}/{feed}/accounts"), None).await;
        ceo.ok("PUT", &format!("{feeds}/{feed}/mapping"), Some(json!({ "mapping": { "ext-aed": main } }))).await;
        let on = json!({ "enabled": true, "account_id": main });
        adm.ok("PUT", &format!("{base}/direct-debits/settings"), Some(on)).await;
        let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
            "trn": "100765432100003", "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "Abu Dhabi DED",
            "address": { "street": "Khalifa Street", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
        let customer = id(&ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await);
        Some(Self { db, url, bridge, email, fake, ceo, adm, acc, base, main, feed, customer })
    }

    /// The owner on a server whose day is `days` ahead (`Config::dd_days_ahead`): same database and bank.
    async fn ahead(&self, days: i64) -> Browser {
        let mut cfg = test_config(self.url.clone());
        cfg.bank_bridge = Some(Bridge { url: self.bridge.clone(), token: TOKEN.into() });
        cfg.dd_days_ahead = days;
        let mut b = Browser::new(&app(AppState::new(self.db.clone(), cfg)));
        assert_eq!(b.login_mfa(&self.email, "correct horse battery staple").await.0, StatusCode::OK);
        b
    }

    fn dd(&self, rest: &str) -> String {
        format!("{}/direct-debits/{rest}", self.base)
    }

    /// A collection of `invoice` by a new active mandate, sent: its first instalment pending at the bank, under `key`.
    async fn sent(&mut self, invoice: &str, plan: Value) -> (String, String) {
        let mandates = self.dd("mandates");
        let m = active_mandate(&mut self.adm, &self.fake, &mandates, &self.customer).await;
        let confirmed = confirm(1, plan[0]["amount"].as_str().unwrap());
        let c = json!({ "invoice_id": invoice, "mandate_id": m, "instalments": plan });
        let c = id(&self.ceo.ok("POST", &self.dd("collections"), Some(c)).await);
        let sent = self.ceo.ok("POST", &self.dd(&format!("collections/{c}/send")), Some(confirmed)).await;
        assert_eq!(sent["instalments"][0]["status"], "pending", "{sent}");
        let key = last(&self.fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
        (c, key)
    }
}

#[tokio::test]
async fn mandate_cancellation_cannot_overtake_a_collection() {
    let Some(mut w) = Dd::new("dd-cancel").await else { return };
    let inv = invoice(&mut w.ceo, &w.base, &w.customer, "100").await;
    let mandates = w.dd("mandates");
    let m = active_mandate(&mut w.adm, &w.fake, &mandates, &w.customer).await;
    let plan = json!({ "invoice_id": inv, "mandate_id": m, "instalments": [{ "date": day(0), "amount": "105" }] });
    let c = id(&w.ceo.ok("POST", &w.dd("collections"), Some(plan)).await);
    let cancel = w.dd(&format!("mandates/{m}/cancel"));
    let send = w.dd(&format!("collections/{c}/send"));
    let mut held = w.db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM dd_collections WHERE id = $1::uuid FOR UPDATE")
        .bind(&c)
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let mut sender = w.adm.clone();
    let sending = tokio::spawn(async move {
        sender.call("POST", &send, Some(json!({"live":false, "instalment":1, "amount":"105"}))).await
    });
    common::wait_behind(&w.db, holder, 1).await;
    let (status, err) = w.ceo.call("POST", &cancel, None).await;
    held.commit().await.unwrap();
    assert_eq!(sending.await.unwrap().0, StatusCode::OK);
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("sync_running")));
    assert_eq!(w.ceo.ok("POST", &cancel, None).await["status"], "cancelled");
}

/// The bank's "paid" for an instalment recorded while an accountant matches that instalment's bank line to the invoice:
/// the match checked the invoice before the payment was recorded, so it stops rather than record the money twice.
#[tokio::test]
async fn a_match_checked_before_the_debit_was_recorded_records_nothing() {
    let Some(mut w) = Dd::new("dd-match").await else { return };
    let inv = invoice(&mut w.ceo, &w.base, &w.customer, "200").await;
    let plan = json!([{ "date": day(0), "amount": "105" }, { "date": day(31), "amount": "105" }]);
    let (c, key) = w.sent(&inv, plan).await;
    let entry = json!({ "date": day(0), "description": "DD Oasis Retail", "amount": "105" });
    let line = id(&w.ceo.ok("POST", &format!("{}/bank/accounts/{}/entries", w.base, w.main), Some(entry)).await);
    // The payment is being recorded, held at the invoice, when the match checks the invoice (210 due) and waits too.
    let mut gate = w.db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *gate).await.unwrap();
    sqlx::query("SELECT 1 FROM invoices WHERE id = $1::uuid FOR UPDATE").bind(&inv).execute(&mut *gate).await.unwrap();
    w.fake.lock().unwrap().held.insert(key, "paid");
    let (mut tab, path) = (w.acc.clone(), w.dd(&format!("collections/{c}/status")));
    let asking = tokio::spawn(async move { tab.ok("POST", &path, None).await });
    common::wait_behind(&w.db, holder, 1).await;
    let (mut tab, path) = (w.acc.clone(), format!("{}/bank/transactions/{line}/match", w.base));
    let to_invoice = json!({ "links": [{ "kind": "invoice", "id": inv }] });
    let matching = tokio::spawn(async move { tab.call("POST", &path, Some(to_invoice)).await });
    common::wait_behind(&w.db, holder, 2).await;
    gate.commit().await.unwrap();
    let checked = asking.await.unwrap();
    assert!(checked["instalments"][0]["payment_id"].is_string(), "{checked}");
    let (status, body) = matching.await.unwrap();
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("invoice_changed")), "{body}");
    let doc = w.acc.ok("GET", &format!("{}/invoices/{inv}", w.base), None).await;
    assert_eq!(
        (doc["payments"].as_array().unwrap().len(), doc["totals"]["due"].as_str()),
        (1, Some("105.00")),
        "once: {doc}"
    );
    let line = w.acc.ok("GET", &format!("{}/bank/transactions?account_id={}", w.base, w.main), None).await;
    assert_eq!(line["items"][0]["status"], "unmatched", "{line}");
}

/// A debit sent before its customer was matched on a sanctions list and paid by the bank afterwards is recorded, or its
/// invoice would still ask for the money; the invoice names the hold, and nothing new is collected.
#[tokio::test]
async fn a_debit_paid_after_the_hold_is_recorded_beside_it() {
    let Some(mut w) = Dd::new("dd-hold").await else { return };
    let inv = invoice(&mut w.ceo, &w.base, &w.customer, "100").await;
    let (c, key) = w.sent(&inv, json!([{ "date": day(0), "amount": "105" }])).await;
    let xml = "<CONSOLIDATED_LIST><ENTITY><FIRST_NAME>OASIS RETAIL LLC</FIRST_NAME></ENTITY></CONSOLIDATED_LIST>";
    let file = format!("data:application/xml;base64,{}", data_encoding::BASE64.encode(xml.as_bytes()));
    let list = json!({ "version": "2026-12-20", "filename": "un.xml", "file": file });
    w.ceo.ok("POST", &format!("{}/screening/lists", w.base), Some(list)).await;
    w.fake.lock().unwrap().held.insert(key, "paid");
    let checked = w.acc.ok("POST", &w.dd(&format!("collections/{c}/status")), None).await;
    assert!(checked["instalments"][0]["payment_id"].is_string(), "{checked}");
    let doc = w.acc.ok("GET", &format!("{}/invoices/{inv}", w.base), None).await;
    assert_eq!((doc["totals"]["due"].as_str(), &doc["sanctions_hold"]), (Some("0.00"), &json!(true)), "{doc}");
    let (status, e) = w.adm.call("POST", &w.dd("mandates"), Some(mandate(&w.customer, IBAN))).await;
    assert_eq!((status, e["error"].as_str()), (StatusCode::CONFLICT, Some("sanctions_hold")), "{e}");
}

/// A transaction a test holds open, with its backend's pid.
type Held = (i32, sqlx::Transaction<'static, sqlx::Postgres>);

/// The bank refuses the last instalment while the invoice is being written by someone else: the reminders the
/// collection paused go on all the same (read again), never left paused by a collection that is over.
#[tokio::test]
async fn reminders_resume_after_a_concurrent_invoice_edit() {
    let Some(mut w) = Dd::new("dd-resume").await else { return };
    let inv = invoice(&mut w.ceo, &w.base, &w.customer, "100").await;
    let (c, key) = w.sent(&inv, json!([{ "date": day(0), "amount": "105" }])).await;
    let pause = |doc: &Value| doc["dunning_pause"].clone();
    let doc = w.acc.ok("GET", &format!("{}/invoices/{inv}", w.base), None).await;
    assert!(pause(&doc).is_object(), "paused while the bank collects: {doc}");
    w.fake.lock().unwrap().held.insert(key, "rejected");
    // While the bank answers, another write of the invoice begins; it ends once the reminders' write waits for it.
    let hold: Arc<tokio::sync::Mutex<Option<Held>>> = Arc::default();
    let (into, pool, edited) = (hold.clone(), w.db.clone(), inv.clone());
    meanwhile(&w.fake, "/v1/direct_debits/collections/status", async move {
        let mut t = pool.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *t).await.unwrap();
        sqlx::query("UPDATE invoices SET updated_at = updated_at + interval '1 second' WHERE id = $1::uuid")
            .bind(&edited)
            .execute(&mut *t)
            .await
            .unwrap();
        *into.lock().await = Some((pid, t));
    });
    let (mut tab, path) = (w.acc.clone(), w.dd(&format!("collections/{c}/status")));
    let checking = tokio::spawn(async move { tab.call("POST", &path, None).await });
    let holder = loop {
        if let Some((pid, _)) = hold.lock().await.as_ref() {
            break *pid;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    common::wait_behind(&w.db, holder, 1).await;
    hold.lock().await.take().unwrap().1.commit().await.unwrap();
    let (status, c) = checking.await.unwrap();
    assert_eq!(
        (status, c["status"].as_str(), c["instalments"][0]["status"].as_str()),
        (StatusCode::OK, Some("done"), Some("rejected")),
        "{c}"
    );
    let doc = w.acc.ok("GET", &format!("{}/invoices/{inv}", w.base), None).await;
    assert_eq!(pause(&doc), Value::Null, "reminders go on: {doc}");
}

/// The invoice's reminders follow the instalments as they are, whatever order the bank answers in: a debit back unpaid
/// while another was at the bank lets them go on once that one is answered, though later instalments are still to go.
#[tokio::test]
async fn reminders_resume_after_a_bounce_once_nothing_is_at_the_bank() {
    let Some(mut w) = Dd::new("dd-bounce").await else { return };
    let inv = invoice(&mut w.ceo, &w.base, &w.customer, "300").await;
    let mandates = w.dd("mandates");
    let mut daily = mandate(&w.customer, IBAN);
    daily["frequency"] = json!("daily");
    let m = id(&w.adm.ok("POST", &mandates, Some(daily)).await);
    let key = last(&w.fake, "/v1/direct_debits/mandates")["idempotency_key"].as_str().unwrap().to_string();
    w.fake.lock().unwrap().mandates.insert(key, "active");
    w.adm.ok("POST", &format!("{mandates}/{m}/status"), None).await;
    let plan = json!([{ "date": day(0), "amount": "105" }, { "date": day(1), "amount": "105" },
                      { "date": day(2), "amount": "105" }]);
    let c = id(&w
        .ceo
        .ok("POST", &w.dd("collections"), Some(json!({ "invoice_id": inv, "mandate_id": m, "instalments": plan })))
        .await);
    let send = w.dd(&format!("collections/{c}/send"));
    let sent_key =
        |w: &Dd| last(&w.fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    w.ceo.ok("POST", &send, Some(confirm(1, "105"))).await;
    let first = sent_key(&w);
    // The next day the second goes while the first is still at the bank.
    let mut tomorrow = w.ahead(1).await;
    let both = tomorrow.ok("POST", &send, Some(confirm(2, "105"))).await;
    assert_eq!(
        (both["instalments"][0]["status"].as_str(), both["instalments"][1]["status"].as_str()),
        (Some("pending"), Some("pending")),
        "{both}"
    );
    let second = sent_key(&w);
    let paused = async |w: &mut Dd| {
        w.acc.ok("GET", &format!("{}/invoices/{inv}", w.base), None).await["dunning_pause"].is_object()
    };
    assert!(paused(&mut w).await);
    let check = w.dd(&format!("collections/{c}/status"));
    w.fake.lock().unwrap().held.insert(first, "bounced");
    w.acc.ok("POST", &check, None).await;
    assert!(paused(&mut w).await, "the second is still at the bank");
    w.fake.lock().unwrap().held.insert(second, "paid");
    let c = w.acc.ok("POST", &check, None).await;
    assert_eq!(c["instalments"][2]["status"], "scheduled", "{c}");
    assert!(!paused(&mut w).await, "a debit came back unpaid and nothing is at the bank: reminders go on");
}

/// What the invoice offers is what goes: a mandate in another currency than the collection account's is not offered,
/// and a collection is not offered for sending while direct debits are off.
#[tokio::test]
async fn only_what_can_go_is_offered() {
    let Some(mut w) = Dd::new("dd-offer").await else { return };
    let inv = invoice(&mut w.ceo, &w.base, &w.customer, "100").await;
    let mandates = w.dd("mandates");
    let m = active_mandate(&mut w.adm, &w.fake, &mandates, &w.customer).await;
    let collectable = async |w: &mut Dd| {
        let list = w.acc.ok("GET", &w.dd(&format!("mandates?customer_id={}", w.customer)), None).await;
        list.as_array().unwrap().iter().find(|x| x["id"] == m.as_str()).unwrap()["collectable"].clone()
    };
    assert_eq!(collectable(&mut w).await, true);
    let plan = json!({ "invoice_id": inv, "mandate_id": m, "instalments": [{ "date": day(0), "amount": "105" }] });
    let c = id(&w.ceo.ok("POST", &w.dd("collections"), Some(plan)).await);
    let can_send = async |w: &mut Dd| {
        w.adm.ok("GET", &w.dd(&format!("collections?invoice_id={inv}")), None).await[0]["can_send"].clone()
    };
    assert_eq!(can_send(&mut w).await, true);
    // The collection account becomes a dollar account of the same bank, in the same mode.
    let usd = json!({ "name": "Dollar", "currency": "USD", "exchange_rate": "3.6725" });
    let usd = id(&w.ceo.ok("POST", &format!("{}/bank/accounts", w.base), Some(usd)).await);
    let mapping = json!({ "mapping": { "ext-aed": w.main, "ext-usd": usd } });
    w.ceo.ok("PUT", &format!("{}/bank-feeds/{}/mapping", w.base, w.feed), Some(mapping)).await;
    w.adm.ok("PUT", &w.dd("settings"), Some(json!({ "enabled": true, "account_id": usd }))).await;
    assert_eq!(collectable(&mut w).await, false, "an AED mandate collects nothing into a dollar account");
    // Not offered whenever sending would be refused, with the reason sending gives: direct debits off, then no
    // connection offering them for the collection account (an expired or inactive mandate: `sendable`'s unit test).
    let send = w.dd(&format!("collections/{c}/send"));
    let refused = async |w: &mut Dd, code: &str| {
        let shown = w.adm.ok("GET", &w.dd(&format!("collections?invoice_id={inv}")), None).await[0].clone();
        assert_eq!((shown["can_send"].as_bool(), shown["send_blocked"].as_str()), (Some(false), Some(code)), "{shown}");
        let (s, e) = w.adm.call("POST", &send, Some(json!({ "live": false }))).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some(code)), "{e}");
    };
    w.adm.ok("PUT", &w.dd("settings"), Some(json!({ "enabled": false, "account_id": w.main }))).await;
    refused(&mut w, "direct_debits_off").await;
    w.adm.ok("PUT", &w.dd("settings"), Some(json!({ "enabled": true, "account_id": w.main }))).await;
    let spare = id(&w.ceo.ok("POST", &format!("{}/bank/accounts", w.base), Some(json!({ "name": "Spare" }))).await);
    let mapping = json!({ "mapping": { "ext-aed": spare } });
    w.ceo.ok("PUT", &format!("{}/bank-feeds/{}/mapping", w.base, w.feed), Some(mapping)).await;
    refused(&mut w, "direct_debits_unavailable").await;
    let mapping = json!({ "mapping": { "ext-aed": w.main } });
    w.ceo.ok("PUT", &format!("{}/bank-feeds/{}/mapping", w.base, w.feed), Some(mapping)).await;
    assert_eq!(can_send(&mut w).await, true);
}
