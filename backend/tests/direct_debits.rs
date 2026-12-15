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
use common::{Browser, test_config};
use fiscenvo::bankfeeds::Bridge;
use fiscenvo::{AppState, app, crypto};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "bridge-secret";
const IBAN: &str = "AE070331234567890123456";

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
                    json!({ "accounts": [{ "id": "ext-aed", "name": "Current", "iban": IBAN, "currency": "AED" }] }),
                ),
                "/v1/direct_debits/mandates" => {
                    let key = b["idempotency_key"].as_str().unwrap().to_string();
                    if b["payer"]["iban"] == "AE580260001015333439201" {
                        return reply(StatusCode::BAD_REQUEST, json!({ "error": "invalid_request", "message": "no" }));
                    }
                    if b["payer"]["iban"] == "GB82WEST12345698765432" {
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
                      "features": ["statements", "direct_debits"], "sandbox": true }] }))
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

fn mandate(customer: &str, iban: &str) -> Value {
    json!({ "customer_id": customer, "currency": "AED", "start_date": day(0), "expiry_date": day(400),
            "amount_type": "variable", "max_amount": "2000", "min_amount": "10", "frequency": "monthly",
            "purpose": "Maintenance contract",
            "payer": { "name": "Oasis Retail LLC", "iban": iban, "type": "business", "id_type": "trade_licence",
                       "id_number": "CN-1234567", "reference": "C-0001", "mobile": "+971501234567",
                       "email": "ap@oasis.ae" } })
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let (bridge_url, fake) = fake_bridge().await;
    let mut cfg = test_config(url.clone());
    cfg.bank_bridge = Some(Bridge { url: bridge_url, token: TOKEN.into() });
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
    // No answer: kept `unknown` (sent again under the same key), and an owner or admin may give it up.
    let (s, e) = adm.call("POST", &mandates, Some(mandate(&customer, "GB82WEST12345698765432"))).await;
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
    let plan = |a: &str, b: &str| json!({ "invoice_id": inv, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": a }, { "date": day(30), "amount": b }] });
    assert_eq!(viewer.call("POST", &collections, Some(plan("500", "550"))).await.0, StatusCode::FORBIDDEN);
    let (s, e) = acc.call("POST", &collections, Some(plan("500", "550.01"))).await;
    assert_eq!(
        (s, e["fields"]["instalments"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("above_due")),
        "a cent over"
    );
    let (s, e) = acc.call("POST", &collections, Some(plan("500", "2000.01"))).await;
    assert_eq!(e["fields"]["instalments.1.amount"], "out_of_range", "above the mandate's limit: {s}");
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
    let c = adm.ok("POST", &send, Some(json!({ "live": false }))).await;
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

    // --- A second invoice by the owner: no approval; returned unpaid, its reminders go on ---------------------------------
    let inv2 = invoice(&mut ceo, &base, &customer, "200").await;
    let c = ceo
        .ok(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv2, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": "210" }] }),
            ),
        )
        .await;
    let c2 = id(&c);
    assert_eq!(c["status"], "approved", "the owner's own request");
    ceo.ok("POST", &format!("{collections}/{c2}/send"), Some(json!({ "live": false }))).await;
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
    let c3 = id(&ceo
        .ok(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv3, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": "105" }] }),
            ),
        )
        .await);
    fake.lock().unwrap().fail_next = Some(("provider_unavailable", false));
    let send3 = format!("{collections}/{c3}/send");
    let (s, e) = ceo.call("POST", &send3, Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_GATEWAY, Some("bank_unavailable")));
    let k3 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    let list = acc.ok("GET", &format!("{collections}?invoice_id={inv3}"), None).await;
    assert_eq!(
        (list[0]["instalments"][0]["status"].as_str(), list[0]["can_cancel"].as_bool()),
        (Some("unknown"), Some(false))
    );
    let (s, e) = ceo.call("POST", &send3, Some(json!({ "live": false }))).await;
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
    let c4 = id(&ceo
        .ok(
            "POST",
            &collections,
            Some(
                json!({ "invoice_id": inv4, "mandate_id": mid, "instalments": [{ "date": day(0), "amount": "105" }] }),
            ),
        )
        .await);
    fake.lock().unwrap().fail_next = Some(("rate_limited", false));
    let (s, e) = ceo.call("POST", &format!("{collections}/{c4}/send"), Some(json!({ "live": false }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("bank_rate_limited")), "{e}");
    let list = acc.ok("GET", &format!("{collections}?invoice_id={inv4}"), None).await;
    assert_eq!(list[0]["instalments"][0]["status"], "scheduled", "nothing left");
    let k4 = last(&fake, "/v1/direct_debits/collections")["idempotency_key"].as_str().unwrap().to_string();
    let c = ceo.ok("POST", &format!("{collections}/{c4}/send"), Some(json!({ "live": false }))).await;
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
