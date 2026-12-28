//! Point of sale (docs/POS.md): a cashier sells catalogue items through the invoice engine (simplified tax
//! invoices to the walk-in customer, full ones to a business), split tenders with change, refunds as credit
//! notes, cash in and out, and closing with the counted cash: stock, the ledger and the Z report follow.
//! `DATABASE_URL_TEST=postgres://… cargo test --test pos` (skipped when unset).
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};

#[test]
fn loyalty_expiry_stays_with_each_award() {
    use fiscenvo::pos::{PointsEvent, points};
    use rust_decimal::Decimal;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let issued = time::macros::date!(2026 - 01 - 31);
    let award = |months: Option<u32>| -> PointsEvent {
        serde_json::from_value(json!({"id":uuid::Uuid::now_v7(),"date":issued,"earned":"100",
                "redeemed":"0","value":"0.05","terms":{"expiry_months":months}}))
        .unwrap()
    };
    let feb = time::macros::date!(2026 - 02 - 28);
    let paid = [award(Some(1))];
    assert_eq!(points(&paid, None, feb.previous_day().unwrap()).0, d("100"));
    assert_eq!(points(&paid, None, feb), (Decimal::ZERO, vec![(feb, d("100"), d("0.05"))]));
    assert_eq!(points(&[award(None)], Some(1), feb).0, d("100"), "no expiry promised");
}

#[tokio::test]
async fn till_sells_refunds_and_closes_through_the_books() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    // A cashier sees no books: every company route but the till's (and the app shell's) is closed.
    for path in [
        "/dashboard",
        "/invoices",
        "/customers",
        "/items",
        "/stock",
        "/ledger/accounts",
        "/ledger/journals",
        "/reports/vat",
        "/custom-reports",
        "/payroll/runs",
        "/employees",
        "/expenses",
        "/documents",
        "/bank/accounts",
        "/members",
        "/tokens",
        "/chats",
        "/audit",
        "/einvoicing",
        "/sales/settings",
        // The other role below viewer has its own routes (feat/claims): expense claims are not a cashier's.
        "/claims",
        "/claims/count",
    ] {
        let (status, _) = till.call("GET", &format!("{base}{path}"), None).await;
        assert!([StatusCode::FORBIDDEN, StatusCode::NOT_FOUND].contains(&status), "cashier reached {path}: {status}");
    }
    let (status, _) = till.call("POST", &format!("{base}/chats"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no assistant either");
    let (status, _) = till.call("POST", &format!("{base}/tokens"), Some(json!({ "name": "x", "scope": "read" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no API token");
    let shell = till.ok("GET", &base, None).await;
    assert_eq!(shell["role"], "cashier", "the app shell still knows the company");
    // The till's catalogue: prices, barcodes, categories and what is on hand; never cost.
    let shelf = till.ok("GET", &format!("{pos}/items"), None).await;
    let beans_row = shelf.as_array().unwrap().iter().find(|i| i["id"] == beans.as_str()).unwrap().clone();
    assert_eq!((beans_row["on_hand"].as_str(), beans_row["barcode"].as_str()), (Some("10"), Some("6291234567890")));
    assert!(beans_row.get("cost").is_none() && beans_row.get("stock").is_none(), "{beans_row}");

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

    // A completed till sale issues even when every sales draft requires approval.
    ceo.ok(
        "PUT",
        &format!("{base}/approvals/settings"),
        Some(json!({"invoices":{"enabled":true}, "credit_notes":{"enabled":true}})),
    )
    .await;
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
        (Some("POS-1-0001"), Some("issued"), Some(true))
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
    let hooks = format!("{base}/webhooks");
    let subscription = json!({
        "url":"http://127.0.0.1:9/hook",
        "events":["invoice.paid","payment.recorded","invoice.partially_paid"]
    });
    let hook = ceo.ok("POST", &hooks, Some(subscription)).await;
    let rule = json!({"name":"Paid in full","object":"invoice","event":"paid",
        "actions":[{"kind":"task","text":"Send receipt"}]});
    ceo.ok("POST", &format!("{base}/automation-rules"), Some(rule)).await;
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
    assert_eq!(r2["document"]["number"], "POS-1-0002");
    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE type='payment.recorded'), \
         count(DISTINCT data->>'payment_id') FILTER (WHERE type='payment.recorded'), \
         count(*) FILTER (WHERE type='invoice.paid'), count(*) FILTER (WHERE type='invoice.partially_paid'), \
         (SELECT count(*) FROM automation_events WHERE company_id=$1::uuid AND record_id::text=$2 AND event='paid') \
         FROM webhook_events WHERE company_id=$1::uuid AND data->>'id'=$2",
    )
    .bind(&cid)
    .bind(r2["document"]["id"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    ceo.ok("DELETE", &format!("{hooks}/{}", hook["endpoint"]["id"].as_str().unwrap()), None).await;
    assert_eq!(counts, (2, 2, 1, 0, 1), "one payment per tender, one paid invoice, one rule event");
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
            Some(json!({ "kind": "individual", "name": "Omar (sole trader)", "trn": "100765432100003", "credit_hold": true,
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    // On credit hold with credit control on: a sale paid at the till takes no credit, so it goes through
    // (docs/STATEMENTS.md "Credit control").
    let credit = |mode: &str| json!({ "credit": { "mode": mode } });
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(credit("block"))).await;
    let r3 = till
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "customer_id": firm, "lines": one(&mug, "1"), "payments": [{ "method": "card", "amount": "21" }] })),
        )
        .await;
    ceo.ok("PUT", &format!("{base}/sales/settings"), Some(credit("off"))).await;
    assert_eq!((r3["document"]["number"].as_str(), r3["document"]["b2c"].as_bool()), (Some("POS-1-0003"), Some(false)));
    assert_eq!(r3["document"]["payment_means"], "54", "a card sale: credit card, the UAE list has no bank card");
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
    assert_eq!(cn["credit_note"]["original_number"], "POS-1-0001");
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
    let receipt = till.ok("GET", &format!("{pos}/sales?number=pos-1-0001"), None).await;
    assert_eq!(receipt["document"]["id"], sale1.as_str(), "found by its number, for a refund");
    // A buyer is picked by search, with nothing but a name and a TRN.
    let found = till.ok("GET", &format!("{pos}/customers?q=omar"), None).await;
    assert_eq!(
        found,
        json!([{ "id": firm, "name": "Omar (sole trader)", "trn": "100765432100003", "consumer": false }])
    );
    assert_eq!(till.ok("GET", &format!("{pos}/customers?q=o"), None).await, json!([]), "search only");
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
    assert_eq!(till.ok("GET", &format!("{pos}/sessions"), None).await.as_array().unwrap().len(), 1, "its own only");
    assert_eq!(ceo.ok("GET", &format!("{pos}/sessions"), None).await.as_array().unwrap().len(), 2);
    assert_eq!(till.call("GET", &format!("{pos}/sessions/{other}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(till.call("GET", &format!("{pos}/sessions/{other}/report"), None).await.0, StatusCode::NOT_FOUND);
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

/// Currencies at the till, goods without HS codes for consumers, exempt items, and offline sales sent later
/// in the register's own series.
#[tokio::test]
async fn currencies_offline_sales_and_simplified_invoice_rules() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos2-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Dates LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));

    // --- Goods without an HS code; an exempt item needs its reason ------------------------------------
    let dates = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Dates box", "item_type": "G", "unit_code": "H87",
            "price": "40", "currency": "AED", "tax_category": "S", "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let opening = json!({ "kind": "opening", "date": "2026-01-01", "quantity": "10", "unit_cost": "20" });
    ceo.ok("POST", &format!("{base}/items/{dates}/movements"), Some(opening)).await;
    let ticket = json!({ "name": "Bus ticket", "item_type": "S", "unit_code": "C62", "price": "10", "currency": "AED",
                         "tax_category": "E" });
    let (status, body) = ceo.call("POST", &format!("{base}/items"), Some(ticket.clone())).await;
    assert_eq!(
        (status, body["fields"]["exemption_code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let mut ticket = ticket;
    ticket["exemption_code"] = json!("DL8.46.4");
    let ticket = ceo.ok("POST", &format!("{base}/items"), Some(ticket)).await["id"].as_str().unwrap().to_string();

    let session = ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "100", "device": "dev-A" }))).await;
    let sid = session["id"].as_str().unwrap().to_string();
    assert_eq!((session["series"].as_str(), session["next_receipt"].as_u64()), (Some("POS-1-"), Some(1)));
    let cash = |amount: &str| json!([{ "method": "cash", "amount": amount }]);
    let sale = |lines: Value, payments: Value| json!({ "lines": lines, "payments": payments, "device": "dev-A" });

    // A consumer: no HS code needed, the exempt line carries its reason. 40 + 2 VAT + 10 exempt = 52.
    let r = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(sale(
                json!([{ "item_id": dates, "quantity": "1" },
                                                              { "item_id": ticket, "quantity": "1" }]),
                cash("52"),
            )),
        )
        .await;
    let d = &r["document"];
    assert_eq!(
        (d["number"].as_str(), d["b2c"].as_bool(), d["totals"]["tax_inclusive"].as_str()),
        (Some("POS-1-0001"), Some(true), Some("52.00"))
    );
    assert_eq!(d["lines"][1]["exemption_code"], "DL8.46.4");
    // A business buyer: an e-invoice, so PINT AE's HS code is required, and the number goes back.
    let firm = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Omar", "trn": "100765432100003",
            "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut b2b = sale(json!([{ "item_id": dates, "quantity": "1" }]), cash("42"));
    b2b["customer_id"] = json!(firm);
    // From the company's go-live on (docs/E-INVOICING.md).
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(b2b)).await;
    assert_eq!(
        (status, body["fields"]["lines.0.hs_code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let (status, body) = ceo
        .call(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "lines": [{ "item_id": dates, "quantity": "1" }],
        "payments": [{ "method": "cash", "amount": "42" }], "device": "dev-B" })),
        )
        .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("other_device")),
        "one device per register"
    );

    // --- Currencies: the day's rate; a stale one is refused ------------------------------------------
    let today = fiscenvo::invoices::today().to_string();
    let settings = json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": false,
        "currencies": [{ "code": "usd", "rate": "3.6725", "date": today }, { "code": "EUR", "rate": "4.0", "date": "2020-01-01" }] });
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings)).await;
    let mut eur = sale(json!([{ "item_id": dates, "quantity": "1" }]), cash("20"));
    eur["currency"] = json!("EUR");
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(eur)).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("rate_outdated")));
    // A USD receipt: AED 40 → USD 10.8918; 10.89 + 0.54 VAT = 11.43, VAT AED 1.98 (0.54 × 3.6725).
    let mut usd = sale(json!([{ "item_id": dates, "quantity": "1" }]), cash("20"));
    usd["currency"] = json!("USD");
    let r = ceo.ok("POST", &format!("{pos}/sales"), Some(usd)).await;
    let d = &r["document"];
    assert_eq!(
        (d["number"].as_str(), d["currency"].as_str(), d["exchange_rate"].as_str()),
        (Some("POS-1-0002"), Some("USD"), Some("3.6725"))
    );
    assert_eq!(
        (d["totals"]["tax_inclusive"].as_str(), d["totals"]["tax_total_aed"].as_str()),
        (Some("11.43"), Some("1.98"))
    );
    assert_eq!(r["change"], "8.57");
    // Dollars for an AED receipt: USD 20 = AED 73.45, AED 31.45 back.
    let r = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(sale(
                json!([{ "item_id": dates, "quantity": "1" }]),
                json!([{ "method": "cash", "amount": "20", "currency": "USD" }]),
            )),
        )
        .await;
    assert_eq!(
        (r["document"]["currency"].as_str(), r["change"].as_str(), r["foreign"][0]["value"].as_str()),
        (Some("AED"), Some("31.45"), Some("73.45"))
    );

    // --- Offline: the till's own numbers, in order, at the prices it charged ---------------------------
    let sold_at = fiscenvo::rfc3339(time::OffsetDateTime::now_utc() - time::Duration::seconds(60));
    let offline = |seq: u32, device: &str| {
        json!({ "lines": [{ "item_id": dates, "quantity": "1", "unit_price": "40" }, { "item_id": dates, "quantity": "1", "unit_price": "38" }],
                "payments": [{ "method": "cash", "amount": "100" }], "device": device, "offline": { "seq": seq, "sold_at": sold_at },
                "client_id": format!("00000000-0000-4000-8000-00000000000{seq}") })
    };
    let mut anonymous = offline(4, "dev-A");
    anonymous.as_object_mut().unwrap().remove("client_id");
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(anonymous)).await;
    assert_eq!((status, body["fields"]["client_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let mut bare = offline(4, "dev-A");
    bare.as_object_mut().unwrap().remove("device");
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(bare)).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("other_device")),
        "the device must say so"
    );
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(offline(5, "dev-A"))).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("out_of_order")),
        "the register's next is 4"
    );
    let r = ceo.ok("POST", &format!("{pos}/sales"), Some(offline(4, "dev-A"))).await;
    assert_eq!(
        (r["document"]["number"].as_str(), r["offline"].as_bool(), r["sold_at"].as_str()),
        (Some("POS-1-0004"), Some(true), Some(sold_at.as_str()))
    );
    assert_eq!(r["document"]["issued_at"].as_str(), Some(sold_at.as_str()), "issued when it was sold (its IssueTime)");
    assert_eq!(
        (r["document"]["totals"]["tax_inclusive"].as_str(), r["conflicts"].as_array().unwrap().len()),
        (Some("81.90"), 1),
        "sold at 38 while the catalogue says 40"
    );
    let again = ceo.ok("POST", &format!("{pos}/sales"), Some(offline(4, "dev-A"))).await;
    assert_eq!(again["document"]["id"], r["document"]["id"], "a retried sync answers with the same receipt");
    // Another sale under a number already used is no retry: it is refused, not taken for synced.
    let mut stale = offline(4, "dev-A");
    stale["client_id"] = json!("00000000-0000-4000-8000-0000000000aa");
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(stale)).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("number_taken")));
    let mut moved = offline(5, "dev-A");
    moved["client_id"] = json!("00000000-0000-4000-8000-000000000004");
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(moved)).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("sale_conflict")), "sale 4 sent as 5");

    // A sale whose issue stopped after it took its number (a restart) is issued when sent again.
    let mut cut = offline(5, "dev-A");
    cut["lines"] = json!([{ "item_id": dates, "quantity": "1", "unit_price": "40" }]);
    cut["payments"] = json!([{ "method": "cash", "amount": "42" }]);
    let five = ceo.ok("POST", &format!("{pos}/sales"), Some(cut.clone())).await;
    let five_id = five["document"]["id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE invoices SET status = 'draft', number = NULL WHERE id = $1::uuid")
        .bind(&five_id)
        .execute(&db)
        .await
        .unwrap();
    let resumed = ceo.ok("POST", &format!("{pos}/sales"), Some(cut)).await;
    assert_eq!(
        (resumed["document"]["id"].as_str(), resumed["document"]["number"].as_str()),
        (Some(five_id.as_str()), Some("POS-1-0005"))
    );

    // A refused offline sale a manager drops: its number is voided on the server, so the next ones go through.
    let mut refused = offline(6, "dev-A");
    refused["lines"][0]["discount_percent"] = json!("101");
    let (status, _) = ceo.call("POST", &format!("{pos}/sales"), Some(refused)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(offline(7, "dev-A"))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("out_of_order")));
    for (seq, code) in [(7, "out_of_order"), (5, "number_taken")] {
        let (status, body) = ceo
            .call("POST", &format!("{pos}/sessions/{sid}/void"), Some(json!({ "seq": seq, "reason": "Refused" })))
            .await;
        assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some(code)), "only the next number");
    }
    let voided = ceo
        .ok("POST", &format!("{pos}/sessions/{sid}/void"), Some(json!({ "seq": 6, "reason": "Refused at sync" })))
        .await;
    assert_eq!(voided["number"], "POS-1-0006");
    let mut seven = offline(7, "dev-A");
    seven["lines"] = json!([{ "item_id": dates, "quantity": "1", "unit_price": "40" }]);
    seven["payments"] = json!([{ "method": "cash", "amount": "42" }]);
    assert_eq!(ceo.ok("POST", &format!("{pos}/sales"), Some(seven)).await["document"]["number"], "POS-1-0007");
    let mut b2b_offline = offline(8, "dev-A");
    b2b_offline["customer_id"] = json!(firm);
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(b2b_offline)).await;
    assert_eq!(
        (status, body["fields"]["customer_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "a business buyer needs the network"
    );

    // --- Closing counts every currency ------------------------------------------------------------------
    // AED: 100 + 52 + (42 − 73.45) + 81.90 + 42 + 42 = 286.45; USD: 11.43 + 20 = 31.43.
    let (status, body) =
        ceo.call("POST", &format!("{pos}/sessions/{sid}/close"), Some(json!({ "counted": "286.45" }))).await;
    assert_eq!(
        (status, body["fields"]["counted_foreign.USD"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let closed = ceo
        .ok(
            "POST",
            &format!("{pos}/sessions/{sid}/close"),
            Some(json!({ "counted": "286.45", "counted_foreign": [{ "currency": "USD", "amount": "31.43" }] })),
        )
        .await;
    let z = &closed["report"];
    assert_eq!(
        (z["difference"].as_str(), z["offline"].as_u64(), z["conflicts"].as_u64()),
        (Some("0.00"), Some(3), Some(1))
    );
    assert_eq!(z["voided"], json!(["POS-1-0006"]));
    let usd_sales =
        z["by_currency"].as_array().unwrap().iter().find(|c| c["currency"] == "USD").unwrap()["gross_sales"].clone();
    assert_eq!(usd_sales, "11.43");
    let (status, pdf) = ceo.call("GET", &format!("{pos}/sessions/{sid}/report"), None).await;
    assert!(status.is_success() && pdf.as_str().unwrap().starts_with("%PDF"));
    // Stock: 10 − 1 − 1 − 1 − 2 − 1 − 1 = 3.
    let item = ceo.ok("GET", &format!("{base}/items/{dates}"), None).await;
    assert_eq!(item["stock"]["on_hand"], "3");
}

#[tokio::test]
async fn registers_sell_and_take_returns_at_their_location() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos3-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Coffee LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let (pos, stock) = (format!("{base}/pos"), format!("{base}/stock"));
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let mall = ceo.ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Mall kiosk" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let beans = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Beans 1 kg", "item_type": "G", "unit_code": "H87", "price": "40", "currency": "AED",
                         "tax_category": "S", "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    for loc in [&main, &mall] {
        let receipt =
            json!({ "kind": "receipt", "date": "2026-01-01", "quantity": "10", "unit_cost": "25", "location_id": loc });
        ceo.ok("POST", &format!("{base}/items/{beans}/movements"), Some(receipt)).await;
    }
    let at = |item: &Value, loc: &str| item["stock"]["locations"][loc].as_str().unwrap_or("0").to_string();

    // --- Registers: set up by an admin, each on an active location -----------------------------------
    let settings = |registers: Value| json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": false, "registers": registers });
    let (status, body) = ceo
        .call(
            "PUT",
            &format!("{pos}/settings"),
            Some(settings(json!([{ "name": "Front", "location_id": uuid::Uuid::now_v7() }, { "name": " front " }]))),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (body["fields"]["registers.0.location_id"].as_str(), body["fields"]["registers.1.name"].as_str()),
        (Some("invalid"), Some("duplicate"))
    );
    let saved = ceo
        .ok(
            "PUT",
            &format!("{pos}/settings"),
            Some(settings(json!([{ "name": "Front", "location_id": mall }, { "name": "Back" }]))),
        )
        .await;
    assert_eq!(saved["settings"]["registers"][0]["location_id"], mall.as_str());
    // Once there are registers, a session opens on one of them.
    let (status, body) = ceo.call("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0" }))).await;
    assert_eq!((status, body["fields"]["register"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let (status, body) =
        ceo.call("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "register": "Side" }))).await;
    assert_eq!((status, body["fields"]["register"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let session = ceo
        .ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "register": " front", "device": "d1" })))
        .await;
    assert_eq!(
        (session["register"].as_str(), session["location_id"].as_str(), session["location"].as_str()),
        (Some("Front"), Some(mall.as_str()), Some("Mall kiosk"))
    );
    let sid = session["id"].as_str().unwrap().to_string();

    // --- A sale leaves the register's location, its refund comes back to it, an offline sale too ------
    let sale = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "lines": [{ "item_id": beans, "quantity": "3" }], "payments": [{ "method": "cash", "amount": "126" }],
                         "device": "d1" })),
        )
        .await;
    assert_eq!(sale["document"]["location_id"], mall.as_str());
    let item = ceo.ok("GET", &format!("{base}/items/{beans}"), None).await;
    assert_eq!((at(&item, &mall), at(&item, &main)), ("7".into(), "10".into()), "{item}");
    let sale_id = sale["document"]["id"].as_str().unwrap();
    let refund = ceo
        .ok(
            "POST",
            &format!("{pos}/sales/{sale_id}/refund"),
            Some(json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "cash" })),
        )
        .await;
    assert_eq!(refund["document"]["location_id"], mall.as_str());
    let sold_at = fiscenvo::rfc3339(time::OffsetDateTime::now_utc());
    ceo.ok(
        "POST",
        &format!("{pos}/sales"),
        Some(json!({ "lines": [{ "item_id": beans, "quantity": "2", "unit_price": "40" }],
                     "payments": [{ "method": "cash", "amount": "84" }], "device": "d1",
                     "offline": { "seq": 2, "sold_at": sold_at }, "client_id": "00000000-0000-4000-8000-000000000002" })),
    )
    .await;
    let item = ceo.ok("GET", &format!("{base}/items/{beans}"), None).await;
    assert_eq!((at(&item, &mall), at(&item, &main)), ("6".into(), "10".into()), "7 + 1 returned − 2 offline");
    ceo.ok("POST", &format!("{pos}/sessions/{sid}/close"), Some(json!({ "counted": "168" }))).await;

    // --- A register in a designated zone: the excise stamp rule still holds at the till ---------------
    let excise = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                         "activities": ["importer", "warehouse_keeper"] });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(excise)).await;
    let zone = ceo
        .ok(
            "POST",
            &format!("{stock}/locations"),
            Some(json!({ "name": "Jebel Ali bonded", "designated_zone": "DZ-0001" })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cigs = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Falcon Gold 20s", "item_type": "G", "unit_code": "H87", "price": "30", "currency": "AED",
                         "tax_category": "S", "track_stock": true,
                         "excise": { "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let import = json!({ "kind": "receipt", "date": "2026-10-04", "quantity": "50", "unit_cost": "6",
                         "excise": "import", "location_id": zone });
    ceo.ok("POST", &format!("{base}/items/{cigs}/movements"), Some(import)).await;
    ceo.ok(
        "PUT",
        &format!("{pos}/settings"),
        Some(settings(json!([{ "name": "Front", "location_id": mall }, { "name": "Duty free", "location_id": zone }]))),
    )
    .await;
    let session =
        ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "register": "Duty free" }))).await;
    assert_eq!(session["location_id"], zone.as_str());
    let (status, body) = ceo
        .call(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "lines": [{ "item_id": cigs, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "31.50" }] })),
        )
        .await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("stamps_missing")), "{body}");
    let range = json!({ "item_id": cigs, "first": "AE000000001", "last": "AE000000010", "date": "2026-10-05" });
    ceo.ok("POST", &format!("{base}/excise/stamps"), Some(range)).await;
    let sale = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "lines": [{ "item_id": cigs, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "31.50" }] })),
        )
        .await;
    assert_eq!(sale["document"]["location_id"], zone.as_str(), "released from the zone");
    let item = ceo.ok("GET", &format!("{base}/items/{cigs}"), None).await;
    assert_eq!(at(&item, &zone), "49");

    // --- The sale's location archived since: its goods come back to the refunding register's -------------
    ceo.ok("PUT", &format!("{stock}/locations/{mall}"), Some(json!({ "name": "Mall kiosk", "archived": true }))).await;
    let refund = ceo
        .ok(
            "POST",
            &format!("{pos}/sales/{sale_id}/refund"),
            Some(json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "cash" })),
        )
        .await;
    assert_eq!(refund["document"]["location_id"], zone.as_str());
}

/// Refunds of a sale add up to it exactly: VAT is worked out per document, so two one-unit refunds of a
/// two-unit sale at AED 0.10 would otherwise pay back 0.22 for 0.21 taken.
#[tokio::test]
async fn refunds_add_up_to_the_sale_they_return() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos4-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Sweets LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));
    let item = json!({ "name": "Toffee", "item_type": "S", "unit_code": "C62", "price": "0.10", "currency": "AED",
                       "tax_category": "S" });
    let toffee = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0" }))).await;
    let sale = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "lines": [{ "item_id": toffee, "quantity": "2" }],
            "payments": [{ "method": "cash", "amount": "0.21" }] })),
        )
        .await;
    assert_eq!(sale["document"]["totals"]["tax_inclusive"], "0.21");
    let sid = sale["document"]["id"].as_str().unwrap().to_string();
    let one =
        |preview: bool| json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "cash", "preview": preview });
    let preview = ceo.ok("POST", &format!("{pos}/sales/{sid}/refund"), Some(one(true))).await;
    assert_eq!(preview["total"], "0.09", "the rounding goes to the last refund");
    assert!(
        ceo.ok("GET", &format!("{pos}/sales/{sid}"), None).await["refunds"].as_array().unwrap().is_empty(),
        "nothing kept"
    );
    let mut first = one(false);
    first["client_id"] = json!("00000000-0000-4000-8000-0000000000b1");
    let recorded = ceo.ok("POST", &format!("{pos}/sales/{sid}/refund"), Some(first.clone())).await;
    // A restart left that refund's credit note before it was issued: a preview naming it changes nothing.
    let cn = recorded["document"]["id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE invoices SET status = 'draft', number = NULL WHERE id = $1::uuid")
        .bind(&cn)
        .execute(&db)
        .await
        .unwrap();
    let mut peek = first.clone();
    peek["preview"] = json!(true);
    let (status, _) = ceo.call("POST", &format!("{pos}/sales/{sid}/refund"), Some(peek)).await;
    assert!(status.is_success() || status == StatusCode::UNPROCESSABLE_ENTITY, "{status}");
    let state: String =
        sqlx::query_scalar("SELECT status FROM invoices WHERE id = $1::uuid").bind(&cn).fetch_one(&db).await.unwrap();
    assert_eq!(state, "draft", "a preview never issues a refund");
    // The recording sent again (its answer lost) replays it.
    let first = ceo.ok("POST", &format!("{pos}/sales/{sid}/refund"), Some(first)).await;
    assert_eq!(
        (first["document"]["id"].as_str(), first["document"]["status"].as_str()),
        (Some(cn.as_str()), Some("issued"))
    );
    let second = ceo.ok("POST", &format!("{pos}/sales/{sid}/refund"), Some(one(false))).await;
    let t = |r: &Value, k: &str| r["document"]["totals"][k].as_str().unwrap().to_string();
    assert_eq!((t(&first, "tax_inclusive"), t(&second, "tax_inclusive")), ("0.09".into(), "0.12".into()));
    assert_eq!(
        (t(&first, "tax_total"), t(&second, "tax_total")),
        ("0.00".into(), "0.01".into()),
        "VAT 0.01 back, as taken"
    );
    assert_eq!(
        (first["tenders"][0]["amount"].as_str(), second["tenders"][0]["amount"].as_str()),
        (Some("0.09"), Some("0.12"))
    );
}

/// Foreign cash and other currencies at the drawer: change given in dirhams against foreign cash leaves the AED
/// drawer even when a card paid the sale; a card-only sale in another currency opens no drawer; foreign cash
/// takes a fresh rate; an offline sale sent later keeps its own day's rate (Decree-Law Art. 69).
#[tokio::test]
async fn foreign_cash_drawers_and_sale_day_rates() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos5-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Gifts LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));
    let item = |name: &str, price: &str, currency: &str| json!({ "name": name, "item_type": "S", "unit_code": "C62", "price": price, "currency": currency, "tax_category": "S" });
    let gift = ceo.ok("POST", &format!("{base}/items"), Some(item("Gift card", "100", "AED"))).await["id"].clone();
    let tour = ceo.ok("POST", &format!("{base}/items"), Some(item("Tour", "10", "USD"))).await["id"].clone();
    let today = fiscenvo::invoices::today();
    let yesterday = (today - time::Duration::days(1)).to_string();
    let settings = |rate: &str, date: &str| {
        json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": false,
                "currencies": [{ "code": "USD", "rate": rate, "date": date }, { "code": "EUR", "rate": "4.0", "date": "2020-01-01" }] })
    };
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings("3.6700", &yesterday))).await;
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings("3.6725", &today.to_string()))).await;

    // --- A card-only sale in dollars: nothing to count in dollars at closing ------------------------------
    let s1 = ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "100" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "currency": "USD", "lines": [{ "item_id": tour, "quantity": "1" }],
            "payments": [{ "method": "card", "amount": "10.50" }] })),
        )
        .await;
    assert_eq!(
        (r["document"]["currency"].as_str(), r["document"]["exchange_rate"].as_str()),
        (Some("USD"), Some("3.6725"))
    );
    let current = ceo.ok("GET", &format!("{pos}/sessions/{s1}"), None).await;
    assert_eq!(current["documents"][0]["currency"], "USD", "recent receipt and refund are in dollars");
    assert_eq!(current["documents"][0]["total"], "10.50");
    let closed = ceo.ok("POST", &format!("{pos}/sessions/{s1}/close"), Some(json!({ "counted": "100" }))).await;
    assert_eq!(closed["report"]["difference"], "0.00");

    // --- Card for the sale, dollars exchanged: the change leaves the AED drawer ----------------------------
    let s2 = ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "100" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let eur = json!({ "lines": [{ "item_id": gift, "quantity": "1" }],
                      "payments": [{ "method": "cash", "amount": "50", "currency": "EUR" }, { "method": "card", "amount": "105" }] });
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(eur)).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("rate_outdated")),
        "a stale rate for foreign cash"
    );
    let r = ceo
        .ok("POST", &format!("{pos}/sales"), Some(json!({ "lines": [{ "item_id": gift, "quantity": "1" }],
            "payments": [{ "method": "card", "amount": "105" }, { "method": "cash", "amount": "20", "currency": "USD" }] })))
        .await;
    assert_eq!(r["change"], "73.45");
    // 100 float − 73.45 change = 26.55 dirhams; 20 dollars.
    let (status, body) =
        ceo.call("POST", &format!("{pos}/sessions/{s2}/close"), Some(json!({ "counted": "26.55" }))).await;
    assert_eq!(
        (status, body["fields"]["counted_foreign.USD"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );

    // --- An offline sale of yesterday, sent today, keeps yesterday's rate ------------------------------------
    sqlx::query("UPDATE pos_sessions SET opened_at = now() - interval '2 days' WHERE id = $1::uuid")
        .bind(&s2)
        .execute(&db)
        .await
        .unwrap();
    let sold_at = fiscenvo::rfc3339(time::OffsetDateTime::now_utc() - time::Duration::days(1));
    let offline = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "currency": "USD", "lines": [{ "item_id": tour, "quantity": "1", "unit_price": "10" }],
            "payments": [{ "method": "cash", "amount": "10.50" }], "client_id": "00000000-0000-4000-8000-0000000000f1",
            "offline": { "seq": 2, "sold_at": sold_at } })),
        )
        .await;
    assert_eq!(
        (offline["document"]["issue_date"].as_str(), offline["document"]["exchange_rate"].as_str()),
        (Some(yesterday.as_str()), Some("3.6700"))
    );
    let closed = ceo
        .ok(
            "POST",
            &format!("{pos}/sessions/{s2}/close"),
            Some(json!({ "counted": "26.55", "counted_foreign": [{ "currency": "USD", "amount": "30.50" }] })),
        )
        .await;
    assert_eq!(closed["report"]["difference"], "0.00", "no false shortage");
}

/// Without the network the till sells as the server would: it has the price list's quantity breaks and the limits a sale is
/// refused for, and the receipt it prints keeps its exchange rate. EUR 30 taken at 4.00 against AED 105 gave 15 back; the
/// day's 4.10 entered meanwhile would have given 18 and left the drawer 3 short of the books.
#[tokio::test]
async fn without_the_network_the_till_sells_as_the_server_does() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos9-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Oils LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));
    let item = json!({ "name": "Olive oil", "item_type": "S", "unit_code": "C62", "price": "100", "currency": "AED",
        "tax_category": "S" });
    let oil = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let today = fiscenvo::invoices::today().to_string();
    let breaks = json!({ "name": "Shop", "valid_from": today,
        "items": [{ "item_id": oil, "min_quantity": "10", "price": "90" }] });
    let list = ceo.ok("POST", &format!("{base}/price-lists"), Some(breaks)).await["id"].as_str().unwrap().to_string();
    let settings = |rate: &str| {
        json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": false, "price_list_id": list,
                "currencies": [{ "code": "EUR", "rate": rate, "date": today }] })
    };
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings("4.00"))).await;
    let session = ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "100", "device": "d" }))).await;
    let sid = session["id"].as_str().unwrap().to_string();

    // --- What the till keeps to sell from ------------------------------------------------------------------
    let till = ceo.ok("GET", &format!("{pos}/items"), None).await;
    assert_eq!((till[0]["price"].as_str(), till[0]["catalogue_price"].as_str()), (Some("100"), Some("100")));
    assert_eq!(
        till[0]["list"],
        json!({ "currency": "AED", "valid_from": today, "valid_to": null,
                "prices": [{ "min_quantity": "10", "price": "90" }] })
    );
    let state = ceo.ok("GET", &pos, None).await;
    assert_eq!((state["tourist_refunds"].as_bool(), state["cash_limit"].is_null()), (Some(false), true));
    ceo.ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "dpms", "enabled_on": today }))).await;
    assert_eq!(ceo.ok("GET", &pos, None).await["cash_limit"], "55000");

    // --- The rate changes while the till is without the network ----------------------------------------------
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings("4.10"))).await;
    let offline = |seq: u32, quantity: &str, price: &str, payment: Value, rate: &str| {
        json!({ "lines": [{ "item_id": oil, "quantity": quantity, "unit_price": price }], "payments": [payment],
                "device": "d", "rates": { "EUR": rate },
                "offline": { "seq": seq, "sold_at": fiscenvo::rfc3339(time::OffsetDateTime::now_utc()) },
                "client_id": format!("00000000-0000-4000-8000-0000000009{seq:02}") })
    };
    let euros = json!({ "method": "cash", "amount": "30", "currency": "EUR" });
    // 30 × 4.00 = 120 against 105: 15 back, as printed.
    let r = ceo.ok("POST", &format!("{pos}/sales"), Some(offline(1, "1", "100", euros.clone(), "4.00"))).await;
    assert_eq!((r["change"].as_str(), r["foreign"][0]["value"].as_str()), (Some("15.00"), Some("120.00")));
    assert_eq!(r["conflicts"], json!(["EUR: taken at 4.00, the day's rate is 4.10"]));
    // A rate nobody entered is not taken from the till: 30 × 4.10 = 123, 18 back.
    let r = ceo.ok("POST", &format!("{pos}/sales"), Some(offline(2, "1", "100", euros.clone(), "5"))).await;
    assert_eq!((r["change"].as_str(), r["conflicts"].clone()), (Some("18.00"), json!([])));
    // Ten at the break: 900 and 45 of VAT, no difference to the catalogue.
    let dirhams = json!({ "method": "cash", "amount": "945" });
    let r = ceo.ok("POST", &format!("{pos}/sales"), Some(offline(3, "10", "90", dirhams, "4.00"))).await;
    assert_eq!(
        (r["document"]["totals"]["tax_inclusive"].as_str(), r["change"].as_str()),
        (Some("945.00"), Some("0.00"))
    );
    assert_eq!(r["conflicts"], json!([]));
    // A receipt in euros states its VAT at the printed rate: 100 / 4.00 = 25, VAT 1.25 = AED 5.00.
    let mut eur = offline(4, "1", "25", json!({ "method": "cash", "amount": "26.25" }), "4.00");
    eur["currency"] = json!("EUR");
    let r = ceo.ok("POST", &format!("{pos}/sales"), Some(eur)).await;
    let d = &r["document"];
    assert_eq!((d["exchange_rate"].as_str(), d["totals"]["tax_total_aed"].as_str()), (Some("4.00"), Some("5.00")));
    assert_eq!(r["conflicts"], json!(["EUR: taken at 4.00, the day's rate is 4.10"]));

    // --- Online the change on the screen is what is booked, or the price is asked for again ------------------
    let online = |rate: &str| {
        json!({ "lines": [{ "item_id": oil, "quantity": "1" }], "payments": [euros], "device": "d",
                "rates": { "EUR": rate } })
    };
    let (status, body) = ceo.call("POST", &format!("{pos}/sales"), Some(online("4.00"))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("quote_changed")));
    assert_eq!(ceo.ok("POST", &format!("{pos}/sales"), Some(online("4.10"))).await["change"], "18.00");

    // The drawer: 100 − 15 − 18 + 945 − 18 = 994 dirhams; 30 × 3 + 26.25 = 116.25 euros.
    let counted = json!({ "counted": "994", "counted_foreign": [{ "currency": "EUR", "amount": "116.25" }] });
    let closed = ceo.ok("POST", &format!("{pos}/sessions/{sid}/close"), Some(counted)).await;
    let z = &closed["report"];
    assert_eq!((z["difference"].as_str(), z["conflicts"].as_u64()), (Some("0.00"), Some(2)));
}

/// Tea at 100 sells at 90 from the register's list of -10%. Its price goes up to 120 while the till is without the
/// network: the sale it made at 90 is taken, though the list now makes 108 of it; one below 90 is not.
#[tokio::test]
async fn an_item_dearer_since_does_not_stop_the_offline_sales_at_its_list_price() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos-dearer-{run}@falcon.ae"), pw).await;
    let profile = json!({ "legal_name": "Falcon Tea LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"].clone();
    let base = format!("/api/companies/{}", company.as_str().unwrap());
    let pos = format!("{base}/pos");
    let tea = json!({ "name": "Tea", "item_type": "S", "unit_code": "C62", "price": "100", "currency": "AED",
        "tax_category": "S" });
    let mut tea = ceo.ok("POST", &format!("{base}/items"), Some(tea)).await;
    let item = tea["id"].clone();
    let list = json!({ "name": "Shop", "currency": "AED", "percent": "-10", "items": [] });
    let list = ceo.ok("POST", &format!("{base}/price-lists"), Some(list)).await["id"].clone();
    let settings =
        json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": false, "price_list_id": list });
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings)).await;
    let email = format!("till-dearer-{run}@falcon.ae");
    let invite = json!({ "email": email, "role": "cashier" });
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(invite)).await;
    let mut till = Browser::new(&app);
    till.register("Tariq", &email, pw).await;
    till.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    till.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "device": "t9" }))).await;
    tea["price"] = json!("120");
    ceo.ok("PUT", &format!("{base}/items/{}", item.as_str().unwrap()), Some(tea)).await;
    let offline = |seq: u32, price: &str| {
        json!({ "lines": [{ "item_id": item, "quantity": "1", "unit_price": price }],
                "payments": [{ "method": "cash", "amount": "100" }], "device": "t9",
                "offline": { "seq": seq, "sold_at": fiscenvo::rfc3339(time::OffsetDateTime::now_utc()) },
                "client_id": format!("00000000-0000-4000-8000-00000000110{seq}") })
    };
    let (status, err) = till.call("POST", &format!("{pos}/sales"), Some(offline(1, "89.99"))).await;
    let got = (status, err["fields"]["lines.0.unit_price"].as_str());
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("discount_limit")), "{err}");
    let sold = till.ok("POST", &format!("{pos}/sales"), Some(offline(1, "90"))).await;
    assert_eq!(sold["document"]["totals"]["tax_inclusive"], "94.50");
    assert_eq!(sold["conflicts"], json!(["Tea: sold at 90, catalogue now 108"]));
    // Priced in dollars since, at a till without a rate for them: the receipts of the day still come in, at a price it had.
    let path = format!("{base}/items/{}", item.as_str().unwrap());
    let mut usd = ceo.ok("GET", &path, None).await;
    (usd["price"], usd["currency"]) = (json!("30"), json!("USD"));
    ceo.ok("PUT", &path, Some(usd)).await;
    let (status, err) = till.call("POST", &format!("{pos}/sales"), Some(offline(2, "89.99"))).await;
    let got = (status, err["fields"]["lines.0.unit_price"].as_str());
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("discount_limit")), "{err}");
    for seq in [2, 3] {
        let sold = till.ok("POST", &format!("{pos}/sales"), Some(offline(seq, "90"))).await;
        assert_eq!(sold["document"]["totals"]["tax_inclusive"], "94.50");
        assert_eq!(sold["conflicts"], json!(["Tea: sold at 90, catalogue now USD 30"]));
    }
}

/// What a cashier may not do through the back door: an "offline" sale priced below any price the item had in
/// the session (beyond the discount limit), a till payment removed from the invoice alone; and a sale whose
/// issue commits while the register closes is counted, never also listed as void.
#[tokio::test]
async fn offline_prices_till_payments_and_closing_during_an_issue() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pos5-{run}@falcon.ae"), pw).await;
    let profile = json!({ "legal_name": "Falcon Tea LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));
    let item = |name: &str| json!({ "name": name, "item_type": "S", "unit_code": "C62", "price": "40", "currency": "AED", "tax_category": "S" });
    let tea = ceo.ok("POST", &format!("{base}/items"), Some(item("Tea"))).await["id"].as_str().unwrap().to_string();
    let old = ceo.ok("POST", &format!("{base}/items"), Some(item("Old blend"))).await;
    let old_id = old["id"].as_str().unwrap().to_string();
    let mut archived = old.clone();
    archived["archived"] = json!(true);
    ceo.ok("PUT", &format!("{base}/items/{old_id}"), Some(archived)).await;
    let settings = json!({ "prefix": "POS-", "cashier_max_discount": "10", "cashier_refunds": false });
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings)).await;
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("till5-{run}@falcon.ae"), "role": "cashier" })),
        )
        .await;
    let mut till = Browser::new(&app);
    till.register("Tariq", &format!("till5-{run}@falcon.ae"), pw).await;
    till.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let session = till.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "device": "t5" }))).await;
    let sid = session["id"].as_str().unwrap().to_string();
    let offline = |seq: u32, item: &str, price: &str| {
        json!({ "lines": [{ "item_id": item, "quantity": "1", "unit_price": price }],
                "payments": [{ "method": "cash", "amount": "100" }], "device": "t5",
                "offline": { "seq": seq, "sold_at": fiscenvo::rfc3339(time::OffsetDateTime::now_utc()) },
                "client_id": format!("00000000-0000-4000-8000-0000000005{seq:02}") })
    };
    let refused = |r: &(StatusCode, Value)| (r.0, r.1["fields"]["lines.0.unit_price"].as_str().map(str::to_string));
    let limit = (StatusCode::UNPROCESSABLE_ENTITY, Some("discount_limit".to_string()));

    // --- "Offline" is the till's word: its prices are held to the session's catalogue and the limit -------
    assert_eq!(refused(&till.call("POST", &format!("{pos}/sales"), Some(offline(1, &tea, "0"))).await), limit);
    assert_eq!(refused(&till.call("POST", &format!("{pos}/sales"), Some(offline(1, &tea, "35.99"))).await), limit);
    assert_eq!(
        refused(&till.call("POST", &format!("{pos}/sales"), Some(offline(1, &old_id, "40"))).await),
        limit,
        "archived before the session: not on the till"
    );
    // Out-of-range input is refused field by field, never an arithmetic overflow.
    let huge = "79228162514264337593543950335";
    let r = till.call("POST", &format!("{pos}/sales"), Some(offline(1, &tea, huge))).await;
    assert_eq!(
        (r.0, r.1["fields"]["lines.0.unit_price"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let mut negative = offline(1, &tea, "40");
    negative["lines"][0]["discount_percent"] = json!(format!("-{huge}"));
    let r = till.call("POST", &format!("{pos}/sales"), Some(negative)).await;
    assert_eq!(
        (r.0, r.1["fields"]["lines.0.discount_percent"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let r = till.ok("POST", &format!("{pos}/sales"), Some(offline(1, &tea, "36"))).await;
    assert_eq!(r["document"]["number"], "POS-1-0001", "10% off is within the cashier's limit");
    // A price raised during the session: the till may still have sold at the earlier one.
    let mut dearer = ceo.ok("GET", &format!("{base}/items/{tea}"), None).await;
    dearer["price"] = json!("50");
    ceo.ok("PUT", &format!("{base}/items/{tea}"), Some(dearer)).await;
    let r = till.ok("POST", &format!("{pos}/sales"), Some(offline(2, &tea, "40"))).await;
    assert_eq!(r["conflicts"].as_array().unwrap().len(), 1, "kept as a difference for the manager");
    // The owner may price as they see fit (no limit).
    let owner_sale = |seq: u32| {
        let mut s = offline(seq, &tea, "1");
        s["device"] = json!("o5");
        s
    };
    ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "device": "o5" }))).await;
    ceo.ok("POST", &format!("{pos}/sales"), Some(owner_sale(1))).await;

    // --- A till payment is corrected with a refund, never removed from the invoice alone ---------------------
    let sale = r["document"]["id"].as_str().unwrap().to_string();
    let pid = r["document"]["payments"][0]["id"].as_str().unwrap().to_string();
    let (status, body) = ceo.call("DELETE", &format!("{base}/invoices/{sale}/payments/{pid}"), None).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("pos_payment")));

    // --- Closing while a sale's issue commits: the sale counts and its number is not void -----------------
    let r3 = till
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "lines": [{ "item_id": tea, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "52.50" }],
                         "device": "t5" })),
        )
        .await;
    till.ok(
        "POST",
        &format!("{pos}/sales"),
        Some(json!({ "lines": [{ "item_id": tea, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "52.50" }],
                     "device": "t5" })),
    )
    .await;
    let (r3_id, r3_number) = (r3["document"]["id"].as_str().unwrap(), r3["document"]["number"].as_str().unwrap());
    sqlx::query("UPDATE invoices SET status = 'draft', number = NULL WHERE id = $1::uuid")
        .bind(r3_id)
        .execute(&db)
        .await
        .unwrap();
    let mut issuing = db.begin().await.unwrap();
    sqlx::query("UPDATE invoices SET status = 'issued', number = $2 WHERE id = $1::uuid")
        .bind(r3_id)
        .bind(r3_number)
        .execute(&mut *issuing)
        .await
        .unwrap();
    let mut tab = till.clone();
    let path = format!("{pos}/sessions/{sid}/close");
    let closing = tokio::spawn(async move { tab.call("POST", &path, Some(json!({ "counted": "205" }))).await });
    for _ in 0..100 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'DELETE FROM invoices%'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    issuing.commit().await.unwrap();
    let (status, closed) = closing.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{closed}");
    let z = &closed["report"];
    assert_eq!((z["sales"].as_u64(), z["voided"].clone()), (Some(4), json!([])), "{z}");
}

/// Price lists (B153): customer A on "Trade 10%" pays 90 for an item priced 100, customer B pays 100; a 10-unit break
/// overrides the percent; VAT is 5% of the price charged; an expired list stops applying; changing a list leaves issued
/// documents alone; the till sells at its register's list (and the customer's own list wins there).
#[tokio::test]
async fn price_lists_price_customers_documents_and_the_till() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pl-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Wholesale LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003", "tin": "1001234567",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let id = |v: &Value| v["id"].as_str().unwrap().to_string();
    let item = id(&ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Olive oil 5 L", "item_type": "S", "unit_code": "C62",
                                                            "price": "100", "currency": "AED", "tax_category": "S" })),
        )
        .await);
    let (status, body) = ceo
        .call(
            "POST",
            &format!("{base}/price-lists"),
            Some(json!({ "name": "Trade", "percent": "-10",
               "items": [{ "item_id": uuid::Uuid::now_v7(), "min_quantity": "10", "price": "85" }] })),
        )
        .await;
    assert_eq!(
        (status, body["fields"]["items.0.item_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let trade = id(&ceo
        .ok(
            "POST",
            &format!("{base}/price-lists"),
            Some(json!({ "name": "Trade", "percent": "-10",
               "items": [{ "item_id": item, "min_quantity": "10", "price": "85" }] })),
        )
        .await);
    let customer = |name: &str, list: Option<&str>| {
        json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"), "trn": "100765432100003",
                "tin": "1007654321", "allow_duplicate": true,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
                "price_list_id": list })
    };
    let (status, _) = ceo
        .call("POST", &format!("{base}/customers"), Some(customer("Ghost", Some(&uuid::Uuid::now_v7().to_string()))))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "an unknown price list");
    let a = id(&ceo.ok("POST", &format!("{base}/customers"), Some(customer("Alpha", Some(&trade)))).await);
    let b = id(&ceo.ok("POST", &format!("{base}/customers"), Some(customer("Beta", None))).await);
    let price = |c: &str, q: &str| format!("{base}/items/{item}/price?customer={c}&quantity={q}");
    let p = ceo.ok("GET", &price(&a, "1"), None).await;
    assert_eq!((p["price"].as_str(), p["list"]["name"].as_str()), (Some("90"), Some("Trade")));
    assert_eq!(ceo.ok("GET", &price(&b, "1"), None).await["price"], "100");
    assert_eq!(ceo.ok("GET", &price(&a, "9.9999"), None).await["price"], "90");
    assert_eq!(ceo.ok("GET", &price(&a, "10"), None).await["price"], "85", "the 10-unit break overrides the percent");

    // An invoice at the list price: VAT is 5% of the price charged; changing the list leaves it alone.
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date().to_string();
    let inv = id(&ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "customer_id": a, "issue_date": today, "currency": "AED",
               "payment_means": "30", "transaction_flags": "00000000",
               "lines": [{ "description": "Olive oil 5 L", "item_type": "S", "quantity": "1", "unit_code": "C62",
                           "unit_price": "90", "tax_category": "S", "item_id": item }] })),
        )
        .await);
    let issued = ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    assert_eq!(
        (issued["totals"]["tax_total"].as_str(), issued["totals"]["tax_inclusive"].as_str()),
        (Some("4.50"), Some("94.50"))
    );
    let yesterday = (time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
        - time::Duration::days(1))
    .to_string();
    ceo.ok(
        "PUT",
        &format!("{base}/price-lists/{trade}"),
        Some(json!({ "name": "Trade", "percent": "-20", "valid_to": yesterday })),
    )
    .await;
    assert_eq!(
        ceo.ok("GET", &price(&a, "1"), None).await["price"],
        "100",
        "an expired list falls back to the catalogue"
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await["totals"]["tax_inclusive"], "94.50");
    let (status, body) = ceo.call("DELETE", &format!("{base}/price-lists/{trade}"), None).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("in_use")));

    // Its customer in the trash still uses it, and comes back with its price: 100 less 10%.
    let vip =
        id(&ceo.ok("POST", &format!("{base}/price-lists"), Some(json!({ "name": "VIP", "percent": "-10" }))).await);
    let c = id(&ceo.ok("POST", &format!("{base}/customers"), Some(customer("Gamma", Some(&vip)))).await);
    ceo.ok("DELETE", &format!("{base}/customers/{c}"), None).await;
    let (status, body) = ceo.call("DELETE", &format!("{base}/price-lists/{vip}"), None).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("in_use")));
    let restore = format!("{base}/trash/customer/{c}/restore");
    ceo.ok("POST", &restore, Some(json!({ "allow_duplicate": true }))).await;
    assert_eq!(ceo.ok("GET", &price(&c, "1"), None).await["price"], "90");

    // --- The till: the register's list; a customer's own list wins ----------------------------------------
    let shop =
        id(&ceo.ok("POST", &format!("{base}/price-lists"), Some(json!({ "name": "Shop", "percent": "5" }))).await);
    let staff =
        id(&ceo.ok("POST", &format!("{base}/price-lists"), Some(json!({ "name": "Staff", "percent": "-50" }))).await);
    let settings = json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": false,
                           "registers": [{ "name": "Front", "price_list_id": shop }] });
    ceo.ok("PUT", &format!("{base}/pos/settings"), Some(settings)).await;
    let state = ceo.ok("GET", &format!("{base}/pos"), None).await;
    assert_eq!(state["settings"]["registers"][0]["price_list_id"].as_str(), Some(shop.as_str()));
    ceo.ok("POST", &format!("{base}/pos/sessions"), Some(json!({ "float": "0", "register": "Front", "device": "d1" })))
        .await;
    let till = ceo.ok("GET", &format!("{base}/pos/items"), None).await;
    assert_eq!(till[0]["price"], "105", "the till shows its register's prices");
    assert_eq!(till[0]["list"]["prices"], json!([{ "min_quantity": "0", "price": "105" }]));
    let sale = ceo
        .ok(
            "POST",
            &format!("{base}/pos/sales"),
            Some(json!({ "lines": [{ "item_id": item, "quantity": "1" }],
               "payments": [{ "method": "cash", "amount": "200" }], "device": "d1" })),
        )
        .await;
    assert_eq!(sale["document"]["lines"][0]["unit_price"], "105");
    ceo.ok("PUT", &format!("{base}/customers/{b}"), Some(customer("Beta", Some(&staff)))).await;
    let sale = ceo
        .ok(
            "POST",
            &format!("{base}/pos/sales"),
            Some(json!({ "lines": [{ "item_id": item, "quantity": "1" }], "customer_id": b,
               "payments": [{ "method": "cash", "amount": "200" }], "device": "d1" })),
        )
        .await;
    assert_eq!(sale["document"]["lines"][0]["unit_price"], "50", "the customer's own list wins at the till");
}

/// Loyalty points (B155): a named customer earns a point per AED paid, redeems them as a tender worth AED 0.05 each
/// (never more than it has; sending the same sale twice awards nothing twice), a refund takes back what its share earned
/// and can pay back as points; 2400 holds the points outstanding at their value.
#[tokio::test]
async fn loyalty_points_are_earned_redeemed_and_taken_back() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("loy-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Coffee LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));
    let beans = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Beans 1 kg", "item_type": "S", "unit_code": "C62",
               "price": "100", "currency": "AED", "tax_category": "S" })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let maryam = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Maryam",
               "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let settings = json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": true,
                           "loyalty": { "earn": "1", "value": "0.05", "expiry_months": 12 } });
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings)).await;
    // The till and the settings page read them back (saving the page again keeps them).
    let till = ceo.ok("GET", &pos, None).await;
    assert_eq!(
        (till["settings"]["loyalty"]["earn"].as_str(), till["settings"]["loyalty"]["expiry_months"].as_u64()),
        (Some("1"), Some(12))
    );
    ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "device": "d1" }))).await;
    let balance = |b: &Value| (b["points"].as_str().unwrap().to_string(), b["worth"].as_str().unwrap().to_string());
    let loyalty = format!("{pos}/loyalty?customer={maryam}");
    let sale = |qty: &str, payments: Value, client: &str| {
        json!({ "lines": [{ "item_id": beans, "quantity": qty }], "customer_id": maryam, "payments": payments,
                "device": "d1", "client_id": client })
    };
    // 105.00 paid in cash: 105 points, worth 5.25; sent twice, it counts once.
    let first = sale("1", json!([{ "method": "cash", "amount": "105" }]), "00000000-0000-4000-8000-0000000000a1");
    let s1 = ceo.ok("POST", &format!("{pos}/sales"), Some(first.clone())).await;
    ceo.ok("POST", &format!("{pos}/sales"), Some(first)).await;
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), ("105".into(), "5.25".into()));
    // More points than it has: refused; 5.25 of them pay part of the next sale, which earns on the 99.75 paid in cash.
    let over = sale(
        "1",
        json!([{ "method": "loyalty", "amount": "5.30" }, { "method": "cash", "amount": "99.70" }]),
        "00000000-0000-4000-8000-0000000000a2",
    );
    let (status, err) = ceo.call("POST", &format!("{pos}/sales"), Some(over)).await;
    assert_eq!(
        (status, err["fields"]["payments"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("loyalty_balance"))
    );
    let paid = sale(
        "1",
        json!([{ "method": "loyalty", "amount": "5.25" }, { "method": "cash", "amount": "99.75" }]),
        "00000000-0000-4000-8000-0000000000a3",
    );
    let s2 = ceo.ok("POST", &format!("{pos}/sales"), Some(paid)).await;
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), ("99".into(), "4.95".into()), "105 − 105 + 99");
    // A redemption releases the loyalty liability. No bank line can take it as a receipt.
    let account = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({"name":"Current"}))).await;
    let entries = format!("{base}/bank/accounts/{}/entries", account["id"].as_str().unwrap());
    let line = ceo
        .ok(
            "POST",
            &entries,
            Some(json!({"date":fiscenvo::invoices::today().to_string(),"description":"Deposit","amount":"5.25"})),
        )
        .await;
    let path = format!("{base}/bank/transactions/{}", line["id"].as_str().unwrap());
    let invoice = s2["document"]["id"].as_str().unwrap();
    let doc = ceo.ok("GET", &format!("{base}/invoices/{invoice}"), None).await;
    let points = doc["payments"].as_array().unwrap().iter().find(|p| p["method"] == "loyalty").unwrap();
    let candidates = ceo.ok("GET", &format!("{path}/candidates?kind=payment"), None).await;
    let body = json!({"links":[{"kind":"payment","id":invoice,"payment_id":points["id"]}]});
    let (status, err) = ceo.call("POST", &format!("{path}/match"), Some(body)).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("payment_not_matchable"))
    );
    assert!(!candidates.as_array().unwrap().iter().any(|c| c["payment_id"] == points["id"]));
    // The walk-in customer neither earns nor pays with points.
    let walk_in = json!({ "lines": [{ "item_id": beans, "quantity": "1" }], "payments": [{ "method": "loyalty", "amount": "1" }, { "method": "cash", "amount": "104" }], "device": "d1" });
    let (status, _) = ceo.call("POST", &format!("{pos}/sales"), Some(walk_in)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    // Refunding the second sale takes back its 99 points; refunded as points, 105.00 comes back as 2,100 points.
    let s2_id = s2["document"]["id"].as_str().unwrap();
    let refund = json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "loyalty" });
    let returned = ceo.ok("POST", &format!("{pos}/sales/{s2_id}/refund"), Some(refund)).await;
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), ("2100".into(), "105.00".into()));
    // The liability: the points outstanding at their value (2400 credit 105.00).
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date() + time::Duration::days(1);
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={today}"), None).await;
    let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "2400").cloned().unwrap();
    assert_eq!(
        (row["debit"].as_str().map(|d| d.parse::<f64>().unwrap()), row["credit"].as_str()),
        (Some(0.0), Some("105.00")),
        "{row}"
    );
    let _ = s1;
    // Balances read from a checkpoint sealed with the company key (no decrypted points kept in the server's memory
    // between requests): re-sealed by a key rotation, counted again when missing, unreadable or out of step.
    let sealed = async || {
        sqlx::query_scalar::<_, Vec<u8>>("SELECT data FROM pos_loyalty WHERE company_id = $1::uuid")
            .bind(&cid)
            .fetch_optional(&db)
            .await
            .unwrap()
    };
    let blob = sealed().await.expect("kept with the company's data");
    assert!(!String::from_utf8_lossy(&blob).contains(&maryam), "sealed");
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_ne!(sealed().await.as_ref(), Some(&blob), "re-sealed with the new key");
    let now = ("2100".to_string(), "105.00".to_string());
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), now);
    sqlx::query("UPDATE pos_loyalty SET data = $2 WHERE company_id = $1::uuid")
        .bind(&cid)
        .bind(&blob)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), now, "sealed under the old key: counted again");
    sqlx::query("DELETE FROM pos_loyalty WHERE company_id = $1::uuid").bind(&cid).execute(&db).await.unwrap();
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), now, "missing: counted again");
    assert!(sealed().await.is_some());
    // A counted document gone (the second sale): 105 − 99 taken back by the refund, + 2,100 given back as points.
    sqlx::query("DELETE FROM pos_sales WHERE invoice_id = $1::uuid").bind(s2_id).execute(&db).await.unwrap();
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), ("2106".into(), "105.30".into()));
    // A sign-off holds the company row while its ledger is read through other connections: the checkpoint's first
    // write (none yet, as after a restore) does not wait for it.
    sqlx::query("DELETE FROM pos_loyalty WHERE company_id = $1::uuid").bind(&cid).execute(&db).await.unwrap();
    let petty = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Petty" }))).await;
    let sign_off = json!({ "date": fiscenvo::invoices::today().to_string(), "statement_balance": "0" });
    let path = format!("{base}/bank/accounts/{}/reconciliations", petty["id"].as_str().unwrap());
    let signing = ceo.call("POST", &path, Some(sign_off));
    let (status, body) = tokio::time::timeout(std::time::Duration::from_secs(60), signing).await.expect("not held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(balance(&ceo.ok("GET", &loyalty, None).await), ("2106".into(), "105.30".into()));

    let points_only =
        sale("1", json!([{ "method": "loyalty", "amount": "105.00" }]), "00000000-0000-4000-8000-0000000000a4");
    let redeemed = ceo.ok("POST", &format!("{pos}/sales"), Some(points_only)).await;
    for receipt in [&redeemed, &returned] {
        let d = &receipt["document"];
        assert_eq!(receipt["tenders"][0]["method"], "loyalty");
        assert_eq!(d["payments"][0]["method"], "loyalty");
        let doc_id = d["id"].as_str().unwrap();
        let payment_id = d["payments"][0]["id"].as_str().unwrap();
        let voucher =
            ceo.ok("GET", &format!("{base}/invoices/{doc_id}/payments/{payment_id}/voucher?format=json"), None).await;
        assert_eq!(voucher["method"], json!(["Loyalty points", "نقاط الولاء"]));
        assert_eq!(d["payment_means"], "1");
        assert_eq!(d["payment_means_text"], "Loyalty points");
        let doc = serde_json::from_value(d.clone()).unwrap();
        let xml = fiscenvo::pint_ae::to_xml(d["number"].as_str().unwrap(), &doc).unwrap();
        assert!(xml.contains(r#"<cbc:PaymentMeansCode name="Loyalty points">1</cbc:PaymentMeansCode>"#));
    }
    assert_eq!(s2["document"]["payment_means"], "10");
    assert_eq!(s2["document"]["payment_means_text"], "Cash and loyalty points");
    let state = ceo.ok("GET", &pos, None).await;
    let sales =
        state["session"]["report"]["tenders"].as_array().unwrap().iter().find(|t| t["method"] == "loyalty").unwrap();
    assert_eq!(sales["sales"], "105.00");
    assert_eq!(sales["refunds"], "105.00");
}

/// A sale redeeming points waits for its register while another till's sale is issued and counted: its draft, written
/// behind the counted sales (its transaction began first), still holds the points it spends until it is issued.
#[tokio::test]
async fn a_redemption_waiting_for_its_register_holds_its_points() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("loy2-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Coffee LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));
    let item = json!({ "name": "Beans 1 kg", "item_type": "S", "unit_code": "C62", "price": "100", "currency": "AED",
                       "tax_category": "S" });
    let beans = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let person = json!({ "kind": "individual", "name": "Maryam",
                         "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let maryam = ceo.ok("POST", &format!("{base}/customers"), Some(person)).await["id"].as_str().unwrap().to_string();
    let settings = json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": true,
                           "loyalty": { "earn": "1", "value": "0.05", "expiry_months": 12 } });
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings)).await;
    let session = ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "device": "d1" }))).await;
    let sid = session["id"].as_str().unwrap().to_string();
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("till2-{run}@falcon.ae"), "role": "cashier" })),
        )
        .await;
    let mut till = Browser::new(&app);
    till.register("Tariq", &format!("till2-{run}@falcon.ae"), "correct horse battery staple").await;
    till.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    till.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "register": "Till 2" }))).await;
    let loyalty = format!("{pos}/loyalty?customer={maryam}");
    let points = async |b: &mut Browser| b.ok("GET", &loyalty, None).await["points"].as_str().unwrap().to_string();
    let sale = |payments: Value, client: &str| {
        json!({ "lines": [{ "item_id": beans, "quantity": "1" }], "customer_id": maryam, "payments": payments,
                "device": "d1", "client_id": client })
    };
    let earn = sale(json!([{ "method": "cash", "amount": "105" }]), "00000000-0000-4000-8000-0000000000b1");
    ceo.ok("POST", &format!("{pos}/sales"), Some(earn)).await;
    assert_eq!(points(&mut ceo).await, "105");
    // Maryam spends her 105 points (5.25): the sale has checked them and waits for its register.
    let mut held = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *held).await.unwrap();
    sqlx::query("SELECT 1 FROM pos_sessions WHERE id = $1::uuid FOR UPDATE")
        .bind(&sid)
        .execute(&mut *held)
        .await
        .unwrap();
    let spend = sale(
        json!([{ "method": "loyalty", "amount": "5.25" }, { "method": "cash", "amount": "99.75" }]),
        "00000000-0000-4000-8000-0000000000b2",
    );
    let (mut a, path) = (ceo.clone(), format!("{pos}/sales"));
    let spending = tokio::spawn(async move { a.call("POST", &path, Some(spend)).await });
    common::wait_behind(&db, holder, 1).await;
    // Meanwhile the other till's sale is issued and counted: the checkpoint moves past it.
    let walk_in = json!({ "lines": [{ "item_id": beans, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "105" }] });
    till.ok("POST", &format!("{pos}/sales"), Some(walk_in)).await;
    assert_eq!(points(&mut ceo).await, "105");
    // The waiting sale writes its draft and is held before it is issued (the company row taken exclusively once the
    // sale's own transaction ends).
    let mut exclusive = db.begin().await.unwrap();
    let taker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *exclusive).await.unwrap();
    let company = cid.clone();
    let taking = tokio::spawn(async move {
        sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR UPDATE")
            .bind(company)
            .execute(&mut *exclusive)
            .await
            .unwrap();
        exclusive
    });
    // Queued behind the sale's own transaction (which holds the row shared until it commits).
    for _ in 0..500 {
        let waits: bool = sqlx::query_scalar("SELECT cardinality(pg_blocking_pids($1)) > 0")
            .bind(taker)
            .fetch_one(&db)
            .await
            .unwrap();
        if waits {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    held.commit().await.unwrap();
    let exclusive = taking.await.unwrap();
    assert_eq!(points(&mut ceo).await, "0", "spent by the sale being issued");
    exclusive.commit().await.unwrap();
    let (status, body) = spending.await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(points(&mut ceo).await, "99", "what it earned on the cash it paid");
}

/// A sale read among those not issued yet, then issued and counted by another reader before this one reads the
/// checkpoint: its points count once, not once in the checkpoint and again as a sale being issued.
#[tokio::test]
async fn a_sale_issued_between_the_two_reads_counts_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("loy3-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Coffee LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, pos) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/pos"));
    let item = json!({ "name": "Beans 1 kg", "item_type": "S", "unit_code": "C62", "price": "100", "currency": "AED",
                       "tax_category": "S" });
    let beans = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let person = json!({ "kind": "individual", "name": "Maryam",
                         "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let maryam = ceo.ok("POST", &format!("{base}/customers"), Some(person)).await["id"].as_str().unwrap().to_string();
    let settings = json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": true,
                           "loyalty": { "earn": "1", "value": "0.05", "expiry_months": 12 } });
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings)).await;
    ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "device": "d1" }))).await;
    let sale = json!({ "lines": [{ "item_id": beans, "quantity": "1" }], "customer_id": maryam,
                       "payments": [{ "method": "cash", "amount": "105" }], "device": "d1" });
    let sold =
        ceo.ok("POST", &format!("{pos}/sales"), Some(sale)).await["document"]["id"].as_str().unwrap().to_string();
    let loyalty = format!("{pos}/loyalty?customer={maryam}");
    assert_eq!(ceo.ok("GET", &loyalty, None).await["points"], "105", "counted: the checkpoint is past the sale");
    // As the sale stood before it was issued, for a reader that looks for sales being issued first.
    sqlx::query("UPDATE invoices SET status = 'draft' WHERE id = $1::uuid").bind(&sold).execute(&db).await.unwrap();
    let mut gate = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *gate).await.unwrap();
    common::lock_table(&mut gate, "LOCK TABLE pos_loyalty IN ACCESS EXCLUSIVE MODE").await;
    let mut tab = ceo.clone();
    let reading = tokio::spawn(async move { tab.call("GET", &loyalty, None).await });
    common::wait_behind(&db, holder, 1).await;
    // Issued (and counted, as the checkpoint already says) before the reader gets to the checkpoint.
    sqlx::query("UPDATE invoices SET status = 'issued' WHERE id = $1::uuid")
        .bind(&sold)
        .execute(&mut *gate)
        .await
        .unwrap();
    gate.commit().await.unwrap();
    let (status, body) = reading.await.unwrap();
    assert_eq!((status, body["points"].as_str()), (StatusCode::OK, Some("105")), "once: {body}");
}

/// A sale that earns points defers their share of its price (IFRS 15.74), and the till offers no more than the points
/// left pay for, to the fils.
#[tokio::test]
async fn points_take_their_share_of_the_price_and_round_down() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("loy3-{run}@falcon.ae"), "correct horse battery staple").await;
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let profile = json!({ "legal_name": "Falcon Coffee LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003", "address": address });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let pos = format!("{base}/pos");
    // 96.19 + 4.81 VAT = 101.00 paid: 101 points.
    let item = json!({ "name": "Beans", "item_type": "S", "unit_code": "C62", "price": "96.19", "currency": "AED",
                       "tax_category": "S" });
    let beans = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone();
    let person = json!({ "kind": "individual", "name": "Maryam", "address": address });
    let maryam = ceo.ok("POST", &format!("{base}/customers"), Some(person)).await["id"].clone();
    let deferred = async |b: &mut Browser| {
        let to = fiscenvo::invoices::today() + time::Duration::days(1);
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={to}"), None).await;
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "2400").cloned();
        row.map(|r| r["credit"].as_str().unwrap().to_string())
    };
    let settings = |value: &str| {
        json!({ "prefix": "POS-", "cashier_max_discount": "0", "cashier_refunds": true,
                "loyalty": { "earn": "1", "value": value } })
    };
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings("0.005"))).await;
    ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "device": "d1" }))).await;
    let sale = |payments: Value| json!({ "lines": [{ "item_id": beans, "quantity": "1" }], "customer_id": maryam, "payments": payments, "device": "d1" });
    let cash = |amount: &str| json!({ "method": "cash", "amount": amount });
    ceo.ok("POST", &format!("{pos}/sales"), Some(sale(json!([cash("101")])))).await;
    let balance = format!("{pos}/loyalty?customer={}", maryam.as_str().unwrap());
    let left = ceo.ok("GET", &balance, None).await;
    assert_eq!((left["points"].as_str(), left["worth"].as_str()), (Some("101"), Some("0.50")), "0.505 at 0.005 each");
    // 96.19 x 0.505 / 96.695 = 0.50.
    assert_eq!(deferred(&mut ceo).await.as_deref(), Some("0.50"));
    let offered = json!([{ "method": "loyalty", "amount": left["worth"] }, cash("100.50")]);
    ceo.ok("POST", &format!("{pos}/sales"), Some(sale(offered))).await;
    // The first award is released with the points used; the second sale's 100 points took 96.19 x 0.50 / 96.69 = 0.50.
    // At AED 0.10 a point the third's 101 points are worth 10.10 and take 96.19 x 10.10 / 106.29 = 9.14.
    ceo.ok("PUT", &format!("{pos}/settings"), Some(settings("0.1"))).await;
    ceo.ok("POST", &format!("{pos}/sales"), Some(sale(json!([cash("101")])))).await;
    assert_eq!(deferred(&mut ceo).await.as_deref(), Some("9.64"));
}
