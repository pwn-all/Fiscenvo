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
    setup_at(url, today() - Duration::days(60)).await
}

async fn setup_at(url: String, opening_day: time::Date) -> Setup {
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    let opening = json!({ "kind": "opening", "date": opening_day.to_string(), "quantity": "100", "unit_cost": "10" });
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

/// A customer's portal link.
async fn open_portal(b: &mut Browser, base: &str, customer: &str) -> String {
    let portal = b.ok("POST", &format!("{base}/customers/{customer}/portal"), Some(json!({}))).await;
    portal["url"].as_str().unwrap().to_string()
}

/// A portal page as the visitor's browser decrypts it.
async fn portal_page(app: &axum::Router, url: &str) -> Value {
    let (path, key) = url.split_once("/p/").unwrap().1.split_once('#').unwrap();
    let key: [u8; 32] = crypto::b64u_decode(key).unwrap().try_into().unwrap();
    let proof = crypto::b64u(&crypto::sha256(&[b"fiscenvo-portal:".as_slice(), &key].concat()));
    let mut visitor = Browser::new(app);
    let mut req = visitor.request("GET", &format!("/api/portal/{path}"), "", false);
    req.headers_mut().insert("x-portal-proof", proof.parse().unwrap());
    let (status, body) = visitor.send(req).await;
    assert_eq!(status, StatusCode::OK);
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let nonce: [u8; 12] = crypto::b64u_decode(body["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
    let mut data = crypto::b64u_decode(body["data"].as_str().unwrap()).unwrap();
    let plain = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap())
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(format!("portal:{path}").as_bytes()), &mut data)
        .unwrap()
        .to_vec();
    serde_json::from_slice(&plain).unwrap()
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

    // Low is what orders leave, wherever it shows: 100 on hand with a reorder level of 95, 10 of them ordered.
    let low = async |b: &mut Browser| {
        let (item, list) = (b.ok("GET", &item_url, None).await, b.ok("GET", &format!("{base}/items"), None).await);
        let listed = list.as_array().unwrap().iter().find(|i| i["id"] == paper.as_str()).unwrap();
        assert_eq!(listed["stock"]["low"], item["stock"]["low"]);
        let stock = b.ok("GET", &format!("{base}/stock"), None).await;
        let reorder = b.ok("GET", &format!("{base}/stock/reorder"), None).await;
        let count = |v: &Value| v.as_array().unwrap().len();
        (item["stock"]["low"].as_bool().unwrap(), count(&stock["low_stock"]), count(&reorder["suggestions"]))
    };
    let mut edit = b.ok("GET", &item_url, None).await;
    edit["reorder_level"] = json!("95");
    b.ok("PUT", &item_url, Some(edit)).await;
    assert_eq!(low(&mut b).await, (false, 0, 0));

    // Confirmed: the ordered paper is reserved, not yet gone.
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    assert_eq!(stock(&b.ok("GET", &item_url, None).await), (Decimal::from(100), Decimal::from(10), Decimal::from(90)));
    assert_eq!(low(&mut b).await, (true, 1, 1));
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
    assert_eq!(sdoc["delivery"]["date"], late.to_string(), "the delivery date travels with it (IBT-072)");
    let paper_now = b.ok("GET", &format!("{base}/items/{paper}"), None).await;
    assert_eq!(dec(&paper_now["stock"]["on_hand"]), Decimal::from(95), "3 + 2 delivered, invoicing moved none");
    let (status, err) = b.call("POST", &format!("{base}/delivery-notes/{sid}/cancel"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoiced")));

    // --- Customer portal: the order, its delivery and the deposit (an advance) -----------------------------------
    let page = portal_page(&app, &open_portal(&mut b, &base, &oasis).await).await;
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
    // Delivering an order moves stock, and the deliveries report lists delivery notes: Inventory as well.
    let deliver = json!({ "lines": [{ "line": 0, "quantity": "1" }], "deliver": true });
    assert_eq!(omar.call("POST", &format!("{o}/deliver"), Some(deliver)).await.0, StatusCode::FORBIDDEN);
    let report = |v: &str| format!("{base}/sales-orders/report?view={v}");
    assert_eq!(omar.call("GET", &report("uninvoiced"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(omar.call("GET", &report("open"), None).await.0, StatusCode::OK);
    b.ok("PUT", &access, Some(json!({ "access": { "sales": "view" } }))).await;
    assert_eq!(omar.call("GET", &o, None).await.0, StatusCode::OK);
    assert_eq!(omar.call("POST", &format!("{o}/invoice"), None).await.0, StatusCode::FORBIDDEN, "view only");
    b.ok("PUT", &access, Some(json!({ "access": { "sales": "none" } }))).await;
    assert_eq!(omar.call("GET", &format!("{base}/sales-orders"), None).await.0, StatusCode::FORBIDDEN);
    let bell = omar.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert!(bell["to_invoice"].is_null(), "no sales, no deliveries to invoice");
}

#[tokio::test]
async fn credit_notes_direct_invoices_and_foreign_deposits_keep_the_advance_right() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let issue = |id: &str| format!("{base}/invoices/{id}/issue");
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    let so = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(order_body(&oasis, &paper))).await);
    let o = format!("{base}/sales-orders/{so}");
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    let dep = id(&b.ok("POST", &format!("{o}/deposit"), Some(json!({ "percent": "20" }))).await);
    b.ok("POST", &issue(&dep), None).await;
    b.ok("POST", &format!("{o}/deliver"), Some(json!({ "deliver": true }))).await;
    let inv = id(&b.ok("POST", &format!("{o}/invoice"), None).await);
    let final_doc = b.ok("POST", &issue(&inv), None).await;

    // --- Credit notes give back only what was taken (Art. 25(7), Executive Regulation Art. 19) ---------------
    // The advance is deducted: crediting the deposit would reduce its VAT and 2400 a second time.
    let cn_dep = id(&b.ok("POST", &format!("{base}/invoices/{dep}/credit-note"), None).await);
    let (status, err) = b.call("POST", &issue(&cn_dep), None).await;
    assert_eq!((status, err["fields"]["lines.0.unit_price"].as_str()), (unprocessable, Some("out_of_range")));
    let lines = final_doc["lines"].as_array().unwrap();
    let deduction = lines.iter().find(|l| !l["deposit_id"].is_null()).unwrap().clone();
    let cn = |lines: Value| {
        json!({ "kind": "credit_note", "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000", "lines": lines,
                "credit_note": { "reason_code": "DL8.61.1.C", "original_invoice_id": inv, "original_number": final_doc["number"],
                                 "original_issue_date": final_doc["issue_date"] } })
    };
    // Its deduction alone would be a negative credit note.
    let only = id(&b.ok("POST", &format!("{base}/invoices"), Some(cn(json!([deduction])))).await);
    let (status, err) = b.call("POST", &issue(&only), None).await;
    assert_eq!((status, err["fields"]["lines.0.unit_price"].as_str()), (unprocessable, Some("out_of_range")), "{err}");
    // A deduction of an advance the invoice never deducted.
    let mut stranger = deduction.clone();
    stranger["deposit_id"] = json!(inv);
    let wrong = id(&b.ok("POST", &format!("{base}/invoices"), Some(cn(json!([lines[1], stranger])))).await);
    let (status, err) = b.call("POST", &issue(&wrong), None).await;
    assert_eq!((status, err["fields"]["lines.1.deposit_id"].as_str()), (unprocessable, Some("invalid")), "{err}");
    for draft in [&only, &wrong, &cn_dep] {
        b.ok("DELETE", &format!("{base}/invoices/{draft}"), None).await;
    }
    // Crediting the final invoice gives the advance back to the deposit, which can then be credited; a return
    // reason on it moves no goods (an advance never moved any).
    let cn_inv = id(&b.ok("POST", &format!("{base}/invoices/{inv}/credit-note"), None).await);
    b.ok("POST", &issue(&cn_inv), None).await;
    let dep_doc = b.ok("GET", &format!("{base}/invoices/{dep}"), None).await;
    // Saved as an ordinary credit note, its negative "deduction" of the advance is no longer one once it becomes
    // the advance's credit note on issue: it would add to the advance instead of giving it back.
    let mut negative = cn(json!([{ "description": "Advance", "item_type": "S", "quantity": "-1", "unit_code": "C62",
                                   "unit_price": "100", "tax_category": "S", "deposit_id": dep }]));
    negative["credit_note"] = json!({ "reason_code": "DL8.61.1.A", "original_invoice_id": dep,
                                      "original_number": dep_doc["number"], "original_issue_date": dep_doc["issue_date"] });
    let negative = id(&b.ok("POST", &format!("{base}/invoices"), Some(negative)).await);
    let (status, err) = b.call("POST", &issue(&negative), None).await;
    assert_eq!((status, err["fields"]["lines.0.quantity"].as_str()), (unprocessable, Some("out_of_range")), "{err}");
    b.ok("DELETE", &format!("{base}/invoices/{negative}"), None).await;
    let mut back = dep_doc["lines"][0].clone();
    back["item_id"] = json!(paper);
    let mut cn_body = cn(json!([back]));
    cn_body["credit_note"] = json!({ "reason_code": "DL8.61.1.A", "original_invoice_id": dep,
                                     "original_number": dep_doc["number"], "original_issue_date": dep_doc["issue_date"] });
    let cn_dep = id(&b.ok("POST", &format!("{base}/invoices"), Some(cn_body)).await);
    let on_hand = |v: Value| dec(&v["stock"]["on_hand"]);
    let before = on_hand(b.ok("GET", &format!("{base}/items/{paper}"), None).await);
    let credited = b.ok("POST", &issue(&cn_dep), None).await;
    assert_eq!((credited["deposit"].as_bool(), credited["lines"][0]["item_id"].as_str()), (Some(true), None));
    assert_eq!(on_hand(b.ok("GET", &format!("{base}/items/{paper}"), None).await), before);
    let t = trial(&mut b, &base).await;
    assert_eq!(
        (account(&t, "2400"), account(&t, "4000"), account(&t, "2100")),
        (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO)
    );

    // --- Invoices made by hand: an advance is deposit-shaped, a deduction takes no discount ---------------------
    let direct = |lines: Value, deposit: bool| {
        json!({ "kind": "invoice", "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000", "deposit": deposit, "lines": lines })
    };
    let rc = json!([{ "description": "Phones", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100",
                      "tax_category": "AE", "rc_goods_type": "DL8.48.8.2", "gtin": "6291234567890" }]);
    let (status, err) = b.call("POST", &format!("{base}/invoices"), Some(direct(rc, true))).await;
    assert_eq!((status, err["fields"]["deposit"].as_str()), (unprocessable, Some("invalid")));
    let mut discounted = deduction.clone();
    discounted["discount_percent"] = json!("10");
    let (status, err) =
        b.call("POST", &format!("{base}/invoices"), Some(direct(json!([lines[1], discounted]), false))).await;
    assert_eq!((status, err["fields"]["lines.1.discount_percent"].as_str()), (unprocessable, Some("invalid")));

    // --- A dollar advance leaves 2400 at its own rate (IAS 21.23, IFRIC 22), the final invoice at today's ------
    let usd = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "USD", "exchange_rate": "3.67",
                      "payment_means": "30", "transaction_flags": "00000000",
                      "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                  "unit_price": "1000", "tax_category": "S" }] });
    let so2 = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(usd.clone())).await);
    b.ok("POST", &format!("{base}/sales-orders/{so2}/status"), Some(json!({ "status": "confirmed" }))).await;
    let dep2 = id(&b.ok("POST", &format!("{base}/sales-orders/{so2}/deposit"), Some(json!({ "amount": "400" }))).await);
    b.ok("POST", &issue(&dep2), None).await;
    let mut fin = usd;
    fin["kind"] = json!("invoice");
    fin["exchange_rate"] = json!("3.70");
    fin["sales_order_id"] = json!(so2);
    fin["lines"][0]["order_line"] = json!({ "id": so2, "line": 0 });
    fin["lines"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "description": "Less advance", "item_type": "S", "quantity": "-1",
        "unit_code": "C62", "unit_price": "400", "tax_category": "S", "deposit_id": dep2 }));
    let fin = id(&b.ok("POST", &format!("{base}/invoices"), Some(fin)).await);
    let done = b.ok("POST", &issue(&fin), None).await;
    assert_eq!(done["lines"][1]["deposit_rate"], "3.67");
    let t = trial(&mut b, &base).await;
    // Revenue 400 × 3.67 + 600 × 3.70; VAT 20 × 3.67 on the advance, 30 × 3.70 on the rest.
    assert_eq!((account(&t, "2400"), account(&t, "4000")), (Decimal::ZERO, "-3688".parse().unwrap()));
    assert_eq!(account(&t, "2100"), "-184.40".parse().unwrap());

    // --- Deducted in halves: each half is 1.835 AED, the last one takes what is left (3.67 − 1.84) ---------
    let usd = |lines: Value, deposit: bool| {
        json!({ "kind": "invoice", "customer_id": oasis, "issue_date": today().to_string(), "currency": "USD",
                "exchange_rate": if deposit { "3.67" } else { "3.70" }, "payment_means": "30",
                "transaction_flags": "00000000", "deposit": deposit, "lines": lines })
    };
    let service = |price: &str| {
        json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                "unit_price": price, "tax_category": "S" })
    };
    let dep3 = id(&b.ok("POST", &format!("{base}/invoices"), Some(usd(json!([service("1.00")]), true))).await);
    b.ok("POST", &issue(&dep3), None).await;
    let half = json!({ "description": "Less advance", "item_type": "S", "quantity": "-1", "unit_code": "C62",
                       "unit_price": "0.50", "tax_category": "S", "deposit_id": dep3 });
    let deduct = async |b: &mut Browser| {
        let f = id(&b
            .ok("POST", &format!("{base}/invoices"), Some(usd(json!([service("10"), half.clone()]), false)))
            .await);
        b.ok("POST", &issue(&f), None).await;
        f
    };
    deduct(&mut b).await;
    let second = deduct(&mut b).await;
    assert_eq!(account(&trial(&mut b, &base).await, "2400"), Decimal::ZERO, "nothing stranded in 2400");
    // Its credit note gives back what it took, so the next deduction clears it again.
    let back = id(&b.ok("POST", &format!("{base}/invoices/{second}/credit-note"), None).await);
    b.ok("POST", &issue(&back), None).await;
    assert_eq!(account(&trial(&mut b, &base).await, "2400"), "-1.83".parse().unwrap());
    deduct(&mut b).await;
    assert_eq!(account(&trial(&mut b, &base).await, "2400"), Decimal::ZERO);
}

#[tokio::test]
async fn deliveries_undo_bill_and_portal_follow_what_left() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { app, ceo: mut b, base, oasis, paper } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let day = |n: i64| (today() - Duration::days(n)).to_string();
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    let cancel = |n: &str| format!("{base}/delivery-notes/{n}/cancel");
    let paper_line = |so: &str, qty: &str, item: Value| {
        json!({ "description": "Paper A4", "item_type": "G", "hs_code": "480256", "quantity": qty, "unit_code": "H87",
                "unit_price": "25", "tax_category": "S", "item_id": item, "order_line": { "id": so, "line": 0 } })
    };
    let mut bill = order_body(&oasis, &paper);
    bill["kind"] = json!("invoice");
    let confirmed = async |b: &mut Browser| {
        let so = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(order_body(&oasis, &paper))).await);
        b.ok("POST", &format!("{base}/sales-orders/{so}/status"), Some(json!({ "status": "confirmed" }))).await;
        so
    };

    // --- One note delivers an order line as 5 + 5; 4 are invoiced: the note can no longer be undone -----------
    let so = confirmed(&mut b).await;
    let both = json!({ "lines": [{ "line": 0, "quantity": "5" }, { "line": 0, "quantity": "5" }], "date": day(3), "deliver": true });
    let dn = id(&b.ok("POST", &format!("{base}/sales-orders/{so}/deliver"), Some(both)).await);
    bill["supply_date"] = json!(day(3));
    bill["lines"] = json!([paper_line(&so, "4", json!(paper))]);
    let inv = id(&b.ok("POST", &format!("{base}/invoices"), Some(bill.clone())).await);
    b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    // The line moves no stock itself: it bills the item that left, no other.
    bill["lines"] = json!([paper_line(&so, "1", Value::Null)]);
    let other = id(&b.ok("POST", &format!("{base}/invoices"), Some(bill.clone())).await);
    let (status, err) = b.call("POST", &format!("{base}/invoices/{other}/issue"), None).await;
    assert_eq!((status, err["fields"]["lines.0.item_id"].as_str()), (unprocessable, Some("invalid")));
    let (status, err) = b.call("POST", &cancel(&dn), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoiced")));

    // --- Invoices bill the earliest delivery first: that one stays, a later one can be undone -------------------
    let so2 = confirmed(&mut b).await;
    let o2 = format!("{base}/sales-orders/{so2}");
    let five = |d: i64| json!({ "lines": [{ "line": 0, "quantity": "5" }], "date": day(d), "deliver": true });
    let dn1 = id(&b.ok("POST", &format!("{o2}/deliver"), Some(five(5))).await);
    let dn2 = id(&b.ok("POST", &format!("{o2}/deliver"), Some(five(2))).await);
    bill["supply_date"] = json!(day(5));
    bill["lines"] = json!([paper_line(&so2, "5", json!(paper))]);
    let inv2 = id(&b.ok("POST", &format!("{base}/invoices"), Some(bill.clone())).await);
    b.ok("POST", &format!("{base}/invoices/{inv2}/issue"), None).await;
    let (status, err) = b.call("POST", &cancel(&dn1), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoiced")));
    assert_eq!(b.ok("POST", &cancel(&dn2), None).await["status"], "cancelled");
    // Credited and re-issued, the copy bills the same delivery: the goods stay with the customer.
    let invoices = format!("{base}/invoices");
    let (status, err) =
        b.call("POST", &format!("{invoices}/{inv2}/reissue"), Some(json!({ "reason_code": "DL8.61.1.A" }))).await;
    assert_eq!((status, err["fields"]["reason_code"].as_str()), (unprocessable, Some("invalid")));
    let out = b.ok("POST", &format!("{invoices}/{inv2}/reissue"), Some(json!({}))).await;
    assert_eq!(out["credit_note"]["credit_note"]["reason_code"], "DL8.61.1.C");
    b.ok("POST", &format!("{invoices}/{}/issue", id(&out["draft"])), None).await;
    let (status, err) = b.call("POST", &cancel(&dn1), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoiced")));
    // Delivered at once or not at all: a refused delivery leaves no draft note behind.
    let count =
        async |b: &mut Browser| b.ok("GET", &format!("{base}/delivery-notes"), None).await.as_array().unwrap().len();
    let notes = count(&mut b).await;
    let tomorrow = (today() + Duration::days(1)).to_string();
    let (status, err) =
        b.call("POST", &format!("{o2}/deliver"), Some(json!({ "date": tomorrow, "deliver": true }))).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (unprocessable, Some("out_of_range")));
    assert_eq!(count(&mut b).await, notes);

    // --- Undoing a delivery brings its serials back: never one that came in again meanwhile -------------------
    let item = async |b: &mut Browser, body: Value| id(&b.ok("POST", &format!("{base}/items"), Some(body)).await);
    let laptop = item(
        &mut b,
        json!({ "name": "Laptop", "item_type": "G", "unit_code": "H87", "price": "3000",
                                      "hs_code": "847130", "track_stock": true, "tracking": "serial" }),
    )
    .await;
    let mv = format!("{base}/items/{laptop}/movements");
    let receive = |d: i64| {
        json!({ "kind": "receipt", "date": day(d), "quantity": "1", "unit_cost": "2000",
                                   "lots": [{ "lot": "SN1", "quantity": "1" }] })
    };
    b.ok("POST", &mv, Some(receive(30))).await;
    let note = json!({ "customer_id": oasis, "date": day(5),
                       "lines": [{ "item_id": laptop, "quantity": "1", "lots": [{ "lot": "SN1", "quantity": "1" }] }] });
    let sn = id(&b.ok("POST", &format!("{base}/delivery-notes"), Some(note)).await);
    b.ok("POST", &format!("{base}/delivery-notes/{sn}/deliver"), Some(json!({}))).await;
    b.ok("POST", &mv, Some(receive(1))).await;
    let (status, err) = b.call("POST", &cancel(&sn), None).await;
    assert_eq!((status, err["fields"]["lines.0.lots.0.lot"].as_str()), (unprocessable, Some("duplicate")), "{err}");

    // --- An order moved to another customer leaves the first one's portal ----------------------------------------
    let dune = id(&b
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "business", "name": "Dune", "legal_name": "Dune LLC",
                "trn": "100111222300003", "address": { "street": "Corniche", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })))
        .await);
    let so3 = confirmed(&mut b).await;
    let link = open_portal(&mut b, &base, &oasis).await;
    let listed = |page: Value| page["orders"].as_array().unwrap().iter().any(|x| x["id"] == so3.as_str());
    assert!(listed(portal_page(&app, &link).await));
    b.ok("PUT", &format!("{base}/sales-orders/{so3}"), Some(order_body(&dune, &paper))).await;
    assert!(!listed(portal_page(&app, &link).await), "no longer Oasis's order");

    // --- A standalone note's invoice: catalogue prices in AED only, reverse-charge goods ready to issue ---------
    let gadget = item(
        &mut b,
        json!({ "name": "Gadget", "item_type": "G", "unit_code": "H87", "price": "10",
                                      "currency": "USD", "hs_code": "847130" }),
    )
    .await;
    let phone = item(
        &mut b,
        json!({ "name": "Phone", "item_type": "G", "unit_code": "H87", "price": "900",
                                     "tax_category": "AE", "hs_code": "851713", "barcode": "6291234567890" }),
    )
    .await;
    let note = json!({ "customer_id": oasis, "date": day(1),
                       "lines": [{ "item_id": gadget, "quantity": "2" }, { "item_id": phone, "quantity": "1" }] });
    let sn2 = id(&b.ok("POST", &format!("{base}/delivery-notes"), Some(note)).await);
    b.ok("POST", &format!("{base}/delivery-notes/{sn2}/deliver"), Some(json!({}))).await;
    let draft = id(&b.ok("POST", &format!("{base}/delivery-notes/{sn2}/invoice"), None).await);
    let d = b.ok("GET", &format!("{base}/invoices/{draft}"), None).await;
    assert_eq!(
        (dec(&d["lines"][0]["unit_price"]), d["lines"][1]["rc_goods_type"].as_str(), d["lines"][1]["gtin"].as_str()),
        (Decimal::ZERO, Some("DL8.48.8.2"), Some("6291234567890"))
    );
}

/// A contract order of AED 1,000,000 (B151): a 10% advance recovered 10% a certificate, 10% retention withheld
/// upfront (VAT on the whole now). Certificates of 30% and then 70% bill 300,000 and 400,000; a cumulative value above
/// 100% or below what is billed is refused. The retention is a part of the receivable not yet due (1105) until
/// released; a release makes it due, a write-off books a bad debt; closed periods refuse both. A variation adds a line.
#[tokio::test]
async fn progress_certificates_recover_the_advance_and_hold_retention_upfront() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let mut body = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "advance_recovery": "10",
        "retention": { "percent": "10", "vat": "upfront", "schedule": [
            { "date": (today() + Duration::days(180)).to_string(), "percent": "50" },
            { "date": (today() + Duration::days(545)).to_string(), "percent": "50" } ] },
        "lines": [{ "description": "Fit-out works, villa 12", "item_type": "S", "quantity": "1", "unit_code": "LS",
                    "unit_price": "1000000", "tax_category": "S" }] });
    let so = b.ok("POST", &format!("{base}/sales-orders"), Some(body.clone())).await;
    let o = format!("{base}/sales-orders/{}", so["id"].as_str().unwrap());
    assert_eq!(so["retention"]["vat"], "upfront");
    assert_eq!(so["lines"].as_array().unwrap().len(), 1, "an order keeps terms, never retention lines");
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    // The proforma of an order (B157): a PDF, no document and no entry.
    let (status, pdf) = b.call("GET", &format!("{o}/pdf?proforma=1"), None).await;
    assert!(status.is_success() && pdf.as_str().unwrap().starts_with("%PDF"));

    let dep = b.ok("POST", &format!("{o}/deposit"), Some(json!({ "percent": "10" }))).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    b.ok("POST", &format!("{base}/invoices/{dep}/issue"), None).await;

    // --- Certificate 1 at 30%: 300,000 less 30,000 advance; retention 30,000 withheld, VAT on 270,000 -----------
    let c1 = b.ok("POST", &format!("{o}/invoice"), Some(json!({ "percent": "30" }))).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let draft = b.ok("GET", &format!("{base}/invoices/{c1}"), None).await;
    let lines = draft["lines"].as_array().unwrap();
    assert_eq!((lines.len(), dec(&lines[0]["quantity"]), dec(&lines[1]["unit_price"])), (2, d("0.3"), d("30000")));
    assert_eq!(draft["certificate"]["number"], 1);
    let issued = b.ok("POST", &format!("{base}/invoices/{c1}/issue"), None).await;
    let t = &issued["totals"];
    assert_eq!(
        (dec(&t["tax_exclusive"]), dec(&t["tax_total"]), dec(&t["tax_inclusive"]), dec(&t["due"])),
        (d("270000"), d("13500"), d("283500"), d("253500"))
    );
    assert_eq!(dec(&issued["retention_totals"]["held"]), d("30000"));
    assert_eq!(
        (dec(&issued["certificate"]["previous"]), dec(&issued["certificate"]["to_date"])),
        (d("0"), d("300000"))
    );
    let xml = b.call("GET", &format!("{base}/invoices/{c1}/xml"), None).await.1;
    assert!(xml.as_str().unwrap().contains("Retention 10% (AED 30,000.00) is withheld"), "said in the payment terms");
    // Dr 1100 253,500 + 1105 30,000 + 2400 30,000 / Cr 4000 300,000 + 2100 13,500 (and the advance's own entry).
    let tb = trial(&mut b, &base).await;
    assert_eq!(
        (account(&tb, "1100"), account(&tb, "1105"), account(&tb, "2400"), account(&tb, "4000"), account(&tb, "2100")),
        (d("358500"), d("30000"), d("-70000"), d("-300000"), d("-18500"))
    );

    // --- Certificate 2 at 70% bills the 40% increment; above 100% or below what is billed: 422 -------------------
    for (percent, code) in [("100.01", "out_of_range"), ("20", "below_billed")] {
        let (status, err) = b.call("POST", &format!("{o}/invoice"), Some(json!({ "percent": percent }))).await;
        assert_eq!((status, err["fields"]["percent"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)));
    }
    let c2 = b.ok("POST", &format!("{o}/invoice"), Some(json!({ "lines": [{ "line": 0, "amount": "700000" }] }))).await
        ["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let issued2 = b.ok("POST", &format!("{base}/invoices/{c2}/issue"), None).await;
    assert_eq!(
        (dec(&issued2["totals"]["tax_exclusive"]), dec(&issued2["retention_totals"]["held"])),
        (d("360000"), d("40000"))
    );
    assert_eq!(
        (issued2["certificate"]["number"].as_u64(), dec(&issued2["certificate"]["to_date"])),
        (Some(2), d("700000"))
    );
    let order = b.ok("GET", &o, None).await;
    assert_eq!((order["invoiced"].as_str(), dec(&order["contract"]["percent"])), (Some("partial"), d("70")));
    assert_eq!(dec(&order["contract"]["retention_held"]), d("70000"));

    // --- Release, write-off, closed periods ---------------------------------------------------------------------
    let (status, err) =
        b.call("POST", &format!("{base}/invoices/{c1}/retention/release"), Some(json!({ "amount": "30000.01" }))).await;
    assert_eq!((status, err["fields"]["amount"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let released =
        b.ok("POST", &format!("{base}/invoices/{c1}/retention/release"), Some(json!({ "amount": "15000" }))).await;
    assert_eq!(
        (dec(&released["totals"]["due"]), dec(&released["retention_totals"]["held"])),
        (d("268500"), d("15000"))
    );
    let written = b
        .ok(
            "POST",
            &format!("{base}/invoices/{c2}/retention/write-off"),
            Some(json!({ "amount": "5000", "reason": "Dispute settled" })),
        )
        .await;
    assert_eq!(dec(&written["retention_totals"]["held"]), d("35000"));
    // Written off, it is never asked for: the balance due stays the total less all of the retention (378,000 - 40,000).
    assert_eq!(dec(&written["totals"]["due"]), d("338000"));
    let tb = trial(&mut b, &base).await;
    assert_eq!((account(&tb, "1105"), account(&tb, "6950")), (d("50000"), d("5000")));
    // The aged receivables tie to 1100: retention not yet released is outside both (1105).
    let aged = b.ok("GET", &format!("{base}/ledger/reports/aged-receivables"), None).await;
    assert_eq!(dec(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{}", aged["reconciliation"]);
    // A credit note of an invoice holding retention upfront waits for its release.
    let cn = b.ok("POST", &format!("{base}/invoices/{c1}/credit-note"), None).await["id"].as_str().unwrap().to_string();
    let (status, err) = b.call("POST", &format!("{base}/invoices/{cn}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("retention_held")));
    b.ok("DELETE", &format!("{base}/invoices/{cn}"), None).await;
    let report = b.ok("GET", &format!("{base}/reports/retention"), None).await;
    let held: Vec<(String, Decimal)> = report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["vat"].as_str().unwrap().to_string(), dec(&r["held"])))
        .collect();
    assert_eq!(held, vec![("upfront".to_string(), d("15000")), ("upfront".to_string(), d("35000"))]);
    assert_eq!(dec(&report["total_aed"]), d("50000"));
    // As at a day, the report leaves out what is released after it.
    let later = (today() + Duration::days(30)).to_string();
    let release = json!({ "amount": "1000", "date": later });
    let fut = b.ok("POST", &format!("{base}/invoices/{c2}/retention/release"), Some(release)).await;
    assert_eq!(
        (dec(&fut["retention_totals"]["held"]), fut["retention_totals"]["releasable"].as_bool()),
        (d("34000"), Some(true))
    );
    let held_at = async |b: &mut Browser, day: &str| {
        let r = b.ok("GET", &format!("{base}/reports/retention?as_of={day}"), None).await;
        r["rows"].as_array().unwrap().iter().map(|r| dec(&r["held"])).collect::<Vec<_>>()
    };
    assert_eq!(held_at(&mut b, &today().to_string()).await, vec![d("15000"), d("35000")]);
    assert_eq!(held_at(&mut b, &later).await, vec![d("15000"), d("34000")]);
    let closed = today();
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": closed.to_string() }))).await;
    let back = json!({ "amount": "100", "date": closed.to_string() });
    let (status, err) = b.call("POST", &format!("{base}/invoices/{c2}/retention/release"), Some(back)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));

    // --- A variation adds a line; later certificates bill it ---------------------------------------------------
    let extra = json!({ "lines": [{ "description": "Variation 1: extra joinery", "item_type": "S", "quantity": "1",
                                   "unit_code": "LS", "unit_price": "50000", "tax_category": "S" }] });
    let varied = b.ok("POST", &format!("{o}/variation"), Some(extra)).await;
    assert_eq!((varied["lines"].as_array().unwrap().len(), dec(&varied["contract"]["value"])), (2, d("1050000")));
    let c3 = b.ok("POST", &format!("{o}/invoice"), Some(json!({ "lines": [{ "line": 1, "percent": "100" }] }))).await
        ["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let draft3 = b.ok("GET", &format!("{base}/invoices/{c3}"), None).await;
    assert_eq!(dec(&draft3["lines"][0]["unit_price"]), d("50000"));
    body["lines"][0]["unit_price"] = json!("1");
    let (status, _) = b.call("PUT", &o, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "its own lines never change once billed");
}

/// A 50% advance with no recovery share on a contract of 100,000 with 10% retention: a certificate deducts the advance up
/// to what it asks for now (40,000 less 4,000 held), and the next one what is left of it.
#[tokio::test]
async fn an_advance_is_deducted_after_the_retention() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let id = |v: &Value| v["invoice_id"].as_str().unwrap().to_string();
    // Upfront: VAT is on all but the advance (4,000: 200 due now, 4,000 held). On release: nothing to bill now.
    for (vat, [net, total, due]) in [("upfront", ["4000", "4200", "200"]), ("on_release", ["0", "0", "0"])] {
        let body = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "retention": { "percent": "10", "vat": vat },
            "lines": [{ "description": "Fit-out works", "item_type": "S", "quantity": "1", "unit_code": "LS",
                        "unit_price": "100000", "tax_category": "S" }] });
        let so = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
        let o = format!("{base}/sales-orders/{}", so["id"].as_str().unwrap());
        b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
        let dep = id(&b.ok("POST", &format!("{o}/deposit"), Some(json!({ "percent": "50" }))).await);
        b.ok("POST", &format!("{base}/invoices/{dep}/issue"), None).await;
        let deducted = |inv: &Value| {
            let lines = inv["lines"].as_array().unwrap();
            dec(&lines.iter().find(|l| l["deposit_id"] == dep.as_str()).unwrap()["unit_price"])
        };
        let first = id(&b.ok("POST", &format!("{o}/invoice"), Some(json!({ "percent": "40" }))).await);
        let first = b.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
        let t = &first["totals"];
        assert_eq!(deducted(&first), d("36000"), "{vat}");
        assert_eq!((dec(&t["tax_exclusive"]), dec(&t["tax_inclusive"]), dec(&t["due"])), (d(net), d(total), d(due)));
        assert_eq!(dec(&first["retention_totals"]["withheld"]), d("4000"), "{vat}");
        let next = id(&b.ok("POST", &format!("{o}/invoice"), Some(json!({ "percent": "100" }))).await);
        let next = b.ok("POST", &format!("{base}/invoices/{next}/issue"), None).await;
        assert_eq!(deducted(&next), d("14000"), "{vat}");
    }
}

/// Retention left off the tax invoice (B151, VATGRE1): a certificate of AED 100,000 with 10% retention invoices
/// 90,000 now (VAT 4,500) and books the whole 100,000 as revenue with 10,000 in 1105; the release is a tax invoice of
/// its own for 10,000 with VAT 500 that clears 1105 without revenue again. Across both the VAT is on 100,000 once.
/// A subcontractor's bill holds 10% back in retention payable (2010) until released.
#[tokio::test]
async fn retention_on_release_is_invoiced_with_its_vat_and_bills_hold_retention_payable() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let body = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "on_release" },
        "lines": [{ "description": "MEP works", "item_type": "S", "quantity": "1", "unit_code": "LS",
                    "unit_price": "100000", "tax_category": "S" }] });
    let so = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
    let o = format!("{base}/sales-orders/{}", so["id"].as_str().unwrap());
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    let inv = b.ok("POST", &format!("{o}/invoice"), Some(json!({ "percent": "100" }))).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let issued = b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let last = issued["lines"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (last["retention"].as_bool(), dec(&last["quantity"]), dec(&last["unit_price"])),
        (Some(true), d("-1"), d("10000"))
    );
    let t = &issued["totals"];
    assert_eq!(
        (dec(&t["tax_exclusive"]), dec(&t["tax_total"]), dec(&t["tax_inclusive"]), dec(&t["due"])),
        (d("90000"), d("4500"), d("94500"), d("94500"))
    );
    let tb = trial(&mut b, &base).await;
    assert_eq!(
        (account(&tb, "1100"), account(&tb, "1105"), account(&tb, "4000"), account(&tb, "2100")),
        (d("94500"), d("10000"), d("-100000"), d("-4500"))
    );
    let report = b.ok("GET", &format!("{base}/reports/retention"), None).await;
    let row = &report["rows"][0];
    assert_eq!((row["vat"].as_str(), dec(&row["held"])), (Some("on_release"), d("10000")));
    let a_year = row["vat_by"].as_str().unwrap().to_string();
    assert!(a_year > today().to_string(), "its VAT waits at most a year after the work (Art. 26(1)(d))");

    // The release: a tax invoice of its own, VAT 500; over-releasing is refused.
    let rel = b.ok("POST", &format!("{base}/invoices/{inv}/retention/release"), None).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _) =
        b.call("POST", &format!("{base}/invoices/{inv}/retention/release"), Some(json!({ "amount": "1" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "the draft release already bills it all");
    let rel_doc = b.ok("POST", &format!("{base}/invoices/{rel}/issue"), None).await;
    assert_eq!(
        (dec(&rel_doc["totals"]["tax_exclusive"]), dec(&rel_doc["totals"]["tax_total"])),
        (d("10000"), d("500"))
    );
    let tb = trial(&mut b, &base).await;
    assert_eq!(
        (account(&tb, "1100"), account(&tb, "1105"), account(&tb, "4000"), account(&tb, "2100")),
        (d("105000"), d("0"), d("-100000"), d("-5000"))
    );
    // A second release invoice made by hand for more than is held is refused on issue.
    let mut extra = b.ok("GET", &format!("{base}/invoices/{rel}"), None).await;
    extra["lines"][0]["unit_price"] = json!("1");
    let fields: Vec<&str> =
        ["customer_id", "issue_date", "currency", "payment_means", "transaction_flags", "lines"].to_vec();
    let draft: serde_json::Map<String, Value> = fields.iter().map(|k| (k.to_string(), extra[*k].clone())).collect();
    let more =
        b.ok("POST", &format!("{base}/invoices"), Some(Value::Object(draft))).await["id"].as_str().unwrap().to_string();
    let (status, err) = b.call("POST", &format!("{base}/invoices/{more}/issue"), None).await;
    assert_eq!(
        (status, err["fields"]["lines.0.retention_of"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    b.ok("DELETE", &format!("{base}/invoices/{more}"), None).await;

    // --- Credit notes: crediting the release puts the retention back in 1105; crediting the invoice gives back what
    // it left off, after which it holds nothing to release (nor to credit twice) ---------------------------------------
    let credit = |id: &str| format!("{base}/invoices/{id}/credit-note");
    let back = b.ok("POST", &credit(&rel), None).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{back}/issue"), None).await;
    let report = b.ok("GET", &format!("{base}/reports/retention"), None).await;
    assert_eq!(dec(&report["rows"][0]["held"]), d("10000"));
    let whole = b.ok("POST", &credit(&inv), None).await["id"].as_str().unwrap().to_string();
    let again = b.ok("POST", &credit(&inv), None).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{whole}/issue"), None).await;
    let tb = trial(&mut b, &base).await;
    assert_eq!(
        (account(&tb, "1100"), account(&tb, "1105"), account(&tb, "4000"), account(&tb, "2100")),
        (d("0"), d("0"), d("0"), d("0"))
    );
    let (status, err) = b.call("POST", &format!("{base}/invoices/{inv}/retention/release"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("no_retention")));
    // Its card offers no release then.
    let credited = b.ok("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!(
        (credited["retention_totals"]["releasable"].as_bool(), dec(&credited["retention_totals"]["held"])),
        (Some(false), Decimal::ZERO)
    );
    let (status, err) = b.call("POST", &format!("{base}/invoices/{again}/issue"), None).await;
    let last = err["fields"].as_object().map(|f| f.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
    assert_eq!(
        (status, last.contains(&"lines.1.retention".to_string())),
        (StatusCode::UNPROCESSABLE_ENTITY, true),
        "{err}"
    );

    // --- A subcontractor's bill: 10% held in retention payable, released, then paid ---------------------------------
    let bill = json!({ "date": today().to_string(), "supplier_name": "Gulf MEP Subcontracting", "supplier_trn": "100222333400003",
                       "supplier_country": "AE", "document_number": "GM-77", "description": "MEP works, certificate 1",
                       "category": "cost_of_sales", "currency": "AED", "net_amount": "50000", "vat_amount": "2500",
                       "treatment": "standard", "recoverable_percent": "100",
                       "due_date": (today() + Duration::days(30)).to_string() });
    let e = b.ok("POST", &format!("{base}/expenses"), Some(bill)).await["id"].as_str().unwrap().to_string();
    let held = b.ok("POST", &format!("{base}/expenses/{e}/retention"), Some(json!({ "percent": "10" }))).await;
    assert_eq!(dec(&held["open_balance"]), d("47500"));
    let voucher = format!("{base}/expenses/{e}/voucher?format=json");
    for url in [voucher.clone(), format!("{voucher}&payment_id={}", held["payments"][0]["id"].as_str().unwrap())] {
        let (status, err) = b.call("GET", &url, None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_paid")));
    }
    let tb = trial(&mut b, &base).await;
    assert_eq!((account(&tb, "2000"), account(&tb, "2010")), (d("-47500"), d("-5000")));
    let (status, _) =
        b.call("POST", &format!("{base}/expenses/{e}/retention/release"), Some(json!({ "amount": "5000.01" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let released = b.ok("POST", &format!("{base}/expenses/{e}/retention/release"), Some(json!({}))).await;
    assert_eq!(dec(&released["open_balance"]), d("52500"));
    let tb = trial(&mut b, &base).await;
    assert_eq!((account(&tb, "2000"), account(&tb, "2010")), (d("-52500"), d("0")));
    // The hold a release drew on stays while the release does (2010 never holds a debit); the release may go.
    let (hold, release) = (released["payments"][0]["id"].clone(), released["payments"][1]["id"].clone());
    let payment = |id: &Value| format!("{base}/expenses/{e}/payments/{}", id.as_str().unwrap());
    let (status, err) = b.call("DELETE", &payment(&hold), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("retention_released")), "{err}");
    b.ok("DELETE", &payment(&release), None).await;
    let tb = trial(&mut b, &base).await;
    assert_eq!((account(&tb, "2000"), account(&tb, "2010")), (d("-47500"), d("-5000")));
    // Two releases of all of it at once (two tabs): one releases it, the other is refused.
    let path = format!("{base}/expenses/{e}/retention/release");
    let mut tab = b.clone();
    let (x, y) = tokio::join!(b.call("POST", &path, Some(json!({}))), tab.call("POST", &path, Some(json!({}))));
    assert_eq!([x.0, y.0].iter().filter(|s| s.is_success()).count(), 1, "{x:?} {y:?}");
    let tb = trial(&mut b, &base).await;
    assert_eq!((account(&tb, "2000"), account(&tb, "2010")), (d("-52500"), d("0")));
}

#[tokio::test]
async fn progress_amounts_must_match_the_actual_increment() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let mut body = order_body(&oasis, &paper);
    body["lines"][1]["unit_price"] = json!("1000000");
    let so = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
    let path = format!("{base}/sales-orders/{}", so["id"].as_str().unwrap());
    b.ok("POST", &format!("{path}/status"), Some(json!({"status":"confirmed"}))).await;
    let certificate = format!("{path}/invoice");
    let amount = |a: &str| json!({"lines":[{"line":1,"amount":a}]});
    for a in ["333333", "333300.01"] {
        let (status, err) = b.call("POST", &certificate, Some(amount(a))).await;
        assert_eq!(
            (status, err["fields"]["lines.0.amount"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("not_representable"))
        );
    }
    let quantity = json!({"lines":[{"line":1,"quantity":"0.33333"}]});
    let (status, err) = b.call("POST", &certificate, Some(quantity)).await;
    assert_eq!(
        (status, err["fields"]["lines.0.quantity"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_decimal"))
    );
    for (target, increment) in [("333300", 333300), ("500000", 166700)] {
        let d = b.ok("POST", &certificate, Some(amount(target))).await;
        let inv = b.ok("POST", &format!("{base}/invoices/{}/issue", d["invoice_id"].as_str().unwrap()), None).await;
        assert_eq!(inv["lines"].as_array().unwrap().len(), 1);
        assert_eq!(dec(&inv["totals"]["tax_exclusive"]), Decimal::from(increment));
        assert_eq!(dec(&inv["certificate"]["to_date"]), target.parse::<Decimal>().unwrap());
    }
}

/// Each line a certificate bills is checked on its own: a line of the order, one measure (a percent, a quantity or an
/// amount) within the line, goods no further than delivered, each line once. A variation is for a confirmed order and
/// its errors name the request's lines. An order's retention cap is shared by its invoices: the first withholds up to
/// it, the next nothing, and the progress report holds what is withheld.
#[tokio::test]
async fn certificates_check_every_line_and_share_the_retention_cap() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let mut body = order_body(&oasis, &paper);
    body["retention"] = json!({ "percent": "10", "cap": "40", "vat": "upfront" });
    let so = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
    let o = format!("{base}/sales-orders/{}", so["id"].as_str().unwrap());
    let extra = json!({ "lines": [{ "description": "Extra hour", "item_type": "S", "quantity": "1", "unit_code": "HUR",
                                   "unit_price": "100", "tax_category": "S" }] });
    let (status, err) = b.call("POST", &format!("{o}/variation"), Some(extra.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("status")), "a draft order is edited");
    b.ok("POST", &format!("{o}/status"), Some(json!({ "status": "confirmed" }))).await;
    let mut wrong = extra.clone();
    wrong["lines"][0]["tax_category"] = json!("Q");
    let (status, err) = b.call("POST", &format!("{o}/variation"), Some(wrong)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert!(err["fields"]["lines.0.tax_category"].is_string(), "the request's first line: {err}");

    // Paper: 10 at 25 (goods, none delivered); installation: 1 at 500.
    let cases = [
        (json!([{ "line": 5, "percent": "10" }]), "lines.0.line", "invalid"),
        (json!([{ "line": 0, "quantity": "11" }]), "lines.0.quantity", "out_of_range"),
        (json!([{ "line": 1, "amount": "500.01" }]), "lines.0.amount", "out_of_range"),
        (json!([{ "line": 1 }]), "lines.0.percent", "required"),
        (json!([{ "line": 1, "percent": "10", "amount": "50" }]), "lines.0.percent", "invalid"),
        (json!([{ "line": 0, "quantity": "2" }]), "lines.0.quantity", "not_delivered"),
        (json!([{ "line": 1, "percent": "10" }, { "line": 1, "percent": "20" }]), "lines.1.line", "duplicate"),
    ];
    for (lines, field, code) in cases {
        let (status, err) = b.call("POST", &format!("{o}/invoice"), Some(json!({ "lines": lines }))).await;
        assert_eq!(
            (status, err["fields"][field].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{lines}: {err}"
        );
    }
    let many: Vec<Value> = (0..501).map(|_| json!({ "line": 1, "percent": "1" })).collect();
    let (status, err) = b.call("POST", &format!("{o}/invoice"), Some(json!({ "lines": many }))).await;
    assert_eq!((status, err["fields"]["lines"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_long")));

    // The installation in full: 10% of 500 would be 50, the cap keeps it at 40.
    let c1 = b.ok("POST", &format!("{o}/invoice"), Some(json!({ "lines": [{ "line": 1, "percent": "100" }] }))).await
        ["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let first = b.ok("POST", &format!("{base}/invoices/{c1}/issue"), None).await;
    assert_eq!(dec(&first["retention_totals"]["withheld"]), Decimal::from(40), "{first}");
    // Four reams delivered, then billed: the cap is used up, nothing more is withheld.
    b.ok("POST", &format!("{o}/deliver"), Some(json!({ "lines": [{ "line": 0, "quantity": "4" }], "deliver": true })))
        .await;
    let c2 = b.ok("POST", &format!("{o}/invoice"), Some(json!({ "lines": [{ "line": 0, "quantity": "4" }] }))).await
        ["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let second = b.ok("POST", &format!("{base}/invoices/{c2}/issue"), None).await;
    assert!(second.get("retention_totals").is_none(), "{second}");
    assert_eq!(
        (dec(&second["totals"]["tax_exclusive"]), dec(&second["totals"]["due"])),
        (Decimal::from(100), Decimal::from(105))
    );
    let report = b.ok("GET", &format!("{base}/sales-orders/report?view=progress"), None).await;
    let row = report["rows"].as_array().unwrap().iter().find(|r| r["order_id"] == so["id"]).unwrap().clone();
    assert_eq!(dec(&row["retention_held"]), Decimal::from(40), "{report}");
    assert_eq!(dec(&report["total_aed"]), Decimal::from(40));
}

async fn file_june(b: &mut Browser, base: &str) {
    let calendar = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12});
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let q = format!("{base}/filings/vat/2026-04-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q}/confirm"), Some(json!({"item": item}))).await;
    }
    b.ok("POST", &format!("{q}/approve"), None).await;
    b.ok("POST", &format!("{q}/mark-filed"), Some(json!({"reference":"VAT-2","filed_at":"2026-07-20"}))).await;
}

#[tokio::test]
async fn a_delivery_of_a_filed_period_is_billed_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup_at(url, time::macros::date!(2026 - 06 - 01)).await;
    let mut body = order_body(&oasis, &paper);
    body["issue_date"] = json!("2026-06-20");
    body["lines"].as_array_mut().unwrap().truncate(1);
    body["lines"][0]["unit_price"] = json!("70");
    let order = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
    let o = format!("{base}/sales-orders/{}", order["id"].as_str().unwrap());
    b.ok("POST", &format!("{o}/status"), Some(json!({"status":"confirmed"}))).await;
    b.ok("POST", &format!("{o}/deliver"), Some(json!({"date":"2026-06-28","deliver":true}))).await;
    let delivered = trial(&mut b, &base).await;
    file_june(&mut b, &base).await;
    let doc = b.ok("POST", &format!("{o}/invoice"), None).await;
    let path = format!("{base}/invoices/{}", doc["invoice_id"].as_str().unwrap());
    let mut draft = b.ok("GET", &path, None).await;
    assert_eq!(draft["supply_date"], "2026-06-28");
    draft["issue_date"] = json!("2026-07-21");
    b.ok("PUT", &path, Some(draft)).await;
    b.ok("POST", &format!("{path}/late-supply"), None).await;
    let sold = b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(sold["supply_dropped"], "2026-06-28");
    let order = b.ok("GET", &o, None).await;
    assert_eq!(order["invoiced"], "full");
    assert!(order["deadline"].is_null());
    let waits = b.ok("GET", &format!("{base}/sales-orders/report?view=uninvoiced"), None).await;
    assert_eq!(waits["rows"], json!([]));
    let item = b.ok("GET", &format!("{base}/items/{paper}"), None).await;
    assert_eq!(dec(&item["stock"]["on_hand"]), Decimal::from(90));
    for tb in [delivered, trial(&mut b, &base).await] {
        assert_eq!((account(&tb, "1200"), account(&tb, "5000")), (Decimal::from(900), Decimal::from(100)));
    }
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(dec(&q3["vat"]["payable"]), Decimal::from(35));
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(q2["changed_since_approval"], false);
}

#[tokio::test]
async fn late_billing_keeps_the_retention_limit_and_export_register_on_the_supply_day() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    file_june(&mut b, &base).await;
    let mut work = order_body(&oasis, &paper);
    work["lines"].as_array_mut().unwrap().remove(0);
    work["retention"] = json!({"percent":"10","vat":"on_release"});
    let buyer = json!({"kind":"business","name":"Riyadh Foods","legal_name":"Riyadh Foods Co.","legal_id":"1010123456",
        "address":{"street":"King Fahd Road","city":"Riyadh","region":"Riyadh Province","country":"SA"}});
    let saudi = b.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    let mut goods = order_body(saudi["id"].as_str().unwrap(), &paper);
    goods["lines"].as_array_mut().unwrap().truncate(1);
    goods["lines"][0].as_object_mut().unwrap().remove("item_id");
    goods["lines"][0]["tax_category"] = json!("Z");
    goods["transaction_flags"] = json!("00000001");
    for mut body in [work, goods] {
        body["kind"] = json!("invoice");
        body["issue_date"] = json!("2026-07-21");
        body["supply_date"] = json!("2026-06-28");
        let draft = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
        let path = format!("{base}/invoices/{}", draft["id"].as_str().unwrap());
        b.ok("POST", &format!("{path}/late-supply"), None).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    }
    let report = b.ok("GET", &format!("{base}/reports/retention"), None).await;
    assert_eq!(report["rows"][0]["vat_by"], "2027-06-28");
    let exports = format!("{base}/reports/vat-registers/exports");
    let june = b.ok("GET", &format!("{exports}?from=2026-06-01&to=2026-06-30"), None).await;
    assert_eq!(june["rows"][0][0], "2026-06-28");
    assert_eq!(june["rows"][0][5], "2026-09-26");
    let july = b.ok("GET", &format!("{exports}?from=2026-07-01&to=2026-07-31"), None).await;
    assert_eq!(july["rows"], json!([]));
}

#[tokio::test]
async fn each_delivery_keeps_its_supply_date_when_billed_later() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let mut body = order_body(&oasis, &paper);
    body["lines"].as_array_mut().unwrap().truncate(1);
    let order = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
    let o = format!("{base}/sales-orders/{}", order["id"].as_str().unwrap());
    b.ok("POST", &format!("{o}/status"), Some(json!({"status":"confirmed"}))).await;
    let dates = [(today() - Duration::days(35), "4"), (today() - Duration::days(1), "6")];
    for (day, q) in dates {
        b.ok(
            "POST",
            &format!("{o}/deliver"),
            Some(json!({"date":day.to_string(), "deliver":true,
            "lines":[{"line":0,"quantity":q}]})),
        )
        .await;
    }
    for (day, q) in dates {
        let doc = b.ok("POST", &format!("{o}/invoice"), None).await;
        let url = format!("{base}/invoices/{}", doc["invoice_id"].as_str().unwrap());
        let draft = b.ok("GET", &url, None).await;
        assert_eq!(draft["supply_date"], day.to_string());
        assert_eq!(draft["lines"][0]["quantity"], q);
        b.ok("POST", &format!("{url}/issue"), None).await;
    }
}

/// The advances asked on an order (AED 750 excluding VAT) come to its value at most, drafts included: 60% twice would be
/// tax invoices of 945 on an order of 787.50. What a credit note gave back can be asked again.
#[tokio::test]
async fn advances_of_an_order_stay_within_its_value() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let so = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(order_body(&oasis, &paper))).await);
    let deposit = format!("{base}/sales-orders/{so}/deposit");
    b.ok("POST", &format!("{base}/sales-orders/{so}/status"), Some(json!({ "status": "confirmed" }))).await;
    let refused = |r: &(StatusCode, Value), field: &str| {
        let got = (r.0, r.1["fields"][field].as_str());
        assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_order")), "{}", r.1);
    };
    let percent = |p: &str| Some(json!({ "percent": p }));
    // Pressed by two people at once: one draft of 450.
    let mut tab = b.clone();
    let (x, y) = tokio::join!(b.call("POST", &deposit, percent("60")), tab.call("POST", &deposit, percent("60")));
    let (first, lost) = if x.0 == StatusCode::CREATED { (x, y) } else { (y, x) };
    assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
    refused(&lost, "percent");
    refused(&b.call("POST", &deposit, Some(json!({ "amount": "300.01" }))).await, "amount");
    let rest = id(&b.ok("POST", &deposit, percent("40")).await);
    refused(&b.call("POST", &deposit, percent("1")).await, "percent");

    // Raised by hand on the draft: checked again on issue, against the issued ones.
    let first = id(&first.1);
    b.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
    let rest_path = format!("{base}/invoices/{rest}");
    let mut draft = b.ok("GET", &rest_path, None).await;
    draft["lines"][0]["unit_price"] = json!("300.01");
    draft = b.ok("PUT", &rest_path, Some(draft)).await;
    refused(&b.call("POST", &format!("{rest_path}/issue"), None).await, "lines.0.unit_price");
    draft["lines"][0]["unit_price"] = json!("300");
    b.ok("PUT", &rest_path, Some(draft)).await;
    let issued = b.ok("POST", &format!("{rest_path}/issue"), None).await;
    assert_eq!((dec(&issued["totals"]["tax_exclusive"]), dec(&issued["totals"]["tax_total"])), (d("300"), d("15")));

    // Credited, the first one's 60% is free again, and no more.
    let cn = id(&b.ok("POST", &format!("{base}/invoices/{first}/credit-note"), None).await);
    b.ok("POST", &format!("{base}/invoices/{cn}/issue"), None).await;
    refused(&b.call("POST", &deposit, percent("61")).await, "percent");
    b.ok("POST", &deposit, percent("60")).await;

    // Two halves of 100.01 are 50.01 and 50.00, not a fils over the order.
    let odd = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "lines": [{ "description": "Installation", "item_type": "S", "quantity": "1",
        "unit_code": "C62", "unit_price": "100.01", "tax_category": "S" }] });
    let odd = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(odd)).await);
    let mut nets = Vec::new();
    let mut room = Vec::new();
    for _ in 0..2 {
        room.push(dec(&b.ok("GET", &format!("{base}/sales-orders/{odd}"), None).await["advance_room"]));
        let half = id(&b.ok("POST", &format!("{base}/sales-orders/{odd}/deposit"), percent("50")).await);
        nets.push(dec(&b.ok("GET", &format!("{base}/invoices/{half}"), None).await["totals"]["tax_exclusive"]));
    }
    assert_eq!(nets, [d("50.01"), d("50.00")]);
    assert_eq!(room, [d("100.01"), d("50.00")], "what a preview of the next advance has to stay within");

    // An advance is in its order's currency: USD 1,000 would be AED 3,672.50 on an order of 1,000.
    let whole = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "lines": [{ "description": "Installation", "item_type": "S", "quantity": "1",
        "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let whole = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(whole)).await);
    let asked = b.ok("POST", &format!("{base}/sales-orders/{whole}/deposit"), Some(json!({ "amount": "1000" }))).await;
    let path = format!("{base}/invoices/{}", id(&asked));
    let mut draft = b.ok("GET", &path, None).await;
    (draft["currency"], draft["exchange_rate"]) = (json!("USD"), json!("3.6725"));
    let mut draft = b.ok("PUT", &path, Some(draft)).await;
    let (status, err) = b.call("POST", &format!("{path}/issue"), None).await;
    let got = (status, err["fields"]["currency"].as_str());
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("order_currency")), "{err}");
    (draft["currency"], draft["exchange_rate"]) = (json!("AED"), Value::Null);
    b.ok("PUT", &path, Some(draft)).await;
    assert_eq!(dec(&b.ok("POST", &format!("{path}/issue"), None).await["totals"]["tax_exclusive"]), d("1000"));
}

/// An invoice bills the deliveries that waited for it when it was issued. One recorded afterwards with an earlier date is
/// the next invoice's: it frees neither the delivery billed nor its serial number. Each note shows what is billed of it.
#[tokio::test]
async fn an_invoice_keeps_the_deliveries_it_billed() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let day = |n: i64| (today() - Duration::days(n)).to_string();
    let laptop = json!({ "name": "Laptop", "item_type": "G", "unit_code": "H87", "price": "3000", "hs_code": "847130",
                         "track_stock": true, "tracking": "serial" });
    let laptop = id(&b.ok("POST", &format!("{base}/items"), Some(laptop)).await);
    let receipt = json!({ "kind": "receipt", "date": day(30), "quantity": "2", "unit_cost": "2000",
                          "lots": [{ "lot": "X", "quantity": "1" }, { "lot": "Y", "quantity": "1" }] });
    b.ok("POST", &format!("{base}/items/{laptop}/movements"), Some(receipt)).await;
    let mut body = order_body(&oasis, &laptop);
    body["lines"].as_array_mut().unwrap().truncate(1);
    body["lines"][0]["description"] = json!("Laptop");
    body["lines"][0]["hs_code"] = json!("847130");
    body["lines"][0]["quantity"] = json!("2");
    body["lines"][0]["unit_price"] = json!("3000");
    let confirmed = async |b: &mut Browser, body: Value| {
        let so = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
        b.ok("POST", &format!("{base}/sales-orders/{so}/status"), Some(json!({ "status": "confirmed" }))).await;
        format!("{base}/sales-orders/{so}")
    };
    let deliver = async |b: &mut Browser, order: &str, ago: i64, quantity: &str, lots: Value| {
        let note =
            json!({ "date": day(ago), "deliver": true, "lines": [{ "line": 0, "quantity": quantity, "lots": lots }] });
        id(&b.ok("POST", &format!("{order}/deliver"), Some(note)).await)
    };
    let bill = async |b: &mut Browser, order: &str| {
        let draft = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
        b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await
    };
    let state = async |b: &mut Browser, note: &str| {
        let n = b.ok("GET", &format!("{base}/delivery-notes/{note}"), None).await;
        (n["invoiced"].as_str().unwrap().to_string(), dec(&n["lines"][0]["invoiced"]), n["deadline"].is_null())
    };
    let refused = async |b: &mut Browser, note: &str| {
        let (status, err) = b.call("POST", &format!("{base}/delivery-notes/{note}/cancel"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoiced")), "{err}");
    };

    let order = confirmed(&mut b, body).await;
    let x = deliver(&mut b, &order, 3, "1", json!([{ "lot": "X", "quantity": "1" }])).await;
    let first = bill(&mut b, &order).await;
    assert_eq!(first["lines"][0]["lots"][0]["lot"], "X");
    let y = deliver(&mut b, &order, 5, "1", json!([{ "lot": "Y", "quantity": "1" }])).await;
    refused(&mut b, &x).await;
    assert_eq!(state(&mut b, &x).await, ("full".into(), Decimal::ONE, true));
    assert_eq!(state(&mut b, &y).await, ("none".into(), Decimal::ZERO, false));
    let second = bill(&mut b, &order).await;
    assert_eq!(
        (second["supply_date"].as_str(), second["lines"][0]["lots"][0]["lot"].as_str()),
        (Some(&*day(5)), Some("Y"))
    );
    refused(&mut b, &y).await;

    // Six units and then four, six billed: all of the first note, nothing of the second.
    let order = confirmed(&mut b, order_body(&oasis, &paper)).await;
    let six = deliver(&mut b, &order, 4, "6", json!([])).await;
    let four = deliver(&mut b, &order, 2, "4", json!([])).await;
    bill(&mut b, &order).await;
    assert_eq!(state(&mut b, &six).await, ("full".into(), Decimal::from(6), true));
    assert_eq!(state(&mut b, &four).await, ("none".into(), Decimal::ZERO, false));
}

/// Cancelling an order names its draft invoices and deletes them with it when told to; one brought back from the trash
/// cannot be issued. An order with an issued advance is not cancelled.
#[tokio::test]
async fn a_cancelled_order_issues_no_advance() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    for confirm in [false, true] {
        let so = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(order_body(&oasis, &paper))).await);
        let order = format!("{base}/sales-orders/{so}");
        let status = format!("{order}/status");
        if confirm {
            b.ok("POST", &status, Some(json!({ "status": "confirmed" }))).await;
        }
        let dep = id(&b.ok("POST", &format!("{order}/deposit"), Some(json!({ "amount": "100" }))).await);
        let (code, err) = b.call("POST", &status, Some(json!({ "status": "cancelled" }))).await;
        assert_eq!((code, err["error"].as_str()), (StatusCode::CONFLICT, Some("open_drafts")), "{err}");
        assert!(err["message"].as_str().unwrap().contains("AED 105.00"), "names the draft: {err}");
        assert_eq!(b.ok("GET", &order, None).await["invoices"].as_array().unwrap().len(), 1);
        let agreed = |drafts: Value| json!({ "status": "cancelled", "delete_drafts": true, "drafts": drafts });
        for other in [json!([]), json!([so]), json!([dep, so])] {
            let (code, err) = b.call("POST", &status, Some(agreed(other))).await;
            assert_eq!((code, err["error"].as_str()), (StatusCode::CONFLICT, Some("record_changed")), "{err}");
        }
        let gone = b.ok("POST", &status, Some(agreed(json!([dep])))).await;
        assert_eq!((gone["status"].as_str(), gone["invoices"].as_array().unwrap().len()), (Some("cancelled"), 0));
        let (code, _) = b.call("GET", &format!("{base}/invoices/{dep}"), None).await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        b.ok("POST", &format!("{base}/trash/invoice/{dep}/restore"), None).await;
        let (code, err) = b.call("POST", &format!("{base}/invoices/{dep}/issue"), None).await;
        assert_eq!((code, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_cancelled")), "{err}");
    }
    let so = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(order_body(&oasis, &paper))).await);
    let order = format!("{base}/sales-orders/{so}");
    b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let dep = id(&b.ok("POST", &format!("{order}/deposit"), Some(json!({ "amount": "100" }))).await);
    b.ok("POST", &format!("{base}/invoices/{dep}/issue"), None).await;
    let cancel = json!({ "status": "cancelled", "delete_drafts": true });
    let (code, err) = b.call("POST", &format!("{order}/status"), Some(cancel)).await;
    assert_eq!((code, err["error"].as_str()), (StatusCode::CONFLICT, Some("status")), "{err}");
}

/// The certificates of a contract add up to it to the fils. Two units at 10.005 are 20.01: 10.01, then 10.00. Three at
/// 10.10 are 30.30 with VAT 1.52 (1.515): 0.51, 0.51 and 0.50, though 5% of each 10.10 is 0.51.
#[tokio::test]
async fn certificates_add_up_to_the_contract() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let mut last = String::new();
    for (units, price, vat, nets, taxes) in [
        ("2", "10.005", "1.00", vec!["10.01", "10.00"], vec!["0.50", "0.50"]),
        ("3", "10.10", "1.52", vec!["10.10", "10.10", "10.10"], vec!["0.51", "0.51", "0.50"]),
    ] {
        let body = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "lines": [{ "description": "Survey", "item_type": "S", "quantity": units,
            "unit_code": "C62", "unit_price": price, "tax_category": "S" }] });
        let so = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await;
        assert_eq!(dec(&so["totals"]["tax_total"]), d(vat));
        let order = format!("{base}/sales-orders/{}", id(&so));
        b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
        for (k, (net, tax)) in nets.iter().zip(&taxes).enumerate() {
            let done = json!({ "lines": [{ "line": 0, "quantity": (k + 1).to_string() }] });
            last = id(&b.ok("POST", &format!("{order}/invoice"), Some(done)).await);
            let draft = b.ok("GET", &format!("{base}/invoices/{last}"), None).await;
            assert_eq!(dec(&draft["totals"]["tax_exclusive"]), d(net), "the draft shows it");
            let issued = b.ok("POST", &format!("{base}/invoices/{last}/issue"), None).await;
            assert_eq!(
                (dec(&issued["totals"]["tax_exclusive"]), dec(&issued["totals"]["tax_total"])),
                (d(net), d(tax)),
                "{units} units, certificate {}",
                k + 1
            );
        }
        let done = b.ok("GET", &order, None).await;
        assert_eq!(done["invoiced"], "full");
        assert_eq!(
            (dec(&done["contract"]["certified"]), dec(&done["contract"]["to_bill"])),
            (dec(&so["totals"]["line_total"]), d("0"))
        );
    }
    // The e-invoice states the VAT issued, and a credit note gives back exactly that.
    let xml = b.call("GET", &format!("{base}/invoices/{last}/xml"), None).await.1;
    assert!(xml.as_str().unwrap().contains("<cbc:TaxAmount currencyID=\"AED\">0.50</cbc:TaxAmount>"), "{xml}");
    let note = id(&b.ok("POST", &format!("{base}/invoices/{last}/credit-note"), None).await);
    let note = b.ok("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    assert_eq!((dec(&note["totals"]["tax_exclusive"]), dec(&note["totals"]["tax_total"])), (d("10.10"), d("0.50")));
}

/// Works of 100,000: certified at 60%, then 10,000 of it credited, by the quantity or as an amount. 50% is billed, and
/// the rest of the contract is 50,000 with VAT of 2,500: the sales come to 100,000 and the VAT to 5,000.
#[tokio::test]
async fn what_a_credit_note_takes_off_a_certificate_is_billed_again() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    for (k, (quantity, price)) in [("0.1", "100000"), ("1", "10000")].into_iter().enumerate() {
        let body = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "lines": [{ "description": "Fit-out", "item_type": "S", "quantity": "1",
            "unit_code": "LS", "unit_price": "100000", "tax_category": "S" }] });
        let order = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
        let order = format!("{base}/sales-orders/{order}");
        b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
        let percent = |p: &str| Some(json!({ "percent": p }));
        let first = id(&b.ok("POST", &format!("{order}/invoice"), percent("60")).await);
        b.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
        let mut note = b.ok("POST", &format!("{base}/invoices/{first}/credit-note"), None).await;
        (note["lines"][0]["quantity"], note["lines"][0]["unit_price"]) = (json!(quantity), json!(price));
        let path = format!("{base}/invoices/{}", id(&note));
        b.ok("PUT", &path, Some(note)).await;
        let note = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!(dec(&note["totals"]["tax_exclusive"]), d("10000"));

        let shown = b.ok("GET", &order, None).await;
        let c = &shown["contract"];
        assert_eq!((dec(&c["certified"]), dec(&c["percent"]), dec(&c["to_bill"])), (d("50000"), d("50"), d("50000")));
        assert_eq!((dec(&shown["progress"][0]["invoiced"]), shown["to_invoice"].as_bool()), (d("0.5"), Some(true)));
        let (status, err) = b.call("POST", &format!("{order}/invoice"), percent("50")).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("nothing_to_invoice")), "{err}");
        let rest = id(&b.ok("POST", &format!("{order}/invoice"), percent("100")).await);
        let rest = b.ok("POST", &format!("{base}/invoices/{rest}/issue"), None).await;
        assert_eq!((dec(&rest["totals"]["tax_exclusive"]), dec(&rest["totals"]["tax_total"])), (d("50000"), d("2500")));
        let c = &rest["certificate"];
        assert_eq!((dec(&c["previous"]), dec(&c["to_date"]), c["number"].as_u64()), (d("50000"), d("100000"), Some(2)));
        let shown = b.ok("GET", &order, None).await;
        assert_eq!((dec(&shown["contract"]["to_bill"]), shown["invoiced"].as_str()), (d("0"), Some("full")));
        let (status, _) = b.call("POST", &format!("{order}/invoice"), percent("100")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (books, contracts) = (trial(&mut b, &base).await, Decimal::from(k as u64 + 1));
        assert_eq!(account(&books, "4000"), d("-100000") * contracts);
        assert_eq!(account(&books, "2100"), d("-5000") * contracts);
    }
}

/// Ten reams at 25 delivered and invoiced; the customer refuses the invoice for its order number. Credited for its price,
/// the delivery waits for an invoice again; the new one is taxed today, as the credit note was. Stock and cost of sales
/// moved once. The same with credit and re-issue. Reams that come back leave the order fulfilled.
#[tokio::test]
async fn a_credited_delivery_is_invoiced_again_without_moving_stock() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let mut body = order_body(&oasis, &paper);
    body["lines"].as_array_mut().unwrap().truncate(1);
    let order = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
    let order = format!("{base}/sales-orders/{order}");
    b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let left = today() - Duration::days(2);
    let note = json!({ "date": left.to_string(), "deliver": true });
    let note = id(&b.ok("POST", &format!("{order}/deliver"), Some(note)).await);
    let bill = async |b: &mut Browser| {
        let draft = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
        b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await
    };
    let credit = async |b: &mut Browser, invoice: &str, reason: &str| {
        let mut cn = b.ok("POST", &format!("{base}/invoices/{invoice}/credit-note"), None).await;
        cn["credit_note"]["reason_code"] = json!(reason);
        let path = format!("{base}/invoices/{}", id(&cn));
        b.ok("PUT", &path, Some(cn)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    };
    // On hand, cost of sales, sales; the order's invoicing and the units its delivery waits to be invoiced for.
    let state = async |b: &mut Browser| {
        let item = b.ok("GET", &format!("{base}/items/{paper}"), None).await;
        let books = trial(b, &base).await;
        let shown = b.ok("GET", &order, None).await;
        let report = b.ok("GET", &format!("{base}/sales-orders/report?view=uninvoiced"), None).await;
        let waits: Decimal = report["rows"].as_array().unwrap().iter().map(|r| dec(&r["quantity"])).sum();
        let whole = |v: Decimal| i64::try_from(v).unwrap();
        (
            [dec(&item["stock"]["on_hand"]), account(&books, "5000"), account(&books, "4000"), waits].map(whole),
            shown["invoiced"].as_str().unwrap().to_string(),
            shown["deadline"].as_str().map(str::to_string),
        )
    };
    let first = bill(&mut b).await;
    assert_eq!(first["supply_date"], left.to_string());
    let billed = ([90, 100, -250, 0], "full".to_string(), None);
    assert_eq!(state(&mut b).await, billed);
    credit(&mut b, &id(&first), "DL8.61.1.C").await;
    let due = (left + Duration::days(14)).to_string();
    assert_eq!(state(&mut b).await, ([90, 100, 0, 10], "none".to_string(), Some(due)));
    let second = bill(&mut b).await;
    assert_eq!(
        (second["supply_date"].is_null(), second["delivery"]["date"].as_str(), dec(&second["totals"]["tax_exclusive"])),
        (true, Some(&*left.to_string()), Decimal::from(250))
    );
    assert_eq!(state(&mut b).await, billed);
    let out = b.ok("POST", &format!("{base}/invoices/{}/reissue", id(&second)), Some(json!({}))).await;
    let third = b.ok("POST", &format!("{base}/invoices/{}/issue", id(&out["draft"])), None).await;
    assert_eq!(state(&mut b).await, billed);
    let (status, err) = b.call("POST", &format!("{base}/delivery-notes/{note}/cancel"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoiced")));
    credit(&mut b, &id(&third), "DL8.61.1.D").await;
    assert_eq!(state(&mut b).await, ([100, 0, 0, 0], "full".to_string(), None));
}

/// Serials X and Y of one delivery on an invoice each: once the first is credited, its new invoice names X again.
#[tokio::test]
async fn a_delivery_billed_again_names_its_own_serials() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let day = |n: i64| (today() - Duration::days(n)).to_string();
    let laptop = json!({ "name": "Laptop", "item_type": "G", "unit_code": "H87", "price": "3000", "hs_code": "847130",
                         "track_stock": true, "tracking": "serial" });
    let laptop = id(&b.ok("POST", &format!("{base}/items"), Some(laptop)).await);
    let both = json!([{ "lot": "X", "quantity": "1" }, { "lot": "Y", "quantity": "1" }]);
    let receipt = json!({ "kind": "receipt", "date": day(30), "quantity": "2", "unit_cost": "2000", "lots": both });
    b.ok("POST", &format!("{base}/items/{laptop}/movements"), Some(receipt)).await;
    let mut body = order_body(&oasis, &laptop);
    body["lines"].as_array_mut().unwrap().truncate(1);
    (body["lines"][0]["quantity"], body["lines"][0]["hs_code"]) = (json!("2"), json!("847130"));
    let order = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
    let order = format!("{base}/sales-orders/{order}");
    b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let note = json!({ "date": day(3), "deliver": true, "lines": [{ "line": 0, "quantity": "2", "lots": both }] });
    b.ok("POST", &format!("{order}/deliver"), Some(note)).await;
    let serials = |doc: &Value| -> Vec<String> {
        let lots = doc["lines"][0]["lots"].as_array().unwrap();
        lots.iter().map(|l| l["lot"].as_str().unwrap().to_string()).collect()
    };
    let mut sold = Vec::new();
    for lot in ["X", "Y"] {
        let path = format!("{base}/invoices/{}", id(&b.ok("POST", &format!("{order}/invoice"), None).await));
        let mut draft = b.ok("GET", &path, None).await;
        draft["lines"][0]["quantity"] = json!("1");
        b.ok("PUT", &path, Some(draft)).await;
        let issued = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!(serials(&issued), [lot], "{issued}");
        sold.push(path);
    }
    let note = id(&b.ok("POST", &format!("{}/credit-note", sold[0]), None).await);
    b.ok("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    let again = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
    let again = b.ok("POST", &format!("{base}/invoices/{again}/issue"), None).await;
    assert_eq!(serials(&again), ["X"], "{again}");
}

/// Serials X and Y on one invoice: Y comes back, X is credited at its price. The next invoice names X, the one the
/// customer has.
#[tokio::test]
async fn a_serial_that_came_back_is_not_billed_again() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let day = |n: i64| (today() - Duration::days(n)).to_string();
    let laptop = json!({ "name": "Laptop", "item_type": "G", "unit_code": "H87", "price": "3000", "hs_code": "847130",
                         "track_stock": true, "tracking": "serial" });
    let laptop = id(&b.ok("POST", &format!("{base}/items"), Some(laptop)).await);
    let both = json!([{ "lot": "X", "quantity": "1" }, { "lot": "Y", "quantity": "1" }]);
    let receipt = json!({ "kind": "receipt", "date": day(30), "quantity": "2", "unit_cost": "2000", "lots": both });
    b.ok("POST", &format!("{base}/items/{laptop}/movements"), Some(receipt)).await;
    let mut body = order_body(&oasis, &laptop);
    body["lines"].as_array_mut().unwrap().truncate(1);
    (body["lines"][0]["quantity"], body["lines"][0]["hs_code"]) = (json!("2"), json!("847130"));
    let order = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
    let order = format!("{base}/sales-orders/{order}");
    b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let note = json!({ "date": day(3), "deliver": true, "lines": [{ "line": 0, "quantity": "2", "lots": both }] });
    b.ok("POST", &format!("{order}/deliver"), Some(note)).await;
    let sale = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
    b.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    for (lot, reason) in [("Y", "DL8.61.1.D"), ("X", "DL8.61.1.C")] {
        let mut note = b.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await;
        note["credit_note"]["reason_code"] = json!(reason);
        (note["lines"][0]["quantity"], note["lines"][0]["lots"]) =
            (json!("1"), json!([{ "lot": lot, "quantity": "1" }]));
        let path = format!("{base}/invoices/{}", id(&note));
        b.ok("PUT", &path, Some(note)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    }
    let again = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
    let again = b.ok("POST", &format!("{base}/invoices/{again}/issue"), None).await;
    assert_eq!(
        (dec(&again["lines"][0]["quantity"]), again["lines"][0]["lots"][0]["lot"].as_str()),
        (1.into(), Some("X"))
    );
    assert_eq!(again["lines"][0]["lots"].as_array().unwrap().len(), 1, "{again}");
}

/// Three orders of 1,000 each. An advance of 400 deducted and the 600 asked credited: 600 are billed again and the
/// advance is used once. A retention of 100, the cap, and 200 of work credited: 200 are billed again, nothing more is
/// held. Certificates of 300, 300 and, once the first is credited, 700: the last is number 3.
#[tokio::test]
async fn after_a_credit_the_rest_is_billed_once_and_held_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let confirmed = async |b: &mut Browser, retention: Value| {
        let body = json!({ "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "retention": retention, "lines": [{ "description": "Fit-out", "item_type": "S",
            "quantity": "1", "unit_code": "LS", "unit_price": "1000", "tax_category": "S" }] });
        let order = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
        b.ok("POST", &format!("{base}/sales-orders/{order}/status"), Some(json!({ "status": "confirmed" }))).await;
        format!("{base}/sales-orders/{order}")
    };
    // An issued document of the order (`invoice`, `deposit`): with its net and VAT.
    let bill = async |b: &mut Browser, path: String, body: Option<Value>| {
        let draft = id(&b.ok("POST", &path, body).await);
        let doc = b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
        let figures = (dec(&doc["totals"]["tax_exclusive"]), dec(&doc["totals"]["tax_total"]));
        (doc, figures)
    };
    // Credits `amount` of the work alone.
    let credit = async |b: &mut Browser, invoice: &Value, amount: &str| {
        let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(invoice)), None).await;
        let mut line = note["lines"][0].clone();
        (line["quantity"], line["unit_price"]) = (json!("1"), json!(amount));
        note["lines"] = json!([line]);
        let path = format!("{base}/invoices/{}", id(&note));
        b.ok("PUT", &path, Some(note)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    };
    let contract = async |b: &mut Browser, order: &str| {
        let c = b.ok("GET", order, None).await["contract"].clone();
        ["to_bill", "retention_held", "advance_left"].map(|k| dec(&c[k]))
    };
    let zero = d("0");

    let order = confirmed(&mut b, Value::Null).await;
    bill(&mut b, format!("{order}/deposit"), Some(json!({ "amount": "400" }))).await;
    let (last, asked) = bill(&mut b, format!("{order}/invoice"), None).await;
    assert_eq!(asked, (d("600"), d("30")));
    credit(&mut b, &last, "600").await;
    assert_eq!(contract(&mut b, &order).await, [d("600"), zero, zero]);
    let (_, again) = bill(&mut b, format!("{order}/invoice"), None).await;
    assert_eq!(again, (d("600"), d("30")));
    assert_eq!(contract(&mut b, &order).await, [zero, zero, zero]);
    let books = trial(&mut b, &base).await;
    assert_eq!(["4000", "2100", "2400"].map(|c| account(&books, c)), [d("-1000"), d("-50"), zero]);

    let retention = json!({ "percent": "10", "cap": "100", "vat": "on_release" });
    let order = confirmed(&mut b, retention).await;
    let (all, asked) = bill(&mut b, format!("{order}/invoice"), None).await;
    assert_eq!(asked, (d("900"), d("45")));
    credit(&mut b, &all, "200").await;
    assert_eq!(contract(&mut b, &order).await, [d("200"), d("100"), zero]);
    let (_, again) = bill(&mut b, format!("{order}/invoice"), None).await;
    assert_eq!(again, (d("200"), d("10")));
    assert_eq!(contract(&mut b, &order).await, [zero, d("100"), zero]);
    let books = trial(&mut b, &base).await;
    assert_eq!(["4000", "2100", "1105"].map(|c| account(&books, c)), [d("-2000"), d("-95"), d("100")]);

    let order = confirmed(&mut b, Value::Null).await;
    let percent = |p: &str| Some(json!({ "percent": p }));
    let (first, _) = bill(&mut b, format!("{order}/invoice"), percent("30")).await;
    let (second, _) = bill(&mut b, format!("{order}/invoice"), percent("60")).await;
    credit(&mut b, &first, "300").await;
    let (last, asked) = bill(&mut b, format!("{order}/invoice"), percent("100")).await;
    assert_eq!(asked, (d("700"), d("35")));
    let c = &last["certificate"];
    assert_eq!((second["certificate"]["number"].as_u64(), c["number"].as_u64()), (Some(2), Some(3)));
    assert_eq!((dec(&c["previous"]), dec(&c["to_date"])), (d("300"), d("1000")));
}

/// A confirmed order of one service, its path.
async fn service_order(
    b: &mut Browser,
    base: &str,
    customer: &str,
    (quantity, price): (&str, &str),
    cap: Option<&str>,
) -> String {
    let retention = cap.map(|cap| json!({ "percent": "10", "cap": cap, "vat": "on_release" }));
    let body = json!({ "customer_id": customer, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "retention": retention, "lines": [{ "description": "Fit-out", "item_type": "S",
        "quantity": quantity, "unit_code": "LS", "unit_price": price, "tax_category": "S" }] });
    let order = b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/sales-orders/{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    format!("{base}/sales-orders/{order}")
}

/// Changes a draft (`with`) and issues it: its net and VAT.
async fn issue_with(b: &mut Browser, path: &str, with: impl Fn(&mut Value)) -> (Decimal, Decimal) {
    let mut draft = b.ok("GET", path, None).await;
    with(&mut draft);
    b.ok("PUT", path, Some(draft)).await;
    let doc = b.ok("POST", &format!("{path}/issue"), None).await;
    (dec(&doc["totals"]["tax_exclusive"]), dec(&doc["totals"]["tax_total"]))
}

/// Ten days at 100, invoiced and credited less 400: on the whole credit note or as 40% off its line, six days are billed
/// again. Each order ends with 1,000 of revenue (1,000 - 600 + 600) and 50 of VAT.
#[tokio::test]
async fn a_discount_on_a_credit_note_counts_however_it_is_written() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let net = |x: i64| (Decimal::from(x), Decimal::from(x) / Decimal::from(20));
    for whole in [true, false] {
        let order = service_order(&mut b, &base, &oasis, ("10", "100"), None).await;
        let sale = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
        b.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
        let note = id(&b.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await);
        let credited = issue_with(&mut b, &format!("{base}/invoices/{note}"), |n| {
            if whole {
                n["adjustments"] =
                    json!([{ "charge": false, "amount": "400", "reason": "Work kept", "tax_category": "S" }]);
            } else {
                n["lines"][0]["discount_percent"] = json!("40");
            }
        })
        .await;
        assert_eq!(credited, net(600));
        let again = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
        let again = b.ok("POST", &format!("{base}/invoices/{again}/issue"), None).await;
        assert_eq!(dec(&again["lines"][0]["quantity"]), Decimal::from(6), "{again}");
        assert_eq!((dec(&again["totals"]["tax_exclusive"]), dec(&again["totals"]["tax_total"])), net(600));
    }
    let books = trial(&mut b, &base).await;
    assert_eq!(["4000", "2100"].map(|c| account(&books, c)), [Decimal::from(-2000), Decimal::from(-100)]);
}

/// Orders of 2,000 with 10% retained, 100 at most. Half of it less a discount of 100 is billed at 800 and credited in full:
/// the invoice of all the work holds 100, not more, and is for 1,900. Certificates of 25% and 50% drafted together, the
/// first then raised to 35%, bill 1,200 of work and hold 100 between them, whichever is issued first.
#[tokio::test]
async fn the_cap_of_an_orders_retention_holds_whatever_became_of_its_drafts() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let draft = async |b: &mut Browser, path: String, body: Option<Value>| {
        let made = b.ok("POST", &path, body).await;
        format!("{base}/invoices/{}", made["id"].as_str().or(made["invoice_id"].as_str()).unwrap())
    };
    let percent = |p: &str| Some(json!({ "percent": p }));
    let order = service_order(&mut b, &base, &oasis, ("1", "2000"), Some("100")).await;
    let sale = draft(&mut b, format!("{order}/invoice"), percent("50")).await;
    let asked = issue_with(&mut b, &sale, |s| {
        s["adjustments"] = json!([{ "charge": false, "amount": "100", "reason": "Discount", "tax_category": "S" }]);
    })
    .await;
    assert_eq!(asked, (d("800"), d("40")));
    let note = draft(&mut b, format!("{sale}/credit-note"), None).await;
    assert_eq!(issue_with(&mut b, &note, |_| ()).await, (d("800"), d("40")));
    let all = draft(&mut b, format!("{order}/invoice"), None).await;
    assert_eq!(issue_with(&mut b, &all, |_| ()).await, (d("1900"), d("95")));

    for (first, nets) in [(0, [("630", "31.5"), ("470", "23.5")]), (1, [("650", "32.5"), ("450", "22.5")])] {
        let order = service_order(&mut b, &base, &oasis, ("1", "2000"), Some("100")).await;
        let mut drafts = Vec::new();
        for p in ["25", "50"] {
            drafts.push(draft(&mut b, format!("{order}/invoice"), percent(p)).await);
        }
        let mut raised = b.ok("GET", &drafts[0], None).await;
        raised["lines"][0]["quantity"] = json!("0.35");
        b.ok("PUT", &drafts[0], Some(raised)).await;
        for i in [first, 1 - first] {
            let doc = b.ok("POST", &format!("{}/issue", drafts[i]), None).await;
            let figures = (dec(&doc["totals"]["tax_exclusive"]), dec(&doc["totals"]["tax_total"]));
            assert_eq!(figures, (d(nets[i].0), d(nets[i].1)), "draft {i}, {first} issued first: {doc}");
        }
        let contract = b.ok("GET", &order, None).await["contract"].clone();
        assert_eq!(dec(&contract["retention_held"]), d("100"), "{contract}");
    }
}

/// Serials X and Y of one delivery. X is invoiced and Y drafted; X is credited before the draft is issued. The draft bills Y
/// on the day it was delivered, and the next invoice X on its own day.
#[tokio::test]
async fn a_draft_issued_after_a_credit_keeps_its_own_units() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let day = |n: i64| (today() - Duration::days(n)).to_string();
    let laptop = json!({ "name": "Laptop", "item_type": "G", "unit_code": "H87", "price": "3000", "hs_code": "847130",
                         "track_stock": true, "tracking": "serial" });
    let laptop = id(&b.ok("POST", &format!("{base}/items"), Some(laptop)).await);
    let both = json!([{ "lot": "X", "quantity": "1" }, { "lot": "Y", "quantity": "1" }]);
    let receipt = json!({ "kind": "receipt", "date": day(30), "quantity": "2", "unit_cost": "2000", "lots": both });
    b.ok("POST", &format!("{base}/items/{laptop}/movements"), Some(receipt)).await;
    let mut body = order_body(&oasis, &laptop);
    body["lines"].as_array_mut().unwrap().truncate(1);
    (body["lines"][0]["quantity"], body["lines"][0]["hs_code"]) = (json!("2"), json!("847130"));
    let order = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
    let order = format!("{base}/sales-orders/{order}");
    b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let note = json!({ "date": day(1), "deliver": true, "lines": [{ "line": 0, "quantity": "2", "lots": both }] });
    b.ok("POST", &format!("{order}/deliver"), Some(note)).await;
    let first = format!("{base}/invoices/{}", id(&b.ok("POST", &format!("{order}/invoice"), None).await));
    issue_with(&mut b, &first, |s| s["lines"][0]["quantity"] = json!("1")).await;
    let second = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
    let credit = id(&b.ok("POST", &format!("{first}/credit-note"), None).await);
    b.ok("POST", &format!("{base}/invoices/{credit}/issue"), None).await;
    let mut billed = Vec::new();
    let mut issue = async |b: &mut Browser, draft: String| {
        let doc = b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
        billed.push((doc["lines"][0]["lots"][0]["lot"].clone(), doc["supply_date"].clone()));
    };
    issue(&mut b, second).await;
    let third = id(&b.ok("POST", &format!("{order}/invoice"), None).await);
    issue(&mut b, third).await;
    assert_eq!(billed, [(json!("Y"), json!(day(1))), (json!("X"), Value::Null)]);
}

/// An invoice of ten delivered reams and two filters it took out of stock itself. One credit note cannot leave the reams
/// with the customer and bring the filters back, so it is not re-issued in one step. By hand: the reams credited for their
/// price, the filters as returned, both billed again. Stock and cost of sales (10 × 10 + 2 × 30) stay as they were.
#[tokio::test]
async fn delivered_goods_and_others_are_not_re_issued_together() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let id = |v: &Value| v["id"].as_str().or(v["invoice_id"].as_str()).unwrap().to_string();
    let filter = json!({ "name": "Filter", "item_type": "G", "unit_code": "H87", "price": "40", "hs_code": "842139",
                         "cost": "30", "track_stock": true });
    let filter = id(&b.ok("POST", &format!("{base}/items"), Some(filter)).await);
    let opening = json!({ "kind": "opening", "date": (today() - Duration::days(60)).to_string(), "quantity": "10",
                          "unit_cost": "30" });
    b.ok("POST", &format!("{base}/items/{filter}/movements"), Some(opening)).await;
    let filters = json!({ "description": "Filter", "item_type": "G", "hs_code": "842139", "quantity": "2", "unit_code": "H87",
                          "unit_price": "40", "tax_category": "S", "item_id": filter });
    let mut body = order_body(&oasis, &paper);
    body["lines"].as_array_mut().unwrap().truncate(1);
    let order = id(&b.ok("POST", &format!("{base}/sales-orders"), Some(body)).await);
    let order = format!("{base}/sales-orders/{order}");
    b.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    b.ok("POST", &format!("{order}/deliver"), Some(json!({ "deliver": true }))).await;
    let bill = async |b: &mut Browser| {
        let path = format!("{base}/invoices/{}", id(&b.ok("POST", &format!("{order}/invoice"), None).await));
        let mut draft = b.ok("GET", &path, None).await;
        draft["lines"].as_array_mut().unwrap().push(filters.clone());
        b.ok("PUT", &path, Some(draft)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
        path
    };
    let state = async |b: &mut Browser| {
        let mut out = Vec::new();
        for item in [&paper, &filter] {
            out.push(dec(&b.ok("GET", &format!("{base}/items/{item}"), None).await["stock"]["on_hand"]));
        }
        let books = trial(b, &base).await;
        out.extend([account(&books, "5000"), account(&books, "4000")]);
        out.into_iter().map(|v| i64::try_from(v).unwrap()).collect::<Vec<_>>()
    };
    let billed = [90, 8, 160, -330];
    let sale = bill(&mut b).await;
    assert_eq!(state(&mut b).await, billed);
    for reason in [json!({}), json!({ "reason_code": "DL8.61.1.B" })] {
        let (status, err) = b.call("POST", &format!("{sale}/reissue"), Some(reason)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("mixed_goods")), "{err}");
    }
    assert_eq!(state(&mut b).await, billed);
    for (line, reason) in [(0, "DL8.61.1.C"), (1, "DL8.61.1.A")] {
        let mut note = b.ok("POST", &format!("{sale}/credit-note"), None).await;
        note["credit_note"]["reason_code"] = json!(reason);
        note["lines"] = json!([note["lines"][line]]);
        let path = format!("{base}/invoices/{}", id(&note));
        b.ok("PUT", &path, Some(note)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    }
    assert_eq!(state(&mut b).await, [90, 10, 100, 0]);
    bill(&mut b).await;
    assert_eq!(state(&mut b).await, billed);
    // Goods the invoice took out itself leave again with its copy: the credit note has to bring them back.
    let direct = json!({ "kind": "invoice", "customer_id": oasis, "issue_date": today().to_string(), "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000", "lines": [filters] });
    let direct = id(&b.ok("POST", &format!("{base}/invoices"), Some(direct)).await);
    let direct = format!("{base}/invoices/{direct}");
    b.ok("POST", &format!("{direct}/issue"), None).await;
    let kept = json!({ "reason_code": "DL8.61.1.C" });
    let (status, err) = b.call("POST", &format!("{direct}/reissue"), Some(kept)).await;
    let got = (status, err["fields"]["reason_code"].as_str());
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "{err}");
}

/// Ten reams delivered while a list sold them at 20, invoiced after its last day: 200, not the catalogue's 250. Nor the 220
/// of the list the customer has since.
#[tokio::test]
async fn a_delivery_note_is_priced_on_its_own_day() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let Setup { ceo: mut b, base, oasis, paper, .. } = setup(url).await;
    let day = |n: i64| (today() - Duration::days(n)).to_string();
    let list = json!({ "name": "Trade", "currency": "AED", "valid_from": day(30), "valid_to": day(1),
                       "items": [{ "item_id": paper, "min_quantity": "10", "price": "20" }] });
    let list = b.ok("POST", &format!("{base}/price-lists"), Some(list)).await["id"].clone();
    let path = format!("{base}/customers/{oasis}");
    let mut buyer = b.ok("GET", &path, None).await;
    buyer["price_list_id"] = list;
    b.ok("PUT", &path, Some(buyer)).await;
    let note = json!({ "customer_id": oasis, "date": day(2), "lines": [{ "item_id": paper, "quantity": "10" }] });
    let note = b.ok("POST", &format!("{base}/delivery-notes"), Some(note)).await;
    let note = format!("{base}/delivery-notes/{}", note["id"].as_str().unwrap());
    b.ok("POST", &format!("{note}/deliver"), Some(json!({}))).await;
    let next = json!({ "name": "Trade, next", "currency": "AED", "items": [{ "item_id": paper, "price": "22" }] });
    let next = b.ok("POST", &format!("{base}/price-lists"), Some(next)).await["id"].clone();
    let mut buyer = b.ok("GET", &path, None).await;
    buyer["price_list_id"] = next;
    b.ok("PUT", &path, Some(buyer)).await;
    let shown = b.ok("GET", &note, None).await;
    assert_eq!(dec(&shown["lines"][0]["unit_price"]), Decimal::from(20), "{shown}");
    let draft = b.ok("POST", &format!("{note}/invoice"), None).await["invoice_id"].clone();
    let draft = b.ok("GET", &format!("{base}/invoices/{}", draft.as_str().unwrap()), None).await;
    assert_eq!(
        (dec(&draft["lines"][0]["unit_price"]), dec(&draft["totals"]["tax_exclusive"]), draft["supply_date"].as_str()),
        (Decimal::from(20), Decimal::from(200), Some(&*day(2)))
    );
}
