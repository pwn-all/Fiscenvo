//! Point of sale (docs/POS.md): a cashier sells catalogue items through the invoice engine (simplified tax
//! invoices to the walk-in customer, full ones to a business), split tenders with change, refunds as credit
//! notes, cash in and out, and closing with the counted cash: stock, the ledger and the Z report follow.
//! `DATABASE_URL_TEST=postgres://… cargo test --test pos` (skipped when unset).
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};

#[tokio::test]
async fn till_sells_refunds_and_closes_through_the_books() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos-{run}@falcon.ae"), pw).await;
    let profile = json!({ "legal_name": "Falcon Coffee LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let pos = format!("{base}/pos");

    // --- Catalogue: two stocked goods and a zero-rated one --------------------------------------------
    let item = |name: &str, price: &str, cat: &str, barcode: &str| {
        json!({ "name": name, "item_type": "G", "hs_code": "09012100", "unit_code": "H87", "price": price,
                "currency": "AED", "tax_category": cat, "track_stock": true, "category": "Coffee", "barcode": barcode })
    };
    let mut ids = Vec::new();
    for body in [
        item("Beans 1 kg", "40", "S", "6291234567890"),
        item("Mug", "20", "S", "6291234567891"),
        item("Export pack", "10", "Z", "SHOP-7"),
    ] {
        let it = ceo.ok("POST", &format!("{base}/items"), Some(body)).await;
        assert_eq!(it["category"], "Coffee");
        let id = it["id"].as_str().unwrap().to_string();
        let opening = json!({ "kind": "opening", "date": "2026-01-01", "quantity": "10", "unit_cost": "25" });
        ceo.ok("POST", &format!("{base}/items/{id}/movements"), Some(opening)).await;
        ids.push(id);
    }
    let [beans, mug, export] = <[String; 3]>::try_from(ids).unwrap();
    let found = ceo.ok("GET", &format!("{base}/items?q=6291234567891"), None).await;
    assert_eq!(found[0]["id"], mug.as_str(), "the barcode finds the item");

    // --- A cashier: sells, nothing else --------------------------------------------------------------
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("till-{run}@falcon.ae"), "role": "cashier" })),
        )
        .await;
    let mut till = Browser::new(&app);
    till.register("Tariq", &format!("till-{run}@falcon.ae"), pw).await;
    till.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let st = till.ok("GET", &pos, None).await;
    assert_eq!((st["session"].clone(), st["can_refund"].clone()), (Value::Null, json!(false)));
    assert_eq!(st["max_discount"], "0");
    let walk_in_sale = |lines: Value, payments: Value| json!({ "lines": lines, "payments": payments });
    let one = |id: &str, qty: &str| json!([{ "item_id": id, "quantity": qty }]);
    let (status, body) = till
        .call(
            "POST",
            &format!("{pos}/sales"),
            Some(walk_in_sale(one(&mug, "1"), json!([{ "method": "cash", "amount": "21" }]))),
        )
        .await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("no_open_session")));
    let draft = json!({ "kind": "invoice", "customer_id": cid, "issue_date": "2027-01-05", "lines": [] });
    assert_eq!(till.call("POST", &format!("{base}/invoices"), Some(draft)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        till.call("PUT", &format!("{pos}/settings"), Some(json!({ "prefix": "T-" }))).await.0,
        StatusCode::FORBIDDEN
    );

    let session =
        till.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "200", "register": "Till 1" }))).await;
    let sid = session["id"].as_str().unwrap().to_string();
    assert_eq!((session["number"].as_i64(), session["status"].as_str()), (Some(1), Some("open")));
    let (status, body) = till.call("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0" }))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("session_open")));

    // Discounts: none for cashiers until the owner allows some.
    let discounted = json!([{ "item_id": beans, "quantity": "2", "discount_percent": "5" }]);
    let (status, body) = till
        .call(
            "POST",
            &format!("{pos}/sales"),
            Some(walk_in_sale(discounted.clone(), json!([{ "method": "cash", "amount": "100" }]))),
        )
        .await;
    assert_eq!(
        (status, body["fields"]["lines.0.discount_percent"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("discount_limit"))
    );
    let (status, body) = ceo.call("PUT", &format!("{pos}/settings"), Some(json!({ "prefix": "INV-" }))).await;
    assert_eq!((status, body["fields"]["prefix"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("taken")));
    let settings = json!({ "prefix": "POS-", "cashier_max_discount": "10", "cashier_refunds": true });
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings)).await;
    assert_eq!(till.ok("GET", &pos, None).await["can_refund"], true);

    // --- Sale 1, walk-in (B2C): 2 × 40 − 5% = 76 + mug 20 → 96 + 4.80 VAT; 10 zero-rated: 110.80 -------
    let lines = json!([
        { "item_id": beans, "quantity": "2", "discount_percent": "5" },
        { "item_id": mug, "quantity": "1" },
        { "item_id": export, "quantity": "1" },
    ]);
    let r1 = till
        .ok("POST", &format!("{pos}/sales"), Some(walk_in_sale(lines, json!([{ "method": "cash", "amount": "120" }]))))
        .await;
    let d1 = &r1["document"];
    assert_eq!(
        (d1["number"].as_str(), d1["status"].as_str(), d1["b2c"].as_bool()),
        (Some("POS-00001"), Some("issued"), Some(true))
    );
    assert_eq!(
        (d1["totals"]["tax_total"].as_str(), d1["totals"]["tax_inclusive"].as_str()),
        (Some("4.80"), Some("110.80"))
    );
    assert_eq!(d1["payment_status"], "paid");
    assert_eq!((r1["change"].as_str(), r1["tenders"][0]["amount"].as_str()), (Some("9.20"), Some("110.80")));
    assert_eq!(d1["seller"]["trn"], "100123456700003", "the receipt carries the seller as issued");
    assert_eq!(d1["lines"][0]["unit_price"], "40", "catalogue price, never the request's");
    let sale1 = d1["id"].as_str().unwrap().to_string();

    // --- Sale 2, split tender: 3 mugs = 63.00; card 40 + cash 30 → 7.00 change -------------------------
    let r2 = till
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(walk_in_sale(
                one(&mug, "3"),
                json!([{ "method": "card", "amount": "40" }, { "method": "cash", "amount": "30" }]),
            )),
        )
        .await;
    assert_eq!(r2["document"]["number"], "POS-00002");
    assert_eq!(r2["change"], "7.00");
    let tenders: Vec<(&str, &str)> = r2["tenders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["method"].as_str().unwrap(), t["amount"].as_str().unwrap()))
        .collect();
    assert_eq!(tenders, vec![("card", "40.00"), ("cash", "23.00")]);
    let (status, body) = till
        .call(
            "POST",
            &format!("{pos}/sales"),
            Some(walk_in_sale(one(&mug, "1"), json!([{ "method": "card", "amount": "22" }]))),
        )
        .await;
    assert_eq!(
        (status, body["fields"]["payments"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "no change on a card"
    );
    let (status, body) = till
        .call(
            "POST",
            &format!("{pos}/sales"),
            Some(walk_in_sale(one(&mug, "1"), json!([{ "method": "cash", "amount": "20" }]))),
        )
        .await;
    assert_eq!((status, body["fields"]["payments"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("insufficient")));

    // --- Sale 3, a business buyer: a full tax invoice (an e-invoice), paid by card: 21.00 ---------------
    let firm = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Omar (sole trader)", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r3 = till
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "customer_id": firm, "lines": one(&mug, "1"), "payments": [{ "method": "card", "amount": "21" }] })),
        )
        .await;
    assert_eq!((r3["document"]["number"].as_str(), r3["document"]["b2c"].as_bool()), (Some("POS-00003"), Some(false)));
    assert_eq!(r3["document"]["payment_means"], "48");
    let list = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    assert_eq!(list.as_array().unwrap().len(), 3, "failed attempts left no drafts behind");

    // --- Stock moved through the invoices ------------------------------------------------------------
    let on_hand = |v: &Value| v["stock"]["on_hand"].as_str().unwrap().to_string();
    assert_eq!(on_hand(&ceo.ok("GET", &format!("{base}/items/{beans}"), None).await), "8");
    assert_eq!(on_hand(&ceo.ok("GET", &format!("{base}/items/{mug}"), None).await), "5");

    // --- Refund one bag of beans from sale 1 in cash: 40 − 5% = 38 + 1.90 VAT ---------------------------
    let refund = |line: usize, qty: &str| json!({ "lines": [{ "line": line, "quantity": qty }], "method": "cash" });
    let back = till.ok("POST", &format!("{pos}/sales/{sale1}/refund"), Some(refund(0, "1"))).await;
    let cn = &back["document"];
    assert_eq!(
        (cn["kind"].as_str(), cn["number"].as_str(), cn["b2c"].as_bool()),
        (Some("credit_note"), Some("CN-00001"), Some(true))
    );
    assert_eq!(cn["credit_note"]["original_number"], "POS-00001");
    assert_eq!(
        (cn["credit_note"]["reason_code"].as_str(), cn["totals"]["tax_inclusive"].as_str()),
        (Some("DL8.61.1.D"), Some("39.90"))
    );
    assert_eq!(back["refund_of"], sale1.as_str());
    let (status, body) = till.call("POST", &format!("{pos}/sales/{sale1}/refund"), Some(refund(0, "2"))).await;
    assert_eq!(
        (status, body["fields"]["lines.0.quantity"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "one bag left"
    );
    let receipt = till.ok("GET", &format!("{pos}/sales/{sale1}"), None).await;
    assert_eq!(
        (receipt["returned"][0].as_str(), receipt["refunds"][0]["number"].as_str()),
        (Some("1"), Some("CN-00001"))
    );
    assert_eq!(on_hand(&ceo.ok("GET", &format!("{base}/items/{beans}"), None).await), "9");

    // --- Cash in and out; the cashier cannot touch someone else's drawer ---------------------------------
    let mv = |kind: &str, amount: &str, reason: &str| json!({ "kind": kind, "amount": amount, "reason": reason });
    till.ok("POST", &format!("{pos}/sessions/{sid}/cash"), Some(mv("in", "50", "Change from the safe"))).await;
    till.ok("POST", &format!("{pos}/sessions/{sid}/cash"), Some(mv("out", "30", "Bank deposit"))).await;
    let owner_session = ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0" }))).await;
    assert_eq!(owner_session["number"], 2);
    let other = owner_session["id"].as_str().unwrap();
    assert_eq!(
        till.call("POST", &format!("{pos}/sessions/{other}/close"), Some(json!({ "counted": "0" }))).await.0,
        StatusCode::FORBIDDEN
    );

    // --- X figures, then closing 0.50 short --------------------------------------------------------------
    // Cash: 200 float + 50 in − 30 out + 110.80 + 23.00 sales − 39.90 refunded = 313.90.
    let x = till.ok("GET", &pos, None).await["session"]["report"].clone();
    assert_eq!(x["expected_cash"], "313.90");
    let closed = till.ok("POST", &format!("{pos}/sessions/{sid}/close"), Some(json!({ "counted": "313.40" }))).await;
    let z = &closed["report"];
    assert_eq!(closed["status"], "closed");
    assert_eq!((z["sales"].as_u64(), z["refunds"].as_u64()), (Some(3), Some(1)));
    assert_eq!(
        (z["gross_sales"].as_str(), z["refunded"].as_str(), z["net_sales"].as_str()),
        (Some("194.80"), Some("39.90"), Some("154.90"))
    );
    let tender = |m: &str| z["tenders"].as_array().unwrap().iter().find(|t| t["method"] == m).unwrap().clone();
    assert_eq!((tender("cash")["sales"].as_str(), tender("cash")["refunds"].as_str()), (Some("133.80"), Some("39.90")));
    assert_eq!(tender("card")["sales"], "61.00");
    // Standard rate: 96 + 60 + 20 − 38 = 138 taxable, 4.80 + 3 + 1 − 1.90 = 6.90 VAT; zero rate: 10.
    let vat: Vec<(&str, &str, &str)> = z["vat"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["category"].as_str().unwrap(), v["taxable"].as_str().unwrap(), v["tax"].as_str().unwrap()))
        .collect();
    assert_eq!(vat, vec![("S", "138.00", "6.90"), ("Z", "10.00", "0.00")]);
    assert_eq!((z["discounts"].as_str(), z["difference"].as_str()), (Some("2.00"), Some("-0.50")));
    let (status, pdf) = till.call("GET", &format!("{pos}/sessions/{sid}/report"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(pdf.as_str().unwrap().starts_with("%PDF"), "the Z report is a PDF");
    let (status, body) = till
        .call(
            "POST",
            &format!("{pos}/sales"),
            Some(walk_in_sale(one(&mug, "1"), json!([{ "method": "cash", "amount": "21" }]))),
        )
        .await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("no_open_session")));
    let sessions = ceo.ok("GET", &format!("{pos}/sessions"), None).await;
    assert_eq!((sessions[1]["number"].as_i64(), sessions[1]["difference"].as_str()), (Some(1), Some("-0.50")));

    // --- The books: every document through the existing paths, the shortfall to cash over and short -------
    let accounts = ceo.ok("GET", &format!("{base}/ledger/accounts"), None).await;
    let bal = |code: &str| {
        accounts.as_array().unwrap().iter().find(|a| a["code"] == code).unwrap()["balance"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // Cash: 133.80 received − 39.90 refunded − 0.50 short; the float and cash in/out move no books.
    assert_eq!(bal("1000"), "93.40");
    assert_eq!(bal("1010"), "61.00", "card takings go to the bank");
    assert_eq!(bal("1100"), "0.00", "every receipt is paid");
    assert_eq!(bal("2100"), "6.90");
    assert_eq!(bal("4000"), "148.00");
    assert_eq!(bal("7350"), "0.50");
    // Cost of sales at 25 a unit: beans 2 − 1 returned, 5 mugs, 1 export pack = 7 units.
    assert_eq!(bal("5000"), "175.00");

    // --- Refunds from the owner's own drawer; only POS sales are refunded at the till -----------------------
    let back = ceo
        .ok("POST", &format!("{pos}/sales/{}/refund", r3["document"]["id"].as_str().unwrap()), Some(refund(0, "1")))
        .await;
    assert_eq!(
        (back["document"]["number"].as_str(), back["document"]["b2c"].as_bool()),
        (Some("CN-00002"), Some(false))
    );
    let office = json!({ "kind": "invoice", "customer_id": firm, "issue_date": "2026-12-01", "payment_means": "10",
                         "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "HUR",
                                     "unit_price": "100", "tax_category": "S" }] });
    let office = ceo.ok("POST", &format!("{base}/invoices"), Some(office)).await["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{office}/issue"), None).await;
    assert_eq!(issued["number"], "INV-00001", "the office series is untouched by the till");
    let (status, body) = ceo.call("POST", &format!("{pos}/sales/{office}/refund"), Some(refund(0, "1"))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("not_refundable")));
}
