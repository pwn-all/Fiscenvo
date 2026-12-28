//! End-to-end test of phase 4: Stripe payment links (fake Stripe) and the AI agent (fake Claude with tool use).
//! `DATABASE_URL_TEST=postgres://… cargo test --test phase4` (skipped when unset).

mod common;

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, Query, State as AxState};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use common::{Browser, test_config};
use fiscenvo::{AppState, agent, app};
use serde_json::{Value, json};

#[derive(Default)]
struct FakeStripe {
    requests: Vec<(String, String, String)>, // (path, authorization, body)
    paid: Vec<Value>,                        // sessions returned for any payment link
    links: usize,
    broken: std::collections::HashMap<String, (u16, &'static str)>, // link → Stripe error status and code
    refunds: Vec<Value>,                                            // refunds made, with their current status
    refund_status: String, // the status of a new refund (`succeeded` when empty)
    refuse: bool,          // the next refund is refused (400)
    lose: bool,            // the next refund is made but its answer is lost (500)
    unlisted: bool,        // the next refund is not in the list yet (Stripe's list lags behind)
    keys: std::collections::HashMap<String, Value>, // Idempotency-Key → the refund it made, as Stripe keeps them
    sessions: Vec<Value>,  // Checkout Sessions made one by one (on demand), with their current state
}

async fn fake_stripe() -> (String, Arc<Mutex<FakeStripe>>) {
    let state = Arc::new(Mutex::new(FakeStripe::default()));
    type S = AxState<Arc<Mutex<FakeStripe>>>;
    let router = axum::Router::new()
        .route(
            "/v1/prices",
            post(|AxState(s): S, h: HeaderMap, body: String| async move {
                s.lock().unwrap().requests.push((
                    "/v1/prices".into(),
                    h["authorization"].to_str().unwrap().into(),
                    body,
                ));
                Json(json!({ "id": "price_1" }))
            })
            // The key check when the settings are saved: Stripe refuses an unknown key with a 401.
            .get(|h: HeaderMap| async move {
                if h["authorization"] == "Bearer rk_test_bad" {
                    let error = json!({ "error": { "type": "invalid_request_error", "message": "Invalid API Key provided: rk_test_bad" } });
                    return (StatusCode::UNAUTHORIZED, Json(error));
                }
                (StatusCode::OK, Json(json!({ "data": [] })))
            }),
        )
        .route(
            "/v1/payment_links",
            post(|AxState(s): S, h: HeaderMap, body: String| async move {
                let mut st = s.lock().unwrap();
                st.links += 1;
                st.requests.push(("/v1/payment_links".into(), h["authorization"].to_str().unwrap().into(), body));
                let n = st.links;
                Json(json!({ "id": format!("plink_{n}"), "url": format!("https://buy.stripe.com/test_{n}") }))
            }),
        )
        .route(
            "/v1/payment_links/{id}",
            post(|AxState(s): S, Path(id): Path<String>, body: String| async move {
                s.lock().unwrap().requests.push((format!("/v1/payment_links/{id}"), String::new(), body));
                Json(json!({ "id": id, "active": false }))
            }),
        )
        .route(
            "/v1/checkout/sessions",
            get(|AxState(s): S, Query(q): Query<std::collections::HashMap<String, String>>| async move {
                let mut st = s.lock().unwrap();
                let link = q["payment_link"].clone();
                st.requests.push(("/v1/checkout/sessions".into(), String::new(), link.clone()));
                if let Some((status, code)) = st.broken.get(&link) {
                    let error =
                        json!({ "error": { "code": code, "message": format!("No such payment_link: '{link}'") } });
                    return (StatusCode::from_u16(*status).unwrap(), Json(error));
                }
                let data: Vec<Value> = st.paid.iter().filter(|p| p["payment_link"] == link).cloned().collect();
                (StatusCode::OK, Json(json!({ "data": data })))
            })
            .post(|AxState(s): S, axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| async move {
                let mut st = s.lock().unwrap();
                let id = format!("cs_{}", st.sessions.len() + 1);
                st.requests.push(("POST /v1/checkout/sessions".into(), String::new(), json!(form).to_string()));
                let session = json!({ "id": id, "url": format!("https://checkout.stripe.com/c/pay/{id}"), "status": "open",
                                      "payment_status": "unpaid", "currency": form["line_items[0][price_data][currency]"],
                                      "amount_total": form["line_items[0][price_data][unit_amount]"].parse::<i64>().unwrap(),
                                      "created": 1_796_000_000, "form": form });
                st.sessions.push(session.clone());
                Json(session)
            }),
        )
        .route(
            "/v1/checkout/sessions/{id}",
            get(|AxState(s): S, Path(id): Path<String>| async move {
                let st = s.lock().unwrap();
                match st.sessions.iter().find(|x| x["id"] == id) {
                    Some(x) => (StatusCode::OK, Json(x.clone())),
                    None => (StatusCode::NOT_FOUND, Json(json!({ "error": { "code": "resource_missing", "message": "No such session" } }))),
                }
            }),
        )
        .route(
            "/v1/checkout/sessions/{id}/expire",
            post(|AxState(s): S, Path(id): Path<String>| async move {
                let mut st = s.lock().unwrap();
                st.requests.push((format!("/v1/checkout/sessions/{id}/expire"), String::new(), String::new()));
                match st.sessions.iter_mut().find(|x| x["id"] == id) {
                    Some(x) if x["status"] == "open" => {
                        x["status"] = json!("expired");
                        (StatusCode::OK, Json(x.clone()))
                    }
                    _ => {
                        let error = json!({ "error": { "type": "invalid_request_error", "message": "Only open sessions can be expired" } });
                        (StatusCode::BAD_REQUEST, Json(error))
                    }
                }
            }),
        )
        .route(
            "/v1/refunds",
            post(|AxState(s): S, h: HeaderMap, axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| async move {
                let mut st = s.lock().unwrap();
                let key = h.get("idempotency-key").map(|k| k.to_str().unwrap().to_string()).unwrap_or_default();
                st.requests.push(("/v1/refunds".into(), key.clone(), json!(form).to_string()));
                // Stripe answers a repeated key with the first request's result and makes nothing new.
                if let Some(done) = st.keys.get(&key).filter(|_| !key.is_empty()) {
                    return (StatusCode::OK, Json(done.clone()));
                }
                if std::mem::take(&mut st.refuse) {
                    let error = json!({ "error": { "type": "invalid_request_error", "message": "Refund exceeds the charge" } });
                    return (StatusCode::BAD_REQUEST, Json(error));
                }
                let status = Some(st.refund_status.clone()).filter(|s| !s.is_empty()).unwrap_or("succeeded".into());
                let refund = json!({ "id": format!("re_{}", st.refunds.len() + 1), "status": status, "amount": form["amount"].parse::<i64>().unwrap(),
                                     "payment_intent": form["payment_intent"], "metadata": { "fiscenvo_refund": form["metadata[fiscenvo_refund]"] },
                                     "unlisted": std::mem::take(&mut st.unlisted) });
                st.refunds.push(refund.clone());
                st.keys.insert(key, refund.clone());
                if std::mem::take(&mut st.lose) {
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": { "message": "Lost" } })));
                }
                (StatusCode::OK, Json(refund))
            })
            .get(|AxState(s): S, Query(q): Query<std::collections::HashMap<String, String>>| async move {
                let st = s.lock().unwrap();
                let data: Vec<&Value> =
                    st.refunds.iter().filter(|r| r["payment_intent"] == q["payment_intent"] && r["unlisted"] != true).collect();
                Json(json!({ "data": data }))
            }),
        )
        .route(
            "/v1/refunds/{id}",
            get(|AxState(s): S, Path(id): Path<String>| async move {
                Json(s.lock().unwrap().refunds.iter().find(|r| r["id"] == id).cloned().unwrap_or_default())
            }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, state)
}

/// Fake Claude: on a new user message it searches customers, then drafts an invoice for the first
/// customer found, then answers in text. Every request is recorded.
async fn fake_claude() -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let s = seen.clone();
    let router = axum::Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            s.lock().unwrap().push(body.clone());
            async move {
                let last = body["messages"].as_array().unwrap().last().unwrap().clone();
                let tool_result = last["content"].as_array().and_then(|c| c.iter().find(|b| b["type"] == "tool_result")).cloned();
                let reply = match tool_result {
                    None if body["tools"].as_array().unwrap().iter().any(|t| t["name"] == "create_invoice_draft") => json!({
                        "stop_reason": "tool_use",
                        "content": [{ "type": "text", "text": "Looking up the customer." },
                                    { "type": "tool_use", "id": "t1", "name": "search_customers", "input": { "query": "oasis" } }]
                    }),
                    None => json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "You are read-only: ask an accountant to create invoices." }] }),
                    Some(r) if r["tool_use_id"] == "t1" => {
                        let found: Value = serde_json::from_str(r["content"].as_str().unwrap()).unwrap();
                        let id = found["customers"][0]["id"].clone();
                        json!({
                            "stop_reason": "tool_use",
                            "content": [{ "type": "tool_use", "id": "t2", "name": "create_invoice_draft",
                                          "input": { "customer_id": id, "lines": [{ "description": "Consulting", "quantity": 2, "unit_price": 500 }] } }]
                        })
                    }
                    Some(_) => json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Created a **draft invoice** for Oasis: AED 1,050.00." }] }),
                };
                Json(reply)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

async fn issue(b: &mut Browser, base: &str, customer: &Value) -> Value {
    let body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-11-30", "currency": "AED", "payment_means": "30",
                       "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let d = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await
}

#[tokio::test]
async fn payments_and_agent() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (stripe_url, stripe) = fake_stripe().await;
    let (claude_url, claude) = fake_claude().await;
    let mut cfg = test_config(url);
    cfg.stripe_api_url = stripe_url;
    cfg.ai_anthropic_url = claude_url;
    cfg.plugins.key = None; // without PLUGIN_KEY Stripe falls back to Payment Links (one completed session)
    let state = AppState::new(db.clone(), cfg);
    let (guard, app) = (state.guard.clone(), app(state));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), pw).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({
                "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" }
            })),
        )
        .await;
    // --- Online payments -------------------------------------------------------------------------
    let inv = issue(&mut ceo, &base, &customer).await;
    let inv_id = inv["id"].as_str().unwrap().to_string();
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{inv_id}/payment-link"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("payments_not_configured")));
    let (status, _) = ceo
        .call(
            "PUT",
            &format!("{base}/payment-settings"),
            Some(json!({ "provider": "stripe", "secret_key": "pk_test_nope" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "publishable keys are refused");
    let ps = ceo
        .ok(
            "PUT",
            &format!("{base}/payment-settings"),
            Some(json!({ "provider": "stripe", "secret_key": "rk_test_123" })),
        )
        .await;
    assert_eq!((ps["mode"].as_str(), ps["has_secret_key"].as_bool()), (Some("test"), Some(true)));

    let linked = ceo.ok("POST", &format!("{base}/invoices/{inv_id}/payment-link"), None).await;
    assert_eq!(linked["online_payment"]["url"], "https://buy.stripe.com/test_1");
    assert_eq!(linked["online_payment"]["active"], true);
    {
        let st = stripe.lock().unwrap();
        let (_, auth, body) = st.requests.iter().find(|r| r.0 == "/v1/prices").unwrap();
        assert_eq!(auth, "Bearer rk_test_123");
        assert!(body.contains("currency=aed") && body.contains("unit_amount=105000"), "{body}");
        let (_, _, link) = st.requests.iter().find(|r| r.0 == "/v1/payment_links").unwrap();
        assert!(link.contains("restrictions%5Bcompleted_sessions%5D%5Blimit%5D=1"), "{link}");
    }
    // A provider receipt dated before the sale needs an advance. Staff must see
    // why sync did not apply it, even when the polling request runs in the background.
    stripe.lock().unwrap().paid.push(json!({
        "id": "cs_1", "payment_link": "plink_1", "payment_status": "paid", "currency": "aed", "amount_total": 105000,
        "payment_intent": "pi_1", "created": 1_795_913_600
    }));
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 0);
    let early = ceo.ok("GET", &format!("{base}/invoices/{inv_id}"), None).await;
    assert!(early["online_payment"]["last_error"].as_str().is_some_and(|s| s.contains("advance")));
    assert_eq!(early["totals"]["due"], "1050.00");
    // A subsequent check with the correct charge date can record the payment once.
    stripe.lock().unwrap().paid[0]["created"] = json!(1_796_000_000);
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 1);
    let paid = ceo.ok("GET", &format!("{base}/invoices/{inv_id}"), None).await;
    assert_eq!(paid["payment_status"], "paid");
    assert!(paid["online_payment"]["last_error"].is_null());
    assert_eq!(paid["payments"][0]["online"], true);
    assert_eq!(paid["payments"][0]["method"], "54");
    assert_eq!(paid["payments"][0]["reference"], "pi_1");
    assert_eq!(paid["online_payment"]["active"], false, "a link takes one payment");
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 0, "never recorded twice");

    // --- A credit note refunds the card payment through Stripe's Refunds API ---------------------------
    let receipt = paid["payments"][0]["id"].as_str().unwrap().to_string();
    let cn_id = ceo.ok("POST", &format!("{base}/invoices/{inv_id}/credit-note"), None).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    let refunds = format!("{base}/invoices/{cn_id}/refunds");
    stripe.lock().unwrap().refund_status = "pending".into();
    let out = ceo.ok("POST", &refunds, Some(json!({ "payment_id": receipt, "amount": "300.50" }))).await;
    assert_eq!(
        (out["online_refunds"][0]["status"].as_str(), out["payments"].as_array().unwrap().len()),
        (Some("pending"), 0)
    );
    let made = stripe
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| r.0 == "/v1/refunds")
        .map(|r| r.2.clone())
        .collect::<Vec<_>>();
    let sent: Value = serde_json::from_str(&made[0]).unwrap();
    assert_eq!((sent["payment_intent"].as_str(), sent["amount"].as_str()), (Some("pi_1"), Some("30050")));
    assert_eq!(sent["metadata[fiscenvo_refund]"], out["online_refunds"][0]["id"]);
    // Stripe settles it: the credit note records it when opened.
    stripe.lock().unwrap().refunds[0]["status"] = json!("succeeded");
    let cn = ceo.ok("GET", &format!("{base}/invoices/{cn_id}"), None).await;
    assert_eq!(
        (
            cn["payments"][0]["amount"].as_str(),
            cn["payments"][0]["reference"].as_str(),
            cn["online_refunds"][0]["status"].as_str()
        ),
        (Some("300.50"), Some("re_1"), Some("refunded"))
    );
    // Refused by Stripe: failed at once, nothing recorded.
    stripe.lock().unwrap().refuse = true;
    let out = ceo.ok("POST", &refunds, Some(json!({ "payment_id": receipt, "amount": "749.50" }))).await;
    assert_eq!(
        (out["online_refunds"][1]["status"].as_str(), out["online_refunds"][1]["message"].as_str()),
        (Some("failed"), Some("Refund exceeds the charge"))
    );
    // Made at Stripe but its answer lost: found again by its tag when the credit note is opened, made once.
    {
        let mut st = stripe.lock().unwrap();
        (st.lose, st.refund_status) = (true, String::new());
    }
    let out = ceo.ok("POST", &refunds, Some(json!({ "payment_id": receipt, "amount": "749.50" }))).await;
    assert_eq!(
        (out["online_refunds"][2]["status"].as_str(), out["online_refunds"][2]["reference"].as_str()),
        (Some("pending"), None)
    );
    let cn = ceo.ok("GET", &format!("{base}/invoices/{cn_id}"), None).await;
    assert_eq!((cn["payments"][1]["reference"].as_str(), cn["totals"]["due"].as_str()), (Some("re_2"), Some("0.00")));
    assert_eq!(stripe.lock().unwrap().refunds.len(), 2, "never refunded twice");
    // Money the provider took or gave back stays in the books: neither the card payment (a sync would record it
    // again, free of its refunds) nor a refund of it (its credit would be refunded twice) is removed by hand.
    for (doc, pid) in [(&inv_id, receipt.as_str()), (&cn_id, cn["payments"][0]["id"].as_str().unwrap())] {
        let (status, err) = ceo.call("DELETE", &format!("{base}/invoices/{doc}/payments/{pid}"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("online_payment")), "{err}");
    }
    // --- Confirmed, then sent back by the customer's bank: the admins are told, the books wait for one of them ----------
    let refund_id = out["online_refunds"][0]["id"].as_str().unwrap().to_string();
    let reverse = format!("{refunds}/{refund_id}/reverse");
    let (status, err) = ceo.call("POST", &reverse, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_returned")), "{err}");
    {
        let mut st = stripe.lock().unwrap();
        (st.refunds[0]["status"], st.refunds[0]["failure_reason"]) = (json!("failed"), json!("lost_or_stolen_card"));
    }
    let open = async |b: &mut Browser| b.ok("GET", &format!("{base}/invoices/{cn_id}"), None).await;
    assert!(open(&mut ceo).await["online_refunds"][0].get("returned_at").is_none(), "asked about once a day");
    guard.reset(&format!("refund-recheck:{refund_id}")).await; // the next day
    let cn = open(&mut ceo).await;
    assert!(cn["online_refunds"][0]["returned_at"].is_string(), "{cn}");
    assert_eq!(cn["online_refunds"][0]["message"], "lost_or_stolen_card");
    assert_eq!(cn["totals"]["due"], "0.00", "nothing is reversed by itself");
    let told: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = 'payments.refund_returned' \
         AND details->>'refund_id' = $2",
    )
    .bind(&cid)
    .bind(&refund_id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(told, 1);
    assert!(fiscenvo::alerts::find("payments.refund_returned").is_some());
    let bank = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2030-12-31"), None).await;
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "1010").cloned().unwrap_or_default();
        (row["debit"].as_str().unwrap_or("0").to_string(), row["credit"].as_str().unwrap_or("0").to_string())
    };
    // 1,050.00 taken, 300.50 and 749.50 given back; then the 300.50 are in the balance again.
    assert_eq!(bank(&mut ceo).await, ("0".into(), "0".into()));
    for _ in 0..2 {
        let cn = ceo.ok("POST", &reverse, None).await; // twice: once in the books
        let amounts: Vec<&str> =
            cn["payments"].as_array().unwrap().iter().map(|p| p["amount"].as_str().unwrap()).collect();
        assert_eq!((amounts, cn["totals"]["due"].as_str()), (vec!["300.50", "749.50", "-300.50"], Some("300.50")));
    }
    assert_eq!(bank(&mut ceo).await.0, "300.50");
    let again = json!({ "payment_id": receipt, "amount": "300.50" });
    let cn = ceo.ok("POST", &refunds, Some(again)).await;
    assert_eq!(cn["totals"]["due"], "0.00", "the customer can be refunded once more: {cn}");
    let keys: Vec<String> =
        stripe.lock().unwrap().requests.iter().filter(|r| r.0 == "/v1/refunds").map(|r| r.1.clone()).collect();
    let first = out["online_refunds"][0]["id"].as_str().unwrap();
    assert_eq!(keys[0], format!("fiscenvo-refund-{first}"), "every creation carries a key from our refund id");

    // A manual partial payment switches the (now wrong-amount) link off at Stripe.
    let inv2 = issue(&mut ceo, &base, &customer).await;
    let inv2_id = inv2["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv2_id}/payment-link"), None).await;
    let after = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{inv2_id}/payments"),
            Some(json!({ "date": "2026-12-05", "amount": "500", "method": "30" })),
        )
        .await;
    assert_eq!(after["online_payment"]["active"], false);
    assert!(
        stripe.lock().unwrap().requests.iter().any(|r| r.0 == "/v1/payment_links/plink_2" && r.2 == "active=false")
    );

    // Paid but not synced yet: asking for a new link records the payment instead of replacing the link.
    let session = |link: &str, pi: &str| {
        json!({ "id": format!("cs_{pi}"), "payment_link": link, "payment_status": "paid", "currency": "aed",
                "amount_total": 105000, "payment_intent": pi, "created": 1_796_000_000 })
    };
    let inv3_id = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv3_id}/payment-link"), None).await;
    stripe.lock().unwrap().paid.push(session("plink_3", "pi_3"));
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{inv3_id}/payment-link"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing is due any more");
    let inv3 = ceo.ok("GET", &format!("{base}/invoices/{inv3_id}"), None).await;
    assert_eq!(
        (inv3["payment_status"].as_str(), inv3["payments"][0]["reference"].as_str()),
        (Some("paid"), Some("pi_3"))
    );
    assert_eq!(stripe.lock().unwrap().links, 3, "no second link was created");
    // A lost answer and an incomplete list must never turn a read into another refund request.
    let receipt3 = inv3["payments"][0]["id"].as_str().unwrap().to_string();
    let cn3 = ceo.ok("POST", &format!("{base}/invoices/{inv3_id}/credit-note"), None).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{base}/invoices/{cn3}/issue"), None).await;
    {
        let mut st = stripe.lock().unwrap();
        (st.lose, st.unlisted) = (true, true);
    }
    let out = ceo
        .ok("POST", &format!("{base}/invoices/{cn3}/refunds"), Some(json!({ "payment_id": receipt3, "amount": "100" })))
        .await;
    assert_eq!(out["online_refunds"][0]["status"], "pending");
    let posts = || stripe.lock().unwrap().requests.iter().filter(|r| r.0 == "/v1/refunds").count();
    let before = posts();
    let cn = ceo.ok("GET", &format!("{base}/invoices/{cn3}"), None).await;
    assert_eq!(posts(), before, "polling cannot initiate a payment");
    assert_eq!(cn["online_refunds"][0]["status"], "pending");
    stripe.lock().unwrap().refunds.last_mut().unwrap()["unlisted"] = json!(false);
    let cn = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{cn3}/refunds"),
            Some(json!({ "refund_id": out["online_refunds"][0]["id"] })),
        )
        .await;
    assert_eq!(cn["payments"][0]["amount"], "100.00", "{cn}");
    let made: Vec<Value> =
        stripe.lock().unwrap().refunds.iter().filter(|r| r["payment_intent"] == "pi_3").cloned().collect();
    assert_eq!(made.len(), 1, "never refunded twice: {made:?}");
    // A replaced link paid afterwards (its Checkout session was already open) is still recorded once.
    let inv4_id = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv4_id}/payment-link"), None).await;
    let replaced = ceo.ok("POST", &format!("{base}/invoices/{inv4_id}/payment-link"), None).await;
    assert_eq!(replaced["online_payment"]["url"], "https://buy.stripe.com/test_5");
    stripe.lock().unwrap().paid.push(session("plink_4", "pi_4"));
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 1);
    let inv4 = ceo.ok("GET", &format!("{base}/invoices/{inv4_id}"), None).await;
    assert_eq!(
        (inv4["payment_status"].as_str(), inv4["payments"][0]["reference"].as_str()),
        (Some("paid"), Some("pi_4"))
    );
    assert_eq!(inv4["online_payment"]["active"], false);
    assert!(
        stripe.lock().unwrap().requests.iter().any(|r| r.0 == "/v1/payment_links/plink_5" && r.2 == "active=false"),
        "the current link cannot take the money a second time"
    );
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 0);
    // An earlier link Stripe cannot answer for right now may have been paid: no new link for the full amount.
    let inv5_id = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let link_path = format!("{base}/invoices/{inv5_id}/payment-link");
    ceo.ok("POST", &link_path, None).await;
    ceo.ok("DELETE", &link_path, None).await;
    stripe.lock().unwrap().broken.insert("plink_6".into(), (500, "api_error"));
    let (status, err) = ceo.call("POST", &link_path, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("payment_error")));
    assert_eq!(stripe.lock().unwrap().links, 6, "no second link was created");
    let inv5 = ceo.ok("GET", &format!("{base}/invoices/{inv5_id}"), None).await;
    assert_eq!(inv5["online_payment"]["retired"][0]["link_id"], "plink_6", "still to be checked");
    assert_eq!(inv5["online_payment"]["last_error"], "No such payment_link: 'plink_6'", "shown to staff");
    // Unknown to Stripe for good (another account or mode since): dropped and audited, no longer blocking.
    stripe.lock().unwrap().broken.insert("plink_6".into(), (400, "resource_missing"));
    let relinked = ceo.ok("POST", &link_path, None).await;
    assert_eq!(relinked["online_payment"]["url"], "https://buy.stripe.com/test_7");
    assert_eq!(relinked["online_payment"]["retired"], json!([]));
    let unreadable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = 'payments.link_unreadable'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(unreadable, 1);
    let asked = || stripe.lock().unwrap().requests.iter().filter(|r| r.2 == "plink_6").count();
    let before = asked();
    ceo.ok("POST", &format!("{base}/payments/sync"), None).await;
    assert_eq!(asked(), before, "never polled again");
    // The link-created audit entry carries no amount (audit details are plaintext).
    let amount: Option<String> = sqlx::query_scalar(
        "SELECT details->>'amount' FROM audit_log WHERE company_id = $1::uuid AND action = 'payments.link_created' LIMIT 1",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(amount, None);

    // Paid on a day whose books were closed before the sync saw it: booked on the first open day after them.
    let inv5_id = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let link5 = ceo.ok("POST", &format!("{base}/invoices/{inv5_id}/payment-link"), None).await;
    let plink5 = link5["online_payment"]["url"].as_str().unwrap().rsplit('_').next().unwrap().to_string();
    sqlx::query("UPDATE companies SET books_closed_until = '2026-11-30' WHERE id = $1::uuid")
        .bind(&cid)
        .execute(&db)
        .await
        .unwrap();
    stripe.lock().unwrap().paid.push(json!({ "id": "cs_late", "payment_link": format!("plink_{plink5}"),
        "payment_status": "paid", "currency": "aed", "amount_total": 105000, "payment_intent": "pi_late",
        "created": 1_796_000_000 }));
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 1);
    let late = ceo.ok("GET", &format!("{base}/invoices/{inv5_id}"), None).await;
    assert_eq!(
        (late["payments"][0]["reference"].as_str(), late["payments"][0]["date"].as_str()),
        (Some("pi_late"), Some("2026-12-01")),
        "charged 30 November, in closed books: {late}"
    );
    sqlx::query("UPDATE companies SET books_closed_until = NULL WHERE id = $1::uuid")
        .bind(&cid)
        .execute(&db)
        .await
        .unwrap();

    // --- AI agent --------------------------------------------------------------------------------
    let (status, err) = ceo.call("POST", &format!("{base}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("ai_disabled")));
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let (status, err) = ceo.call("POST", &format!("{base}/chats"), Some(json!({ "message": "hi" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("ai_not_configured")));
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let chat = ceo
        .ok(
            "POST",
            &format!("{base}/chats"),
            Some(json!({ "message": "Draft an invoice for Oasis: 2 hours consulting at 500 AED" })),
        )
        .await;
    let chat_id = chat["id"].as_str().unwrap().to_string();
    let answer = &chat["messages"][1];
    assert_eq!(answer["role"], "assistant");
    assert!(answer["text"].as_str().unwrap().contains("draft invoice"));
    let action = &answer["actions"][0];
    assert_eq!((action["tool"].as_str(), action["ok"].as_bool()), (Some("create_invoice_draft"), Some(true)));
    let draft_path = action["link"].as_str().unwrap().replace("/c/", "/api/companies/");
    let draft = ceo.ok("GET", &draft_path, None).await;
    assert_eq!((draft["status"].as_str(), draft["totals"]["tax_inclusive"].as_str()), (Some("draft"), Some("1050.00")));
    {
        let reqs = claude.lock().unwrap();
        assert_eq!(reqs.len(), 3, "search → draft → answer");
        assert_eq!(reqs[0]["model"], "claude-haiku-5-5");
        assert!(reqs[0]["system"].as_str().unwrap().contains("Falcon Trading LLC"));
        // The assistant turn with tool_use is replayed unchanged before the tool_result.
        assert_eq!(reqs[1]["messages"][1]["content"][1]["type"], "tool_use");
    }
    // A follow-up message replays the conversation as text.
    let chat = ceo
        .ok("POST", &format!("{base}/chats/{chat_id}/messages"), Some(json!({ "message": "And another one" })))
        .await;
    assert_eq!(chat["messages"].as_array().unwrap().len(), 4);
    assert!(claude.lock().unwrap()[3]["messages"].as_array().unwrap().len() >= 3, "history sent");
    assert_eq!(ceo.ok("GET", &format!("{base}/chats"), None).await[0]["id"], chat_id.as_str());

    // Chats are private to their author; viewers get read-only tools.
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("viewer-{run}@falcon.ae"), "role": "viewer" })),
        )
        .await;
    let mut viewer = Browser::new(&app);
    viewer.register("Vera", &format!("viewer-{run}@falcon.ae"), pw).await;
    viewer.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(viewer.call("GET", &format!("{base}/chats/{chat_id}"), None).await.0, StatusCode::NOT_FOUND);
    viewer.ok("POST", &format!("{base}/chats"), Some(json!({ "message": "Create an invoice" }))).await;
    {
        let reqs = claude.lock().unwrap();
        let tools: Vec<&str> =
            reqs.last().unwrap()["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(!tools.iter().any(|t| t.starts_with("create_") || *t == "record_payment"), "{tools:?}");
    }

    // Key rotation keeps chats readable; chats expire 90 days after the last message.
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/chats/{chat_id}"), None).await["messages"].as_array().unwrap().len(), 4);
    sqlx::query("UPDATE chats SET updated_at = now() - interval '91 days' WHERE id = $1::uuid")
        .bind(&chat_id)
        .execute(&db)
        .await
        .unwrap();
    assert!(agent::purge(&db).await.unwrap() >= 1);
    assert_eq!(ceo.call("GET", &format!("{base}/chats/{chat_id}"), None).await.0, StatusCode::NOT_FOUND);
}

/// Stripe on demand (PLUGIN_KEY set): the invoice carries Fiscenvo's pay page; each click closes earlier
/// open Checkout Sessions and opens one for what is due; an overpayment is flagged and refunded to the card
/// without a credit note; the key is checked when saved.
#[tokio::test]
async fn stripe_on_demand_sessions_and_overpayments() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (stripe_url, stripe) = fake_stripe().await;
    let mut cfg = test_config(url);
    cfg.stripe_api_url = stripe_url;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("od-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "email": "pay@oasis.example",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let calls = |path: &str| stripe.lock().unwrap().requests.iter().filter(|r| r.0 == path).count();

    // --- The key is tried when saved; Stripe's own words come back ----------------------------------
    let settings = |key: &str| json!({ "provider": "stripe", "secret_key": key });
    let (status, err) = ceo.call("PUT", &format!("{base}/payment-settings"), Some(settings("rk_test_bad"))).await;
    assert_eq!(
        (status, err["error"].as_str(), err["message"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("stripe_key_rejected"), Some("Invalid API Key provided: rk_test_bad"))
    );
    let ps = ceo.ok("PUT", &format!("{base}/payment-settings"), Some(settings("rk_test_123"))).await;
    assert_eq!((ps["has_secret_key"].as_bool(), ps["on_demand"].as_bool()), (Some(true), Some(true)));

    // --- The invoice carries the pay page; nothing is made at Stripe before a click -------------------
    let inv = issue(&mut ceo, &base, &customer).await;
    let inv_id = inv["id"].as_str().unwrap().to_string();
    let link = ceo.ok("POST", &format!("{base}/invoices/{inv_id}/payment-link"), None).await["online_payment"].clone();
    let page = link["url"].as_str().unwrap().to_string();
    let token =
        page.strip_prefix(&format!("https://books.test/pay/{cid}/{inv_id}/")).unwrap_or_else(|| panic!("{page}"));
    assert_eq!((link["provider"].as_str(), link["on_demand"].as_bool()), (Some("stripe"), Some(true)));
    assert_eq!((calls("/v1/payment_links"), calls("POST /v1/checkout/sessions")), (0, 0));
    let api = format!("/api/pay/{cid}/{inv_id}/{token}");
    let mut customer_side = Browser::new(&app);
    let shown = customer_side.ok("GET", &api, None).await;
    assert_eq!((shown["due"].as_str(), shown["provider"].as_str()), (Some("1050.00"), Some("Stripe")));

    // --- A click: one Checkout Session for what is due, back to the pay page ----------------------------
    let first = customer_side.ok("POST", &api, Some(json!({ "amount": "1" }))).await;
    assert_eq!(first["url"], "https://checkout.stripe.com/c/pay/cs_1");
    let made = stripe.lock().unwrap().sessions[0]["form"].clone();
    assert_eq!(
        (
            made["line_items[0][price_data][unit_amount]"].as_str(),
            made["client_reference_id"].as_str(),
            made["mode"].as_str()
        ),
        (Some("105000"), Some(inv_id.as_str()), Some("payment"))
    );
    assert_eq!(
        (made["success_url"].as_str(), made["customer_email"].as_str()),
        (Some(format!("{page}?result=success").as_str()), Some("pay@oasis.example"))
    );
    let expires: i64 = made["expires_at"].as_str().unwrap().parse().unwrap();
    assert!(expires - time::OffsetDateTime::now_utc().unix_timestamp() >= 30 * 60, "Stripe's minimum");
    // Cards only (Apple Pay and Google Pay included): no delayed method that completes a session unpaid.
    assert_eq!(made["payment_method_types[0]"].as_str(), Some("card"));
    assert!(made.get("payment_method_types[1]").is_none());
    // A cancelled checkout or a declined card leaves the session open at Stripe: the next click (within the
    // ten minutes a plugin's session is reused) expires it and opens a fresh one.
    let second = customer_side.ok("POST", &api, None).await;
    assert_eq!(second["url"], "https://checkout.stripe.com/c/pay/cs_2");
    assert_eq!(stripe.lock().unwrap().sessions[0]["status"], "expired");

    // --- A manual payment closes the open session at once; the next click is for the new amount ---------
    let partial = json!({ "date": "2026-12-05", "amount": "300", "method": "30" });
    ceo.ok("POST", &format!("{base}/invoices/{inv_id}/payments"), Some(partial)).await;
    assert_eq!(stripe.lock().unwrap().sessions[1]["status"], "expired");
    let third = customer_side.ok("POST", &api, None).await;
    assert_eq!(third["url"], "https://checkout.stripe.com/c/pay/cs_3");
    assert_eq!(stripe.lock().unwrap().sessions[2]["amount_total"], 75000);

    // --- Paid at Stripe: recorded on the pay page, dated by the charge; no new session meanwhile ---------
    {
        let mut st = stripe.lock().unwrap();
        let s3 = &mut st.sessions[2];
        s3["status"] = json!("complete");
        s3["payment_status"] = json!("paid");
        s3["payment_intent"] = json!({ "id": "pi_3", "latest_charge": { "created": 1_796_100_000 } });
    }
    let (status, err) = customer_side.call("POST", &api, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("nothing_due")));
    let paid = ceo.ok("GET", &format!("{base}/invoices/{inv_id}"), None).await;
    let card = paid["payments"].as_array().unwrap().iter().find(|p| p["reference"] == "pi_3").unwrap().clone();
    let charged =
        time::OffsetDateTime::from_unix_timestamp(1_796_100_000).unwrap().to_offset(time::macros::offset!(+4)).date();
    assert_eq!((card["amount"].as_str(), card["date"].as_str()), (Some("750.00"), Some(charged.to_string().as_str())));
    assert_eq!((paid["payment_status"].as_str(), paid["overpaid"].as_str()), (Some("paid"), Some("0.00")));
    assert_eq!(calls("POST /v1/checkout/sessions"), 3, "no fourth session");

    // --- An overpayment (a session paid just before a manual payment) is recorded, flagged, refunded ----
    let inv2 = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let link2 = ceo.ok("POST", &format!("{base}/invoices/{inv2}/payment-link"), None).await["online_payment"]["url"]
        .as_str()
        .unwrap()
        .replace("https://books.test/pay/", "/api/pay/");
    customer_side.ok("POST", &link2, None).await; // cs_4 for 1,050
    {
        let mut st = stripe.lock().unwrap();
        let s4 = &mut st.sessions[3];
        s4["status"] = json!("complete");
        s4["payment_status"] = json!("paid");
        s4["payment_intent"] = json!("pi_4");
    }
    // The bank transfer pays another invoice in full and these 100 (one line matched to both).
    let inv3 = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let bank = format!("{base}/bank");
    let acc = ceo
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })))
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               05/12/2026;OASIS LLC;T1;;1150.00;1150.00\n";
    let import = json!({ "content": csv, "filename": "statement" });
    ceo.ok("POST", &format!("{bank}/accounts/{}/import", acc["id"].as_str().unwrap()), Some(import)).await;
    let line =
        ceo.ok("GET", &format!("{bank}/transactions"), None).await["items"][0]["id"].as_str().unwrap().to_string();
    let both = json!({ "links": [{ "kind": "invoice", "id": inv3, "amount": "1050" }, { "kind": "invoice", "id": inv2, "amount": "100" }] });
    ceo.ok("POST", &format!("{bank}/transactions/{line}/match"), Some(both)).await;
    let over = ceo.ok("GET", &format!("{base}/invoices/{inv2}"), None).await;
    assert_eq!((over["payments"].as_array().unwrap().len(), over["overpaid"].as_str()), (2, Some("100.00")));
    let overpaid: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1::uuid AND action = 'payments.overpaid')",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(overpaid, "audited (and emailed to owners and admins)");
    let c = ceo.ok("GET", &format!("{base}/customers/{}", customer["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (c["overpaid"][0]["invoice_id"].as_str(), c["overpaid"][0]["amount"].as_str()),
        (Some(inv2.as_str()), Some("100.00"))
    );
    let receipt = over["payments"].as_array().unwrap().iter().find(|p| p["reference"] == "pi_4").unwrap()["id"].clone();
    let refunds = format!("{base}/invoices/{inv2}/refunds");
    let (status, err) = ceo.call("POST", &refunds, Some(json!({ "payment_id": receipt, "amount": "100.01" }))).await;
    assert_eq!(
        (status, err["error"].as_str(), err["message"].as_str()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("refund_exceeds"),
            Some("At most 100.00 AED can still be refunded from this payment")
        )
    );
    let rid = uuid::Uuid::now_v7();
    let ask = json!({ "payment_id": receipt, "amount": "100", "refund_id": rid });
    let done = ceo.ok("POST", &refunds, Some(ask.clone())).await;
    let r = &done["online_refunds"][0];
    assert_eq!(
        (r["status"].as_str(), r["credit_note_id"].clone(), r["reference"].as_str()),
        (Some("refunded"), Value::Null, Some("re_1"))
    );
    assert_eq!(
        (done["overpaid"].as_str(), done["payments"].as_array().unwrap().len()),
        (Some("0.00"), 2),
        "no credit note, the receipts stay"
    );
    ceo.ok("POST", &refunds, Some(ask)).await;
    assert_eq!(stripe.lock().unwrap().refunds.len(), 1, "idempotent by refund id");
    let c = ceo.ok("GET", &format!("{base}/customers/{}", customer["id"].as_str().unwrap()), None).await;
    assert_eq!(c["overpaid"], json!([]));
    let (status, _) = ceo.call("POST", &refunds, Some(json!({ "payment_id": receipt, "amount": "1" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "nothing left beyond the total");
    // The refund was of what the bank transfer paid beyond the total: neither payment can be taken out
    // now (the invoice would show paid while the ledger has the customer owing what was refunded), and the
    // card payment never can. The bank transfer's payment is undone only from its bank line, refused below.
    for p in done["payments"].as_array().unwrap() {
        let (status, err) =
            ceo.call("DELETE", &format!("{base}/invoices/{inv2}/payments/{}", p["id"].as_str().unwrap()), None).await;
        let why = if p["online"] == true { "online_payment" } else { "payment_linked" };
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some(why)));
    }
    // Nor can the match be undone, and the refusal comes before the other invoice's payment is removed.
    let (status, err) = ceo.call("POST", &format!("{bank}/transactions/{line}/reset"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("overpayment_refunded")));
    let t = ceo.ok("GET", &format!("{bank}/transactions"), None).await["items"][0].clone();
    assert_eq!((t["status"].as_str(), t["links"].as_array().unwrap().len()), (Some("matched"), 2));
    let other = ceo.ok("GET", &format!("{base}/invoices/{inv3}"), None).await;
    assert_eq!((other["payments"].as_array().unwrap().len(), other["payment_status"].as_str()), (1, Some("paid")));
    // Ledger: the refund leaves the bank and clears the customer's credit (receivables back to zero).
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance"), None).await;
    let receivables = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "1100").cloned();
    assert!(receivables.is_none_or(|r| r["debit"] == r["credit"]), "{tb}");

    // A card session opened before a cheque arrived. Give the excess back to the card, then the
    // cheque bounces. The returned money cannot count towards the sale a second time.
    let inv4 = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let path = format!("{base}/invoices/{inv4}");
    let link = ceo.ok("POST", &format!("{path}/payment-link"), None).await["online_payment"]["url"]
        .as_str()
        .unwrap()
        .replace("https://books.test/pay/", "/api/pay/");
    customer_side.ok("POST", &link, None).await;
    {
        let mut st = stripe.lock().unwrap();
        let card = st.sessions.last_mut().unwrap();
        card["status"] = json!("complete");
        card["payment_status"] = json!("paid");
        card["payment_intent"] = json!("pi_cheque");
    }
    let cheque = json!({ "direction": "in", "number": "000301", "bank": "RAKBANK", "contact_id": customer["id"],
        "amount": "1050", "date": "2026-12-05", "cheque_date": "2026-12-06", "links": [{ "id": inv4 }] });
    let ch = ceo.ok("POST", &format!("{base}/cheques"), Some(cheque)).await;
    let over = ceo.ok("GET", &path, None).await;
    assert_eq!(over["overpaid"], "1050.00");
    let receipt = over["payments"].as_array().unwrap().iter().find(|p| p["online"] == true).unwrap();
    let refund = json!({ "payment_id": receipt["id"], "amount": "1050" });
    let done = ceo.ok("POST", &format!("{path}/refunds"), Some(refund)).await;
    assert_eq!(done["overpaid"], "0.00");
    ceo.ok(
        "POST",
        &format!("{base}/cheques/{}/bounce", ch["id"].as_str().unwrap()),
        Some(json!({"date":fiscenvo::invoices::today().to_string()})),
    )
    .await;
    let reopened = ceo.ok("GET", &path, None).await;
    assert_eq!(reopened["totals"]["due"], "1050.00");
    assert_eq!(reopened["totals"]["paid"], "0.00");
    assert_eq!(reopened["payment_status"], "unpaid");
    let partial = ceo
        .ok(
            "POST",
            &format!("{path}/payments"),
            Some(json!({
                "date": fiscenvo::invoices::today().to_string(), "method":"30", "amount":"450"
            })),
        )
        .await;
    assert_eq!(partial["totals"]["due"], "600.00");
    let pid = partial["payments"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap();
    let print = format!("{path}/payments/{pid}/voucher?format=json");
    let proof = ceo.ok("GET", &print, None).await;
    assert_eq!(proof["documents"][0]["balance"], "600.00");
    let paid = ceo
        .ok(
            "POST",
            &format!("{path}/payments"),
            Some(json!({
                "date": fiscenvo::invoices::today().to_string(), "method":"30", "amount":"600"
            })),
        )
        .await;
    assert_eq!(paid["payment_status"], "paid");
    assert_eq!(paid["overpaid"], "0.00");

    let copy = ceo.ok("GET", &print, None).await;
    assert_eq!(copy["number"], proof["number"]);
    assert_eq!(copy["documents"], proof["documents"]);

    // --- Switching Stripe off deletes the pay page's grant: its links answer 404 ---------------------------
    ceo.ok("PUT", &format!("{base}/payment-settings"), Some(json!({ "provider": "none" }))).await;
    assert_eq!(customer_side.call("GET", &link2, None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stripe_checkout_session_rejects_mismatched_and_missing_currency() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (stripe_url, stripe) = fake_stripe().await;
    let mut cfg = test_config(url);
    cfg.stripe_api_url = stripe_url;
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Owner", &format!("ccy-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "email": "pay@oasis.example",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    ceo.ok(
        "PUT",
        &format!("{base}/payment-settings"),
        Some(json!({ "provider": "stripe", "secret_key": "rk_test_123" })),
    )
    .await;

    // 1. On-demand Checkout Session paid in USD for an AED invoice (e.g. Stripe Adaptive Pricing) is NOT recorded.
    let inv1 = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let link1 = ceo.ok("POST", &format!("{base}/invoices/{inv1}/payment-link"), None).await["online_payment"]["url"]
        .as_str()
        .unwrap()
        .replace("https://books.test/pay/", "/api/pay/");
    let mut customer_side = Browser::new(&app);
    customer_side.ok("POST", &link1, None).await; // creates cs_1
    {
        let mut st = stripe.lock().unwrap();
        let s1 = &mut st.sessions[0];
        s1["status"] = json!("complete");
        s1["payment_status"] = json!("paid");
        s1["currency"] = json!("usd");
        s1["amount_total"] = json!(28600);
        s1["payment_intent"] = json!("pi_usd");
    }
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 0);
    let shown1 = ceo.ok("GET", &format!("{base}/invoices/{inv1}"), None).await;
    assert_eq!(
        (shown1["payment_status"].as_str(), shown1["totals"]["due"].as_str()),
        (Some("unpaid"), Some("1050.00"))
    );
    assert!(shown1["payments"].as_array().unwrap().is_empty(), "mismatched currency payment must not be recorded");
    assert!(
        shown1["online_payment"]["last_error"].as_str().is_some_and(|e| e.contains("USD") && e.contains("AED")),
        "last_error should explain the currency mismatch: {shown1}"
    );
    // Asking for a replacement link or another checkout session is refused so the customer cannot be charged twice.
    let (st_rep, err_rep) = ceo.call("POST", &format!("{base}/invoices/{inv1}/payment-link"), None).await;
    assert_eq!((st_rep, err_rep["error"].as_str()), (StatusCode::CONFLICT, Some("payment_currency_mismatch")));
    let (st_pay, err_pay) = customer_side.call("POST", &link1, None).await;
    assert_eq!((st_pay, err_pay["error"].as_str()), (StatusCode::CONFLICT, Some("payment_currency_mismatch")));

    // 2. Missing currency on a paid Checkout Session is also rejected.
    let inv2 = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let link2 = ceo.ok("POST", &format!("{base}/invoices/{inv2}/payment-link"), None).await["online_payment"]["url"]
        .as_str()
        .unwrap()
        .replace("https://books.test/pay/", "/api/pay/");
    customer_side.ok("POST", &link2, None).await; // creates cs_2
    {
        let mut st = stripe.lock().unwrap();
        let s2 = &mut st.sessions[1];
        s2["status"] = json!("complete");
        s2["payment_status"] = json!("paid");
        s2.as_object_mut().unwrap().remove("currency");
        s2["payment_intent"] = json!("pi_noccy");
    }
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 0);
    let shown2 = ceo.ok("GET", &format!("{base}/invoices/{inv2}"), None).await;
    assert_eq!(shown2["payment_status"], "unpaid");
    assert!(shown2["payments"].as_array().unwrap().is_empty());

    // 3. Matching currency (case-insensitive: "AED" vs invoice "AED") records cleanly.
    {
        let mut st = stripe.lock().unwrap();
        st.sessions[1]["currency"] = json!("AED");
    }
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 1);
    let paid2 = ceo.ok("GET", &format!("{base}/invoices/{inv2}"), None).await;
    assert_eq!((paid2["payment_status"].as_str(), paid2["totals"]["due"].as_str()), (Some("paid"), Some("0.00")));
    assert_eq!(paid2["payments"][0]["reference"], "pi_noccy");
    assert!(paid2["online_payment"]["last_error"].is_null());
}

/// A fixed payment link asks for the amount it was made for: once released retention changes what is due, it is offered no
/// more and switched off, by the automation run on the day of the release or by the release itself.
#[tokio::test]
async fn a_fixed_link_is_not_offered_for_another_amount() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (stripe_url, stripe) = fake_stripe().await;
    let mut cfg = test_config(url);
    cfg.stripe_api_url = stripe_url;
    cfg.plugins.key = None; // fixed links
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("fixed-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await;
    let settings = json!({ "provider": "stripe", "secret_key": "rk_test_123" });
    ceo.ok("PUT", &format!("{base}/payment-settings"), Some(settings)).await;
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let off = |link: &str| {
        let path = format!("/v1/payment_links/{link}");
        stripe.lock().unwrap().requests.iter().any(|r| r.0 == path && r.2 == "active=false")
    };
    let mut paths = Vec::new();
    for link in ["test_1", "test_2"] {
        // 1,050 with 100 retained: the link is for 950.
        let body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-11-30", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "upfront" },
            "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
        let id = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
        let path = format!("{base}/invoices/{id}");
        ceo.ok("POST", &format!("{path}/issue"), None).await;
        let made = ceo.ok("POST", &format!("{path}/payment-link"), None).await;
        assert_eq!(made["online_payment"]["amount"], "950.00", "{made}");
        let sent = ceo.ok("POST", &format!("{path}/whatsapp"), None).await;
        assert_eq!(sent["pay_url"], format!("https://buy.stripe.com/{link}"));
        paths.push((id, path));
    }
    // Released today: switched off at once.
    let released = ceo.ok("POST", &format!("{}/retention/release", paths[0].1), Some(json!({ "amount": "100" }))).await;
    let link = &released["online_payment"];
    assert_eq!((released["totals"]["due"].as_str(), link["active"].as_bool()), (Some("1050.00"), Some(false)));
    assert!(off("plink_1") && !off("plink_2"));
    // Released on a later day, the link still asks for what is due; then that day comes.
    let (id, path) = &paths[1];
    let later = json!({ "amount": "100", "date": (today + time::Duration::days(30)).to_string() });
    let released = ceo.ok("POST", &format!("{path}/retention/release"), Some(later)).await;
    assert_eq!(released["online_payment"]["active"], true);
    common::edit_sealed(&db, &base, company["recovery_key"].as_str().unwrap(), "invoices", id, |d| {
        d["retention_events"][0]["date"] = json!(today.to_string());
    })
    .await;
    let sent = ceo.ok("POST", &format!("{path}/whatsapp"), None).await;
    assert_eq!((sent["amount"].as_str(), &sent["pay_url"]), (Some("1050.00"), &Value::Null), "{sent}");
    assert!(!off("plink_2"));
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert!(off("plink_2"));
    ceo.ok("POST", &format!("{path}/payment-link"), None).await;
    let sent = ceo.ok("POST", &format!("{path}/whatsapp"), None).await;
    assert_eq!(sent["pay_url"], "https://buy.stripe.com/test_3");
}

/// The sanctions list naming `name`, loaded by an owner; the match with it, to be decided.
async fn listed(b: &mut Browser, base: &str, name: &str) -> Value {
    let xml = format!("<CONSOLIDATED_LIST><ENTITY><FIRST_NAME>{name}</FIRST_NAME></ENTITY></CONSOLIDATED_LIST>");
    let file = format!("data:application/xml;base64,{}", data_encoding::BASE64.encode(xml.as_bytes()));
    let list = json!({ "version": "2026-12-20", "filename": "un.xml", "file": file });
    b.ok("POST", &format!("{base}/screening/lists"), Some(list)).await;
    b.ok("GET", &format!("{base}/screening/hits"), None).await[0].clone()
}

/// A customer matched on a list loaded after its invoices were issued: no cheque of it is taken or presented, nothing is
/// refunded, sold at the till or asked for online. What it paid all the same is recorded, and the invoice names the hold.
#[tokio::test]
async fn a_hold_stops_money_in_and_out() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (stripe_url, stripe) = fake_stripe().await;
    let mut cfg = test_config(url);
    cfg.stripe_api_url = stripe_url;
    cfg.plugins.key = None; // fixed links
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("hold-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await;
    let settings = json!({ "provider": "stripe", "secret_key": "rk_test_123" });
    ceo.ok("PUT", &format!("{base}/payment-settings"), Some(settings)).await;
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let bank = id(&ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Current" }))).await);
    let beans = json!({ "name": "Beans", "item_type": "S", "unit_code": "C62", "price": "100", "currency": "AED", "tax_category": "S" });
    let beans = id(&ceo.ok("POST", &format!("{base}/items"), Some(beans)).await);
    ceo.ok("POST", &format!("{base}/pos/sessions"), Some(json!({ "float": "0", "device": "d1" }))).await;

    // Before the list: one invoice paid by card with a credit note, one with a link out, one with a cheque in hand.
    let mut invoices = Vec::new();
    for _ in 0..4 {
        invoices.push(id(&issue(&mut ceo, &base, &customer).await));
    }
    let card = |n: u32| {
        json!({ "id": format!("cs_{n}"), "payment_link": format!("plink_{n}"), "payment_status": "paid", "currency": "aed",
                "amount_total": 105000, "payment_intent": format!("pi_{n}"), "created": 1_796_000_000 })
    };
    let link = |i: &str| format!("{base}/invoices/{i}/payment-link");
    ceo.ok("POST", &link(&invoices[0]), None).await;
    stripe.lock().unwrap().paid.push(card(1));
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 1);
    ceo.ok("POST", &link(&invoices[1]), None).await; // after it: the provider is asked about a link once a minute
    let paid = ceo.ok("GET", &format!("{base}/invoices/{}", invoices[0]), None).await;
    assert!(paid.get("sanctions_hold").is_none());
    let note = id(&ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", invoices[0]), None).await);
    ceo.ok("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    let cheque = |number: &str, invoice: &str| {
        json!({ "direction": "in", "number": number, "bank": "ENBD", "contact_id": customer["id"], "amount": "1050", "date": "2026-11-30",
                "cheque_date": "2026-11-30", "links": [{ "kind": "invoice", "id": invoice, "amount": "1050" }] })
    };
    let mut held = Vec::new();
    for (number, invoice) in [("000101", &invoices[2]), ("000102", &invoices[3])] {
        held.push(id(&ceo.ok("POST", &format!("{base}/cheques"), Some(cheque(number, invoice))).await));
    }
    ceo.ok("POST", &format!("{base}/cheques/{}/deposit", held[0]), Some(json!({ "account_id": bank }))).await;

    let hit = listed(&mut ceo, &base, "OASIS LLC").await;
    assert_eq!(hit["status"], "potential");
    let refund = json!({ "payment_id": paid["payments"][0]["id"], "amount": "1050" });
    let sale = |customer: Value| {
        json!({ "lines": [{ "item_id": beans, "quantity": "1" }], "customer_id": customer, "device": "d1",
                "payments": [{ "method": "cash", "amount": "105" }], "client_id": uuid::Uuid::new_v4() })
    };
    let money = json!({ "date": "2026-11-30", "amount": "10", "method": "30" });
    for (path, body) in [
        ("cheques".to_string(), cheque("000103", &invoices[1])),
        (format!("cheques/{}/deposit", held[1]), json!({ "account_id": bank })),
        (format!("invoices/{note}/refunds"), refund.clone()),
        (format!("invoices/{}/payment-link", invoices[3]), Value::Null),
        (format!("invoices/{}/payments", invoices[1]), money),
        ("pos/sales".into(), sale(customer["id"].clone())),
    ] {
        let (status, e) = ceo.call("POST", &format!("{base}/{path}"), (!body.is_null()).then_some(body)).await;
        assert_eq!((status, e["error"].as_str()), (StatusCode::CONFLICT, Some("sanctions_hold")), "{path}: {e}");
    }
    assert!(!stripe.lock().unwrap().requests.iter().any(|r| r.0 == "/v1/refunds"), "the provider was not asked");
    ceo.ok("POST", &format!("{base}/pos/sales"), Some(sale(Value::Null))).await; // anybody else

    // The link sent before is paid, and the bank pays the cheque presented before: recorded, with the hold beside them.
    stripe.lock().unwrap().paid.push(card(2));
    assert_eq!(ceo.ok("POST", &format!("{base}/payments/sync"), None).await["recorded"], 1);
    ceo.ok("POST", &format!("{base}/cheques/{}/clear", held[0]), Some(json!({ "account_id": bank }))).await;
    for i in &invoices[1..3] {
        let shown = ceo.ok("GET", &format!("{base}/invoices/{i}"), None).await;
        assert_eq!(
            (shown["totals"]["due"].as_str(), &shown["sanctions_hold"]),
            (Some("0.00"), &json!(true)),
            "{shown}"
        );
    }

    // Cleared, the refund goes.
    let decision = json!({ "decision": "false_positive", "reason": "Another company", "revision": hit["revision"] });
    ceo.ok("PUT", &format!("{base}/screening/hits/{}", hit["id"].as_str().unwrap()), Some(decision)).await;
    let done = ceo.ok("POST", &format!("{base}/invoices/{note}/refunds"), Some(refund)).await;
    assert_eq!(done["online_refunds"][0]["status"], "refunded", "{done}");
}
