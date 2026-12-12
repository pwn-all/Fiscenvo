//! Sales orders end to end: quote → order → partial deliveries → partial invoices, stock reserved by open
//! orders and moved once (at delivery), the 14-day VAT invoice deadline of delivered goods, a deposit tax
//! invoice deducted on the final invoice (VAT return and ledger), its credit note, the customer portal, access
//! per area and closed periods. `DATABASE_URL_TEST=postgres://… cargo test --test orders` (skipped when unset).

mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};

fn today() -> time::Date {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
}

fn dec(v: &Value) -> Decimal {
    match v {
        Value::String(s) => s.parse().unwrap(),
        Value::Number(n) => n.to_string().parse().unwrap(),
        _ => Decimal::ZERO,
    }
}

struct Setup {
    app: axum::Router,
    ceo: Browser,
    base: String,
    oasis: String,
    paper: String,
}

async fn setup(url: String) -> Setup {
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "tin": "1001234567",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let oasis = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                          "tin": "1007654321", "email": "ap@oasis.ae",
                          "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let paper = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper A4", "sku": "PA4", "item_type": "G", "unit_code": "H87", "price": "25",
                          "hs_code": "480256", "cost": "10", "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let opening = json!({ "kind": "opening", "date": (today() - Duration::days(60)).to_string(), "quantity": "100", "unit_cost": "10" });
    ceo.ok("POST", &format!("{base}/items/{paper}/movements"), Some(opening)).await;
    Setup { app, ceo, base, oasis, paper }
}

fn order_body(customer: &str, paper: &str) -> Value {
    json!({ "customer_id": customer, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000",
            "lines": [
                { "description": "Paper A4", "item_type": "G", "hs_code": "480256", "quantity": "10", "unit_code": "H87",
                  "unit_price": "25", "tax_category": "S", "item_id": paper },
                { "description": "Installation", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "500",
                  "tax_category": "S" } ] })
}

async fn trial(b: &mut Browser, base: &str) -> Value {
    b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={}", today() + Duration::days(1)), None).await
}

fn account(tb: &Value, code: &str) -> Decimal {
    let r = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
    r.map(|r| dec(&r["debit"]) - dec(&r["credit"])).unwrap_or_default()
}

#[tokio::test]
async fn quote_order_deliveries_invoices_and_deposit() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let stock = |v: &Value| (dec(&v["stock"]["on_hand"]), dec(&v["stock"]["reserved"]), dec(&v["stock"]["available"]));
    let item_url = format!("{base}/items/{paper}");

    // --- Quote → sales order -------------------------------------------------------------------------
    let mut quote_body = order_body(&oasis, &paper);
    quote_body["due_date"] = json!((today() + Duration::days(30)).to_string());
    let quote = b.ok("POST", &format!("{base}/quotes"), Some(quote_body)).await["id"].as_str().unwrap().to_string();
    let conv = b.ok("POST", &format!("{base}/quotes/{quote}/order"), None).await;
    let so = conv["order_id"].as_str().unwrap().to_string();
    assert_eq!(
        (conv["quote"]["status"].as_str(), conv["quote"]["sales_order"]["id"].as_str()),
        (Some("converted"), Some(so.as_str()))
    );
    let (status, _) = b.call("POST", &format!("{base}/quotes/{quote}/order"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "a converted quote makes no second order");
    let o = format!("{base}/sales-orders/{so}");
    let order = b.ok("GET", &o, None).await;
    assert_eq!(
        (order["number"].as_str().map(|n| n.starts_with("SO-")), order["status"].as_str()),
        (Some(true), Some("draft"))
    );
    assert_eq!(order["quote"]["id"], quote.as_str());
    assert_eq!(stock(&b.ok("GET", &item_url, None).await), (Decimal::from(100), Decimal::ZERO, Decimal::from(100)));
    let (status, err) = b.call("POST", &format!("{o}/deliver"), Some(json!({}))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("status")),
        "draft orders are not delivered"
    );

    // Confirmed: the ordered paper is reserved, not yet gone.
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    assert_eq!(stock(&b.ok("GET", &item_url, None).await), (Decimal::from(100), Decimal::from(10), Decimal::from(90)));
    let pdf = b.call("GET", &format!("{o}/pdf"), None).await;
    assert!(pdf.0 == StatusCode::OK && pdf.1.as_str().unwrap().starts_with("%PDF"));

    // --- Deposit: a tax invoice for 20 % of the order's net (AED 750) -------------------------------------
    let (status, err) = b.call("POST", &format!("{o}/deposit"), Some(json!({ "percent": "120" }))).await;
    assert_eq!((status, err["fields"]["percent"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let dep = b.ok("POST", &format!("{o}/deposit"), Some(json!({ "percent": "20" }))).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let dep_doc = b.ok("POST", &format!("{base}/invoices/{dep}/issue"), None).await;
    assert_eq!((dep_doc["deposit"].as_bool(), dep_doc["sales_order_id"].as_str()), (Some(true), Some(so.as_str())));
    assert_eq!(
        (dec(&dep_doc["totals"]["tax_exclusive"]), dec(&dep_doc["totals"]["tax_total"])),
        (Decimal::from(150), "7.5".parse().unwrap())
    );
    let dep_pdf = b.call("GET", &format!("{base}/invoices/{dep}/pdf"), None).await;
    assert!(dep_pdf.1.as_str().unwrap().starts_with("%PDF"));
    b.ok(
        "POST",
        &format!("{base}/invoices/{dep}/payments"),
        Some(json!({ "date": today().to_string(), "amount": "157.50", "method": "30" })),
    )
    .await;
    let t = trial(&mut b, &base).await;
    assert_eq!(account(&t, "2400"), Decimal::from(-150), "the advance is a liability, not revenue (accrual)");
    assert_eq!(account(&t, "4000"), Decimal::ZERO);
    assert_eq!(account(&t, "2100"), "-7.5".parse().unwrap(), "its VAT is due now (Art. 25(7))");

    // --- First delivery: 6 of 10, two days ago: stock leaves now, reservation shrinks ----------------------
    let delivered = today() - Duration::days(2);
    let (status, err) =
        b.call("POST", &format!("{o}/deliver"), Some(json!({ "lines": [{ "line": 0, "quantity": "11" }] }))).await;
    assert_eq!(
        (status, err["fields"]["lines.0.quantity"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let (status, err) =
        b.call("POST", &format!("{o}/deliver"), Some(json!({ "lines": [{ "line": 1, "quantity": "1" }] }))).await;
    assert_eq!(
        (status, err["fields"]["lines.0.line"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "services are not delivered"
    );
    let dn1 = b
        .ok(
            "POST",
            &format!("{o}/deliver"),
            Some(json!({ "lines": [{ "line": 0, "quantity": "6" }], "date": delivered.to_string(), "deliver": true })),
        )
        .await;
    assert_eq!((dn1["status"].as_str(), dn1["invoiced"].as_str()), (Some("delivered"), Some("none")));
    let dn1_id = dn1["id"].as_str().unwrap().to_string();
    assert_eq!(dn1["deadline"], (delivered + Duration::days(14)).to_string(), "Art. 67(1): 14 days after delivery");
    assert_eq!(stock(&b.ok("GET", &item_url, None).await), (Decimal::from(94), Decimal::from(4), Decimal::from(90)));
    let order = b.ok("GET", &o, None).await;
    assert_eq!(
        (order["delivered"].as_str(), order["invoiced"].as_str(), order["to_invoice"].as_bool()),
        (Some("partial"), Some("none"), Some(true))
    );
    assert_eq!(order["progress"][0]["to_deliver"], "4");
    let bell = b.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert_eq!((bell["to_invoice"]["count"].as_u64(), bell["to_invoice"]["overdue"].as_u64()), (Some(1), Some(0)));
    let t = trial(&mut b, &base).await;
    assert_eq!(account(&t, "5000"), Decimal::from(60), "cost of sales at delivery");
    assert_eq!(account(&t, "1200"), Decimal::from(940));

    // A delivery note is not a tax invoice: its PDF says so, and it is shared without prices.
    let dn_pdf = b.call("GET", &format!("{base}/delivery-notes/{dn1_id}/pdf"), None).await;
    assert!(dn_pdf.1.as_str().unwrap().starts_with("%PDF"));
    let proof = json!({ "received_by": "Omar (store keeper)", "received_at": delivered.to_string(),
                        "file": format!("data:image/png;base64,{}", "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==") });
    let with_proof = b.ok("POST", &format!("{base}/delivery-notes/{dn1_id}/proof"), Some(proof.clone())).await;
    assert_eq!(
        (with_proof["proof"]["received_by"].as_str(), with_proof["proof"]["file"].as_str()),
        (Some("Omar (store keeper)"), Some("image/png"))
    );
    let (status, err) = b.call("POST", &format!("{base}/delivery-notes/{dn1_id}/proof"), Some(proof)).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("proof_recorded")),
        "the proof is never replaced"
    );
    let image = b.call("GET", &format!("{base}/delivery-notes/{dn1_id}/proof"), None).await;
    assert_eq!(image.0, StatusCode::OK);

    // --- Invoice the delivered: 6 paper + the installation, less the advance; stock does not move again ----
    let inv1 = b.ok("POST", &format!("{o}/invoice"), None).await["invoice_id"].as_str().unwrap().to_string();
    let (status, err) = b.call("POST", &format!("{o}/invoice"), None).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("nothing_to_invoice")),
        "the draft holds them"
    );
    let draft = b.ok("GET", &format!("{base}/invoices/{inv1}"), None).await;
    let lines = draft["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 3, "{draft}");
    assert_eq!((dec(&lines[0]["quantity"]), lines[0]["order_line"]["line"].as_u64()), (Decimal::from(6), Some(0)));
    assert_eq!(
        (dec(&lines[2]["quantity"]), dec(&lines[2]["unit_price"]), lines[2]["deposit_id"].as_str()),
        (Decimal::from(-1), Decimal::from(150), Some(dep.as_str()))
    );
    assert_eq!(draft["supply_date"], delivered.to_string(), "the date of supply is the delivery (Art. 59(1)(f))");
    let issued = b.ok("POST", &format!("{base}/invoices/{inv1}/issue"), None).await;
    // 150 + 500 − 150 advance = 500 net, VAT 25.
    assert_eq!(
        (dec(&issued["totals"]["tax_exclusive"]), dec(&issued["totals"]["tax_total"])),
        (Decimal::from(500), Decimal::from(25))
    );
    assert_eq!(stock(&b.ok("GET", &item_url, None).await).0, Decimal::from(94), "no second movement on invoicing");
    let note = b.ok("GET", &format!("{base}/delivery-notes/{dn1_id}"), None).await;
    assert_eq!((note["invoiced"].as_str(), note["deadline"].is_null()), (Some("full"), true));
    let bell = b.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert_eq!(bell["to_invoice"]["count"], 0);

    // Billing more than delivered is refused on issue, whatever the draft says.
    let mut extra = order_body(&oasis, &paper);
    extra["kind"] = json!("invoice");
    extra["lines"] = json!([{ "description": "Paper A4", "item_type": "G", "hs_code": "480256", "quantity": "1", "unit_code": "H87",
                              "unit_price": "25", "tax_category": "S", "item_id": paper, "order_line": { "id": so, "line": 0 } }]);
    let over = b.ok("POST", &format!("{base}/invoices"), Some(extra)).await["id"].as_str().unwrap().to_string();
    let (status, err) = b.call("POST", &format!("{base}/invoices/{over}/issue"), None).await;
    assert_eq!(
        (status, err["fields"]["lines.0.quantity"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    b.ok("DELETE", &format!("{base}/invoices/{over}"), None).await;

    // --- Second delivery (the rest) and its invoice: no advance left to deduct -------------------------------
    let dn2 = b.ok("POST", &format!("{o}/deliver"), Some(json!({}))).await;
    assert_eq!((dn2["status"].as_str(), dn2["lines"][0]["quantity"].as_str()), (Some("draft"), Some("4")));
    let dn2_id = dn2["id"].as_str().unwrap().to_string();
    let (status, err) = b
        .call(
            "POST",
            &format!("{base}/delivery-notes/{dn2_id}/deliver"),
            Some(json!({ "date": (today() + Duration::days(1)).to_string() })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "not in the future"
    );
    b.ok("POST", &format!("{base}/delivery-notes/{dn2_id}/deliver"), Some(json!({}))).await;
    assert_eq!(stock(&b.ok("GET", &item_url, None).await), (Decimal::from(90), Decimal::ZERO, Decimal::from(90)));
    let todo = b.ok("GET", &format!("{base}/delivery-notes?filter=to_invoice"), None).await;
    assert_eq!(todo.as_array().unwrap().len(), 1);
    let report = b.ok("GET", &format!("{base}/sales-orders/report?view=uninvoiced"), None).await;
    assert_eq!((report["rows"].as_array().unwrap().len(), report["rows"][0]["quantity"].as_str()), (1, Some("4")));
    let csv = b.call("GET", &format!("{base}/sales-orders/report?view=uninvoiced&format=csv"), None).await;
    assert!(csv.1.as_str().unwrap().contains("Invoice by"), "{}", csv.1);
    let inv2 = b.ok("POST", &format!("{o}/invoice"), None).await["invoice_id"].as_str().unwrap().to_string();
    let issued2 = b.ok("POST", &format!("{base}/invoices/{inv2}/issue"), None).await;
    assert_eq!(
        (issued2["lines"].as_array().unwrap().len(), dec(&issued2["totals"]["tax_exclusive"])),
        (1, Decimal::from(100))
    );
    let order = b.ok("GET", &o, None).await;
    assert_eq!(
        (order["delivered"].as_str(), order["invoiced"].as_str(), order["to_invoice"].as_bool()),
        (Some("full"), Some("full"), Some(false))
    );
    assert_eq!(order["invoices"].as_array().unwrap().len(), 3);
    let open = b.ok("GET", &format!("{base}/sales-orders/report?view=open"), None).await;
    assert!(open["rows"].as_array().unwrap().is_empty(), "fully delivered and invoiced");

    // --- The books: full revenue once, the advance in and out of 2400, VAT on 750 in all, cost of 10 units ----
    let t = trial(&mut b, &base).await;
    assert_eq!((account(&t, "4000"), account(&t, "2400")), (Decimal::from(-750), Decimal::ZERO));
    assert_eq!((account(&t, "5000"), account(&t, "1200")), (Decimal::from(100), Decimal::from(900)));
    assert_eq!(account(&t, "2100"), "-37.5".parse().unwrap());
    let from = today() - Duration::days(90);
    let vat = b.ok("GET", &format!("{base}/reports/vat?from={from}&to={}", today()), None).await;
    assert_eq!(
        (dec(&vat["boxes"]["box1_standard"]["taxable"]), dec(&vat["boxes"]["box1_standard"]["vat"])),
        (Decimal::from(750), "37.5".parse().unwrap())
    );

    // --- Closing: nothing left to deliver, so closing releases nothing; reopening works ----------------------
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "closed" }))).await;
    let (status, _) = b.call("POST", &format!("{o}/status"), Some(json!({ "status": "cancelled" }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "a delivered order is not cancelled");
    let (status, _) = b.call("PUT", &o, Some(order_body(&oasis, &paper))).await;
    assert_eq!(status, StatusCode::CONFLICT, "nor edited");
}

#[tokio::test]
async fn deposit_credit_deadline_closed_periods_portal_and_access() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { app, ceo: mut b, base, oasis, paper } = setup(url).await;
    let so = b.ok("POST", &format!("{base}/sales-orders"), Some(order_body(&oasis, &paper))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let o = format!("{base}/sales-orders/{so}");
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;

    // --- A deposit credited in full gives the advance back: nothing is deducted later --------------------------
    let dep = b.ok("POST", &format!("{o}/deposit"), Some(json!({ "amount": "300" }))).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    b.ok("POST", &format!("{base}/invoices/{dep}/issue"), None).await;
    let order = b.ok("GET", &o, None).await;
    let listed = order["invoices"].as_array().unwrap().iter().find(|d| d["id"] == dep.as_str()).unwrap().clone();
    assert_eq!((listed["deposit"].as_bool(), dec(&listed["remaining"])), (Some(true), Decimal::from(300)));
    let cn =
        b.ok("POST", &format!("{base}/invoices/{dep}/credit-note"), None).await["id"].as_str().unwrap().to_string();
    let cn_doc = b.ok("POST", &format!("{base}/invoices/{cn}/issue"), None).await;
    assert_eq!(cn_doc["deposit"], true, "a credit note of an advance returns it");
    let order = b.ok("GET", &o, None).await;
    let listed = order["invoices"].as_array().unwrap().iter().find(|d| d["id"] == dep.as_str()).unwrap().clone();
    assert_eq!(dec(&listed["remaining"]), Decimal::ZERO);
    let as_of = today() + Duration::days(1);
    let t = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
    assert_eq!(account(&t, "2400"), Decimal::ZERO);

    // --- Delivered 20 days ago and never invoiced: past the 14-day deadline -----------------------------------
    let late = today() - Duration::days(20);
    let dn = b
        .ok(
            "POST",
            &format!("{o}/deliver"),
            Some(json!({ "lines": [{ "line": 0, "quantity": "3" }], "date": late.to_string(), "deliver": true })),
        )
        .await;
    let dn_id = dn["id"].as_str().unwrap().to_string();
    assert_eq!(
        (dn["overdue"].as_bool(), dn["deadline"].as_str()),
        (Some(true), Some((late + Duration::days(14)).to_string().as_str()))
    );
    let bell = b.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert_eq!((bell["to_invoice"]["count"].as_u64(), bell["to_invoice"]["overdue"].as_u64()), (Some(1), Some(1)));
    let report = b.ok("GET", &format!("{base}/sales-orders/report?view=uninvoiced"), None).await;
    assert_eq!(report["rows"][0]["days_late"], 6);
    let list = b.ok("GET", &format!("{base}/sales-orders"), None).await;
    assert_eq!(list[0]["overdue"], true);
    let backlog = b.ok("GET", &format!("{base}/sales-orders/report?view=backlog"), None).await;
    // 7 paper (175) and the installation (500) are still to come.
    assert_eq!(dec(&backlog["total_aed"]), Decimal::from(675));
    // A consumer's simplified tax invoice is due on the day of supply (Executive Regulation Art. 59(13)(a)).
    let walk_in = b
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "individual", "name": "Walk-in Customer",
                                                               "address": { "street": "Marina Walk", "city": "Dubai", "emirate": "DXB", "country": "AE" } })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let standalone = b
        .ok("POST", &format!("{base}/delivery-notes"), Some(json!({ "customer_id": walk_in, "date": late.to_string(),
                                                                    "lines": [{ "item_id": paper, "quantity": "2" }] })))
        .await;
    assert_eq!(
        (standalone["lines"][0]["description"].as_str(), standalone["lines"][0]["unit_code"].as_str()),
        (Some("Paper A4"), Some("H87"))
    );
    let sid = standalone["id"].as_str().unwrap().to_string();
    let sdone = b.ok("POST", &format!("{base}/delivery-notes/{sid}/deliver"), Some(json!({}))).await;
    assert_eq!(sdone["deadline"], late.to_string());
    // Its invoice at catalogue prices, dated with the delivery as the date of supply; then nothing is left.
    let sinv = b.ok("POST", &format!("{base}/delivery-notes/{sid}/invoice"), None).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let sdoc = b.ok("POST", &format!("{base}/invoices/{sid_inv}/issue", sid_inv = sinv), None).await;
    assert_eq!(
        (dec(&sdoc["totals"]["tax_exclusive"]), sdoc["supply_date"].as_str()),
        (Decimal::from(50), Some(late.to_string().as_str()))
    );
    let paper_now = b.ok("GET", &format!("{base}/items/{paper}"), None).await;
    assert_eq!(dec(&paper_now["stock"]["on_hand"]), Decimal::from(95), "3 + 2 delivered, invoicing moved none");
    let (status, err) = b.call("POST", &format!("{base}/delivery-notes/{sid}/cancel"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoiced")));

    // --- Customer portal: the order, its delivery and the deposit (an advance) -----------------------------------
    let portal = b.ok("POST", &format!("{base}/customers/{oasis}/portal"), Some(json!({}))).await;
    let url = portal["url"].as_str().unwrap();
    let (path, key) = url.split_once("/p/").unwrap().1.split_once('#').unwrap();
    let key: [u8; 32] = crypto::b64u_decode(key).unwrap().try_into().unwrap();
    let proof = crypto::b64u(&crypto::sha256(&[b"fiscenvo-portal:".as_slice(), &key].concat()));
    let mut visitor = Browser::new(&app);
    let mut req = visitor.request("GET", &format!("/api/portal/{path}"), "", false);
    req.headers_mut().insert("x-portal-proof", proof.parse().unwrap());
    let (status, body) = visitor.send(req).await;
    assert_eq!(status, StatusCode::OK);
    let page: Value = {
        use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
        let nonce: [u8; 12] = crypto::b64u_decode(body["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
        let mut data = crypto::b64u_decode(body["data"].as_str().unwrap()).unwrap();
        let plain = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap())
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(format!("portal:{path}").as_bytes()),
                &mut data,
            )
            .unwrap()
            .to_vec();
        serde_json::from_slice(&plain).unwrap()
    };
    assert_eq!(
        (page["orders"][0]["id"].as_str(), page["orders"][0]["delivered"].as_str()),
        (Some(so.as_str()), Some("partial"))
    );
    assert_eq!(page["deliveries"][0]["id"], dn_id.as_str());
    assert!(page["documents"].as_array().unwrap().iter().any(|d| d["id"] == dep.as_str() && d["deposit"] == true));
    let snapshot = page.to_string();
    assert!(!snapshot.contains("Walk-in"), "only this customer's documents");

    // --- Closed periods: nothing delivered or undone on or before the closed date ------------------------------
    let closed = today() - Duration::days(10);
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": closed.to_string() }))).await;
    let draft = b
        .ok(
            "POST",
            &format!("{o}/deliver"),
            Some(
                json!({ "lines": [{ "line": 0, "quantity": "1" }], "date": (closed - Duration::days(1)).to_string() }),
            ),
        )
        .await;
    let draft_id = draft["id"].as_str().unwrap().to_string();
    let (status, err) = b.call("POST", &format!("{base}/delivery-notes/{draft_id}/deliver"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let (status, err) = b.call("POST", &format!("{base}/delivery-notes/{dn_id}/cancel"), None).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("period_locked")),
        "its cost of sales is in a closed period"
    );
    b.ok("POST", &format!("{base}/delivery-notes/{draft_id}/deliver"), Some(json!({ "date": today().to_string() })))
        .await;
    // An invoice dated with a delivery in the closed period cannot be issued there either.
    let inv = b.ok("POST", &format!("{o}/invoice"), None).await["invoice_id"].as_str().unwrap().to_string();
    let (status, err) = b.call("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));

    // --- Access per area: sales orders are the Sales area; delivery notes also show Inventory -------------------
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let email = format!("omar-{run}@falcon.ae");
    let invite =
        b.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": "accountant" }))).await;
    let mut omar = Browser::new(&app);
    omar.register("Omar", &email, "correct horse battery staple").await;
    omar.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let members = b.ok("GET", &format!("{base}/members"), None).await;
    let omar_id = members["members"].as_array().unwrap().iter().find(|m| m["name"] == "Omar").unwrap()["user_id"]
        .as_str()
        .unwrap()
        .to_string();
    let access = format!("{base}/members/{omar_id}/access");
    b.ok("PUT", &access, Some(json!({ "access": { "inventory": "none" } }))).await;
    assert_eq!(omar.call("GET", &format!("{base}/sales-orders"), None).await.0, StatusCode::OK);
    assert_eq!(omar.call("GET", &format!("{base}/delivery-notes"), None).await.0, StatusCode::FORBIDDEN);
    b.ok("PUT", &access, Some(json!({ "access": { "sales": "view" } }))).await;
    assert_eq!(omar.call("GET", &o, None).await.0, StatusCode::OK);
    assert_eq!(omar.call("POST", &format!("{o}/invoice"), None).await.0, StatusCode::FORBIDDEN, "view only");
    b.ok("PUT", &access, Some(json!({ "access": { "sales": "none" } }))).await;
    assert_eq!(omar.call("GET", &format!("{base}/sales-orders"), None).await.0, StatusCode::FORBIDDEN);
    let bell = omar.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert!(bell["to_invoice"].is_null(), "no sales, no deliveries to invoice");
}
