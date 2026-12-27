//! Customer portal: one encrypted link per customer with only that customer's documents, quote answers,
//! a statement that agrees with the ledger, PDFs, refresh on payment, email, revocation and expiry.
//! `DATABASE_URL_TEST=postgres://… cargo test --test portal` (skipped when unset).

mod common;

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app, crypto};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

fn today() -> time::Date {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
}

/// A portal link as the customer's browser holds it: the id, the key from the fragment and the proof.
struct Link {
    id: String,
    key: [u8; 32],
    proof: String,
}

fn link(url: &str) -> Link {
    let (path, key) = url.trim_start_matches("https://books.test").split_once('#').unwrap();
    let key: [u8; 32] = crypto::b64u_decode(key).unwrap().try_into().unwrap();
    let proof = crypto::b64u(&crypto::sha256(&[b"fiscenvo-portal:".as_slice(), &key].concat()));
    Link { id: path.trim_start_matches("/p/").to_string(), key, proof }
}

async fn public(
    app: &axum::Router,
    l: &Link,
    method: &str,
    path: &str,
    body: Option<Value>,
    proof: Option<&str>,
) -> (StatusCode, Value) {
    let mut visitor = Browser::new(app);
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = visitor.request(method, &format!("/api/portal/{}{path}", l.id), &body, false);
    if let Some(p) = proof {
        req.headers_mut().insert("x-portal-proof", p.parse().unwrap());
    }
    visitor.send(req).await
}

fn open(l: &Link, aad: &str, body: &Value) -> Vec<u8> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let nonce: [u8; 12] = crypto::b64u_decode(body["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
    let mut data = crypto::b64u_decode(body["data"].as_str().unwrap()).unwrap();
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &l.key).unwrap())
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut data)
        .expect("the link key opens it")
        .to_vec()
}

/// The page as the customer sees it (`None` with the status when refused).
async fn view(app: &axum::Router, l: &Link) -> (StatusCode, Option<Value>, Value) {
    let (status, body) = public(app, l, "GET", "", None, Some(&l.proof)).await;
    if status != StatusCode::OK {
        return (status, None, body);
    }
    let page = serde_json::from_slice(&open(l, &format!("portal:{}", l.id), &body)).unwrap();
    (status, Some(page), body)
}

/// Answers a quote as the page does: with the version of the quote the page shows.
async fn answer(app: &axum::Router, l: &Link, quote: &str, decision: &str) -> StatusCode {
    let (_, page, _) = view(app, l).await;
    let version = page.as_ref().map(|p| version(p, quote)).unwrap_or_default();
    answer_as(app, l, quote, decision, &version).await.0
}

async fn answer_as(app: &axum::Router, l: &Link, quote: &str, decision: &str, version: &str) -> (StatusCode, Value) {
    let body = json!({ "decision": decision, "version": version });
    public(app, l, "POST", &format!("/quotes/{quote}"), Some(body), Some(&l.proof)).await
}

/// The version of a quote on the page ("" when the page does not list it).
fn version(page: &Value, quote: &str) -> String {
    let q = page["quotes"].as_array().unwrap().iter().find(|q| q["id"] == quote);
    q.and_then(|q| q["version"].as_str()).unwrap_or_default().to_string()
}

async fn issued(b: &mut Browser, base: &str, body: Value) -> (String, String) {
    let id = b.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
    let number =
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await["number"].as_str().unwrap().to_string();
    (id, number)
}

async fn sent_quote(b: &mut Browser, base: &str, body: Value) -> String {
    let id = b.ok("POST", &format!("{base}/quotes"), Some(body)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/quotes/{id}/status"), Some(json!({ "status": "sent" }))).await;
    id
}

fn dec(v: &Value) -> Decimal {
    v.as_str().unwrap().parse().unwrap()
}

/// Opening (before `from`) and closing balance of a statement, as the page adds them up.
fn balances(page: &Value, from: &str) -> (Decimal, Decimal) {
    let lines = page["statement"].as_array().unwrap();
    let before = lines.iter().filter(|e| e["date"].as_str().unwrap() < from).map(|e| dec(&e["amount"])).sum();
    (before, lines.iter().map(|e| dec(&e["amount"])).sum())
}

fn numbers(list: &Value) -> Vec<String> {
    let mut out: Vec<String> =
        list.as_array().unwrap().iter().map(|d| d["number"].as_str().unwrap().to_string()).collect();
    out.sort();
    out
}

#[tokio::test]
async fn customer_portal() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), "correct horse battery staple").await;
    verify_email(&mut ceo, &inbox, &format!("ceo-{run}@falcon.ae")).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae", "brand_color": "#0a7cff",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    // Outside e-invoicing: the scenario dates invoices in the past, which an e-invoice cannot be after the go-live.
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "phase": "b2c_only" }))).await;
    let customer = |name: &str, trn: &str| {
        json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn,
                "email": format!("ap-{run}@{}.ae", name.to_lowercase()),
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })
    };
    let oasis = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Oasis", "100765432100003"))).await;
    let mirage = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Mirage", "100876543200003"))).await;
    let (oasis, mirage) = (oasis["id"].as_str().unwrap().to_string(), mirage["id"].as_str().unwrap().to_string());
    let doc = |cust: &str, issue: time::Date, due: Option<time::Date>, qty: &str| {
        json!({ "kind": "invoice", "customer_id": cust, "issue_date": issue.to_string(), "due_date": due.map(|d| d.to_string()),
                "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                "lines": [{ "description": "Consulting", "item_type": "S", "quantity": qty, "unit_code": "C62", "unit_price": "500", "tax_category": "S" }] })
    };

    // --- Books: Oasis has two invoices, a payment and a credit note; Mirage one invoice ------------
    let (inv1, n1) = issued(&mut ceo, &base, doc(&oasis, today() - Duration::days(40), None, "2")).await; // 1050
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv1}/payments"),
        Some(json!({ "date": (today() - Duration::days(20)).to_string(), "amount": "300", "method": "30" })),
    )
    .await;
    let (inv2, n2) = issued(&mut ceo, &base, doc(&oasis, today(), None, "1")).await; // 525
    let cn =
        ceo.ok("POST", &format!("{base}/invoices/{inv2}/credit-note"), None).await["id"].as_str().unwrap().to_string();
    let n_cn =
        ceo.ok("POST", &format!("{base}/invoices/{cn}/issue"), None).await["number"].as_str().unwrap().to_string();
    let (inv3, n3) = issued(&mut ceo, &base, doc(&mirage, today(), None, "2")).await;
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(doc(&oasis, today(), None, "9"))).await;
    let month = Some(today() + Duration::days(30));
    let q_accept = sent_quote(&mut ceo, &base, doc(&oasis, today(), month, "1")).await;
    let q_decline = sent_quote(&mut ceo, &base, doc(&oasis, today(), month, "1")).await;
    let lapsed = doc(&oasis, today() - Duration::days(10), Some(today() - Duration::days(1)), "1");
    let q_lapsed = sent_quote(&mut ceo, &base, lapsed).await;
    let q_mirage = sent_quote(&mut ceo, &base, doc(&mirage, today(), month, "1")).await;
    let q_draft = ceo.ok("POST", &format!("{base}/quotes"), Some(doc(&oasis, today(), None, "1"))).await;

    // --- Links -----------------------------------------------------------------------------------
    assert_eq!(ceo.ok("GET", &format!("{base}/customers/{oasis}/portal"), None).await["portal"], Value::Null);
    let (status, err) =
        ceo.call("POST", &format!("{base}/customers/{oasis}/portal"), Some(json!({ "expires_days": 400 }))).await;
    assert_eq!(
        (status, err["fields"]["expires_days"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let made = ceo.ok("POST", &format!("{base}/customers/{oasis}/portal"), Some(json!({ "expires_days": 30 }))).await;
    let expires =
        OffsetDateTime::parse(made["expires_at"].as_str().unwrap(), &time::format_description::well_known::Rfc3339)
            .unwrap();
    assert!((expires - OffsetDateTime::now_utc() - Duration::days(30)).abs() < Duration::minutes(5));
    let url = made["url"].as_str().unwrap().to_string();
    assert!(url.starts_with("https://books.test/p/"), "{url}");
    let again = ceo.ok("POST", &format!("{base}/customers/{oasis}/portal"), Some(json!({}))).await;
    assert_eq!(
        (again["url"].as_str(), again["expires_at"].clone()),
        (Some(url.as_str()), made["expires_at"].clone()),
        "one live link per customer"
    );
    let m = ceo.ok("POST", &format!("{base}/customers/{mirage}/portal"), Some(json!({ "expires_days": 0 }))).await;
    assert_eq!(m["expires_at"], Value::Null, "0: never expires");
    let (l, lm) = (link(&url), link(m["url"].as_str().unwrap()));

    // --- Only this customer's documents, and only with the full link ---------------------------
    let (status, page, raw) = view(&app, &l).await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    let page = page.unwrap();
    assert_eq!(raw["answers"], json!([]));
    assert_eq!(
        (page["customer"]["name"].as_str(), page["seller"]["name"].as_str()),
        (Some("Oasis"), Some("Falcon Trading LLC"))
    );
    assert_eq!(page["seller"]["brand_color"], "#0a7cff");
    let mut want = vec![n1.clone(), n2.clone(), n_cn.clone()];
    want.sort();
    assert_eq!(numbers(&page["documents"]), want, "issued documents of Oasis only: no draft, nothing of Mirage");
    assert!(!raw.to_string().contains(&n3) && !page.to_string().contains(&inv3));
    assert!(!page.to_string().contains(draft["id"].as_str().unwrap()));
    let quote_ids: Vec<&str> = page["quotes"].as_array().unwrap().iter().map(|q| q["id"].as_str().unwrap()).collect();
    assert_eq!(quote_ids.len(), 3, "sent quotes of Oasis, not drafts: {quote_ids:?}");
    assert!(!quote_ids.contains(&q_mirage.as_str()) && !quote_ids.contains(&q_draft["id"].as_str().unwrap()));
    let lapsed = page["quotes"].as_array().unwrap().iter().find(|q| q["id"] == q_lapsed.as_str()).unwrap();
    assert_eq!(lapsed["status"], "expired");
    let first = page["documents"].as_array().unwrap().iter().find(|d| d["id"] == inv1.as_str()).unwrap();
    assert_eq!(
        (first["status"].as_str(), first["due"].as_str(), first["overdue"].as_bool()),
        (Some("partial"), Some("750.00"), Some(true))
    );
    let (blob,): (Vec<u8>,) =
        sqlx::query_as("SELECT blob FROM portals WHERE id = $1::uuid").bind(&l.id).fetch_one(&db).await.unwrap();
    assert!(!String::from_utf8_lossy(&blob).contains(&n1), "the snapshot is stored encrypted");

    for proof in [None, Some(lm.proof.as_str()), Some("not-base64!")] {
        assert_eq!(
            public(&app, &l, "GET", "", None, proof).await.0,
            StatusCode::NOT_FOUND,
            "the id alone opens nothing"
        );
    }
    let stranger = Link { id: uuid::Uuid::new_v4().to_string(), key: l.key, proof: l.proof.clone() };
    assert_eq!(view(&app, &stranger).await.0, StatusCode::NOT_FOUND);
    let res = tower::ServiceExt::oneshot(app.clone(), {
        let mut r = Browser::new(&app).request("GET", &format!("/api/portal/{}", l.id), "", false);
        r.headers_mut().insert("x-portal-proof", l.proof.parse().unwrap());
        r
    })
    .await
    .unwrap();
    assert_eq!(
        (res.headers()["x-robots-tag"].to_str().unwrap(), res.headers()["cache-control"].to_str().unwrap()),
        ("noindex", "no-store")
    );

    // --- Statement totals agree with the ledger's receivables --------------------------------------
    let from = (today() - Duration::days(30)).to_string();
    let (_, mirage_page, _) = view(&app, &lm).await;
    let mirage_page = mirage_page.unwrap();
    assert_eq!(numbers(&mirage_page["documents"]), [n3.as_str()]);
    let (o_open, o_close) = balances(&page, &from);
    let (m_open, m_close) = balances(&mirage_page, &from);
    assert_eq!(
        (o_open, o_close),
        (Decimal::new(1050, 0), Decimal::new(750, 0)),
        "1050 − 300 + 525 − 525 (the credit applied to its invoice is not counted twice)"
    );
    let gl = ceo
        .ok(
            "GET",
            &format!("{base}/ledger/reports/general-ledger?account=1100&from={from}&to={}&basis=accrual", today()),
            None,
        )
        .await;
    assert_eq!(
        (dec(&gl["opening"]), dec(&gl["closing"])),
        (o_open + m_open, o_close + m_close),
        "receivables = Σ customers' statements: {gl}"
    );
    let kinds: Vec<&str> = page["statement"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["invoice", "payment", "invoice", "credit_note"]);

    // --- PDF copies --------------------------------------------------------------------------------
    let (status, file) = public(&app, &l, "GET", &format!("/files/{inv1}"), None, Some(&l.proof)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(open(&l, &format!("portal-file:{}:{inv1}", l.id), &file).starts_with(b"%PDF-"));
    let (status, file) = public(&app, &l, "GET", &format!("/files/{q_accept}"), None, Some(&l.proof)).await;
    assert!(
        status == StatusCode::OK && open(&l, &format!("portal-file:{}:{q_accept}", l.id), &file).starts_with(b"%PDF-")
    );
    assert_eq!(
        public(&app, &l, "GET", &format!("/files/{inv3}"), None, Some(&l.proof)).await.0,
        StatusCode::NOT_FOUND,
        "another customer's PDF is not reachable"
    );
    assert_eq!(public(&app, &l, "GET", &format!("/files/{inv1}"), None, None).await.0, StatusCode::NOT_FOUND);

    // --- Quote answers -------------------------------------------------------------------------------
    assert_eq!(answer(&app, &l, &q_accept, "maybe").await, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) =
        public(&app, &l, "POST", &format!("/quotes/{q_accept}"), Some(json!({ "decision": "accepted" })), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "answering needs the full link too");
    assert_eq!(answer(&app, &l, &q_accept, "accepted").await, StatusCode::OK);
    assert_eq!(answer(&app, &l, &q_accept, "declined").await, StatusCode::CONFLICT, "answered once");
    assert_eq!(answer(&app, &l, &q_decline, "declined").await, StatusCode::OK);
    assert_eq!(answer(&app, &l, &q_lapsed, "accepted").await, StatusCode::CONFLICT, "past its validity");
    assert_eq!(answer(&app, &l, &q_mirage, "accepted").await, StatusCode::CONFLICT, "another customer's quote");
    assert_eq!(answer(&app, &l, q_draft["id"].as_str().unwrap(), "accepted").await, StatusCode::CONFLICT);
    assert_eq!(
        ceo.ok("GET", &format!("{base}/quotes/{q_accept}"), None).await["status"],
        "accepted",
        "the team sees it at once"
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/quotes/{q_decline}"), None).await["status"], "declined");
    assert_eq!(ceo.ok("GET", &format!("{base}/quotes/{q_mirage}"), None).await["status"], "sent");
    let (_, _, raw) = view(&app, &l).await;
    assert_eq!(raw["answers"].as_array().unwrap().len(), 2, "the page shows answers before the next refresh");
    let ran = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!((ran["portal"]["answers"].as_i64(), ran["portal"]["refreshed"].as_i64()), (Some(2), Some(2)), "{ran}");
    let accepted = ceo.ok("GET", &format!("{base}/quotes/{q_accept}"), None).await;
    assert!(accepted["accepted_at"].is_string(), "the answer's time is written into the quote: {accepted}");
    let timeline = ceo.ok("GET", &format!("{base}/customers/{oasis}/timeline"), None).await;
    assert!(timeline.as_array().unwrap().iter().any(|e| e["type"] == "quote_accepted" && e["id"] == q_accept.as_str()));
    let (_, page, _) = view(&app, &l).await;
    let q = page.unwrap()["quotes"].as_array().unwrap().iter().find(|q| q["id"] == q_accept.as_str()).cloned().unwrap();
    assert_eq!(q["status"], "accepted");
    assert_eq!(ceo.ok("POST", &format!("{base}/automation/run"), None).await["portal"]["answers"], 0, "applied once");
    // An answer applied while a member converts the quote: the conversion and its invoice stay.
    let q_race = sent_quote(&mut ceo, &base, doc(&oasis, today(), month, "1")).await;
    assert_eq!(answer(&app, &l, &q_race, "accepted").await, StatusCode::OK);
    let mut converting = db.begin().await.unwrap();
    sqlx::query("UPDATE quotes SET status = 'converted', invoice_id = $2::uuid WHERE id = $1::uuid")
        .bind(&q_race)
        .bind(draft["id"].as_str().unwrap())
        .execute(&mut *converting)
        .await
        .unwrap();
    let mut tab = ceo.clone();
    let path = format!("{base}/automation/run");
    let running = tokio::spawn(async move { tab.call("POST", &path, None).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    converting.commit().await.unwrap();
    let (status, ran) = running.await.unwrap();
    assert_eq!((status, ran["portal"]["answers"].as_i64()), (StatusCode::OK, Some(1)), "{ran}");
    let q = ceo.ok("GET", &format!("{base}/quotes/{q_race}"), None).await;
    assert_eq!(
        (q["status"].as_str(), q["invoice_id"].as_str(), q["accepted_at"].is_string()),
        (Some("converted"), draft["id"].as_str(), true),
        "{q}"
    );

    // A sent quote moved to another customer leaves the previous customer's portal at once: their open
    // page can no longer accept it, even before the next automation run.
    let q_move = sent_quote(&mut ceo, &base, doc(&oasis, today(), month, "1")).await;
    let (_, before, _) = view(&app, &l).await;
    let v_move = version(&before.unwrap(), &q_move);
    assert!(!v_move.is_empty());
    ceo.ok("PUT", &format!("{base}/quotes/{q_move}"), Some(doc(&mirage, today(), month, "1"))).await;
    assert_eq!(
        answer_as(&app, &l, &q_move, "accepted", &v_move).await.0,
        StatusCode::CONFLICT,
        "no longer Oasis's quote"
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/quotes/{q_move}"), None).await["status"], "sent");
    let (open,): (Value,) =
        sqlx::query_as("SELECT open_quotes FROM portals WHERE id = $1::uuid").bind(&l.id).fetch_one(&db).await.unwrap();
    assert!(!open.to_string().contains(&q_move), "dropped from the previous customer's open quotes: {open}");
    let (_, after, _) = view(&app, &l).await;
    assert_eq!(version(&after.unwrap(), &q_move), "", "and from their page");
    assert_eq!(answer(&app, &lm, &q_move, "accepted").await, StatusCode::OK, "the new customer can answer it");
    // A refresh from books read before the page's last refresh (a slow automation run) never overwrites it.
    let (blob,): (Vec<u8>,) = sqlx::query_as(
        "UPDATE portals SET refreshed_at = now() + interval '1 hour' WHERE id = $1::uuid RETURNING blob",
    )
    .bind(&l.id)
    .fetch_one(&db)
    .await
    .unwrap();
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let (kept,): (Vec<u8>,) =
        sqlx::query_as("SELECT blob FROM portals WHERE id = $1::uuid").bind(&l.id).fetch_one(&db).await.unwrap();
    assert_eq!(kept, blob, "the newer page stays");
    sqlx::query("UPDATE portals SET refreshed_at = now() - interval '1 minute' WHERE id = $1::uuid")
        .bind(&l.id)
        .execute(&db)
        .await
        .unwrap();

    // A quote edited while the customer's page is open: answering the old version asks for a reload.
    let q_price = sent_quote(&mut ceo, &base, doc(&oasis, today(), month, "1")).await;
    let (_, before, _) = view(&app, &l).await;
    let v_old = version(&before.unwrap(), &q_price);
    let quote = format!("{base}/quotes/{q_price}");
    let mut stale = ceo.ok("GET", &quote, None).await;
    let mut revised = doc(&oasis, today(), month, "10");
    revised["updated_at"] = stale["updated_at"].clone();
    ceo.ok("PUT", &quote, Some(revised)).await;
    stale["notes"] = json!("Delivery next week");
    let (status, err) = ceo.call("PUT", &quote, Some(stale)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("quote_changed")));
    let (status, err) = answer_as(&app, &l, &q_price, "accepted", &v_old).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("quote_changed")), "{err}");
    assert_eq!(
        answer_as(&app, &l, &q_price, "accepted", "").await.1["error"],
        "quote_changed",
        "a page without versions reloads"
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/quotes/{q_price}"), None).await["status"], "sent");
    let (_, reloaded, _) = view(&app, &l).await;
    let reloaded = reloaded.unwrap();
    let shown = reloaded["quotes"].as_array().unwrap().iter().find(|q| q["id"] == q_price.as_str()).unwrap();
    assert_eq!(shown["total"], "5250.00", "the reloaded page shows the new price");
    assert_ne!(version(&reloaded, &q_price), v_old);
    assert_eq!(answer(&app, &l, &q_price, "accepted").await, StatusCode::OK);

    // --- A payment refreshes the page within the member's request -------------------------------------
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv1}/payments"),
        Some(json!({ "date": today().to_string(), "amount": "750", "method": "30" })),
    )
    .await;
    let (_, page, _) = view(&app, &l).await;
    let page = page.unwrap();
    let first = page["documents"].as_array().unwrap().iter().find(|d| d["id"] == inv1.as_str()).unwrap();
    assert_eq!((first["status"].as_str(), first["due"].as_str()), (Some("paid"), Some("0.00")));
    assert_eq!(balances(&page, &from).1, Decimal::ZERO);

    // --- Email ----------------------------------------------------------------------------------------
    let sent =
        ceo.ok("POST", &format!("{base}/customers/{oasis}/portal/email"), Some(json!({ "language": "en" }))).await;
    assert_eq!(sent["to"][0], format!("ap-{run}@oasis.ae"));
    let mail = wait_mail(&inbox, &format!("/p/{}#", l.id)).await;
    assert!(
        mail.contains("Falcon Trading LLC has set up a private page for your account") && mail.contains(&url),
        "{mail}"
    );

    // --- Key rotation keeps the link --------------------------------------------------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/customers/{oasis}/portal"), None).await["portal"]["url"], url.as_str());

    // --- Revocation and expiry ----------------------------------------------------------------------------
    ceo.ok("DELETE", &format!("{base}/customers/{oasis}/portal"), None).await;
    assert_eq!(view(&app, &l).await.0, StatusCode::GONE);
    assert_eq!(answer(&app, &l, &q_lapsed, "accepted").await, StatusCode::GONE);
    assert_eq!(ceo.call("DELETE", &format!("{base}/customers/{oasis}/portal"), None).await.0, StatusCode::NOT_FOUND);
    let fresh = ceo.ok("POST", &format!("{base}/customers/{oasis}/portal"), Some(json!({}))).await;
    assert_ne!(fresh["id"], json!(l.id), "a revoked link is never reused");
    sqlx::query("UPDATE portals SET expires_at = now() - interval '1 minute' WHERE id = $1::uuid")
        .bind(fresh["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let lf = link(fresh["url"].as_str().unwrap());
    assert_eq!(view(&app, &lf).await.0, StatusCode::GONE);
    assert_eq!(ceo.ok("GET", &format!("{base}/customers/{oasis}/portal"), None).await["portal"], Value::Null);
    let renewed = ceo.ok("POST", &format!("{base}/customers/{oasis}/portal"), Some(json!({}))).await;
    assert_ne!(renewed["id"], fresh["id"], "an expired link makes way for a new one");
    assert_eq!(view(&app, &lf).await.0, StatusCode::GONE, "and stays refused");
    assert_eq!(view(&app, &link(renewed["url"].as_str().unwrap())).await.0, StatusCode::OK);

    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM portal_files WHERE portal_id = $1::uuid")
        .bind(&l.id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0, "the PDFs of a revoked link are dropped");

    // --- Audit: creation, use, answers, emails and revocation, identifiers only -----------------------------
    let audit: Vec<(String, Value)> = sqlx::query_as(
        "SELECT action, details FROM audit_log WHERE company_id = $1::uuid AND action LIKE 'portal.%' ORDER BY id",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    for action in ["portal.created", "portal.viewed", "portal.quote_answered", "portal.emailed", "portal.revoked"] {
        assert!(audit.iter().any(|(a, _)| a == action), "{action} audited: {audit:?}");
    }
    let flat = format!("{audit:?}");
    assert!(!flat.contains("Oasis") && !flat.contains(&n1) && !flat.contains("1050.00"), "ids only: {flat}");
    let views = audit.iter().filter(|(a, d)| a == "portal.viewed" && d["portal_id"] == json!(l.id)).count();
    assert_eq!(views, 1, "use is audited at most hourly per link");
}

/// A customer's page lists that customer's live subscriptions only (its plan, its price with VAT, how often and the
/// next run): another customer's subscription and one cancelled from today stay off it.
#[tokio::test]
async fn the_portal_lists_only_the_customers_live_subscriptions() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("subs-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = |name: &str, trn: &str| {
        json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": trn,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })
    };
    let oasis = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Oasis", "100765432100003"))).await;
    let mirage = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Mirage", "100876543200003"))).await;
    let next = today() + Duration::days(10);
    async fn subscribe(
        b: &mut Browser,
        base: &str,
        cust: &Value,
        plan: &str,
        price: &str,
        start: time::Date,
    ) -> String {
        let template = json!({ "kind": "invoice", "customer_id": cust["id"], "issue_date": start.to_string(), "currency": "AED",
                               "payment_means": "30", "transaction_flags": "00000000",
                               "lines": [{ "description": plan, "item_type": "S", "quantity": "1", "unit_code": "C62",
                                           "unit_price": price, "tax_category": "S" }] });
        let body = json!({ "template": template, "frequency": "monthly", "start_date": start.to_string(), "subscription": { "plan": plan } });
        b.ok("POST", &format!("{base}/recurring"), Some(body)).await["id"].as_str().unwrap().to_string()
    }
    subscribe(&mut ceo, &base, &oasis, "Analytics", "1000", next).await;
    let start = today() - Duration::days(70);
    let expired = subscribe(&mut ceo, &base, &oasis, "Short plan", "200", start).await;
    let path = format!("{base}/recurring/{expired}");
    let mut fixed = ceo.ok("GET", &path, None).await;
    fixed["end_date"] = json!(start.to_string());
    ceo.ok("PUT", &path, Some(fixed)).await;
    let legacy = subscribe(&mut ceo, &base, &oasis, "Legacy", "200", today() - Duration::days(40)).await;
    subscribe(&mut ceo, &base, &mirage, "Mirage plan", "300", next).await;
    ceo.ok("POST", &format!("{base}/recurring/{legacy}/cancel"), Some(json!({ "date": today().to_string() }))).await;

    let made = ceo
        .ok(
            "POST",
            &format!("{base}/customers/{}/portal", oasis["id"].as_str().unwrap()),
            Some(json!({ "expires_days": 30 })),
        )
        .await;
    let (status, page, _) = view(&app, &link(made["url"].as_str().unwrap())).await;
    assert_eq!(status, StatusCode::OK);
    let page = page.unwrap();
    assert_eq!(
        page["subscriptions"],
        json!([{ "plan": "Analytics", "currency": "AED", "amount": "1050.00", "frequency": "monthly", "interval": 1,
                 "next_run": next.to_string(), "ends": null }]),
        "{}",
        page["subscriptions"]
    );
}
