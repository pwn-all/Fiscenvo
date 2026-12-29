//! Purchasing end to end: a purchase order emailed to the supplier, partly received into stock and
//! billed; expense approvals keeping pending and rejected expenses out of the VAT return until an
//! admin approves them. `DATABASE_URL_TEST=postgres://… cargo test --test purchasing`.
mod common;

use axum::http::StatusCode;
use common::{Browser, Inbox, fake_imap, fake_smtp, smtp_gated, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn num(v: &Value) -> Decimal {
    v.as_str().map(|s| s.parse().unwrap()).unwrap_or_default()
}

fn amount(lines: &Value, code: &str) -> Decimal {
    lines.as_array().unwrap().iter().find(|l| l["code"] == code).map(|l| num(&l["amount"])).unwrap_or_default()
}

fn box9(filing: &Value) -> Value {
    filing["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap()["vat"].clone()
}

fn has_check(filing: &Value, code: &str) -> bool {
    filing["checks"].as_array().unwrap().iter().any(|c| c["code"] == code)
}

/// An invoice with the supplier's own reference offers its open order, however many orders came after it; without a
/// reference the order of the same amount is suggested.
#[tokio::test]
async fn an_open_order_is_offered_whatever_its_age() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("old-order-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let orders = format!("{base}/purchase-orders");
    let order = |supplier: Value, quantity: &str| {
        json!({ "supplier": supplier, "issue_date": "2026-01-05", "currency": "AED",
                "lines": [{ "description": "A4 paper, box", "quantity": quantity, "unit_code": "C62", "unit_price": "10",
                            "tax_category": "S" }] })
    };
    let paper = json!({ "name": "Gulf Paper Trading LLC", "trn": "100222333444003" });
    let old = b.ok("POST", &orders, Some(order(paper, "100"))).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{orders}/{old}/mark-sent"), None).await;
    for _ in 0..1000 {
        b.ok("POST", &orders, Some(order(json!({ "name": "Office Mart" }), "1"))).await;
    }
    let xml = include_str!("fixtures/supplier-invoice.xml").replace("100123456700003", "100222333444003");
    let own = "<cac:OrderReference><cbc:ID>Seller-42</cbc:ID></cac:OrderReference><cac:TaxTotal>";
    let foreign = xml.replace("GP-2026-0412", "GP-OLD-1").replacen("<cac:TaxTotal>", own, 1);
    for (xml, field) in [(foreign, "/order_choices/0/id"), (xml, "/purchase_order/id")] {
        let up = b.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
        let seen = b.ok("GET", &format!("{base}/inbound/{}", up["id"].as_str().unwrap()), None).await;
        assert_eq!(seen.pointer(field).and_then(Value::as_str), Some(old.as_str()), "{seen}");
    }
}

#[tokio::test]
async fn purchase_orders_and_approvals() {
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
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let ceo_email = format!("ceo-{run}@falcon.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    let laptop = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Laptop 14", "item_type": "G", "unit_code": "H87", "price": "4500",
                          "hs_code": "847130", "cost": "1900", "track_stock": true })),
        )
        .await;
    let laptop_id = laptop["id"].as_str().unwrap().to_string();

    // --- Purchase order: draft, validation, email -------------------------------------------------
    let pos = format!("{base}/purchase-orders");
    let supplier_email = format!("sales-{run}@gulfoffice.ae");
    let mut order = json!({
        "supplier": { "name": "Gulf Office Supplies", "trn": "100222333444003", "email": supplier_email },
        "issue_date": "2026-05-01", "expected_date": "2026-05-10", "currency": "AED",
        "lines": [
            { "item_id": laptop_id, "description": "Laptop 14", "quantity": "10", "unit_code": "H87", "unit_price": "2000", "tax_category": "S" },
            { "description": "Installation", "quantity": "1", "unit_code": "C62", "unit_price": "500", "tax_category": "X" }
        ],
        "notes": "Deliver to the Dubai warehouse"
    });
    let (status, err) = ceo.call("POST", &pos, Some(order.clone())).await;
    assert_eq!(
        (status, err["fields"]["lines.1.tax_category"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    order["lines"][1]["tax_category"] = json!("S");
    let po = ceo.ok("POST", &pos, Some(order.clone())).await;
    let po_id = po["id"].as_str().unwrap().to_string();
    let po_url = format!("{pos}/{po_id}");
    assert_eq!((po["number"].as_str(), po["status"].as_str()), (Some("PO-00001"), Some("draft")));
    assert_eq!((po["totals"]["net"].as_str(), po["totals"]["total"].as_str()), (Some("20500.00"), Some("21525.00")));
    assert_eq!(
        ceo.call("POST", &format!("{po_url}/receive"), Some(json!({}))).await.0,
        StatusCode::CONFLICT,
        "send first"
    );
    let suppliers = ceo.ok("GET", &format!("{pos}/suppliers"), None).await;
    assert_eq!(suppliers[0]["email"], supplier_email.as_str());

    let sent = ceo.ok("POST", &format!("{po_url}/email"), Some(json!({ "message": "Please confirm" }))).await;
    assert_eq!((sent["status"].as_str(), sent["sent_to"][0].as_str()), (Some("sent"), Some(supplier_email.as_str())));
    let mail = wait_mail(&inbox, "Purchase order PO-00001 from Falcon Trading LLC").await;
    assert!(mail.contains("Total: AED 21,525.00") && mail.contains("Deliver to the Dubai warehouse"), "{mail}");
    let raw = inbox.lock().unwrap().iter().rev().find(|m| m.contains(&supplier_email)).cloned().unwrap();
    assert!(raw.contains("filename=\"PO-00001.pdf\"") && raw.contains("application/pdf"), "the order goes as a PDF");
    let res =
        tower::ServiceExt::oneshot(app.clone(), ceo.request("GET", &format!("{po_url}/pdf"), "", true)).await.unwrap();
    assert_eq!((res.status(), res.headers()["content-type"].to_str().unwrap()), (StatusCode::OK, "application/pdf"));
    assert_eq!(ceo.call("PUT", &po_url, Some(order)).await.0, StatusCode::CONFLICT, "only drafts are editable");

    // --- Partial receipt: stock arrives, owed to the supplier ----------------------------------------
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{po_url}/receive"),
            Some(json!({ "date": "2026-05-05", "lines": [{ "line": 0, "quantity": "11" }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["lines.0.quantity"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let got = ceo
        .ok(
            "POST",
            &format!("{po_url}/receive"),
            Some(json!({ "date": "2026-05-05", "lines": [{ "line": 0, "quantity": "4" }] })),
        )
        .await;
    assert_eq!((got["status"].as_str(), got["lines"][0]["received"].as_str()), (Some("partially_received"), Some("4")));
    let item = ceo.ok("GET", &format!("{base}/items/{laptop_id}"), None).await;
    assert_eq!((item["stock"]["on_hand"].as_str(), item["stock"]["average"].as_str()), (Some("4"), Some("2000")));
    let l = format!("{base}/ledger/reports");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-05-06"), None).await;
    assert_eq!(
        (amount(&bs["assets"], "1200"), amount(&bs["liabilities"], "2000")),
        (Decimal::from(8000), Decimal::from(8000))
    );
    assert_eq!(ceo.call("POST", &format!("{po_url}/cancel"), None).await.0, StatusCode::CONFLICT, "goods arrived");

    // --- Bill: the purchase covers what arrived; the receipt now sits on it -------------------------
    let billed = ceo
        .ok("POST", &format!("{po_url}/bill"), Some(json!({ "date": "2026-05-20", "document_number": "INV-77" })))
        .await;
    let expense = &billed["expense"];
    assert_eq!(
        (expense["net_amount"].as_str(), expense["vat_amount"].as_str(), expense["category"].as_str()),
        (Some("8000.00"), Some("400.00"), Some("cost_of_sales"))
    );
    assert_eq!((expense["document_number"].as_str(), expense["approval"].as_str()), (Some("INV-77"), None));
    // Only 4 of the 10 laptops arrived: the order stays open for the rest (several bills, B089).
    assert_eq!(billed["purchase_order"]["status"], "partially_billed");
    assert_eq!(billed["purchase_order"]["expense_id"], expense["id"]);
    assert_eq!(ceo.call("POST", &format!("{po_url}/bill"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    // A bill to pay later, due on the supplier's terms (none: on its date), owed until a payment is recorded.
    assert_eq!((expense["due_date"].as_str(), expense["open_balance"].as_str()), (Some("2026-05-20"), Some("8400.00")));
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-05-31"), None).await;
    assert_eq!(
        (amount(&bs["assets"], "1200"), amount(&bs["liabilities"], "2000")),
        (Decimal::from(8000), Decimal::from(8400)),
        "stock stays, the bill is owed once (VAT included), the receipt's payable moved onto it"
    );
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-05-01&to=2026-05-31"), None).await;
    assert_eq!(num(&pl["net_profit"]), Decimal::ZERO, "goods in stock are not a cost yet: {pl}");
    let vat = format!("{base}/filings/vat/2026-04-01");
    assert_eq!(box9(&ceo.ok("GET", &vat, None).await), "400.00");

    // --- Expense approvals ----------------------------------------------------------------------------
    let acc_email = format!("acc-{run}@falcon.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acc_email, "role": "accountant" }))).await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &acc_email, pw).await;
    verify_email(&mut acc, &inbox, &acc_email).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;

    let settings = format!("{base}/expense-approvals/settings");
    let rules = json!({ "enabled": true, "threshold_aed": "10000" });
    assert_eq!(acc.call("PUT", &settings, Some(rules.clone())).await.0, StatusCode::FORBIDDEN);
    ceo.ok("PUT", &settings, Some(rules)).await;

    let expense = |net: &str, vat: &str, supplier: &str| {
        json!({ "date": "2026-05-12", "supplier_name": supplier, "supplier_trn": "100111222333003", "description": "Office chairs",
                "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
                "recoverable_percent": "100" })
    };
    let chairs = acc.ok("POST", &format!("{base}/expenses"), Some(expense("1000", "50", "Chair World"))).await;
    let chairs_id = chairs["id"].as_str().unwrap().to_string();
    assert_eq!(chairs["approval"], "pending");
    let mail = wait_mail(&inbox, "submitted an expense for approval: Chair World").await;
    assert!(mail.contains(&format!("/c/{cid}/approvals")));
    let f = ceo.ok("GET", &vat, None).await;
    assert_eq!(box9(&f), "400.00", "pending expenses are not claimed");
    assert!(has_check(&f, "expense_pending_approval"));
    assert_eq!(ceo.ok("GET", &format!("{base}/expense-approvals/count"), None).await["pending"], 1);
    assert_eq!(acc.ok("GET", &format!("{base}/expense-approvals/count"), None).await["pending"], 0);
    let listed = acc.ok("GET", &format!("{base}/expenses"), None).await;
    assert!(listed.as_array().unwrap().iter().any(|e| e["id"] == chairs_id.as_str()), "the submitter sees it");

    assert_eq!(
        acc.call("POST", &format!("{base}/expenses/{chairs_id}/approve"), Some(json!({}))).await.0,
        StatusCode::FORBIDDEN
    );
    let ok = ceo.ok("POST", &format!("{base}/expenses/{chairs_id}/approve"), Some(json!({ "comment": "Fine" }))).await;
    assert_eq!((ok["approval"].as_str(), ok["decision"]["status"].as_str()), (None, Some("approved")));
    wait_mail(&inbox, "approved your expense Chair World").await;
    let f = ceo.ok("GET", &vat, None).await;
    assert_eq!(box9(&f), "450.00");
    assert!(!has_check(&f, "expense_pending_approval"));
    assert_eq!(
        ceo.call("POST", &format!("{base}/expenses/{chairs_id}/approve"), Some(json!({}))).await.0,
        StatusCode::CONFLICT
    );

    // Rejection needs a reason; editing the rejected expense submits it again.
    let desk = acc.ok("POST", &format!("{base}/expenses"), Some(expense("2000", "100", "Desk Co"))).await;
    let desk_id = desk["id"].as_str().unwrap().to_string();
    let (status, err) = ceo.call("POST", &format!("{base}/expenses/{desk_id}/reject"), Some(json!({}))).await;
    assert_eq!((status, err["fields"]["comment"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let rejected =
        ceo.ok("POST", &format!("{base}/expenses/{desk_id}/reject"), Some(json!({ "comment": "No receipt" }))).await;
    assert_eq!(rejected["approval"], "rejected");
    let mail = wait_mail(&inbox, "rejected your expense Desk Co").await;
    assert!(mail.contains("No receipt"));
    assert_eq!(box9(&ceo.ok("GET", &vat, None).await), "450.00", "rejected expenses stay out");
    let queue = acc.ok("GET", &format!("{base}/expense-approvals"), None).await;
    assert_eq!(queue["rejected"][0]["decision"]["comment"], "No receipt");
    assert_eq!(queue["rejected"][0]["submitted_by_name"], "Omar");
    assert_eq!(acc.ok("GET", &format!("{base}/expense-approvals/count"), None).await["rejected"], 1);
    let again = acc.ok("PUT", &format!("{base}/expenses/{desk_id}"), Some(expense("1900", "95", "Desk Co"))).await;
    assert_eq!(again["approval"], "pending", "resubmitted");

    // Admins below the threshold and the owner book directly; nobody but the owner approves their own.
    let own = ceo.ok("POST", &format!("{base}/expenses"), Some(expense("50000", "2500", "Big Supplier"))).await;
    assert_eq!(own["approval"], Value::Null, "the owner's expenses are booked");
    let queue = ceo.ok("GET", &format!("{base}/expense-approvals"), None).await;
    assert_eq!(
        (queue["pending"].as_array().unwrap().len(), queue["pending"][0]["can_decide"].as_bool()),
        (1, Some(true))
    );

    // Imported rows follow the same rule: pending, out of the VAT return until approved.
    let before = box9(&ceo.ok("GET", &vat, None).await);
    let rows: Vec<Value> = ["IMP-1", "IMP-2"]
        .iter()
        .map(|n| {
            let mut row = expense("1000", "50", "Import Co");
            row["document_number"] = json!(n);
            row
        })
        .collect();
    let imported = acc.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": rows.clone() }))).await;
    assert_eq!(imported["created"]["expenses"], 2);
    // The same file again before anyone approved it: pending expenses count as already there.
    let again = acc.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": rows }))).await;
    assert_eq!(again["created"]["expenses"], 0, "{again}");
    assert_eq!(box9(&ceo.ok("GET", &vat, None).await), before, "imported expenses wait for approval");
    let by_number =
        |list: &Value, n: &str| list.as_array().unwrap().iter().find(|e| e["document_number"] == n).cloned();
    let queue = ceo.ok("GET", &format!("{base}/expense-approvals"), None).await;
    let imp1 = by_number(&queue["pending"], "IMP-1").expect("pending")["id"].as_str().unwrap().to_string();
    assert!(by_number(&queue["pending"], "IMP-2").is_some());
    ceo.ok("POST", &format!("{base}/expenses/{imp1}/reject"), Some(json!({ "comment": "Duplicate" }))).await;
    // A restore keeps pending and rejected expenses out of the books.
    let backup = ceo.ok("POST", &format!("{base}/export"), Some(json!({ "password": pw }))).await;
    let restored = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let restored = format!("/api/companies/{restored}");
    ceo.ok("POST", &format!("{restored}/import/backup"), Some(json!({ "backup": backup }))).await;
    let list = ceo.ok("GET", &format!("{restored}/expenses"), None).await;
    let approval = |n: &str| by_number(&list, n).expect("restored")["approval"].clone();
    assert_eq!(
        (approval("IMP-1"), approval("IMP-2"), approval("INV-77")),
        (json!("rejected"), json!("pending"), Value::Null)
    );

    // --- A supplier e-invoice bills the matching open order ------------------------------------------
    let supplier_profile = json!({
        "legal_name": "Gulf Office Supplies LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100222333444003",
        "address": { "street": "Al Quoz", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let sup = ceo.ok("POST", "/api/companies", Some(json!({ "profile": supplier_profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let sup = format!("/api/companies/{sup}");
    let us = ceo
        .ok("POST", &format!("{sup}/customers"), Some(json!({ "kind": "business", "name": "Falcon", "legal_name": "Falcon Trading LLC",
             "trn": "100123456700003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })))
        .await;
    let inv = ceo
        .ok("POST", &format!("{sup}/invoices"), Some(json!({ "kind": "invoice", "customer_id": us["id"], "issue_date": "2026-05-25",
             "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
             "lines": [{ "description": "Toner", "item_type": "G", "hs_code": "844399", "quantity": "12", "unit_code": "H87",
                         "unit_price": "100", "tax_category": "S" }] })))
        .await;
    let inv_id = inv["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{sup}/invoices/{inv_id}/issue"), None).await;
    let xml = ceo.ok("GET", &format!("{sup}/invoices/{inv_id}/xml"), None).await.as_str().unwrap().to_string();
    let toner = ceo
        .ok("POST", &pos, Some(json!({ "supplier": { "name": "Gulf Office Supplies", "trn": "100222333444003" }, "issue_date": "2026-05-20",
             "currency": "AED", "lines": [{ "description": "Toner", "quantity": "12", "unit_code": "H87", "unit_price": "100", "tax_category": "S" }] })))
        .await;
    let toner_id = toner["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{pos}/{toner_id}/mark-sent"), None).await;
    let uploaded = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
    let inbound_id = uploaded["id"].as_str().unwrap();
    let detail = ceo.ok("GET", &format!("{base}/inbound/{inbound_id}"), None).await;
    assert_eq!(detail["purchase_order"]["id"], toner_id.as_str(), "{detail}");
    let converted = ceo
        .ok("POST", &format!("{base}/inbound/{inbound_id}/convert"), Some(json!({ "purchase_order_id": toner_id })))
        .await;
    let billed = ceo.ok("GET", &format!("{pos}/{toner_id}"), None).await;
    assert_eq!((billed["status"].as_str(), &billed["expense_id"]), (Some("billed"), &converted["expense"]["id"]));
}

/// Two receipts of the same units, or two bills of one order, at once: one lands, stock and the books
/// count it once. An approval of an expense edited after it was reviewed is refused.
#[tokio::test]
async fn purchase_orders_receive_and_bill_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("once-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let item = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Chair", "item_type": "G", "unit_code": "H87", "price": "300", "track_stock": true })),
        )
        .await;
    let item_id = item["id"].as_str().unwrap().to_string();
    let pos = format!("{base}/purchase-orders");
    let po = ceo
        .ok(
            "POST",
            &pos,
            Some(json!({ "supplier": { "name": "Seat Co", "trn": "100222333444003" }, "issue_date": "2026-05-01", "currency": "AED",
                         "lines": [{ "item_id": item_id, "description": "Chair", "quantity": "10", "unit_code": "H87",
                                     "unit_price": "100", "tax_category": "S" }] })),
        )
        .await;
    let po_url = format!("{pos}/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{po_url}/mark-sent"), None).await;

    let six = json!({ "date": "2026-05-05", "lines": [{ "line": 0, "quantity": "6" }] });
    let (receive, bill) = (format!("{po_url}/receive"), format!("{po_url}/bill"));
    let mut tab = ceo.clone();
    let (a, b) =
        tokio::join!(ceo.call("POST", &receive, Some(six.clone())), tab.call("POST", &receive, Some(six.clone())));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert!(outcomes == [200, 409] || outcomes == [200, 422], "{} / {}", a.1, b.1);
    let stock = ceo.ok("GET", &format!("{base}/items/{item_id}"), None).await;
    assert_eq!(stock["stock"]["on_hand"], "6", "the units arrived once");
    assert_eq!(ceo.ok("GET", &po_url, None).await["lines"][0]["received"], "6");

    let mut tab = ceo.clone();
    let on = json!({ "date": "2026-05-20" });
    let (a, b) = tokio::join!(ceo.call("POST", &bill, Some(on.clone())), tab.call("POST", &bill, Some(on.clone())));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    let bills = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    assert_eq!(bills.as_array().unwrap().len(), 1, "one purchase in the books: {bills}");

    // Approval of the version that was reviewed only.
    let body = |net: &str| {
        json!({ "date": "2026-05-12", "supplier_name": "Desk Co", "supplier_trn": "100111222333003", "description": "Desks",
                "category": "office", "currency": "AED", "net_amount": net, "vat_amount": "0", "treatment": "zero" })
    };
    let reviewed = ceo.ok("POST", &format!("{base}/expenses"), Some(body("100"))).await;
    let id = reviewed["id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE expenses SET approval = 'pending' WHERE id = $1::uuid").bind(&id).execute(&db).await.unwrap();
    let reviewed = ceo.ok("GET", &format!("{base}/expenses/{id}"), None).await;
    ceo.ok("PUT", &format!("{base}/expenses/{id}"), Some(body("500000"))).await;
    let approve = format!("{base}/expenses/{id}/approve");
    let (status, err) = ceo.call("POST", &approve, Some(json!({ "updated_at": reviewed["updated_at"] }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("expense_changed")));
    let fresh = ceo.ok("GET", &format!("{base}/expenses/{id}"), None).await;
    assert_eq!(fresh["approval"], "pending", "the edit is still waiting");
    let ok = ceo.ok("POST", &approve, Some(json!({ "updated_at": fresh["updated_at"] }))).await;
    assert_eq!(ok["decision"]["status"], "approved");
    // The decision answers with the version it saved: an edit from it goes through.
    let mut edit = body("400000");
    edit["updated_at"] = ok["updated_at"].clone();
    ceo.ok("PUT", &format!("{base}/expenses/{id}"), Some(edit)).await;

    // Approving books every entry of the expense: its payment in closed books is refused like an edit.
    let mut paid_early = body("100");
    paid_early["paid_at"] = json!("2026-03-31");
    let late = ceo.ok("POST", &format!("{base}/expenses"), Some(paid_early)).await;
    let late_id = late["id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE expenses SET approval = 'pending' WHERE id = $1::uuid")
        .bind(&late_id)
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-04-30" }))).await;
    let (status, err) = ceo.call("POST", &format!("{base}/expenses/{late_id}/approve"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// B001 and B002: billing an order keeps its lines and their VAT categories (a line per order line, no collapse), and
/// runs the duplicate check of manual entry: a supplier invoice already recorded is refused (409 duplicate, the
/// existing purchase named) unless confirmed; two clicks still make one purchase.
#[tokio::test]
async fn billing_an_order_keeps_lines_and_checks_duplicates() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("polines-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    let order = async |ceo: &mut Browser, lines: Value| {
        let po = json!({ "supplier": { "name": "Seat Co", "trn": "100222333444003" }, "issue_date": "2026-05-01",
                         "currency": "AED", "lines": lines });
        let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(po)).await;
        let url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{url}/mark-sent"), None).await;
        url
    };
    let line = |description: &str, price: &str, category: &str| json!({ "description": description, "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": category });
    // S and E lines: one purchase with two lines, each in its own box.
    let po1 =
        order(&mut ceo, json!([line("Chairs", "1000", "S"), line("Insurance of the delivery", "500", "E")])).await;
    let billed =
        ceo.ok("POST", &format!("{po1}/bill"), Some(json!({ "date": "2026-05-20", "document_number": "S-1" }))).await;
    let e = &billed["expense"];
    let lines: Vec<(String, String)> = e["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["treatment"].as_str().unwrap().into(), l["vat_amount"].as_str().unwrap().into()))
        .collect();
    assert_eq!(lines, [("standard".into(), "50.00".into()), ("exempt".into(), "0".into())], "{e}");
    assert_eq!((num(&e["net_amount"]), num(&e["open_balance"])), (Decimal::from(1500), Decimal::from(1550)));
    let q2 = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let b9 = q2["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap().clone();
    assert_eq!(
        (num(&b9["amount"]), num(&b9["vat"])),
        (Decimal::from(1000), Decimal::from(50)),
        "only the S line in box 9"
    );

    // S-9 typed in by hand, then an order billed with S-9: refused, naming the purchase; confirmed, recorded.
    let manual = json!({ "date": "2026-05-21", "supplier_name": "Seat Co", "supplier_trn": "100222333444003", "document_number": "S-9",
                         "description": "Chairs", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5",
                         "treatment": "standard" });
    let manual = ceo.ok("POST", &format!("{base}/expenses"), Some(manual)).await;
    let po2 = order(&mut ceo, json!([line("Chairs", "100", "S")])).await;
    let s9 = json!({ "date": "2026-05-22", "document_number": "S-9" });
    let (status, err) = ceo.call("POST", &format!("{po2}/bill"), Some(s9.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")));
    assert!(err["message"].as_str().unwrap().contains(manual["id"].as_str().unwrap()), "{err}");
    assert_eq!(ceo.ok("GET", &po2, None).await["status"], "sent", "the order is not billed");
    let count =
        async |ceo: &mut Browser| ceo.ok("GET", &format!("{base}/expenses"), None).await.as_array().unwrap().len();
    let before = count(&mut ceo).await;
    // Two clicks on "Record anyway" at once: one purchase.
    let mut confirmed = s9.clone();
    confirmed["allow_duplicate"] = json!(true);
    let mut tab = ceo.clone();
    let bill2 = format!("{po2}/bill");
    let (a, b) =
        tokio::join!(ceo.call("POST", &bill2, Some(confirmed.clone())), tab.call("POST", &bill2, Some(confirmed)));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    assert_eq!(count(&mut ceo).await, before + 1, "exactly one more purchase");
}

// ---------------------------------------------------------------------------------------------------------------
// Round 10: several bills per order and their matching (B089), approvals (B092), recurring bills and journals (B090)
// ---------------------------------------------------------------------------------------------------------------

const PW: &str = "correct horse battery staple";

/// The app with a fake mail server, or `None` without `DATABASE_URL_TEST`.
async fn start() -> Option<(axum::Router, Inbox, sqlx::PgPool)> {
    let (smtp, inbox) = fake_smtp().await;
    let (app, db) = start_with(smtp).await?;
    Some((app, inbox, db))
}

async fn start_with(smtp: String) -> Option<(axum::Router, sqlx::PgPool)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    Some((app(AppState::new(db.clone(), cfg)), db))
}

/// An owner and a VAT-registered company with quarterly returns from 2026: the owner's browser, the company's API base.
async fn company(app: &axum::Router, inbox: &Inbox, tag: &str) -> (Browser, String, String) {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("{tag}-{run}@falcon.ae");
    let mut ceo = Browser::new(app);
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    (ceo, base, run)
}

async fn member(app: &axum::Router, ceo: &mut Browser, base: &str, inbox: &Inbox, who: (&str, &str, &str)) -> Browser {
    let (name, role, run) = who;
    let email = format!("{}-{run}@falcon.ae", name.to_lowercase());
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register(name, &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    b
}

fn find<'a>(list: &'a Value, key: &str, value: &str) -> Option<&'a Value> {
    list.as_array().unwrap().iter().find(|x| x[key] == value)
}

/// B089: an order billed in parts, line by line, matched against what arrived and its prices; a bill beyond the
/// tolerances is held out of payment batches until an admin other than the one who recorded it approves it, and the
/// decision stays on the order.
#[tokio::test]
async fn three_way_matching() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "match").await;
    let mut sara = member(&app, &mut ceo, &base, &inbox, ("Sara", "admin", &run)).await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let settings = format!("{base}/approvals/settings");
    let rules =
        json!({ "matching": { "bill_on": "received", "quantity_tolerance_pct": "0", "price_tolerance_pct": "2" } });
    assert_eq!(omar.call("PUT", &settings, Some(rules.clone())).await.0, StatusCode::FORBIDDEN);
    let (status, err) = ceo.call("PUT", &settings, Some(json!({ "matching": { "bill_on": "invoiced" } }))).await;
    assert_eq!(
        (status, err["fields"]["matching.bill_on"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    ceo.ok("PUT", &settings, Some(rules)).await;

    let pos = format!("{base}/purchase-orders");
    let order = |lines: Value| {
        json!({ "supplier": { "name": "Gulf Paper Trading LLC", "trn": "100222333444003" }, "issue_date": "2026-11-01",
                "currency": "AED", "lines": lines })
    };
    let paper = json!([{ "description": "A4 paper, box", "quantity": "100", "unit_code": "C62", "unit_price": "10", "tax_category": "S" }]);
    let open = async |b: &mut Browser, lines: &Value| {
        let po = b.ok("POST", &pos, Some(order(lines.clone()))).await;
        let url = format!("{pos}/{}", po["id"].as_str().unwrap());
        b.ok("POST", &format!("{url}/mark-sent"), None).await;
        url
    };
    let receive = async |b: &mut Browser, url: &str, q: &str| {
        let body = json!({ "date": "2026-11-05", "lines": [{ "line": 0, "quantity": q }] });
        b.ok("POST", &format!("{url}/receive"), Some(body)).await
    };

    // (1) 100 ordered, 60 arrived, a bill for 60: matched, the order partly billed.
    let po1 = open(&mut omar, &paper).await;
    receive(&mut omar, &po1, "60").await;
    let b1 =
        omar.ok("POST", &format!("{po1}/bill"), Some(json!({ "date": "2026-11-06", "document_number": "GP-1" }))).await;
    let o = &b1["purchase_order"];
    assert_eq!(
        (b1["expense"]["net_amount"].as_str(), o["status"].as_str()),
        (Some("600.00"), Some("partially_billed"))
    );
    assert_eq!((o["lines"][0]["billed"].as_str(), &o["bills"][0]["variances"]), (Some("60"), &json!([])));
    // Nothing more arrived: nothing more to bill (no unit is billed twice).
    let (status, err) = omar.call("POST", &format!("{po1}/bill"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("nothing_to_bill")));
    // (2) A second bill for 50: more than arrived (110 of 60): held.
    let body = json!({ "date": "2026-11-07", "document_number": "GP-2", "lines": [{ "line": 0, "quantity": "50" }] });
    let b2 = omar.ok("POST", &format!("{po1}/bill"), Some(body)).await;
    let held = b2["expense"]["id"].as_str().unwrap().to_string();
    let v = &b2["purchase_order"]["bills"][1];
    assert_eq!(
        (
            v["variances"][0]["kind"].as_str(),
            v["variances"][0]["expected"].as_str(),
            v["variances"][0]["actual"].as_str()
        ),
        (Some("quantity"), Some("60"), Some("110"))
    );
    assert_eq!(v["hold"], "pending", "{v}");
    // Not offered for payment.
    let acc = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE070331234567890123456" })),
        )
        .await;
    let supplier =
        json!({ "name": "Gulf Paper Trading LLC", "trn": "100222333444003", "iban": "AE110300000000555666777" });
    ceo.ok("POST", &format!("{base}/suppliers"), Some(supplier)).await;
    let due = format!("{base}/payment-batches/bills?account_id={}", acc["id"].as_str().unwrap());
    let row = ceo.ok("GET", &due, None).await;
    let row = find(&row["bills"], "id", &held).unwrap();
    assert_eq!((row["state"].as_str(), row["ready"].as_bool()), (Some("on_hold"), Some(false)));
    let batch = json!({ "account_id": acc["id"], "expense_ids": [held] });
    let (status, err) = ceo.call("POST", &format!("{base}/payment-batches"), Some(batch.clone())).await;
    assert_eq!((status, err["fields"]["expense_ids.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("on_hold")));

    // (3) 3% above the order's price with a 2% tolerance: held; exactly 2% matches. Its maker (an admin) cannot
    // release it.
    let po2 = open(&mut sara, &paper).await;
    receive(&mut sara, &po2, "20").await;
    let priced = |n: &str, p: &str| json!({ "date": "2026-11-08", "document_number": n, "lines": [{ "line": 0, "quantity": "10", "unit_price": p }] });
    let b3 = sara.ok("POST", &format!("{po2}/bill"), Some(priced("GP-3", "10.30"))).await;
    let v = &b3["purchase_order"]["bills"][0]["variances"];
    assert_eq!(
        (v.as_array().unwrap().len(), v[0]["kind"].as_str(), v[0]["actual"].as_str()),
        (1, Some("price"), Some("103.00"))
    );
    let bill3 = b3["expense"]["id"].as_str().unwrap();
    let (status, err) = sara.call("POST", &format!("{po2}/bills/{bill3}/approve"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("own_document")));
    let b4 = sara.ok("POST", &format!("{po2}/bill"), Some(priced("GP-4", "10.20"))).await;
    assert_eq!(b4["purchase_order"]["bills"][1]["variances"], json!([]), "2% is within the tolerance");

    // An enlarged bill is a different exception, even with expense approvals off and another bill on this order.
    let revised = format!("{base}/expenses/{bill3}");
    let release = format!("{po2}/bills/{bill3}/approve");
    let before = ceo.ok("GET", &format!("{base}/approvals"), None).await;
    let stale = find(&before["requests"], "record_id", bill3).unwrap();
    let mut bill = omar.ok("GET", &revised, None).await;
    bill["net_amount"] = json!("1030");
    bill["vat_amount"] = json!("51.50");
    let mut changed = omar.ok("PUT", &revised, Some(bill)).await;
    let (status, err) = ceo.call("POST", &release, Some(json!({"updated_at":stale["updated_at"]}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("changed")));
    let waiting = ceo.ok("GET", &format!("{base}/approvals"), None).await;
    let now = find(&waiting["requests"], "record_id", bill3).unwrap();
    assert_eq!(num(&now["amount_aed"]), Decimal::new(108150, 2));
    assert_eq!(num(&now["variances"][0]["actual"]), Decimal::from(1030));
    ceo.ok("POST", &release, Some(json!({"updated_at":now["updated_at"]}))).await;
    changed["net_amount"] = json!("1100");
    changed["vat_amount"] = json!("55");
    omar.ok("PUT", &revised, Some(changed)).await;
    let row = ceo.ok("GET", &due, None).await;
    assert_eq!(find(&row["bills"], "id", bill3).unwrap()["state"], "on_hold");
    let p = ceo.ok("GET", &po2, None).await;
    assert_eq!(p["bills"][0]["hold"], "pending");
    assert_eq!(num(&p["bills"][0]["variances"][0]["actual"]), Decimal::from(1100));
    // A formerly compliant bill also acquires a hold when edited above the tolerance.
    let bill4 = b4["expense"]["id"].as_str().unwrap();
    let edit4 = format!("{base}/expenses/{bill4}");
    let mut matched = omar.ok("GET", &edit4, None).await;
    matched["net_amount"] = json!("103");
    matched["vat_amount"] = json!("5.15");
    omar.ok("PUT", &edit4, Some(matched)).await;
    assert_eq!(find(&ceo.ok("GET", &due, None).await["bills"], "id", bill4).unwrap()["state"], "on_hold");

    // (4) Approving the exception releases it for payment; the decision stays traceable.
    let queue = ceo.ok("GET", &format!("{base}/approvals"), None).await;
    let req = find(&queue["requests"], "record_id", &held).expect("queued").clone();
    assert_eq!((req["kind"].as_str(), req["can_decide"].as_bool()), (Some("bill"), Some(true)));
    assert_eq!(req["variances"][0]["kind"], "quantity");
    let approve = format!("{po1}/bills/{held}/approve");
    assert_eq!(omar.call("POST", &approve, Some(json!({}))).await.0, StatusCode::FORBIDDEN, "accountants never decide");
    let (status, err) = sara.call("POST", &format!("{po2}/bills/{held}/approve"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")), "not that order's bill");
    let decided = sara
        .ok(
            "POST",
            &approve,
            Some(json!({ "comment": "50 more came with the next delivery", "updated_at": req["updated_at"] })),
        )
        .await;
    assert_eq!(decided["status"], "approved");
    let row = ceo.ok("GET", &due, None).await;
    assert_eq!(find(&row["bills"], "id", &held).unwrap()["state"], "unpaid");
    ceo.ok("POST", &format!("{base}/payment-batches"), Some(batch)).await;
    let o = ceo.ok("GET", &po1, None).await;
    assert_eq!(o["bills"][1]["hold"], "approved");
    assert_eq!(o["bills"][1]["hold_request"]["decision"]["comment"], "50 more came with the next delivery");
    assert_eq!(o["bills"][1]["hold_request"]["decision"]["by_name"], "Sara");
    // A short delivery: the partly billed order is closed.
    let closed = omar.ok("POST", &format!("{po2}/close"), None).await;
    assert_eq!(closed["status"], "billed");
    assert_eq!(closed["can_receive"], false);
    assert_eq!(omar.call("POST", &format!("{po2}/bill"), Some(json!({}))).await.0, StatusCode::CONFLICT);

    // A 100-unit order of a stock item billed 40, 35 and 25 as the goods arrive: each bill clears its own receipt,
    // so cost of sales nets to zero and stock and payables are right at every step.
    let item = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Toner", "item_type": "G", "unit_code": "H87", "price": "30", "track_stock": true })),
        )
        .await;
    let toner = json!([{ "item_id": item["id"], "description": "Toner", "quantity": "100", "unit_code": "H87", "unit_price": "10", "tax_category": "S" }]);
    let po3 = open(&mut ceo, &toner).await;
    let l = format!("{base}/ledger/reports");
    for (i, q) in ["40", "35", "25"].iter().enumerate() {
        receive(&mut ceo, &po3, q).await;
        let b = ceo
            .ok(
                "POST",
                &format!("{po3}/bill"),
                Some(json!({ "date": "2026-11-20", "document_number": format!("TN-{i}") })),
            )
            .await;
        assert_eq!(b["expense"]["net_amount"], format!("{}.00", q.parse::<u32>().unwrap() * 10));
        assert!(b["purchase_order"]["bills"][i]["variances"].as_array().unwrap().is_empty());
    }
    let o = ceo.ok("GET", &po3, None).await;
    assert_eq!((o["status"].as_str(), o["lines"][0]["billed"].as_str()), (Some("billed"), Some("100")));
    assert_eq!(ceo.call("POST", &format!("{po3}/bill"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(num(&pl["cost_of_sales"]), Decimal::ZERO, "stock is not a cost until sold: {pl}");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-11-30"), None).await;
    assert_eq!(amount(&bs["assets"], "1200"), Decimal::from(1000));
    let tb = ceo.ok("GET", &format!("{l}/trial-balance?as_of=2026-11-30"), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");

    let prepaid = open(&mut omar, &toner).await;
    let bill =
        omar.ok("POST", &format!("{prepaid}/bill"), Some(json!({"date":"2026-11-02", "document_number":"GP-0"}))).await;
    assert_eq!(bill["purchase_order"]["status"], "billed");
    assert_eq!(bill["purchase_order"]["can_receive"], true);
    assert_eq!(receive(&mut omar, &prepaid, "99.9999").await["can_receive"], true);
    let done = receive(&mut omar, &prepaid, "0.0001").await;
    assert_eq!(done["can_receive"], false);
    assert_eq!(done["status"], "billed");
    for action in ["bill", "receive"] {
        assert_eq!(omar.call("POST", &format!("{prepaid}/{action}"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    }

    let after = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-11-30"), None).await;
    assert_eq!(amount(&after["assets"], "1200"), Decimal::from(2000));
    // Billed ahead, then received: the bill's cost moves into stock as the goods arrive.
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(num(&pl["cost_of_sales"]), Decimal::ZERO, "{pl}");
    let tb = ceo.ok("GET", &format!("{l}/trial-balance?as_of=2026-11-30"), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
    // Billed in full ahead, 60 arrive and the rest never comes: closed, it receives nothing more and is billed.
    let short = open(&mut omar, &toner).await;
    omar.ok("POST", &format!("{short}/bill"), Some(json!({"date":"2026-11-02", "document_number":"SH-1"}))).await;
    assert_eq!(omar.call("POST", &format!("{short}/close"), None).await.0, StatusCode::OK, "nothing arrived yet");
    let short = open(&mut omar, &toner).await;
    omar.ok("POST", &format!("{short}/bill"), Some(json!({"date":"2026-11-02", "document_number":"SH-2"}))).await;
    receive(&mut omar, &short, "60").await;
    let closed = omar.ok("POST", &format!("{short}/close"), None).await;
    assert_eq!((closed["status"].as_str(), closed["can_receive"].as_bool()), (Some("billed"), Some(false)));
    assert!(closed["closed_at"].is_string(), "{closed}");
    for action in ["receive", "close", "bill"] {
        assert_eq!(omar.call("POST", &format!("{short}/{action}"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    }
    let tb = ceo.ok("GET", &format!("{l}/trial-balance?as_of=2026-11-30"), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");

    // A supplier e-invoice for 100 units against 80 received: 20 units over even though its total is the order's,
    // found line by line (the e-invoice's line names the order line, BT-132).
    let po4 = open(&mut omar, &paper).await;
    receive(&mut omar, &po4, "80").await;
    let xml = include_str!("fixtures/supplier-invoice.xml")
        .replace("100123456700003", "100222333444003")
        .replace("GP-2026-0412", "GP-E-1")
        .replace(
            "<cbc:ID>1</cbc:ID>",
            "<cbc:ID>1</cbc:ID><cac:OrderLineReference><cbc:LineID>1</cbc:LineID></cac:OrderLineReference>",
        );
    let up = omar.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
    let po4_id = po4.rsplit('/').next().unwrap();
    let conv = omar
        .ok(
            "POST",
            &format!("{base}/inbound/{}/convert", up["id"].as_str().unwrap()),
            Some(json!({ "purchase_order_id": po4_id })),
        )
        .await;
    assert_eq!(conv["expense"]["net_amount"], "1000.00", "the invoice is booked as the supplier issued it");
    let o = ceo.ok("GET", &po4, None).await;
    let v = &o["bills"][0]["variances"];
    assert_eq!(
        (v.as_array().unwrap().len(), v[0]["expected"].as_str(), v[0]["actual"].as_str()),
        (1, Some("80"), Some("100"))
    );
    assert_eq!((o["bills"][0]["hold"].as_str(), o["lines"][0]["billed"].as_str()), (Some("pending"), Some("100")));

    // A supplier credit note bills no order, even one whose amount it matches: none is suggested, naming one is refused.
    let po5 = open(&mut omar, &paper).await;
    let cn = include_str!("fixtures/supplier-invoice.xml")
        .replace("100123456700003", "100222333444003")
        .replace("GP-2026-0412", "GP-CN-1")
        .replace("xsd:Invoice-2", "xsd:CreditNote-2")
        .replace("<Invoice ", "<CreditNote ")
        .replace("</Invoice>", "</CreditNote>")
        .replace("cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode", "cbc:CreditNoteTypeCode>381</cbc:CreditNoteTypeCode")
        .replace("cac:InvoiceLine", "cac:CreditNoteLine")
        .replace("cbc:InvoicedQuantity", "cbc:CreditedQuantity");
    let up = omar.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": cn }))).await;
    let cn_url = format!("{base}/inbound/{}", up["id"].as_str().unwrap());
    let detail = omar.ok("GET", &cn_url, None).await;
    assert_eq!((detail["kind"].as_str(), &detail["purchase_order"]), (Some("credit_note"), &Value::Null), "{detail}");
    let named = json!({ "purchase_order_id": po5.rsplit('/').next().unwrap() });
    let (status, err) = omar.call("POST", &format!("{cn_url}/convert"), Some(named)).await;
    assert_eq!(
        (status, err["fields"]["purchase_order_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    assert_eq!(ceo.ok("GET", &po5, None).await["status"], "sent", "not billed by it");

    // PO5 is an exact amount match, but IBT-013 names the cheaper order.
    let mut latest = ceo.ok("GET", &format!("{base}/approvals"), None).await["settings"].clone();
    latest["matching"]["price_tolerance_pct"] = json!("0");
    ceo.ok("PUT", &settings, Some(latest)).await;
    let mut cheaper = paper.clone();
    cheaper[0]["unit_price"] = json!("9.95");
    let a = open(&mut omar, &cheaper).await;
    receive(&mut omar, &a, "100").await;
    let order_a = omar.ok("GET", &a, None).await;
    let named = xml.replace("GP-E-1", "GP-E-2").replace(
        "<cac:TaxTotal>",
        &format!(
            "<cac:OrderReference><cbc:ID>{}</cbc:ID></cac:OrderReference><cac:TaxTotal>",
            order_a["number"].as_str().unwrap()
        ),
    );
    let up = omar.ok("POST", &format!("{base}/inbound"), Some(json!({"xml":named}))).await;
    let path = format!("{base}/inbound/{}", up["id"].as_str().unwrap());
    assert_eq!(omar.ok("GET", &path, None).await["purchase_order"]["id"], order_a["id"]);
    let bill = format!("{path}/convert");
    let wrong = json!({"purchase_order_id":po5.rsplit('/').next().unwrap(),"allow_duplicate":true});
    assert_eq!(omar.call("POST", &bill, Some(wrong)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    omar.ok("POST", &bill, Some(json!({"purchase_order_id":order_a["id"],"allow_duplicate":true}))).await;
    let posted = omar.ok("GET", &a, None).await;
    assert_eq!(posted["bills"][0]["variances"][0]["kind"], "price");
    assert_eq!(num(&posted["bills"][0]["variances"][0]["expected"]), Decimal::from(995));
    assert_eq!(omar.ok("GET", &po5, None).await["status"], "sent");

    let manual = open(&mut omar, &cheaper).await;
    receive(&mut omar, &manual, "100").await;
    let m = omar.ok("GET", &manual, None).await;
    let formatted = m["number"].as_str().unwrap().to_lowercase().replace('-', " ");
    for (n, reference) in [formatted.as_str(), "NA", "Seller-42"].iter().enumerate() {
        let doc =
            named.replace(order_a["number"].as_str().unwrap(), reference).replace("GP-E-2", &format!("GP-REF-{n}"));
        let up = omar.ok("POST", &format!("{base}/inbound"), Some(json!({"xml":doc}))).await;
        let path = format!("{base}/inbound/{}", up["id"].as_str().unwrap());
        let d = omar.ok("GET", &path, None).await;
        match n {
            0 => assert_eq!(d["purchase_order"]["id"], m["id"]),
            1 => assert_eq!(d["purchase_order"]["id"], po5.rsplit('/').next().unwrap()),
            _ => {
                assert!(d["purchase_order"].is_null());
                assert!(d["order_choices"].as_array().unwrap().iter().any(|o| o["id"] == m["id"]));
                omar.ok(
                    "POST",
                    &format!("{path}/convert"),
                    Some(json!({"purchase_order_id":m["id"],"allow_duplicate":true})),
                )
                .await;
                let o = omar.ok("GET", &manual, None).await;
                assert_eq!(o["bills"][0]["hold"], "pending");
                assert_eq!(num(&o["bills"][0]["variances"][0]["expected"]), Decimal::from(995));
                assert_eq!(num(&o["bills"][0]["variances"][0]["actual"]), Decimal::from(1000));
            }
        }
    }

    receive(&mut omar, &po5, "100").await;
    let freight = xml.replace("GP-E-1","GP-E-3").replace("<cac:TaxTotal>", r#"
        <cac:AllowanceCharge><cbc:ChargeIndicator>true</cbc:ChargeIndicator><cbc:AllowanceChargeReason>FREIGHT</cbc:AllowanceChargeReason><cbc:Amount currencyID="AED">75.00</cbc:Amount>
        <cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:TaxCategory></cac:AllowanceCharge>
        <cac:TaxTotal>"#).replace(">50.00<",">53.75<").replace(">1050.00<",">1128.75<")
        .replace(">1000.00</cbc:TaxableAmount>",">1075.00</cbc:TaxableAmount>")
        .replace(">1000.00</cbc:TaxExclusiveAmount>",r#">1075.00</cbc:TaxExclusiveAmount><cbc:ChargeTotalAmount currencyID="AED">75.00</cbc:ChargeTotalAmount>"#);
    let up = omar.ok("POST", &format!("{base}/inbound"), Some(json!({"xml":freight}))).await;
    let path = format!("{base}/inbound/{}/convert", up["id"].as_str().unwrap());
    omar.ok("POST", &path, Some(json!({"purchase_order_id":po5.rsplit('/').next().unwrap()}))).await;
    let posted = omar.ok("GET", &po5, None).await;
    let bill = &posted["bills"][0];
    assert_eq!(bill["hold"], "pending");
    assert_eq!(bill["variances"][0]["kind"], "unordered");
    assert_eq!(num(&bill["variances"][0]["actual"]), Decimal::from(75));

    let mut delivered = paper.clone();
    delivered
        .as_array_mut()
        .unwrap()
        .push(json!({"description":"Freight","quantity":"1","unit_code":"C62","unit_price":"75","tax_category":"S"}));
    let po = open(&mut omar, &delivered).await;
    omar.ok(
        "POST",
        &format!("{po}/receive"),
        Some(json!({"date":"2026-11-05","lines":[{"line":0,"quantity":"100"},{"line":1,"quantity":"1"}]})),
    )
    .await;
    let up = omar.ok("POST", &format!("{base}/inbound"), Some(json!({"xml":freight.replace("GP-E-3","GP-E-4")}))).await;
    let path = format!("{base}/inbound/{}/convert", up["id"].as_str().unwrap());
    let result = omar
        .ok("POST", &path, Some(json!({"purchase_order_id":po.rsplit('/').next().unwrap(),"allow_duplicate":true})))
        .await;
    assert_eq!(result["expense"]["net_amount"], "1075.00");
    let o = omar.ok("GET", &po, None).await;
    assert_eq!(o["status"], "billed");
    assert_eq!(o["lines"][1]["billed"], "1");
    assert_eq!(o["bills"][0]["variances"], json!([]));

    // The assistant bills the order the invoice names: 100 at 10.00 against 9.95 is held, as on the screen. A reference
    // that is no order of ours is booked without one and said so.
    let asked = open(&mut omar, &cheaper).await;
    receive(&mut omar, &asked, "100").await;
    let number = omar.ok("GET", &asked, None).await["number"].as_str().unwrap().to_string();
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let scope = json!({ "name": "Agent", "scope": "write", "expires_days": 30 });
    let token = ceo.ok("POST", &format!("{base}/tokens"), Some(scope)).await["token"].as_str().unwrap().to_string();
    let mut api = Browser::new(&app);
    for (invoice, reference) in [("GP-AI-1", number.as_str()), ("GP-AI-2", "Seller-43")] {
        let doc = named.replace(order_a["number"].as_str().unwrap(), reference).replace("GP-E-2", invoice);
        omar.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": doc }))).await;
        let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "import_inbound_invoice", "arguments": { "invoice": invoice } } });
        let mut req = api.request("POST", "/mcp", &rpc.to_string(), false);
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (_, answer) = api.send(req).await;
        let out = &answer["result"]["structuredContent"];
        let billed = reference == number;
        assert_eq!(out["purchase_order"].as_str(), billed.then_some(number.as_str()), "{answer}");
        assert_eq!(out["purchase_order_not_matched"], !billed, "{answer}");
    }
    let o = omar.ok("GET", &asked, None).await;
    assert_eq!((o["bills"].as_array().unwrap().len(), o["bills"][0]["hold"].as_str()), (1, Some("pending")));
    let v = &o["bills"][0]["variances"][0];
    assert_eq!((num(&v["expected"]), num(&v["actual"])), (Decimal::from(995), Decimal::from(1000)));
}

fn tb_amount(tb: &Value, code: &str) -> Decimal {
    find(&tb["rows"], "code", code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
}

/// B092: invoices, credit notes, purchase orders and manual journals wait for an admin or the owner other than the
/// maker (as expenses do: accountants always, admins above the kind's threshold, the owner never); an invoice gets its
/// number when approved, a journal posts when approved, an order goes out once approved; nobody approves their own;
/// a version changed after it was submitted is not approved; no assistant tool approves.
#[tokio::test]
async fn document_approvals() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "docapr").await;
    let mut sara = member(&app, &mut ceo, &base, &inbox, ("Sara", "admin", &run)).await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let rules = json!({
        "invoices": { "enabled": true, "threshold_aed": "50000" }, "credit_notes": { "enabled": true },
        "purchase_orders": { "enabled": true, "threshold_aed": "10000" }, "journals": { "enabled": true }
    });
    let saved = ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(rules)).await;
    assert_eq!((saved["invoices"]["threshold_aed"].as_str(), saved["enabled"].as_bool()), (Some("50000"), Some(false)));
    // The expense route changes only the expenses' rule.
    ceo.ok(
        "PUT",
        &format!("{base}/expense-approvals/settings"),
        Some(json!({ "enabled": false, "updated_at":saved["updated_at"] })),
    )
    .await;
    let s = ceo.ok("GET", &format!("{base}/approvals"), None).await["settings"].clone();
    assert_eq!(s["journals"]["enabled"], true);

    let customer = ceo
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC",
             "trn": "100999888777003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })))
        .await;
    let invoices = format!("{base}/invoices");
    let draft = async |b: &mut Browser, price: &str| {
        let inv = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] });
        b.ok("POST", &invoices, Some(inv)).await["id"].as_str().unwrap().to_string()
    };
    // (1) An accountant issuing 60,000 (above 50,000): 202, waiting, no number used.
    let big = draft(&mut omar, "100").await;
    let path = format!("{invoices}/{big}");
    let mut edited = omar.ok("GET", &path, None).await;
    let reviewed = json!({ "updated_at": edited["updated_at"] });
    edited["lines"][0]["unit_price"] = json!("57142.86");
    let latest = omar.ok("PUT", &path, Some(edited)).await;
    let (status, err) = omar.call("POST", &format!("{path}/issue"), Some(reviewed)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoice_changed")));
    let (status, out) =
        omar.call("POST", &format!("{path}/issue"), Some(json!({"updated_at": latest["updated_at"]}))).await;
    assert_eq!(
        (status, out["number"].clone(), out["status"].as_str()),
        (StatusCode::ACCEPTED, Value::Null, Some("draft"))
    );
    assert_eq!(
        (out["approval"]["status"].as_str(), out["approval"]["amount_aed"].as_str()),
        (Some("pending"), Some("60000.00"))
    );
    wait_mail(&inbox, "Omar sent this for approval: invoice · Oasis Retail LLC · AED 60,000.00").await;
    let queue = sara.ok("GET", &format!("{base}/approvals"), None).await;
    let req = find(&queue["requests"], "record_id", &big).expect("queued").clone();
    assert_eq!(
        (req["kind"].as_str(), req["submitted_by_name"].as_str(), req["can_decide"].as_bool()),
        (Some("invoice"), Some("Omar"), Some(true))
    );
    assert_eq!(
        sara.ok("GET", &format!("{base}/expense-approvals/count"), None).await["pending"],
        1,
        "the badge counts it"
    );
    assert_eq!(omar.call("POST", &format!("{invoices}/{big}/approve"), Some(json!({}))).await.0, StatusCode::FORBIDDEN);
    // An unchanged draft resubmitted during approval changes the request version. A failed
    // decision cannot consume an invoice number or let the invoice out of the queue.
    let mut tx = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar(
        "UPDATE approval_requests SET updated_at=updated_at+interval '1 second' WHERE id=$1::uuid RETURNING pg_backend_pid()"
    ).bind(req["id"].as_str().unwrap()).fetch_one(&mut *tx).await.unwrap();
    let path = format!("{invoices}/{big}/approve");
    let (stale, ()) = tokio::join!(sara.call("POST", &path, Some(json!({"updated_at":req["updated_at"]}))), async {
        common::wait_behind(&db, holder, 1).await;
        tx.commit().await.unwrap();
    });
    assert_eq!(stale.0, StatusCode::CONFLICT);
    let unchanged = ceo.ok("GET", &format!("{invoices}/{big}"), None).await;
    assert_eq!(unchanged["status"], "draft");
    assert!(unchanged["number"].is_null());
    let queue = sara.ok("GET", &format!("{base}/approvals"), None).await;
    let req = find(&queue["requests"], "record_id", &big).expect("still pending");
    // (2) An admin's approval issues it with the next number of the series.
    sara.ok("POST", &format!("{invoices}/{big}/approve"), Some(json!({ "updated_at": req["updated_at"] }))).await;
    let issued = ceo.ok("GET", &format!("{invoices}/{big}"), None).await;
    assert_eq!(issued["status"], "issued");
    let first = issued["number"].as_str().unwrap().to_string();
    wait_mail(&inbox, "Sara approved your invoice · Oasis Retail LLC").await;
    // (3) An admin above the threshold waits too, and cannot approve her own: the owner does.
    let hers = draft(&mut sara, "57142.86").await;
    let customer_path = format!("{base}/customers/{}", customer["id"].as_str().unwrap());
    let mut buyer = ceo.ok("GET", &customer_path, None).await;
    buyer["credit_hold"] = json!(true);
    ceo.ok("PUT", &customer_path, Some(buyer)).await;
    let policy = format!("{base}/sales/settings");
    ceo.ok("PUT", &policy, Some(json!({"credit":{"mode":"block"}}))).await;
    let reason = json!({"credit_override_reason":"Bank guarantee received"});
    let issue = format!("{invoices}/{hers}/issue");
    assert_eq!(omar.call("POST", &issue, Some(reason.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        sara.call("POST", &issue, Some(json!({"credit_override_reason":"no"}))).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(sara.call("POST", &issue, Some(reason)).await.0, StatusCode::ACCEPTED);
    // The approver sees the reason that approving uses.
    let queue = ceo.ok("GET", &format!("{base}/approvals"), None).await;
    let req = find(&queue["requests"], "record_id", &hers).expect("queued").clone();
    assert_eq!(req["credit_override_reason"], "Bank guarantee received");
    let (status, err) = sara.call("POST", &format!("{invoices}/{hers}/approve"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("own_document")));
    ceo.ok("POST", &format!("{invoices}/{hers}/approve"), Some(json!({}))).await;
    let issued = ceo.ok("GET", &format!("{invoices}/{hers}"), None).await;
    assert_eq!(issued["credit_check"]["reason"], "Bank guarantee received");
    ceo.ok("PUT", &policy, Some(json!({"credit":{"mode":"off"}}))).await;
    // Below the threshold an admin issues at once: numbers stay gapless.
    let small = draft(&mut sara, "100").await;
    let (status, small_out) = sara.call("POST", &format!("{invoices}/{small}/issue"), None).await;
    assert_eq!(status, StatusCode::OK);
    let seq = |n: &str| n.trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<u32>().unwrap();
    let second = ceo.ok("GET", &format!("{invoices}/{hers}"), None).await["number"].as_str().unwrap().to_string();
    assert_eq!((seq(&second), seq(small_out["number"].as_str().unwrap())), (seq(&first) + 1, seq(&first) + 2));
    // An accountant's submission gives no reason: approving past the credit asks the approver for one.
    ceo.ok("PUT", &policy, Some(json!({"credit":{"mode":"block"}}))).await;
    let his = draft(&mut omar, "100").await;
    assert_eq!(omar.call("POST", &format!("{invoices}/{his}/issue"), None).await.0, StatusCode::ACCEPTED);
    let approve = format!("{invoices}/{his}/approve");
    let (status, err) = ceo.call("POST", &approve, Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_hold")));
    ceo.ok("POST", &approve, Some(json!({ "credit_override_reason": "Paid in advance" }))).await;
    let issued = ceo.ok("GET", &format!("{invoices}/{his}"), None).await;
    assert_eq!(
        (
            issued["status"].as_str(),
            issued["credit_check"]["outcome"].as_str(),
            issued["credit_check"]["reason"].as_str()
        ),
        (Some("issued"), Some("overridden"), Some("Paid in advance"))
    );
    ceo.ok("PUT", &policy, Some(json!({"credit":{"mode":"off"}}))).await;
    // Rejecting needs a reason; the draft stays unnumbered and shows why.
    let other = draft(&mut omar, "57142.86").await;
    omar.ok("POST", &format!("{invoices}/{other}/issue"), None).await;
    let (status, err) = ceo.call("POST", &format!("{invoices}/{other}/reject"), Some(json!({}))).await;
    assert_eq!((status, err["fields"]["comment"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    ceo.ok("POST", &format!("{invoices}/{other}/reject"), Some(json!({ "comment": "Wrong customer" }))).await;
    wait_mail(&inbox, "rejected your invoice · Oasis Retail LLC").await;
    // Changed after it was submitted: the old version is not approved; issuing again submits the new one.
    let edited = draft(&mut omar, "57142.86").await;
    omar.ok("POST", &format!("{invoices}/{edited}/issue"), None).await;
    let mut body = omar.ok("GET", &format!("{invoices}/{edited}"), None).await;
    body["lines"][0]["unit_price"] = json!("60000");
    omar.ok("PUT", &format!("{invoices}/{edited}"), Some(body)).await;
    let (status, err) = ceo.call("POST", &format!("{invoices}/{edited}/approve"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("changed")));
    assert_eq!(omar.call("POST", &format!("{invoices}/{edited}/issue"), None).await.0, StatusCode::ACCEPTED);
    ceo.ok("POST", &format!("{invoices}/{edited}/approve"), Some(json!({}))).await;
    assert_eq!(ceo.ok("GET", &format!("{invoices}/{edited}"), None).await["totals"]["tax_inclusive"], "63000.00");
    // A credit note waits too (any amount, no threshold).
    let cn = ceo.ok("POST", &format!("{invoices}/{big}/credit-note"), Some(json!({}))).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    let (status, _) = omar.call("POST", &format!("{invoices}/{cn_id}/issue"), None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let state = ceo.ok("GET", &format!("{invoices}/{cn_id}"), None).await;
    assert_eq!((state["status"].as_str(), state["approval"]["kind"].as_str()), (Some("draft"), Some("credit_note")));
    // Crediting and re-issuing an invoice issues its credit note at once: refused while credit notes wait.
    let (status, err) = omar.call("POST", &format!("{invoices}/{big}/reissue"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("approval_required")), "{err}");

    // (4) A pending journal is not in the trial balance; approved, it is.
    let journal = json!({ "date": "2026-12-01", "memo": "Accrued rent December", "lines": [
        { "account": "6100", "debit": "5000", "credit": "0" }, { "account": "2500", "debit": "0", "credit": "5000" } ] });
    let (status, j) = omar.call("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    assert_eq!((status, j["approval"].as_str()), (StatusCode::ACCEPTED, Some("pending")));
    let jid = j["id"].as_str().unwrap().to_string();
    let tb = format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31");
    assert_eq!(tb_amount(&ceo.ok("GET", &tb, None).await, "6100"), Decimal::ZERO, "not posted while pending");
    let listed = ceo.ok("GET", &format!("{base}/ledger/journals"), None).await;
    let row = find(&listed, "id", &jid).unwrap();
    assert_eq!((row["posted"].as_bool(), row["approval"]["status"].as_str()), (Some(false), Some("pending")));
    let (status, err) = omar.call("POST", &format!("{base}/ledger/journals/{jid}/reverse"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_posted")));
    sara.ok("POST", &format!("{base}/ledger/journals/{jid}/approve"), Some(json!({}))).await;
    assert_eq!(tb_amount(&ceo.ok("GET", &tb, None).await, "6100"), Decimal::from(5000));
    // Re-entry is safe only when the reversal posts. A rejection leaves the original open for another attempt.
    let journals = format!("{base}/ledger/journals");
    for decision in ["reject", "approve"] {
        let (status, r) =
            omar.call("POST", &format!("{journals}/{jid}/reverse"), Some(json!({"date":"2026-12-02"}))).await;
        assert_eq!((status, r["approval"].as_str()), (StatusCode::ACCEPTED, Some("pending")));
        let list = ceo.ok("GET", &journals, None).await;
        let original = find(&list, "id", &jid).unwrap();
        assert_eq!(original["reversed"], false);
        assert_eq!(original["reversal_pending"], true);
        let rid = r["id"].as_str().unwrap();
        sara.ok("POST", &format!("{journals}/{rid}/{decision}"), Some(json!({"comment":"Checked the amount"}))).await;
        let list = ceo.ok("GET", &journals, None).await;
        let original = find(&list, "id", &jid).unwrap();
        assert_eq!(original["reversed"], decision == "approve");
        assert_eq!(original["reversal_pending"], false);
        assert_eq!(
            tb_amount(&ceo.ok("GET", &tb, None).await, "6100"),
            Decimal::from(if decision == "approve" { 0 } else { 5000 })
        );
    }
    // The owner's journal posts at once.
    let (status, _) = ceo
        .call("POST", &format!("{base}/ledger/journals"), Some(json!({ "date": "2026-12-02", "memo": "Owner fix", "lines": [
            { "account": "6100", "debit": "1", "credit": "0" }, { "account": "2500", "debit": "0", "credit": "1" } ] })))
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // Purchase orders above 10,000 wait before they go out.
    let pos = format!("{base}/purchase-orders");
    let po = omar
        .ok("POST", &pos, Some(json!({ "supplier": { "name": "Steel Co", "email": "orders@steel.example" }, "issue_date": "2026-12-01",
             "currency": "AED", "lines": [{ "description": "Beams", "quantity": "10", "unit_code": "C62", "unit_price": "2000", "tax_category": "S" }] })))
        .await;
    let po_url = format!("{pos}/{}", po["id"].as_str().unwrap());
    let (status, out) = omar.call("POST", &format!("{po_url}/mark-sent"), None).await;
    assert_eq!(
        (status, out["status"].as_str(), out["approval"]["status"].as_str()),
        (StatusCode::ACCEPTED, Some("draft"), Some("pending"))
    );
    let (status, _) = omar.call("POST", &format!("{po_url}/email"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "emailing waits too");
    sara.ok("POST", &format!("{po_url}/approve"), Some(json!({ "comment": "Budgeted" }))).await;
    let sent = omar.ok("POST", &format!("{po_url}/mark-sent"), None).await;
    assert_eq!(sent["status"], "sent");

    // (5) No assistant or MCP tool decides on these approvals: tools named for them only list the queue.
    for name in fiscenvo::registry::tools().map(|t| t.name).filter(|n| n.contains("approv") || n.contains("reject")) {
        let ours =
            ["invoice", "credit", "order", "journal", "bill", "expense", "document"].iter().any(|k| name.contains(k));
        assert!(!ours || name.starts_with("list_"), "{name} decides an approval");
    }
}

/// The decision on an invoice, an expense and an expense claim goes to who submitted them, and the reminder of a document
/// to the member asked for it, only while they are a member: not once revoked, nor after the last day of their membership.
#[tokio::test]
async fn nobody_who_left_is_written_to() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "left").await;
    let saved =
        ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(json!({ "invoices": { "enabled": true } }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/expense-approvals/settings"),
        Some(json!({ "enabled": true, "updated_at": saved["updated_at"] })),
    )
    .await;
    let customer = ceo
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC",
             "trn": "100999888777003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })))
        .await;
    let today = fiscenvo::invoices::today();
    let id = |v: &Value| v["id"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    let mut submitted = Vec::new();
    let mut users = Vec::new();
    for name in ["Sara", "Omar", "Lina"] {
        let mut b = member(&app, &mut ceo, &base, &inbox, (name, "accountant", &run)).await;
        let user = id(&b.ok("GET", "/api/me", None).await["user"]);
        let invoice = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": today.to_string(), "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] });
        let invoice = id(&b.ok("POST", &format!("{base}/invoices"), Some(invoice)).await);
        let (status, out) = b.call("POST", &format!("{base}/invoices/{invoice}/issue"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        let expense = json!({ "date": today.to_string(), "supplier_name": format!("{name} Supplies"), "description": "Chairs",
            "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "0", "treatment": "zero", "recoverable_percent": "100" });
        let expense = b.ok("POST", &format!("{base}/expenses"), Some(expense)).await;
        assert_eq!(expense["approval"], "pending");
        let claim = id(&b.ok("POST", &format!("{base}/claims"), Some(json!({ "title": "Visit" }))).await);
        let receipt = json!({ "date": today.to_string(), "supplier_name": "Taxi", "amount": "50", "vat_amount": "0",
                              "vat_document": "none", "category": "travel", "notes": "To the customer" });
        b.ok("POST", &format!("{base}/claims/{claim}/receipts"), Some(receipt)).await;
        b.ok("POST", &format!("{base}/claims/{claim}/submit"), None).await;
        let request = json!({ "title": format!("Timesheet of {name}"), "member_id": user, "send": true,
                              "due_date": (today + time::Duration::days(1)).to_string() });
        assert_eq!(ceo.ok("POST", &format!("{base}/files/requests"), Some(request)).await["emailed"], true);
        submitted.extend([
            format!("invoices/{invoice}"),
            format!("expenses/{}", id(&expense)),
            format!("claims/{claim}"),
        ]);
        users.push(user);
    }
    // Omar is revoked; Lina's last day has passed and the hourly housekeeping has not run yet.
    ceo.ok("DELETE", &format!("{base}/members/{}", users[1]), None).await;
    sqlx::query("UPDATE memberships SET valid_until = now() - interval '1 second' WHERE user_id = $1::uuid")
        .bind(&users[2])
        .execute(&db)
        .await
        .unwrap();
    for path in &submitted {
        let mut no = json!({ "comment": "Customer is insolvent" });
        if path.starts_with("claims/") {
            no["updated_at"] = ceo.ok("GET", &format!("{base}/{path}"), None).await["updated_at"].clone();
        }
        ceo.ok("POST", &format!("{base}/{path}/reject"), Some(no)).await;
    }
    assert_eq!(ceo.ok("POST", &format!("{base}/automation/run"), None).await["files"]["reminded"], 1);
    let letters = |name: &str| {
        let to = format!("{}-{run}@falcon.ae", name.to_lowercase());
        let inbox = inbox.lock().unwrap();
        let about = |m: &String| {
            let text = common::decode_mail(m);
            text.contains("rejected your") || text.contains("Reminder: ")
        };
        inbox.iter().filter(|m| m.contains(&to) && about(m)).count()
    };
    for _ in 0..100 {
        if letters("Sara") == 4 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!((letters("Sara"), letters("Omar"), letters("Lina")), (4, 0, 0));
}

/// The maker's save committing after the approver's check and before the issue (`approvals::decide`), then the issue
/// the approval makes.
async fn approve_after_a_save(
    axum::extract::State(st): axum::extract::State<AppState>,
    ctx: fiscenvo::company::CompanyCtx,
    axum::extract::Path((_, id)): axum::extract::Path<(uuid::Uuid, uuid::Uuid)>,
) -> Result<axum::Json<Value>, fiscenvo::error::AppError> {
    let mut s = fiscenvo::invoices::load_any(&st, &ctx, id, true).await?;
    let approved = fiscenvo::rfc3339(s.updated_at);
    s.doc.input.lines[0].unit_price = Decimal::from(99_000);
    fiscenvo::invoices::save(&st, &ctx, &mut s).await?;
    let issued = fiscenvo::invoices::issue_with(&st, &ctx, id, None, None, Some(&approved)).await?;
    Ok(axum::Json(json!({ "number": issued.number })))
}

/// An approval issues only the version it was given for: a save landing between its check and the issue is refused,
/// and the draft stays unnumbered.
#[tokio::test]
async fn an_approval_issues_only_the_version_approved() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let state = AppState::new(db, cfg);
    let app = app(state.clone());
    let (mut ceo, base, _) = company(&app, &inbox, "aprrace").await;
    let customer = ceo
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC",
             "trn": "100999888777003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })))
        .await;
    let draft = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": fiscenvo::invoices::today().to_string(),
        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let id = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    let mut race = ceo.clone();
    race.app = axum::Router::new()
        .route("/api/companies/{cid}/approve-race-test/{id}", axum::routing::post(approve_after_a_save))
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), fiscenvo::auth::require_session))
        .with_state(state.clone());
    let (status, out) = race.call("POST", &format!("{base}/approve-race-test/{id}"), None).await;
    assert_eq!((status, out["error"].as_str()), (StatusCode::CONFLICT, Some("invoice_changed")), "{out}");
    let now = ceo.ok("GET", &format!("{base}/invoices/{id}"), None).await;
    assert_eq!((now["status"].as_str(), now["number"].as_str()), (Some("draft"), None), "{now}");
}

#[tokio::test]
async fn stale_approval_settings_cannot_replace_the_other_rules() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut owner, base, _) = company(&app, &inbox, "rules").await;
    let docs = format!("{base}/approvals/settings");
    let costs = format!("{base}/expense-approvals/settings");
    let mut stale = owner.ok("PUT", &docs, Some(json!({"enabled":false}))).await;
    let fresh = owner
        .ok("PUT", &costs, Some(json!({"enabled":true, "threshold_aed":"500", "updated_at":stale["updated_at"]})))
        .await;
    stale["invoices"]["enabled"] = json!(true);
    let (status, err) = owner.call("PUT", &docs, Some(stale)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("approvals_changed")));
    let mut latest = owner.ok("GET", &format!("{base}/approvals"), None).await["settings"].clone();
    assert_eq!(latest["threshold_aed"], "500");
    latest["invoices"]["enabled"] = json!(true);
    owner.ok("PUT", &docs, Some(latest)).await;
    assert_eq!(
        owner.call("PUT", &costs, Some(json!({"enabled":false,"updated_at":fresh["updated_at"]}))).await.0,
        StatusCode::CONFLICT
    );
}

/// What a schedule makes waits for approval as the document of the member who set it up would, whoever opens the company
/// first: an accountant's 21,000 waits though the owner's visit made it, the owner's is booked though the accountant's
/// did. A schedule that does not say who set it up counts as an accountant's.
#[tokio::test]
async fn a_schedule_waits_for_approval_as_its_maker_would() {
    let Some((app, inbox, db)) = start().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("maker-{run}@falcon.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let key = made["recovery_key"].as_str().unwrap();
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let saved = ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    let rules = json!({ "enabled": true, "invoices": { "enabled": true }, "updated_at": saved["updated_at"] });
    ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(rules)).await;
    let customer = ceo
        .ok("POST", &format!("{base}/customers"), Some(json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC",
             "trn": "100999888777003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })))
        .await["id"]
        .clone();
    let today = fiscenvo::invoices::today().to_string();
    let rent = |supplier: &str| {
        json!({ "frequency": "monthly", "start_date": today, "max_runs": 1, "book": true,
                "bill": { "supplier_name": supplier, "description": "Rent", "category": "rent", "currency": "AED",
                          "net_amount": "20000", "vat_amount": "1000", "treatment": "standard" } })
    };
    let sale = json!({ "frequency": "monthly", "start_date": today, "max_runs": 1, "auto_issue": true,
        "template": { "kind": "invoice", "customer_id": customer, "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] } });
    let (bills, sales, visit) =
        (format!("{base}/recurring-bills"), format!("{base}/recurring"), format!("{base}/automation/run"));
    let made_by = async |b: &mut Browser, path: &str, schedule: &Value| {
        let id = b.ok("POST", path, Some(schedule.clone())).await["id"].as_str().unwrap().to_string();
        format!("{path}/{id}")
    };
    let status = async |b: &mut Browser, schedule: &str| {
        b.ok("GET", schedule, None).await["history"][0]["status"].as_str().unwrap().to_string()
    };

    // The owner opens the company first.
    let (his, hers) =
        (made_by(&mut omar, &bills, &rent("Omar Rent")).await, made_by(&mut ceo, &bills, &rent("Aisha Rent")).await);
    let (his_sale, her_sale) = (made_by(&mut omar, &sales, &sale).await, made_by(&mut ceo, &sales, &sale).await);
    ceo.ok("POST", &visit, None).await;
    assert_eq!((status(&mut ceo, &his).await, status(&mut ceo, &hers).await), ("pending".into(), "booked".into()));
    assert_eq!(
        (status(&mut ceo, &his_sale).await, status(&mut ceo, &her_sale).await),
        ("draft".into(), "issued".into())
    );
    let queue = ceo.ok("GET", &format!("{base}/expense-approvals"), None).await;
    let waiting = find(&queue["pending"], "supplier_name", "Omar Rent").expect("waits");
    assert_eq!(waiting["submitted_by_name"], "Omar", "{queue}");
    // The accountant does. Changed by the owner, a schedule is the owner's; one that names nobody is an accountant's.
    let taken_over = made_by(&mut omar, &bills, &rent("Taken over")).await;
    let hers = made_by(&mut ceo, &bills, &rent("Aisha Rent 2")).await;
    ceo.ok("PUT", &taken_over, Some(rent("Taken over"))).await;
    omar.ok("POST", &visit, None).await;
    assert_eq!(
        (status(&mut ceo, &hers).await, status(&mut ceo, &taken_over).await),
        ("booked".into(), "booked".into())
    );
    let old = made_by(&mut ceo, &bills, &rent("Old Rent")).await;
    common::edit_sealed(&db, &base, key, "recurring", old.rsplit('/').next().unwrap(), |s| {
        s.as_object_mut().unwrap().remove("maker").expect("kept");
    })
    .await;
    ceo.ok("POST", &visit, None).await;
    assert_eq!(status(&mut ceo, &old).await, "pending");
}

/// The first day of the month `back` months before this one (UAE time), and the last day of that month.
fn month(back: i32) -> (time::Date, time::Date) {
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let n = today.year() * 12 + i32::from(u8::from(today.month())) - 1 - back;
    let m = time::Month::try_from((n.rem_euclid(12) + 1) as u8).unwrap();
    let first = time::Date::from_calendar_date(n.div_euclid(12), m, 1).unwrap();
    (first, first.replace_day(time::util::days_in_month(m, first.year())).unwrap())
}

/// B090: recurring bills and journals. A monthly bill from three months back catches up with exactly three bills, each
/// covering its month, made once even by two runs at the same moment; expected bills stay out of the books until the
/// supplier's invoice confirms one or its e-invoice replaces one; a journal accrual is reversed on the 1st; a run into
/// closed books pauses its schedule with the reason, and closing the books makes no second copy of a month.
#[tokio::test]
async fn recurring_bills_and_journals() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "recur").await;
    let bills = format!("{base}/recurring-bills");
    let (start, _) = month(2);
    let rent = json!({ "frequency": "monthly", "interval": 1, "start_date": start.to_string(),
        "bill": { "supplier_name": "Gulf Paper Trading LLC", "supplier_trn": "100222333444003", "description": "Paper subscription",
                  "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" } });
    let (status, err) =
        ceo.call("POST", &bills, Some(json!({ "frequency": "monthly", "start_date": start.to_string() }))).await;
    assert_eq!((status, err["fields"]["bill"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let mut bad = rent.clone();
    bad["bill"]["net_amount"] = json!("-5");
    let (status, err) = ceo.call("POST", &bills, Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert!(err["fields"].as_object().unwrap().keys().all(|k| k.starts_with("bill.")), "{err}");
    let s = ceo.ok("POST", &bills, Some(rent)).await;
    let sid = s["id"].as_str().unwrap().to_string();
    assert_eq!(
        (s["kind"].as_str(), s["name"].as_str(), s["next_run"].as_str()),
        (Some("bill"), Some("Gulf Paper Trading LLC"), Some(start.to_string().as_str()))
    );
    assert!(
        ceo.ok("GET", &format!("{base}/recurring"), None)
            .await
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != sid.as_str()),
        "invoices list their own"
    );
    assert_eq!(ceo.call("GET", &format!("{base}/recurring/{sid}"), None).await.0, StatusCode::NOT_FOUND);

    // Two runs at the same moment: one bill a month, three months caught up.
    let run = format!("{base}/automation/run");
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &run, None), tab.call("POST", &run, None));
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK), "{} / {}", a.1, b.1);
    ceo.ok("POST", &run, None).await;
    let detail = ceo.ok("GET", &format!("{bills}/{sid}"), None).await;
    let history = detail["history"].as_array().unwrap();
    assert_eq!(history.len(), 3, "{detail}");
    assert!(history.iter().all(|h| h["status"] == "expected"), "{detail}");
    let mine = |list: &Value| -> Vec<Value> {
        let mut v: Vec<Value> = list
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["supplier_name"] == "Gulf Paper Trading LLC")
            .cloned()
            .collect();
        v.sort_by_key(|e| e["date"].as_str().unwrap().to_string());
        v
    };
    let expected = mine(&ceo.ok("GET", &format!("{base}/expenses"), None).await);
    assert_eq!(expected.len(), 3);
    for (i, e) in expected.iter().enumerate() {
        let (first, last) = month(2 - i as i32);
        assert_eq!((e["approval"].as_str(), e["date"].as_str()), (Some("expected"), Some(first.to_string().as_str())));
        assert_eq!(
            (e["service_start"].as_str(), e["service_end"].as_str()),
            (Some(first.to_string().as_str()), Some(last.to_string().as_str())),
            "its month"
        );
    }
    // Out of the books: no cost, no input VAT, nothing owed.
    let tb = format!("{base}/ledger/reports/trial-balance?as_of={}", month(0).1);
    let books = ceo.ok("GET", &tb, None).await;
    assert_eq!(
        (tb_amount(&books, "7000"), tb_amount(&books, "1300"), tb_amount(&books, "2000")),
        (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO),
        "{books}"
    );

    // The supplier's invoice confirms the oldest: booked, with its number.
    let oldest = expected[0]["id"].as_str().unwrap().to_string();
    let confirm = format!("{base}/expenses/{oldest}/confirm");
    let (status, err) = ceo.call("POST", &confirm, Some(json!({}))).await;
    assert_eq!(
        (status, err["fields"]["document_number"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let booked = ceo.ok("POST", &confirm, Some(json!({ "document_number": "GP-R-0" }))).await;
    assert_eq!((booked["approval"].clone(), booked["document_number"].as_str()), (Value::Null, Some("GP-R-0")));
    assert_eq!(ceo.call("POST", &confirm, Some(json!({ "document_number": "GP-R-0" }))).await.0, StatusCode::CONFLICT);
    let books = ceo.ok("GET", &tb, None).await;
    assert_eq!((tb_amount(&books, "1300"), tb_amount(&books, "2000")), (Decimal::from(50), Decimal::from(-1050)));

    // Its e-invoice replaces the next expected bill: one cost, one VAT, and the schedule's history follows.
    // Dated this month: fixed dates would leave it unpaid six months after its due date, its VAT taken back.
    let xml = include_str!("fixtures/supplier-invoice.xml")
        .replace("100123456700003", "100222333444003")
        .replace("GP-2026-0412", "GP-R-1")
        .replace("2026-12-10", &month(0).0.to_string())
        .replace("2027-01-09", &month(0).1.to_string());
    let up = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
    let inbound = format!("{base}/inbound/{}", up["id"].as_str().unwrap());
    let detail = ceo.ok("GET", &inbound, None).await;
    let replaced = detail["expected_bill"]["id"].as_str().expect("an expected bill is suggested").to_string();
    assert_eq!(replaced, expected[1]["id"].as_str().unwrap());
    let (status, err) = ceo.call("POST", &format!("{inbound}/convert"), Some(json!({ "replaces": oldest }))).await;
    assert_eq!(
        (status, err["fields"]["replaces"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "a booked one is no expected bill"
    );
    let conv = ceo.ok("POST", &format!("{inbound}/convert"), Some(json!({ "replaces": replaced }))).await;
    let new_id = conv["expense"]["id"].as_str().unwrap().to_string();
    assert_eq!(ceo.call("GET", &format!("{base}/expenses/{replaced}"), None).await.0, StatusCode::NOT_FOUND);
    let left = mine(&ceo.ok("GET", &format!("{base}/expenses"), None).await);
    assert_eq!(left.iter().filter(|e| e["approval"] == "expected").count(), 1);
    let books = ceo.ok("GET", &tb, None).await;
    assert_eq!(tb_amount(&books, "1300"), Decimal::from(100), "the VAT of two bills, not three");
    let detail = ceo.ok("GET", &format!("{bills}/{sid}"), None).await;
    assert!(
        detail["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["document_id"] == new_id.as_str() && h["status"] == "booked"),
        "{detail}"
    );

    // A monthly accrual on the last day, reversed on the 1st (up to last month's end: the same runs on any day).
    let journals = format!("{base}/ledger/recurring-journals");
    let accrual = |start: time::Date| {
        json!({ "frequency": "monthly", "start_date": start.to_string(), "end_date": month(1).1.to_string(), "reverse": true,
                "journal": { "memo": "Accrued rent",
                "lines": [{ "account": "6100", "debit": "3000", "credit": "0" }, { "account": "2500", "debit": "0", "credit": "3000" }] } })
    };
    let mut vat = accrual(month(2).1);
    vat["journal"]["lines"][1]["account"] = json!("1300");
    let (status, err) = ceo.call("POST", &journals, Some(vat)).await;
    assert_eq!(
        (status, err["fields"]["journal.lines.1.account"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("vat_account"))
    );
    let j = ceo.ok("POST", &journals, Some(accrual(month(2).1))).await;
    let jid = j["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &run, None).await;
    let detail = ceo.ok("GET", &format!("{journals}/{jid}"), None).await;
    assert_eq!(detail["history"].as_array().unwrap().len(), 2, "two month ends passed: {detail}");
    let listed = ceo.ok("GET", &format!("{base}/ledger/journals"), None).await;
    let reversals: Vec<&Value> = listed.as_array().unwrap().iter().filter(|x| x["auto_reversal"] == true).collect();
    let mut on: Vec<&str> = reversals.iter().map(|x| x["date"].as_str().unwrap()).collect();
    on.sort();
    assert_eq!(on, [month(1).0.to_string(), month(0).0.to_string()], "reversed on the 1st");
    let end = |d: time::Date| format!("{base}/ledger/reports/trial-balance?as_of={d}");
    assert_eq!(tb_amount(&ceo.ok("GET", &end(month(2).1), None).await, "2500"), Decimal::from(-3000), "accrued");
    let last = ceo.ok("GET", &end(month(1).1), None).await;
    // Last month's, the earlier one reversed; and the 1,000 of last month's paper, billed this month.
    assert_eq!(tb_amount(&last, "2500"), Decimal::from(-4000));
    let now = ceo.ok("GET", &end(month(0).1), None).await;
    assert_eq!(tb_amount(&now, "2500"), Decimal::ZERO, "reversed on this month's 1st");

    // Its edits are kept in the history of recurring journals (the accounting area's), not the invoices'.
    let mut edit = accrual(month(2).1);
    edit["journal"]["memo"] = json!("Accrued office rent");
    ceo.ok("PUT", &format!("{journals}/{jid}"), Some(edit)).await;
    let changes = ceo.ok("GET", &format!("{base}/history/recurring_journals/{jid}"), None).await;
    assert_eq!(changes.as_array().unwrap().len(), 1, "{changes}");
    assert_eq!(ceo.ok("GET", &format!("{base}/history/recurring/{jid}"), None).await, json!([]));

    // The books closed: nothing more for a closed month; a schedule whose run falls in them pauses with the reason and
    // skips that date, so once resumed it goes on with the next month.
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": month(2).1.to_string() })))
        .await;
    let late = ceo.ok("POST", &journals, Some(accrual(month(2).1))).await;
    let late_id = late["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &run, None).await;
    let paused = ceo.ok("GET", &format!("{journals}/{late_id}"), None).await;
    assert_eq!((paused["paused"].as_bool(), paused["history"].as_array().unwrap().len()), (Some(true), 0), "{paused}");
    assert!(paused["last_error"].as_str().unwrap().starts_with(&month(2).1.to_string()), "{paused}");
    // Monthly from that month's last day: the same day of the next month, a shorter month's last (30 November gives
    // 30 December, 31 October 30 November).
    let start = month(2).1;
    let (first, last) = month(1);
    let next = first.replace_day(start.day().min(last.day())).unwrap().to_string();
    assert_eq!(paused["next_run"].as_str(), Some(next.as_str()), "the closed month is skipped");
    let again = ceo.ok("GET", &format!("{journals}/{jid}"), None).await;
    assert_eq!(again["history"].as_array().unwrap().len(), 2, "no second copy of a closed month");
    ceo.ok("POST", &format!("{journals}/{late_id}/pause"), Some(json!({ "paused": false }))).await;
    ceo.ok("POST", &run, None).await;
    let resumed = ceo.ok("GET", &format!("{journals}/{late_id}"), None).await;
    let made: Vec<&str> =
        resumed["history"].as_array().unwrap().iter().map(|h| h["run_date"].as_str().unwrap()).collect();
    assert_eq!(made, [next], "the next month still comes: {resumed}");
    assert_eq!(ceo.ok("GET", &format!("{bills}/{sid}"), None).await["history"].as_array().unwrap().len(), 3);
}

/// An office bill of AED 1,000 and 50 of VAT, 40% of it recoverable, renamed as the page does it (what its form does not
/// show comes back as it was read): the bill each run books still recovers 20, not 50.
#[tokio::test]
async fn a_renamed_schedule_keeps_the_recovery_of_its_bill() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "recur-kept").await;
    let bills = format!("{base}/recurring-bills");
    let schedule = json!({ "frequency": "monthly", "interval": 1, "start_date": month(0).0.to_string(), "book": true,
        "bill": { "supplier_name": "Shared Office LLC", "description": "Office", "category": "office", "currency": "AED",
                  "net_amount": "1000", "vat_amount": "50", "treatment": "standard", "recoverable_percent": "40", "notes": "Floor 2" } });
    let id = ceo.ok("POST", &bills, Some(schedule.clone())).await["id"].as_str().unwrap().to_string();
    let read = ceo.ok("GET", &format!("{bills}/{id}"), None).await;
    let mut back = schedule;
    (back["name"], back["bill"]) = (json!("Head office"), read["bill"].clone());
    let saved = ceo.ok("PUT", &format!("{bills}/{id}"), Some(back)).await;
    assert_eq!((saved["name"].as_str(), &saved["bill"]), (Some("Head office"), &read["bill"]));
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let all = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let e = all.as_array().unwrap().iter().find(|e| e["supplier_name"] == "Shared Office LLC").unwrap();
    let recovered = e["totals"]["recoverable_vat_aed"].as_str().unwrap();
    assert_eq!((recovered.parse::<Decimal>().unwrap(), e["notes"].as_str()), (Decimal::from(20), Some("Floor 2")));
}

/// A raw email from `from` with these attachments (`name`, MIME type, bytes), base64-encoded parts.
fn email(from: &str, id: &str, files: &[(&str, &str, &[u8])]) -> Vec<u8> {
    use base64::Engine;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let mut m = format!(
        "From: Supplier <{from}>\r\nTo: bills@falcon.ae\r\nSubject: Invoice\r\nMessage-ID: <{id}>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"XX\"\r\n\r\n--XX\r\nContent-Type: text/plain\r\n\r\nPlease find our invoice.\r\n"
    );
    for (name, mime, bytes) in files {
        m += &format!(
            "--XX\r\nContent-Type: {mime}; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            b64(bytes)
        );
    }
    m += "--XX--\r\n";
    m.into_bytes()
}

/// B091: a mailbox for bills. A message with a PDF and a PINT AE XML gives one inbox document and one incoming
/// e-invoice, marked as a copy received by email, with the sender recorded; the same message again adds nothing; a
/// PDF with JavaScript is refused and reported; with an allow-list, other senders are ignored. Owners and admins set
/// it in a browser session; its sign-in is sealed.
#[tokio::test]
async fn bills_by_email() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let (imap_port, mails) = fake_imap("bills@falcon.ae", "imap-bills-123").await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    (cfg.allow_private_smtp, cfg.allow_insecure_smtp) = (true, true);
    let app = app(AppState::new(db.clone(), cfg));
    let (mut ceo, base, run) = company(&app, &inbox, "billmail").await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let settings = format!("{base}/smtp/bills-mailbox");
    let mailbox = json!({ "host": "127.0.0.1", "port": imap_port, "username": "bills@falcon.ae",
                          "password": "imap-bills-123", "folder": "INBOX", "senders": [] });
    assert_eq!(omar.call("PUT", &settings, Some(mailbox.clone())).await.0, StatusCode::FORBIDDEN);
    let mut bad = mailbox.clone();
    bad["senders"] = json!(["not an address"]);
    let (status, err) = ceo.call("PUT", &settings, Some(bad)).await;
    assert_eq!((status, err["fields"]["senders.0"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let saved = ceo.ok("PUT", &settings, Some(mailbox.clone())).await;
    assert_eq!((saved["has_password"].as_bool(), saved.get("password")), (Some(true), None));
    assert_eq!(ceo.ok("POST", &format!("{settings}/test"), None).await["ok"], true);
    let key = format!("bills-mailbox:{}", base.rsplit('/').next().unwrap());
    let lease = fiscenvo::try_lock(&db, &key).await.unwrap().unwrap();
    let mut switched = mailbox.clone();
    switched["folder"] = json!("Incoming");
    let (save, _) = ceo.call("PUT", &settings, Some(switched)).await;
    let (remove, _) = ceo.call("DELETE", &settings, None).await;
    lease.release().await;
    assert_eq!((save, remove), (StatusCode::CONFLICT, StatusCode::CONFLICT));
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT bills_imap_enc FROM companies WHERE id = $1::uuid")
        .bind(base.rsplit('/').next().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("imap-bills-123"), "sealed");

    // (1) One PDF and one PINT AE XML: one inbox document, one incoming e-invoice, the sender with both.
    let pdf = b"%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n".to_vec();
    let xml = include_str!("fixtures/supplier-invoice.xml").replace("GP-2026-0412", "GP-MAIL-1");
    mails.lock().unwrap().push(email(
        "billing@gulfpaper.ae",
        "m1@gulfpaper.ae",
        &[("GP-MAIL-1.pdf", "application/pdf", &pdf), ("GP-MAIL-1.xml", "application/xml", xml.as_bytes())],
    ));
    let fetch = format!("{base}/inbound/mailbox/fetch");
    let r = omar.ok("POST", &fetch, None).await;
    assert_eq!(
        (r["messages"].as_u64(), r["documents"].as_u64(), r["einvoices"].as_u64()),
        (Some(1), Some(1), Some(1)),
        "{r}"
    );
    let docs = ceo.ok("GET", &format!("{base}/documents"), None).await;
    let doc = find(&docs, "filename", "GP-MAIL-1.pdf").expect("in the document inbox");
    assert_eq!(doc["uploaded_by"], "Email: billing@gulfpaper.ae");
    let incoming = ceo.ok("GET", &format!("{base}/inbound"), None).await;
    let e = find(&incoming, "number", "GP-MAIL-1").expect("an incoming e-invoice");
    assert_eq!(
        (e["source"].as_str(), e["sender"].as_str(), e["status"].as_str()),
        (Some("email"), Some("billing@gulfpaper.ae"), Some("ready"))
    );

    // (2) The same message again (forwarded twice, or the mailbox's UIDs reset): nothing new.
    let again = mails.lock().unwrap()[0].clone();
    mails.lock().unwrap().push(again);
    sqlx::query("UPDATE bills_mailbox_state SET last_uid = 0 WHERE company_id = $1::uuid")
        .bind(base.rsplit('/').next().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let r = omar.ok("POST", &fetch, None).await;
    assert_eq!((r["documents"].as_u64(), r["einvoices"].as_u64()), (Some(0), Some(0)), "{r}");
    assert_eq!(ceo.ok("GET", &format!("{base}/inbound"), None).await.as_array().unwrap().len(), 1);

    // (3) A PDF with JavaScript: refused and reported (the run, the audit trail, the settings page).
    let js =
        b"%PDF-1.7\n1 0 obj << /Type /Catalog /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >> endobj\n%%EOF\n"
            .to_vec();
    mails.lock().unwrap().push(email(
        "billing@gulfpaper.ae",
        "m2@gulfpaper.ae",
        &[("evil.pdf", "application/pdf", &js)],
    ));
    let r = omar.ok("POST", &fetch, None).await;
    assert_eq!((r["documents"].as_u64(), r["refused"][0].as_str()), (Some(0), Some("active_content")), "{r}");
    let state = ceo.ok("GET", &settings, None).await["state"].clone();
    assert_eq!(state["last_result"]["refused"][0], "active_content");
    let audit = ceo.ok("GET", &format!("{base}/audit"), None).await;
    assert!(audit.to_string().contains("bills_mailbox.refused"), "reported in the audit trail");

    // (4) With an allow-list, other senders are ignored.
    let mut listed = mailbox;
    listed["password"] = json!(null); // kept for the same server and login
    listed["senders"] = json!(["@gulfpaper.ae"]);
    ceo.ok("PUT", &settings, Some(listed)).await;
    mails.lock().unwrap().push(email("someone@spam.example", "m3@spam.example", &[("x.pdf", "application/pdf", &pdf)]));
    mails.lock().unwrap().push(email("ap@gulfpaper.ae", "m4@gulfpaper.ae", &[("GP-2.pdf", "application/pdf", &pdf)]));
    let r = omar.ok("POST", &fetch, None).await;
    assert_eq!((r["ignored"].as_u64(), r["documents"].as_u64()), (Some(1), Some(1)), "{r}");
    let docs = ceo.ok("GET", &format!("{base}/documents"), None).await;
    assert!(find(&docs, "filename", "x.pdf").is_none() && find(&docs, "filename", "GP-2.pdf").is_some());
    // At most 10 attachments of one message are taken; the rest are counted as ignored.
    let names: Vec<String> = (1..=12).map(|i| format!("scan-{i}.pdf")).collect();
    let many: Vec<(&str, &str, &[u8])> =
        names.iter().map(|n| (n.as_str(), "application/pdf", pdf.as_slice())).collect();
    mails.lock().unwrap().push(email("ap@gulfpaper.ae", "m5@gulfpaper.ae", &many));
    let r = omar.ok("POST", &fetch, None).await;
    assert_eq!((r["documents"].as_u64(), r["ignored"].as_u64()), (Some(10), Some(2)), "{r}");
    // The automation run reads it too, and finds nothing new.
    let auto = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(auto["bills_mailbox"]["messages"], 0, "{auto}");
}

/// A received e-invoice's line is the company's item by its GTIN (BT-157; else the seller's item id as SKU): the
/// detail names it, and it bills that item's order line though its description and place differ.
#[tokio::test]
async fn received_lines_bill_the_order_line_of_their_item() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("gtin-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = |name: &str, trn: &str| {
        json!({ "profile": { "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                "legal_id_authority": "DET", "vat_registered": true, "trn": trn,
                "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
                "bank": { "iban": "AE070331234567890123456" } } })
    };
    let company = async |b: &mut Browser, name: &str, trn: &str| {
        let id = b.ok("POST", "/api/companies", Some(profile(name, trn))).await["company"]["id"].clone();
        format!("/api/companies/{}", id.as_str().unwrap())
    };
    let base = company(&mut ceo, "Falcon Trading LLC", "100123456700003").await;
    let sup = company(&mut ceo, "Gulf Office Supplies LLC", "100222333444003").await;
    let toner = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Toner TN-2420", "item_type": "G", "unit_code": "H87", "price": "120",
                         "track_stock": true, "barcode": "5901234123457" })),
        )
        .await["id"]
        .clone();
    let pos = format!("{base}/purchase-orders");
    let line = |item: Value, d: &str, q: &str, p: &str| json!({ "item_id": item, "description": d, "quantity": q, "unit_code": "H87", "unit_price": p, "tax_category": "S" });
    let po = ceo
        .ok(
            "POST",
            &pos,
            Some(json!({ "supplier": { "name": "Gulf Office Supplies", "trn": "100222333444003" }, "issue_date": "2026-05-20",
                         "currency": "AED", "lines": [line(Value::Null, "A4 paper", "10", "20"), line(toner.clone(), "Black toner", "12", "100")] })),
        )
        .await;
    let po_id = po["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{pos}/{po_id}/mark-sent"), None).await;
    let us = ceo
        .ok("POST", &format!("{sup}/customers"), Some(json!({ "kind": "business", "name": "Falcon", "legal_name": "Falcon Trading LLC",
             "trn": "100123456700003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })))
        .await;
    let inv = ceo
        .ok("POST", &format!("{sup}/invoices"), Some(json!({ "kind": "invoice", "customer_id": us["id"], "issue_date": "2026-05-25",
             "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
             "lines": [{ "description": "Cartridge, laser, black", "item_type": "G", "hs_code": "844399", "quantity": "12",
                         "unit_code": "H87", "unit_price": "100", "tax_category": "S", "gtin": "5901234123457" }] })))
        .await;
    let inv_id = inv["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{sup}/invoices/{inv_id}/issue"), None).await;
    let xml = ceo.ok("GET", &format!("{sup}/invoices/{inv_id}/xml"), None).await.as_str().unwrap().to_string();
    assert!(xml.contains("5901234123457"), "the GTIN travels in the XML");
    let inbound = ceo.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await["id"].clone();
    let detail = ceo.ok("GET", &format!("{base}/inbound/{}", inbound.as_str().unwrap()), None).await;
    assert_eq!(detail["line_items"], json!([{ "id": toner, "name": "Toner TN-2420" }]), "{detail}");
    ceo.ok(
        "POST",
        &format!("{base}/inbound/{}/convert", inbound.as_str().unwrap()),
        Some(json!({ "purchase_order_id": po_id })),
    )
    .await;
    let o = ceo.ok("GET", &format!("{pos}/{po_id}"), None).await;
    assert_eq!((o["lines"][0]["billed"].as_str(), o["lines"][1]["billed"].as_str()), (Some("0"), Some("12")), "{o}");
    let day = fiscenvo::invoices::today();
    let books = async |b: &mut Browser, on: time::Date| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={on}"), None).await;
        assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
        ["1200", "1250", "5000", "7900"].map(|code| tb_amount(&tb, code))
    };
    assert_eq!(books(&mut ceo, day).await, aed(["0", "1200", "0", "0"]));
    let arrival = day.next_day().unwrap();
    let receipt = json!({ "date": arrival.to_string(), "lines": [{ "line": 1, "quantity": "12" }] });
    ceo.ok("POST", &format!("{pos}/{po_id}/receive"), Some(receipt)).await;
    assert_eq!(books(&mut ceo, arrival).await, aed(["1200", "0", "0", "0"]));
}

#[tokio::test]
async fn deleting_a_bill_cannot_erase_a_concurrent_payment() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut owner, base, _) = company(&app, &inbox, "payment-delete").await;
    let bill = owner
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({"date":"2026-03-01","supplier_name":"Trading","description":"Office supplies",
        "category":"office","net_amount":"1000","vat_amount":"0","treatment":"out_of_scope","due_date":"2026-03-31"})),
        )
        .await;
    let id = bill["id"].as_str().unwrap();
    let path = format!("{base}/expenses/{id}");
    let pay = format!("{path}/payments");
    let mut tx = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM expenses WHERE id=$1::uuid FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let mut other = owner.clone();
    let (paid, removed, ()) = tokio::join!(
        owner.call("POST", &pay, Some(json!({"date":"2026-03-02","amount":"1000","method":"bank_transfer"}))),
        async {
            common::wait_behind(&db, holder, 1).await;
            other.call("DELETE", &path, None).await
        },
        async {
            common::wait_behind(&db, holder, 2).await;
            tx.commit().await.unwrap();
        }
    );
    assert_eq!(paid.0, StatusCode::CREATED);
    assert_eq!((removed.0, removed.1["error"].as_str()), (StatusCode::CONFLICT, Some("bill_has_payments")));
    let active = owner.ok("GET", &path, None).await;
    assert_eq!(active["payments"].as_array().unwrap().len(), 1);
    assert_eq!(num(&active["open_balance"]), Decimal::ZERO);
}

/// What a bill's settlement may not lose: a paid bill stays a bill (turned into a credit note its payments would
/// vanish); a payment needs a known method and one of the company's accounts; credit comes only from the same
/// supplier's credit note, never the bill itself; retention is dated on or after the bill's tax point; a supplier
/// credit note takes no bad-debt notice; a cheque's payment is changed in the register only; a purchase waiting for
/// approval is not paid.
#[tokio::test]
async fn bill_settlement_keeps_its_money_where_it_is() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "settle").await;
    let bill = |supplier: &str, trn: &str, number: &str, net: &str, credit: bool| {
        json!({ "date": "2026-03-02", "supplier_name": supplier, "supplier_trn": trn, "document_number": number,
                "description": "Steel", "category": "cost_of_sales", "currency": "AED", "net_amount": net,
                "vat_amount": (num(&json!(net)) / Decimal::from(20)).to_string(), "treatment": "standard",
                "due_date": "2026-04-01", "credit_note": credit })
    };
    let a = ceo
        .ok("POST", &format!("{base}/expenses"), Some(bill("Gulf Steel", "100222333444003", "GS-1", "1000", false)))
        .await;
    let a_url = format!("{base}/expenses/{}", a["id"].as_str().unwrap());
    let pay = |amount: &str, method: &str, account: Option<&str>| json!({ "date": "2026-03-10", "amount": amount, "method": method, "account": account });
    for (body, f) in [(pay("100", "barter", None), "method"), (pay("100", "bank_transfer", Some("1999")), "account")] {
        let (status, err) = ceo.call("POST", &format!("{a_url}/payments"), Some(body)).await;
        assert_eq!((status, err["fields"][f].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "{err}");
    }
    ceo.ok("POST", &format!("{a_url}/payments"), Some(pay("500", "bank_transfer", None))).await;
    let mut edit = ceo.ok("GET", &a_url, None).await;
    edit["credit_note"] = json!(true);
    let (status, err) = ceo.call("PUT", &a_url, Some(edit)).await;
    assert_eq!((status, err["fields"]["category"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("has_payments")));

    // Credit: not the bill itself, not another supplier's.
    let other = ceo
        .ok("POST", &format!("{base}/expenses"), Some(bill("Desert Metals", "100333444555003", "DM-C1", "100", true)))
        .await;
    for (credit, f, code) in [(&a, "credit_note_id", "invalid"), (&other, "credit_note_id", "not_applicable")] {
        let (status, err) =
            ceo.call("POST", &format!("{a_url}/apply-credit"), Some(json!({ "credit_note_id": credit["id"] }))).await;
        assert_eq!((status, err["fields"][f].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    }
    // Retention on the bill's day or later; no bad-debt notice on a credit note.
    for (date, code) in [("2026-02-30", "invalid_date"), ("2026-03-01", "out_of_range")] {
        let (status, err) =
            ceo.call("POST", &format!("{a_url}/retention"), Some(json!({ "percent": "10", "date": date }))).await;
        assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    }
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/expenses/{}/bad-debt-notice", other["id"].as_str().unwrap()),
            Some(json!({ "date": "2026-12-01", "amount": "10" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_applicable")), "{err}");
    // A supplier's write-off notice counts from when the input tax was claimed (Decree-Law Art. 64(2)(b)): received in
    // August, a notice of 15 July is too early even though the supply was more than six months before it.
    let mut late = bill("Gulf Steel", "100222333444003", "GS-0", "300", false);
    (late["date"], late["received_on"], late["due_date"]) =
        (json!("2026-01-01"), json!("2026-08-01"), json!("2026-09-01"));
    let late = ceo.ok("POST", &format!("{base}/expenses"), Some(late)).await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/expenses/{}/bad-debt-notice", late["id"].as_str().unwrap()),
            Some(json!({ "date": "2026-07-15", "amount": "10" })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "{err}"
    );

    // A cheque handed over for the rest: its payment on the bill is the register's.
    let account = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE070331234567890123456" })),
        )
        .await;
    ceo.ok(
        "POST",
        &format!("{base}/cheques"),
        Some(json!({ "direction": "out", "number": "000777", "party": "Gulf Steel", "amount": "550", "date": "2026-03-11",
                     "cheque_date": "2026-03-31", "account_id": account["id"], "links": [{ "id": a["id"] }] })),
    )
    .await;
    let paid = ceo.ok("GET", &a_url, None).await;
    let cheque = paid["payments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["cheque"].is_string())
        .unwrap_or_else(|| panic!("{paid}"));
    let (status, err) = ceo.call("DELETE", &format!("{a_url}/payments/{}", cheque["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cheque_payment")), "{err}");
    assert_eq!(ceo.ok("GET", &a_url, None).await["open_balance"], "0.00");

    // An accountant's bill waiting for approval is not in the books: nothing is held back from it.
    ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    let mut acct = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let waiting = acct
        .ok("POST", &format!("{base}/expenses"), Some(bill("Gulf Steel", "100222333444003", "GS-2", "200", false)))
        .await;
    assert_eq!(waiting["approval"], "pending", "{waiting}");
    let (status, err) = acct
        .call(
            "POST",
            &format!("{base}/expenses/{}/retention", waiting["id"].as_str().unwrap()),
            Some(json!({ "percent": "10" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_posted")), "{err}");
}

/// A purchase is checked field by field (one change from a valid one each): its dates, a bill paid when bought, the
/// customs treatment, the Corporate Tax deductibility and an employee benefit's exception (Decree-Law Art. 53's).
#[tokio::test]
async fn purchases_are_checked_field_by_field() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "pcheck").await;
    let valid = json!({ "date": "2026-03-02", "supplier_name": "Gulf Steel", "description": "Steel", "category": "cost_of_sales",
                        "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" });
    let with = |k: &str, v: Value| {
        let mut x = valid.clone();
        x[k] = v;
        x
    };
    let benefit = |b: Value| {
        let mut x = with("category", json!("employee_benefits"));
        x["employee_benefit"] = b;
        x
    };
    let mut paid_when_bought = with("payment_method", json!("cash"));
    paid_when_bought["due_date"] = json!("2026-04-01");
    for (body, f, code) in [
        (with("received_on", json!("2026-02-30")), "received_on", "invalid_date"),
        (with("vat_date", json!("soon")), "vat_date", "invalid_date"),
        (paid_when_bought, "due_date", "invalid"),
        (
            {
                let mut x = with("treatment", json!("import_goods"));
                x["customs"] = json!("smuggled");
                x
            },
            "customs",
            "invalid",
        ),
        (with("deductibility", json!("half")), "deductibility", "invalid"),
        (benefit(json!({ "exception": "bonus" })), "employee_benefit.exception", "invalid"),
        (
            benefit(json!({ "exception": "health_insurance", "children": 31 })),
            "employee_benefit.children",
            "out_of_range",
        ),
    ] {
        let (status, err) = ceo.call("POST", &format!("{base}/expenses"), Some(body.clone())).await;
        assert_eq!(
            (status, err["fields"][f].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{body}: {err}"
        );
    }
    let list = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    assert_eq!(list.as_array().map(Vec::len), Some(0), "nothing was recorded");
}

/// An order of 100 units of a stock item at AED 10.
async fn ordered(b: &mut Browser, base: &str, date: &str) -> (String, Value) {
    let item = json!({ "name": "Toner", "item_type": "G", "unit_code": "H87", "price": "30", "track_stock": true });
    let item = b.ok("POST", &format!("{base}/items"), Some(item)).await;
    let order = json!({ "supplier": { "name": "Gulf Paper Trading LLC", "trn": "100222333444003" }, "issue_date": date,
        "currency": "AED", "lines": [{ "item_id": item["id"], "description": "Toner", "quantity": "100", "unit_code": "H87",
        "unit_price": "10", "tax_category": "S" }] });
    let po = b.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    b.ok("POST", &format!("{url}/mark-sent"), None).await;
    (url, item["id"].clone())
}

async fn received(b: &mut Browser, base: &str) -> (String, Value) {
    let (url, item) = ordered(b, base, "2026-11-01").await;
    b.ok("POST", &format!("{url}/receive"), Some(json!({ "date": "2026-11-05", "receive_all": true }))).await;
    (url, item)
}

#[tokio::test]
async fn billed_goods_stay_in_transit_until_delivery_or_close() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut b, base, _) = company(&app, &inbox, "intransit").await;
    let (po, item) = ordered(&mut b, &base, "2026-09-01").await;
    let reports = format!("{base}/ledger/reports");
    let books = async |b: &mut Browser, day: &str, balances: [i64; 5]| {
        let tb = b.ok("GET", &format!("{reports}/trial-balance?as_of={day}"), None).await;
        assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
        let got = ["1200", "1250", "5000", "1300", "2000"].map(|c| tb_amount(&tb, c));
        assert_eq!(got, balances.map(Decimal::from), "{tb}");
        let aged = b.ok("GET", &format!("{reports}/aged-payables?as_of={day}"), None).await;
        assert_eq!(num(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{aged}");
        assert!(aged["reconciliation"]["unbilled"].as_array().unwrap().is_empty(), "{aged}");
    };
    let profit = async |b: &mut Browser, from: &str, to: &str| {
        let pl = b.ok("GET", &format!("{reports}/profit-and-loss?from={from}&to={to}"), None).await;
        num(&pl["net_profit"])
    };
    let bill = json!({ "date": "2026-09-28", "document_number": "R-100" });
    b.ok("POST", &format!("{po}/bill"), Some(bill)).await;
    let september = [0, 1000, 0, 50, -1050];
    books(&mut b, "2026-09-28", september).await;
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-09-30" }))).await;
    let receipt = json!({ "date": "2026-10-03", "lines": [{ "line": 0, "quantity": "60" }] });
    b.ok("POST", &format!("{po}/receive"), Some(receipt)).await;
    let october = [600, 400, 0, 50, -1050];
    books(&mut b, "2026-10-03", october).await;
    assert_eq!(profit(&mut b, "2026-10-01", "2026-10-03").await, Decimal::ZERO);
    let stock = b.ok("GET", &format!("{base}/items/{}", item.as_str().unwrap()), None).await;
    assert_eq!(num(&stock["stock"]["value"]), 600.into());
    b.ok("POST", &format!("{po}/close"), None).await;
    let closed = fiscenvo::invoices::today();
    books(&mut b, "2026-09-30", september).await;
    books(&mut b, &closed.previous_day().unwrap().to_string(), october).await;
    books(&mut b, &closed.to_string(), [600, 0, 400, 50, -1050]).await;
    assert_eq!(profit(&mut b, "2025-10-01", "2026-09-30").await, Decimal::ZERO);
    assert_eq!(profit(&mut b, "2026-10-01", &closed.to_string()).await, Decimal::from(-400));
}

async fn transit_books(b: &mut Browser, base: &str, day: &str) -> [Decimal; 4] {
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={day}"), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
    ["1200", "1250", "5000", "7300"].map(|code| tb_amount(&tb, code))
}

#[tokio::test]
async fn tracking_a_billed_item_respects_closed_books_before_delivery() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut b, base, _) = company(&app, &inbox, "trackbilled").await;
    let item = |track: bool| json!({ "name": "Toner", "item_type": "G", "unit_code": "H87", "price": "30", "track_stock": track });
    let mut edits = Vec::new();
    for (number, tracked) in [("S-1", true), ("S-2", false)] {
        let (po, id) = ordered(&mut b, &base, "2026-09-01").await;
        let path = format!("{base}/items/{}", id.as_str().unwrap());
        if !tracked {
            b.ok("PUT", &path, Some(item(false))).await;
        }
        let bill = json!({ "date": "2026-09-28", "document_number": number });
        b.ok("POST", &format!("{po}/bill"), Some(bill)).await;
        b.ok("PUT", &path, Some(item(!tracked))).await;
        assert_eq!(transit_books(&mut b, &base, "2026-09-30").await[1], Decimal::from(if tracked { 0 } else { 2000 }));
        b.ok("PUT", &path, Some(item(tracked))).await;
        edits.push((path, tracked));
    }
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-09-30" }))).await;
    for (path, tracked) in edits {
        let (status, err) = b.call("PUT", &path, Some(item(!tracked))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
        assert_eq!(b.ok("GET", &path, None).await["track_stock"], tracked);
        assert_eq!(transit_books(&mut b, &base, "2026-09-30").await[1], Decimal::from(1000));
    }
}

#[tokio::test]
async fn removing_one_bill_keeps_the_other_bills_closed_transit_entry() {
    let Some((app, inbox, _db)) = start().await else { return };
    for (tag, receipt, locked) in [("relink", "2026-10-05", false), ("keepboth", "2026-09-20", true)] {
        let (mut b, base, _) = company(&app, &inbox, tag).await;
        let (po, _) = ordered(&mut b, &base, "2026-09-01").await;
        let half = |day: &str| json!({ "date": day, "lines": [{ "line": 0, "quantity": "50" }] });
        let mut bills = Vec::new();
        for (number, date) in [("A", "2026-10-01"), ("B", "2026-09-28")] {
            let mut bill = half(date);
            bill["document_number"] = json!(number);
            let result = b.ok("POST", &format!("{po}/bill"), Some(bill)).await;
            bills.push(format!("{base}/expenses/{}", result["expense"]["id"].as_str().unwrap()));
        }
        let close = async |b: &mut Browser| {
            b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-09-30" }))).await;
        };
        if !locked {
            close(&mut b).await;
        }
        b.ok("POST", &format!("{po}/receive"), Some(half(receipt))).await;
        if locked {
            close(&mut b).await;
        }
        let september = transit_books(&mut b, &base, "2026-09-30").await;
        assert_eq!(september[1], Decimal::from(500));
        if locked {
            let order = b.ok("GET", &po, None).await;
            let (status, err) = b.call("DELETE", &bills[0], None).await;
            assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
            assert_eq!(b.ok("GET", &po, None).await, order);
            b.ok("GET", &bills[0], None).await;
            b.ok("POST", &format!("{po}/receive"), Some(half("2026-10-07"))).await;
        } else {
            b.ok("DELETE", &bills[0], None).await;
        }
        assert_eq!(transit_books(&mut b, &base, "2026-09-30").await, september);
        let stock = if locked { "1000" } else { "500" };
        assert_eq!(transit_books(&mut b, &base, "2026-10-31").await, aed([stock, "0", "0", "0"]));
    }
}

/// 1200 Inventory, 5000 Cost of sales, 1300 Input VAT and 2000 Payables at the end of November 2026.
async fn stock_accounts(b: &mut Browser, base: &str) -> [Decimal; 4] {
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30"), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
    ["1200", "5000", "1300", "2000"].map(|code| tb_amount(&tb, code))
}

fn aed(amounts: [&str; 4]) -> [Decimal; 4] {
    amounts.map(|a| a.parse().unwrap())
}

/// A bill of an order reversed and entered again with the supplier's right number: the copy covers the same receipt
/// and the same quantities, so nothing is counted twice; one held by matching is held again, whoever entered the copy.
#[tokio::test]
async fn a_corrected_bill_takes_the_place_of_the_reversed_one() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "recorrect").await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let (po, _) = received(&mut omar, &base).await;
    let bill = json!({ "date": "2026-11-10", "document_number": "GP-1" });
    let billed = omar.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"].clone();
    // 100 x 10 in stock; owed: 1,000 and 5% VAT.
    let books = aed(["1000", "0", "50", "-1050"]);
    assert_eq!(stock_accounts(&mut ceo, &base).await, books);
    let mut copy = billed.clone();
    copy["document_number"] = json!("GP-10");
    let reverse = format!("{base}/expenses/{}/reverse", billed["id"].as_str().unwrap());
    let done = omar.ok("POST", &reverse, Some(json!({ "replacement": copy }))).await;
    assert_eq!(stock_accounts(&mut ceo, &base).await, books, "nothing doubled");
    let order = ceo.ok("GET", &po, None).await;
    let b = &order["bills"][0];
    assert_eq!((&b["expense_id"], &order["expense_id"]), (&done["replacement"]["id"], &done["replacement"]["id"]));
    assert_eq!((b["document_number"].as_str(), &b["hold"]), (Some("GP-10"), &Value::Null), "matched: not held");
    assert_eq!(order["status"], "billed");

    // 110 billed of 100: held and rejected. Its identical copy, entered by the accountant, is no way out.
    let (po, _) = received(&mut omar, &base).await;
    let over = json!({ "date": "2026-11-10", "document_number": "GP-2", "lines": [{ "line": 0, "quantity": "110" }] });
    let held = omar.ok("POST", &format!("{po}/bill"), Some(over)).await;
    let id = held["expense"]["id"].as_str().unwrap().to_string();
    let at = held["purchase_order"]["bills"][0]["hold_request"]["updated_at"].clone();
    let no = json!({ "comment": "10 units too many", "updated_at": at });
    ceo.ok("POST", &format!("{po}/bills/{id}/reject"), Some(no)).await;
    let reverse = format!("{base}/expenses/{id}/reverse");
    let done = omar.ok("POST", &reverse, Some(json!({ "replacement": held["expense"] }))).await;
    let copy = done["replacement"]["id"].as_str().unwrap();
    let order = ceo.ok("GET", &po, None).await;
    assert_eq!((order["bills"][0]["expense_id"].as_str(), &order["bills"][0]["hold"]), (Some(copy), &json!("pending")));
    let account = json!({ "name": "Current", "iban": "AE070331234567890123456" });
    let account = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(account)).await;
    let due = format!("{base}/payment-batches/bills?account_id={}", account["id"].as_str().unwrap());
    let due = ceo.ok("GET", &due, None).await;
    assert_eq!(find(&due["bills"], "id", copy).unwrap()["state"], "on_hold");
}

/// 100 units entered as received when 10 came: the 90 are taken back on the order, also after the 10 were billed, and the
/// books are those of an order that received 10 (10 x 10 and 5% VAT). The rest can still arrive; an order whose receipt is
/// taken back whole can be cancelled.
#[tokio::test]
async fn a_receipt_that_never_came_is_taken_back() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "takeback").await;
    let (po, item) = received(&mut ceo, &base).await;
    let order = ceo.ok("GET", &po, None).await;
    let movement = order["receipts"][0]["movements"][0].as_str().unwrap().to_string();
    let r = ceo
        .call(
            "DELETE",
            &format!("{base}/items/{}/movements/{movement}", item.as_str().unwrap()),
            Some(json!({ "reason": "Never came" })),
        )
        .await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("stock_document")));
    assert!(r.1["message"].as_str().unwrap().ends_with(order["number"].as_str().unwrap()), "{}", r.1);

    let bill = json!({ "date": "2026-11-10", "document_number": "P-1", "lines": [{ "line": 0, "quantity": "10" }] });
    ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await;
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1000", "0", "5", "-1005"]));
    let url = format!("{po}/receipts/take-back");
    let back = |order: &Value, lines: Value| json!({ "updated_at": order["updated_at"], "receipt": 0, "at": order["receipts"][0]["at"], "reason": "10 came, not 100", "lines": lines });
    let order = ceo.ok("GET", &po, None).await;
    let mut unseen = back(&order, json!([]));
    unseen["updated_at"] = Value::Null;
    let r = ceo.call("POST", &url, Some(unseen)).await;
    assert_eq!((r.0, &r.1["fields"]["updated_at"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("required")));
    let r = ceo.call("POST", &url, Some(back(&order, json!([{ "line": 0, "quantity": "91" }])))).await;
    assert_eq!(
        (r.0, r.1["fields"]["lines.0.quantity"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "10 are billed"
    );
    let mut other = back(&order, json!([]));
    other["at"] = json!("2026-11-05T00:00:00Z");
    let r = ceo.call("POST", &url, Some(other)).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("purchase_order_changed")));
    let order = ceo.ok("POST", &url, Some(back(&order, json!([])))).await;
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["100", "0", "5", "-105"]));
    assert_eq!(
        (num(&order["lines"][0]["received"]), &order["status"], &order["can_receive"]),
        (Decimal::from(10), &json!("partially_billed"), &json!(true))
    );
    let gone = &order["taken_back"][0];
    assert_eq!((num(&gone["lines"][0]["quantity"]), &gone["by"]), (Decimal::from(90), &json!("Aisha")));
    let r = ceo.call("POST", &url, Some(back(&order, json!([])))).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("receipt_billed")));
    let rest = json!({ "date": "2026-11-20", "receive_all": true });
    ceo.ok("POST", &format!("{po}/receive"), Some(rest)).await;
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1000", "0", "5", "-1005"]));

    // A second order, nothing billed: 60 back, then the other 40.
    let (po, _) = received(&mut ceo, &base).await;
    let url = format!("{po}/receipts/take-back");
    let order = ceo.ok("GET", &po, None).await;
    let sixty = back(&order, json!([{ "line": 0, "quantity": "60" }]));
    let order = ceo.ok("POST", &url, Some(sixty.clone())).await;
    assert_eq!(order["status"], "partially_received");
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1400", "0", "5", "-1405"]));
    // A second person with the order as it was before takes back no other 60 of the 40.
    let few = back(&order, json!([{ "line": 0, "quantity": "10" }]));
    let mut few = few.as_object().unwrap().clone();
    few["updated_at"] = sixty["updated_at"].clone();
    for stale in [sixty, Value::Object(few)] {
        let r = ceo.call("POST", &url, Some(stale)).await;
        assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("record_changed")), "{}", r.1);
    }
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1400", "0", "5", "-1405"]));
    let order = ceo.ok("POST", &url, Some(back(&order, json!([])))).await;
    assert_eq!((&order["status"], &order["receipts"]), (&json!("sent"), &json!([])));
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1000", "0", "5", "-1005"]));
    assert_eq!(ceo.ok("POST", &format!("{po}/cancel"), None).await["status"], "cancelled");

    // A third, whose 100 a count of 20 November found to be 98: the count has counted them.
    let (po, item) = received(&mut ceo, &base).await;
    let main = ceo.ok("GET", &format!("{base}/stock/locations"), None).await["default_location_id"].clone();
    let counts = format!("{base}/stock/counts");
    let new = json!({ "location_id": main, "date": "2026-11-20", "item_ids": [item] });
    let count = ceo.ok("POST", &counts, Some(new)).await;
    let path = format!("{counts}/{}", count["id"].as_str().unwrap());
    ceo.ok("PUT", &path, Some(json!({ "lines": [{ "item_id": item, "counted": "98" }] }))).await;
    for step in ["submit", "approve"] {
        ceo.ok("POST", &format!("{path}/{step}"), None).await;
    }
    let order = ceo.ok("GET", &po, None).await;
    let two = back(&order, json!([{ "line": 0, "quantity": "2" }]));
    let r = ceo.call("POST", &format!("{po}/receipts/take-back"), Some(two)).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("stock_counted")), "{}", r.1);
    assert!(r.1["message"].as_str().unwrap().ends_with(count["number"].as_str().unwrap()), "{}", r.1);
}

/// Stock costs what the supplier charges, not the order's price: a cheaper bill lowers it and can still be edited, a
/// dearer one is shared between the units held and those sold before it came.
#[tokio::test]
async fn stock_takes_the_price_on_the_bill() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "billprice").await;
    let priced = |price: &str| {
        json!({ "date": "2026-11-10", "document_number": format!("P-{price}"),
                "lines": [{ "line": 0, "quantity": "100", "unit_price": price }] })
    };
    let (po, _) = received(&mut ceo, &base).await;
    let bill = ceo.ok("POST", &format!("{po}/bill"), Some(priced("9.50"))).await["expense"].clone();
    // 950 + 47.50 VAT.
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["950", "0", "47.50", "-997.50"]));
    let url = format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
    let mut edit = bill;
    edit["notes"] = json!("Checked with the supplier");
    let mut edit = ceo.ok("PUT", &url, Some(edit)).await;
    // The price itself corrected to 9.80 a unit: stock follows.
    (edit["net_amount"], edit["vat_amount"]) = (json!("980"), json!("49"));
    ceo.ok("PUT", &url, Some(edit)).await;
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["980", "0", "49", "-1029"]));

    // Another item: 40 of 100 sold at the 10 they came in at, then billed at 10.50. 60 x 10.50 = 630 left, 40 x 10.50 =
    // 420 sold; owed 1,050 and 52.50 VAT.
    let (po, item) = received(&mut ceo, &base).await;
    let buyer = json!({ "kind": "individual", "name": "Maryam",
        "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    let sale = json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2026-11-06", "currency": "AED",
        "payment_means": "10", "transaction_flags": "00000000", "lines": [{ "description": "Toner", "item_type": "G",
        "quantity": "40", "unit_code": "H87", "unit_price": "30", "tax_category": "S", "item_id": item }] });
    let sale = ceo.ok("POST", &format!("{base}/invoices"), Some(sale)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", sale["id"].as_str().unwrap()), None).await;
    ceo.ok("POST", &format!("{po}/bill"), Some(priced("10.50"))).await;
    let sum = |a: [&str; 4], b: [&str; 4]| {
        let (a, b) = (aed(a), aed(b));
        [0, 1, 2, 3].map(|i| a[i] + b[i])
    };
    let both = sum(["980", "0", "49", "-1029"], ["630", "420", "52.50", "-1102.50"]);
    assert_eq!(stock_accounts(&mut ceo, &base).await, both);
}

/// An order of EUR 1,000 dated 2 October and received on 20 October at 4.00, billed on 11 November at 4.108401. The goods
/// cost 4,000.00, the rate of the day they came in; what the euros owed rose by since is an exchange difference (IAS 21.21-22,
/// 28). At a dearer price, 1,050 on the bill, the 50 euros more are stock at 4.00 and the rest is the rate's.
#[tokio::test]
async fn goods_received_keep_the_rate_of_their_day() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "receiptrate").await;
    for (day, rate) in [("2026-10-20", "4.00"), ("2026-11-11", "4.108401")] {
        sqlx::query(
            "INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES ('cbuae', $1::text::date, 'EUR', 'AED', $2::text::numeric) \
             ON CONFLICT (provider, date, base, currency) DO UPDATE SET rate = excluded.rate",
        )
        .bind(day)
        .bind(rate)
        .execute(&db)
        .await
        .unwrap();
    }
    let item = json!({ "name": "Valve", "item_type": "G", "unit_code": "H87", "price": "90", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await;
    let order = json!({ "supplier": { "name": "Berlin Ventile GmbH", "country": "DE" }, "issue_date": "2026-10-02",
        "currency": "EUR", "exchange_rate": "3.95", "lines": [{ "item_id": item["id"], "description": "Valve", "quantity": "100",
        "unit_code": "H87", "unit_price": "10", "tax_category": "S" }] });
    let fx = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30"), None).await;
        tb_amount(&tb, "7300")
    };
    let mut expected = aed(["0", "0", "0", "0"]);
    let (mut lost, mut received) = (Decimal::ZERO, Decimal::ZERO);
    // 1,000 × 4.108401 = 4,108.40; 1,050 × 4.108401 = 4,313.82, of which 4,200.00 at 4.00. Reverse charge: 5% in 1300.
    for (price, stock, vat, owed, difference) in
        [("10", "4000", "205.42", "-4108.40", "108.40"), ("10.50", "4200", "215.69", "-4313.82", "113.82")]
    {
        let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order.clone())).await;
        let url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{url}/mark-sent"), None).await;
        ceo.ok("POST", &format!("{url}/receive"), Some(json!({ "date": "2026-10-20", "receive_all": true }))).await;
        // The day before the bills: what came in, at 4.00.
        received += Decimal::from(4000);
        let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-10"), None).await;
        assert_eq!((tb_amount(&tb, "1200"), tb_amount(&tb, "2000")), (received, -received), "{tb}");
        if price == "10" {
            // At a month end the EUR 1,000 are owed at 4.10 and the goods stay at 4,000 (IAS 21.23(a)).
            let runs = format!("{base}/ledger/fx-revaluations");
            let run = json!({ "date": "2026-10-31", "rates": { "EUR": "4.10" } });
            let run = ceo.ok("POST", &runs, Some(run)).await;
            assert_eq!(run["effect"]["EUR"], "-100.00", "{run}");
            let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-10-31"), None).await;
            let got = ["1200", "2000", "7310"].map(|c| tb_amount(&tb, c));
            assert_eq!(got, [4000, -4100, 100].map(Decimal::from), "{tb}");
            let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-payables?as_of=2026-10-31"), None).await;
            assert_eq!(num(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{aged}");
            ceo.ok("DELETE", &format!("{runs}/{}", run["id"].as_str().unwrap()), None).await;
        }
        let bill = json!({ "date": "2026-11-11", "document_number": format!("DE-{price}"),
                           "lines": [{ "line": 0, "quantity": "100", "unit_price": price }] });
        let billed = ceo.ok("POST", &format!("{url}/bill"), Some(bill)).await["expense"].clone();
        assert_eq!(num(&billed["exchange_rate"]), Decimal::new(4108401, 6), "{billed}");
        let add = aed([stock, "0", vat, owed]);
        expected = [0, 1, 2, 3].map(|i| expected[i] + add[i]);
        lost += difference.parse::<Decimal>().unwrap();
        assert_eq!(stock_accounts(&mut ceo, &base).await, expected, "{price}");
        assert_eq!(fx(&mut ceo).await, lost, "{price}");
    }
    let report = format!("{base}/ledger/reports/fx?from=2026-11-01&to=2026-11-30");
    let report = ceo.ok("GET", &report, None).await;
    let items = report["currencies"][0]["items"].as_array().unwrap();
    assert!(items.iter().all(|i| i["kind"] == "receipt"), "{report}");
    assert_eq!((report["currencies"][0]["currency"].as_str(), num(&report["total"])), (Some("EUR"), -lost), "{report}");
    let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-payables?as_of=2026-11-30"), None).await;
    assert_eq!(num(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{aged}");
    assert!(aged["reconciliation"]["unbilled"].as_array().unwrap().is_empty(), "{aged}");
}

async fn valves_paid_ahead(ceo: &mut Browser, base: &str) -> (String, Value, Value) {
    let item = json!({ "name": "Valve", "item_type": "G", "unit_code": "H87", "price": "900", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await;
    let order = json!({ "supplier": { "name": "Berlin Ventile GmbH", "country": "DE" }, "issue_date": "2026-08-01",
        "currency": "EUR", "exchange_rate": "4", "lines": [{ "item_id": item["id"], "description": "Valve", "quantity": "100",
        "unit_code": "H87", "unit_price": "100", "tax_category": "S" }] });
    let expenses = format!("{base}/expenses");
    let advance = json!({ "date": "2026-08-01", "supplier_name": "Berlin Ventile GmbH", "supplier_country": "DE",
        "description": "Deposit 40%", "category": "supplier_advance", "treatment": "out_of_scope", "currency": "EUR",
        "exchange_rate": "3.9", "net_amount": "4000", "vat_amount": "0", "payment_method": "bank_transfer" });
    let advance = ceo.ok("POST", &expenses, Some(advance)).await;
    let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{url}/mark-sent"), None).await;
    (url, item, advance)
}

#[tokio::test]
async fn an_advance_applied_in_transit_changes_the_asset() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut b, base, _) = company(&app, &inbox, "advanceintransit").await;
    let today = fiscenvo::invoices::today();
    let arrival = today.next_day().unwrap();
    for day in [time::macros::date!(2026 - 12 - 01), arrival] {
        sqlx::query(
            "INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES ('cbuae', $1, 'EUR', 'AED', 4.10) \
             ON CONFLICT (provider, date, base, currency) DO UPDATE SET rate = excluded.rate",
        )
        .bind(day)
        .execute(&db)
        .await
        .unwrap();
    }
    let (po, _, advance) = valves_paid_ahead(&mut b, &base).await;
    let bill = json!({ "date": "2026-12-01", "document_number": "DE-2" });
    let bill = b.ok("POST", &format!("{po}/bill"), Some(bill)).await;
    let apply = format!("{base}/expenses/{}/apply-credit", bill["expense"]["id"].as_str().unwrap());
    let day = today.to_string();
    assert_eq!(transit_books(&mut b, &base, &day).await, aed(["0", "41000", "0", "0"]));
    b.ok("POST", &apply, Some(json!({ "credit_note_id": advance["id"] }))).await;
    let held = aed(["0", "40200", "0", "0"]);
    assert_eq!(transit_books(&mut b, &base, &day).await, held);
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": day }))).await;
    let receipt = json!({ "date": arrival.to_string(), "receive_all": true });
    b.ok("POST", &format!("{po}/receive"), Some(receipt)).await;
    assert_eq!(transit_books(&mut b, &base, &day).await, held);
    assert_eq!(transit_books(&mut b, &base, &arrival.to_string()).await, aed(["40200", "0", "0", "0"]));
}

/// EUR 10,000 of valves, 4,000 of it paid ahead at 3.90, received and billed at 4.104286: the part paid ahead costs what was
/// paid for it (IFRIC 22.8), 15,600.00 + 24,625.72 = 40,225.72, and nothing is on 7300. Half sold, half of it is the cost of
/// sales. The advance keeps its day while it is applied; taken off the bill, the goods are at the bill's price again.
#[tokio::test]
async fn goods_paid_ahead_cost_what_was_paid() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "paidahead").await;
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES ('cbuae', '2026-09-01', 'EUR', 'AED', 4.104286) \
         ON CONFLICT (provider, date, base, currency) DO UPDATE SET rate = excluded.rate",
    )
    .execute(&db)
    .await
    .unwrap();
    let (url, item, advance) = valves_paid_ahead(&mut ceo, &base).await;
    let expenses = format!("{base}/expenses");
    ceo.ok("POST", &format!("{url}/receive"), Some(json!({ "date": "2026-09-01", "receive_all": true }))).await;
    let bill = json!({ "date": "2026-09-01", "document_number": "DE-1" });
    let bill = ceo.ok("POST", &format!("{url}/bill"), Some(bill)).await["expense"].clone();
    assert_eq!(num(&bill["exchange_rate"]), Decimal::new(4104286, 6), "{bill}");
    let bill = format!("{expenses}/{}", bill["id"].as_str().unwrap());
    let today = fiscenvo::invoices::today().to_string();
    let books = async |b: &mut Browser| goods_books(b, &base).await;
    assert_eq!(books(&mut ceo).await[0], five(["41042.86", "0", "15600", "-41042.86", "0"]));
    let apply = json!({ "credit_note_id": advance["id"] });
    let applied = ceo.ok("POST", &format!("{bill}/apply-credit"), Some(apply)).await;
    // On cash books the goods not paid for yet are owed in 2000 at what they came in at.
    let paid = vec![five(["40225.72", "0", "0", "-24625.72", "0"]); 2];
    assert_eq!(books(&mut ceo).await, paid);
    let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-payables?as_of={today}"), None).await;
    assert_eq!(num(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{aged}");
    let mut later = ceo.ok("GET", &format!("{expenses}/{}", advance["id"].as_str().unwrap()), None).await;
    (later["date"], later["paid_at"]) = (json!("2026-09-15"), json!("2026-09-15"));
    let (status, err) = ceo.call("PUT", &format!("{expenses}/{}", advance["id"].as_str().unwrap()), Some(later)).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("has_payments")));

    let payment = applied["payments"][0]["id"].as_str().unwrap();
    assert_eq!(ceo.call("DELETE", &format!("{bill}/payments/{payment}"), None).await.0, StatusCode::OK);
    assert_eq!(books(&mut ceo).await[0], five(["41042.86", "0", "15600", "-41042.86", "0"]));
    ceo.ok("POST", &format!("{bill}/apply-credit"), Some(json!({ "credit_note_id": advance["id"] }))).await;
    let out = json!({ "date": today, "kind": "adjustment", "quantity": "-50", "reason": "Scrapped" });
    ceo.ok("POST", &format!("{base}/items/{}/movements", item["id"].as_str().unwrap()), Some(out)).await;
    assert_eq!(books(&mut ceo).await[0][0], "20112.86".parse::<Decimal>().unwrap(), "half of 40,225.72");
}

/// EUR 10,000 of valves received at 4.00 on 18 August, billed at 4.10 on 15 September, 4,000 of it paid ahead at 3.90: the
/// goods cost 15,600 + 24,000 = 39,600 and only the EUR 6,000 owed lost by the rate, 600. Half sold: 19,800 each. Once a
/// VAT return is filed the advance cannot be taken off the bill any more: the cost of what was sold in it would change.
#[tokio::test]
async fn goods_received_before_their_bill_cost_what_was_paid_ahead() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "aheadfirst").await;
    for (day, rate) in [("2026-08-18", "4.00"), ("2026-09-15", "4.10")] {
        sqlx::query(
            "INSERT INTO fx_rates (provider, date, base, currency, rate) VALUES ('cbuae', $1::text::date, 'EUR', 'AED', $2::text::numeric) \
             ON CONFLICT (provider, date, base, currency) DO UPDATE SET rate = excluded.rate",
        )
        .bind(day)
        .bind(rate)
        .execute(&db)
        .await
        .unwrap();
    }
    let item = json!({ "name": "Valve", "item_type": "G", "unit_code": "H87", "price": "900", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await;
    let order = json!({ "supplier": { "name": "Berlin Ventile GmbH", "country": "DE" }, "issue_date": "2026-08-01",
        "currency": "EUR", "exchange_rate": "4", "lines": [{ "item_id": item["id"], "description": "Valve", "quantity": "100",
        "unit_code": "H87", "unit_price": "100", "tax_category": "S" }] });
    let advance = ceo.ok("POST", &format!("{base}/expenses"), Some(deposit("4000"))).await;
    let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{url}/mark-sent"), None).await;
    ceo.ok("POST", &format!("{url}/receive"), Some(json!({ "date": "2026-08-18", "receive_all": true }))).await;
    let bill = json!({ "date": "2026-09-15", "document_number": "DE-2" });
    let bill = ceo.ok("POST", &format!("{url}/bill"), Some(bill)).await["expense"].clone();
    let bill = format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
    assert_eq!(goods_books(&mut ceo, &base).await[0], five(["40000", "0", "15600", "-41000", "1000"]));
    let apply = json!({ "credit_note_id": advance["id"] });
    let applied = ceo.ok("POST", &format!("{bill}/apply-credit"), Some(apply)).await;
    assert_eq!(goods_books(&mut ceo, &base).await, vec![five(["39600", "0", "0", "-24600", "600"]); 2]);
    let today = fiscenvo::invoices::today();
    let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-payables?as_of={today}"), None).await;
    assert_eq!(num(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{aged}");

    let buyer = json!({ "kind": "individual", "name": "Maryam",
        "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    let sale = json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2026-11-06", "currency": "AED",
        "payment_means": "10", "transaction_flags": "00000000", "lines": [{ "description": "Valve", "item_type": "G",
        "quantity": "50", "unit_code": "H87", "unit_price": "900", "tax_category": "S", "item_id": item["id"] }] });
    let sale = ceo.ok("POST", &format!("{base}/invoices"), Some(sale)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", sale["id"].as_str().unwrap()), None).await;
    let sold = five(["19800", "19800", "0", "-24600", "600"]);
    assert_eq!(goods_books(&mut ceo, &base).await[0], sold);

    // The first VAT period begins after the advance was applied: only its cost of sales is in a filed return.
    let company: &str = base.rsplit('/').next().unwrap();
    sqlx::query(
        "INSERT INTO filings (company_id, kind, period_start, period_end, due_date, status, data) \
         VALUES ($1::uuid, 'vat', $2, $3, $3, 'filed', '\\x00')",
    )
    .bind(company)
    .bind(today + time::Duration::days(1))
    .bind(today + time::Duration::days(30))
    .execute(&db)
    .await
    .unwrap();
    let payment = format!("{bill}/payments/{}", applied["payments"][0]["id"].as_str().unwrap());
    let (status, err) = ceo.call("DELETE", &payment, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    sqlx::query("DELETE FROM filings WHERE company_id = $1::uuid").bind(company).execute(&db).await.unwrap();
    assert_eq!(goods_books(&mut ceo, &base).await[0], sold);
}

/// A receipt entered on the item itself and linked to its bill, EUR 1,000 at 4.10, takes the EUR 400 paid ahead at 3.90 as one
/// of an order does: 1,560 + 2,460 = 4,020 in stock, nothing on the cost of sales while nothing is sold.
#[tokio::test]
async fn a_receipt_linked_by_hand_costs_what_was_paid_ahead() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "aheadhand").await;
    let item = json!({ "name": "Valve", "item_type": "G", "unit_code": "H87", "price": "90", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await;
    let expenses = format!("{base}/expenses");
    let advance = ceo.ok("POST", &expenses, Some(deposit("400"))).await;
    let bill = json!({ "date": "2026-09-15", "due_date": "2026-10-15", "supplier_name": "Berlin Ventile GmbH", "supplier_country": "DE",
        "document_number": "DE-3", "description": "Valves", "category": "cost_of_sales", "treatment": "out_of_scope", "currency": "EUR",
        "exchange_rate": "4.1", "net_amount": "1000", "vat_amount": "0" });
    let bill = ceo.ok("POST", &expenses, Some(bill)).await["id"].clone();
    let receipt =
        json!({ "kind": "receipt", "date": "2026-09-16", "quantity": "100", "unit_cost": "41", "expense_id": bill });
    ceo.ok("POST", &format!("{base}/items/{}/movements", item["id"].as_str().unwrap()), Some(receipt)).await;
    let apply = json!({ "credit_note_id": advance["id"] });
    ceo.ok("POST", &format!("{expenses}/{}/apply-credit", bill.as_str().unwrap()), Some(apply)).await;
    assert_eq!(goods_books(&mut ceo, &base).await, vec![five(["4020", "0", "0", "-2460", "0"]); 2]);
}

/// A deposit of `eur` euros paid on 1 August 2026 at 3.90.
fn deposit(eur: &str) -> Value {
    json!({ "date": "2026-08-01", "supplier_name": "Berlin Ventile GmbH", "supplier_country": "DE", "description": "Deposit",
        "category": "supplier_advance", "treatment": "out_of_scope", "currency": "EUR", "exchange_rate": "3.9",
        "net_amount": eur, "vat_amount": "0", "payment_method": "bank_transfer" })
}

fn five(amounts: [&str; 5]) -> [Decimal; 5] {
    amounts.map(|x| x.parse().unwrap())
}

/// 1200, 5000, 1450, 2000 and 7300 today, on the accrual and on the cash basis.
async fn goods_books(b: &mut Browser, base: &str) -> Vec<[Decimal; 5]> {
    let today = fiscenvo::invoices::today();
    let mut out = Vec::new();
    for basis in ["accrual", "cash"] {
        let tb = format!("{base}/ledger/reports/trial-balance?as_of={today}&basis={basis}");
        let tb = b.ok("GET", &tb, None).await;
        assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
        out.push(["1200", "5000", "1450", "2000", "7300"].map(|code| tb_amount(&tb, code)));
    }
    out
}

/// A bill reversed is out of the books: nothing is due on it in the list, though its due date is past.
#[tokio::test]
async fn a_reversed_bill_is_not_due() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "notdue").await;
    let bill = json!({ "date": "2026-03-02", "supplier_name": "Gulf Steel", "supplier_trn": "100222333444003", "document_number": "GS-1",
        "description": "Steel", "category": "office", "currency": "AED", "net_amount": "1100", "vat_amount": "55",
        "treatment": "standard", "due_date": "2026-04-01" });
    let bill = ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let id = bill["id"].as_str().unwrap();
    assert_eq!((num(&bill["open_balance"]), &bill["overdue"]), (Decimal::from(1155), &json!(true)));
    ceo.ok("POST", &format!("{base}/expenses/{id}/reverse"), Some(json!({}))).await;
    let list = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let shown = find(&list, "id", id).unwrap();
    assert!(shown["reversal"].is_object(), "{shown}");
    assert_eq!((num(&shown["open_balance"]), &shown["overdue"]), (Decimal::ZERO, &json!(false)), "{shown}");
}

/// A million units at USD 0.01 are worth USD 10,000 at the rate of their day, however small a unit's price is in dirhams:
/// 36,725.00 in stock and owed, also received in two parts (4,000.01 and 5,999.99), and USD 10,000 are revalued.
#[tokio::test]
async fn goods_in_another_currency_are_worth_the_amount_of_their_line() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "receiptround").await;
    let item = json!({ "name": "Washer", "item_type": "G", "unit_code": "H87", "price": "1", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await;
    let order = json!({ "supplier": { "name": "Ohio Fasteners Inc", "country": "US" }, "issue_date": "2026-10-20",
        "currency": "USD", "exchange_rate": "3.6725", "lines": [{ "item_id": item["id"], "description": "Washer",
        "quantity": "1000000", "unit_code": "H87", "unit_price": "0.01", "tax_category": "S" }] });
    let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{url}/mark-sent"), None).await;
    let books = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-10-31"), None).await;
        ["1200", "2000", "7310"].map(|code| tb_amount(&tb, code))
    };
    // 4,000.01 x 3.6725 = 14,690.04 and 5,999.99 x 3.6725 = 22,034.96.
    for (quantity, stock) in [("400001", "14690.04"), ("599999", "36725")] {
        let body = json!({ "date": "2026-10-20", "lines": [{ "line": 0, "quantity": quantity }] });
        ceo.ok("POST", &format!("{url}/receive"), Some(body)).await;
        let stock: Decimal = stock.parse().unwrap();
        assert_eq!(books(&mut ceo).await, [stock, -stock, Decimal::ZERO], "{quantity}");
    }
    // At 3.70 the USD 10,000 are 37,000.00.
    let run = json!({ "date": "2026-10-31", "rates": { "USD": "3.70" } });
    let run = ceo.ok("POST", &format!("{base}/ledger/fx-revaluations"), Some(run)).await;
    assert_eq!(run["effect"]["USD"], "-275.00", "{run}");
    assert_eq!(books(&mut ceo).await, [36_725, -37_000, 275].map(Decimal::from));
}

/// What arrived without its bill is listed receipt by receipt beside the payables, with its order and supplier, and leaves
/// the list as it is billed.
#[tokio::test]
async fn goods_received_and_not_billed_are_listed() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "unbilled").await;
    let (po, _) = received(&mut ceo, &base).await;
    let number = ceo.ok("GET", &po, None).await["number"].clone();
    let aged = async |b: &mut Browser, day: &str| {
        let r = b.ok("GET", &format!("{base}/ledger/reports/aged-payables?as_of={day}"), None).await;
        let rec = r["reconciliation"].clone();
        let list = rec["unbilled"].as_array().unwrap().clone();
        assert_eq!(list.iter().map(|u| num(&u["aed"])).sum::<Decimal>(), num(&rec["received_not_billed"]), "{rec}");
        assert_eq!(num(&rec["difference"]), Decimal::ZERO, "{rec}");
        list
    };
    let list = aged(&mut ceo, "2026-11-25").await;
    assert_eq!((list.len(), num(&list[0]["aed"]), list[0]["days"].as_i64()), (1, Decimal::from(1000), Some(20)));
    assert_eq!((&list[0]["reference"], list[0]["party"].as_str()), (&number, Some("Gulf Paper Trading LLC")));
    let bill = |number: &str, quantity: &str| {
        json!({ "date": "2026-11-10", "document_number": number,
                "lines": [{ "line": 0, "quantity": quantity, "unit_price": "10" }] })
    };
    ceo.ok("POST", &format!("{po}/bill"), Some(bill("P-1", "40"))).await;
    let list = aged(&mut ceo, "2026-11-25").await;
    assert_eq!((list.len(), num(&list[0]["aed"]), &list[0]["reference"]), (1, Decimal::from(600), &number));
    assert_eq!(num(&aged(&mut ceo, "2026-11-09").await[0]["aed"]), Decimal::from(1000), "before the bill");
    ceo.ok("POST", &format!("{po}/bill"), Some(bill("P-2", "60"))).await;
    assert!(aged(&mut ceo, "2026-11-25").await.is_empty());
}

/// A company not registered for VAT recovers none (Decree-Law Arts. 54, 55(1)): the tax on its purchases is cost, in the
/// stock of goods still held; purchases that claim it are counted when closing a period.
#[tokio::test]
async fn an_unregistered_company_books_input_vat_as_cost() {
    let Some((app, inbox, _db)) = start().await else { return };
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("small-{run}@falcon.ae");
    let mut b = Browser::new(&app);
    b.register("Aisha", &email, PW).await;
    verify_email(&mut b, &inbox, &email).await;
    let profile = json!({ "legal_name": "Small Shop LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": false,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let company = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    // Goods for stock: 1,000 and 50 VAT, all still held.
    let (po, _) = received(&mut b, &base).await;
    b.ok("POST", &format!("{po}/bill"), Some(json!({ "date": "2026-11-10", "document_number": "S-1" }))).await;
    assert_eq!(stock_accounts(&mut b, &base).await, aed(["1050", "0", "0", "-1050"]));
    // Office chairs entered by hand: 1,000 and 50 VAT on 7900.
    let chairs = json!({ "date": "2026-11-12", "supplier_name": "Office Mart", "supplier_country": "AE",
        "description": "Chairs", "category": "other", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
        "treatment": "standard" });
    let mut chairs = b.ok("POST", &format!("{base}/expenses"), Some(chairs)).await;
    assert_eq!(num(&chairs["recoverable_percent"]), Decimal::ZERO);
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30"), None).await;
    assert_eq!((tb_amount(&tb, "7900"), tb_amount(&tb, "1300")), (Decimal::from(1050), Decimal::ZERO));
    let close = format!("{base}/close/2026-11-30");
    let claims = |c: &Value| find(&c["checks"], "key", "input_vat_not_registered").unwrap()["count"].clone();
    assert_eq!(claims(&b.ok("GET", &close, None).await), 0);
    // Neither an edit, a corrected copy nor the approval of one claims what a new purchase may not.
    let tax = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30"), None).await;
        (tb_amount(&tb, "7900"), tb_amount(&tb, "1300"))
    };
    let (cost, claimed) = ((Decimal::from(1050), Decimal::ZERO), (Decimal::from(1000), Decimal::from(50)));
    let at = |e: &Value| format!("{base}/expenses/{}", e["id"].as_str().unwrap());
    chairs["recoverable_percent"] = json!("100");
    let (status, err) = b.call("PUT", &at(&chairs), Some(chairs.clone())).await;
    let refused = (status, err["fields"]["recoverable_percent"].as_str());
    assert_eq!(refused, (StatusCode::UNPROCESSABLE_ENTITY, Some("vat_date_needed")), "{err}");
    assert_eq!(tax(&mut b).await, cost);
    let done = b.ok("POST", &format!("{}/reverse", at(&chairs)), Some(json!({ "replacement": chairs }))).await;
    assert_eq!(tax(&mut b).await, cost);
    b.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    let mut omar = member(&app, &mut b, &base, &inbox, ("Omar", "accountant", &run)).await;
    let mut copy = done["replacement"].clone();
    copy["recoverable_percent"] = json!("100");
    let done = omar.ok("POST", &format!("{}/reverse", at(&copy)), Some(json!({ "replacement": copy }))).await;
    let copy = &done["replacement"];
    assert_eq!(copy["approval"], "pending");
    let seen = json!({ "updated_at": copy["updated_at"] });
    b.ok("POST", &format!("{}/approve", at(copy)), Some(seen)).await;
    assert_eq!(tax(&mut b).await, cost);
    assert_eq!(claims(&b.ok("GET", &close, None).await), 0);
    // Registered: input tax paid before is claimed by editing the purchase (Art. 56).
    let mut chairs = b.ok("GET", &at(copy), None).await;
    let register = |yes: bool| {
        let mut p = profile.clone();
        (p["vat_registered"], p["trn"]) = (json!(yes), if yes { json!("100123456700003") } else { Value::Null });
        json!({ "profile": p })
    };
    b.ok("PUT", &base, Some(register(true))).await;
    chairs["recoverable_percent"] = json!("100");
    let mut chairs = b.ok("PUT", &at(&chairs), Some(chairs)).await;
    assert_eq!(tax(&mut b).await, claimed);
    // A share recorded before stays through another edit, and is counted.
    b.ok("PUT", &base, Some(register(false))).await;
    chairs["notes"] = json!("Reception");
    b.ok("PUT", &at(&chairs), Some(chairs)).await;
    assert_eq!(tax(&mut b).await, claimed);
    assert_eq!(claims(&b.ok("GET", &close, None).await), 1);

    // The file omits the percentage. Its default cannot create a claim.
    let row = json!({"date":"2026-11-15","supplier_name":"Supply Co","supplier_country":"AE",
        "description":"Printer","category":"other","currency":"AED","document_number":"FILE-1",
        "net_amount":"1000","vat_amount":"50","treatment":"standard"});
    let file = b.ok("POST", &format!("{base}/import/expenses"), Some(json!({"rows":[row]}))).await;
    assert_eq!(file["created"]["expenses"], 1);
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30"), None).await;
    // The explicit edit above claimed 50 on the chairs. The import adds only cost.
    assert_eq!((tb_amount(&tb, "7900"), tb_amount(&tb, "1300")), (Decimal::from(2050), Decimal::from(50)));
    assert_eq!(claims(&b.ok("GET", &close, None).await), 1);
}

/// A bill whose lines an edit or a corrected copy put in another order still says what each good cost, those that arrive
/// later too.
#[tokio::test]
async fn bill_lines_in_another_order_keep_their_prices() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "regroup").await;
    let value = async |b: &mut Browser, item: &Value| {
        let item = b.ok("GET", &format!("{base}/items/{}", item.as_str().unwrap()), None).await;
        num(&item["stock"]["value"])
    };
    // Ten A at 10 and ten B at 20, billed on the 3rd with A at 12; `first` of each here before the lines change places.
    for (n, first, reenter) in [("1", "0", false), ("2", "5", false), ("3", "0", true), ("4", "5", true)] {
        let mut ids = Vec::new();
        for name in ["A", "B"] {
            let item = json!({ "name": format!("{name}{n}"), "item_type": "G", "unit_code": "H87", "price": "30",
                               "track_stock": true });
            ids.push(ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone());
        }
        let line = |i: usize, name: &str, price: &str| {
            json!({ "item_id": ids[i], "description": name, "quantity": "10", "unit_code": "H87", "unit_price": price,
                    "tax_category": "S" })
        };
        let order = json!({ "supplier": { "name": "Gulf Paper Trading LLC", "trn": "100222333444003" },
            "issue_date": "2026-11-01", "currency": "AED", "lines": [line(0, "A", "10"), line(1, "B", "20")] });
        let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
        let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
        let receive = |day: &str, q: &str| json!({ "date": day, "lines": [{ "line": 0, "quantity": q }, { "line": 1, "quantity": q }] });
        if first != "0" {
            ceo.ok("POST", &format!("{po}/receive"), Some(receive("2026-11-02", first))).await;
        }
        let bill = json!({ "date": "2026-11-03", "document_number": format!("G-{n}"),
            "lines": [{ "line": 0, "quantity": "10", "unit_price": "12" }, { "line": 1, "quantity": "10" }] });
        let mut bill = ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"].clone();
        bill["lines"].as_array_mut().unwrap().reverse();
        assert_eq!(
            (num(&bill["lines"][0]["net_amount"]), num(&bill["lines"][1]["net_amount"])),
            (200.into(), 120.into())
        );
        let url = format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
        if reenter {
            ceo.ok("POST", &format!("{url}/reverse"), Some(json!({ "replacement": bill }))).await;
        } else {
            ceo.ok("PUT", &url, Some(bill)).await;
        }
        let rest = if first == "0" { "10" } else { "5" };
        ceo.ok("POST", &format!("{po}/receive"), Some(receive("2026-11-05", rest))).await;
        assert_eq!((value(&mut ceo, &ids[0]).await, value(&mut ceo, &ids[1]).await), (120.into(), 200.into()), "{n}");
    }
    // 4 x (120 + 200) in stock and nothing in cost of sales; owed 1,280 and 5% VAT.
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1280", "0", "64", "-1344"]));
}

/// A line the order does not have (the supplier's delivery charge), entered on its bill later and taken off again, changes
/// nothing about the goods' lines: they keep the supplier's price, and only the new line is unordered.
#[tokio::test]
async fn a_line_added_to_a_bill_keeps_the_prices_of_the_others() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "delivery").await;
    for (n, reenter, at) in [("1", false, 0), ("2", true, 2)] {
        let mut ids = Vec::new();
        for name in ["Red", "Blue"] {
            let item = json!({ "name": format!("{name}{n}"), "item_type": "G", "unit_code": "H87", "price": "30",
                               "track_stock": true });
            ids.push(ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone());
        }
        let line = |i: usize, name: &str, quantity: &str, price: &str| {
            json!({ "item_id": ids[i], "description": name, "quantity": quantity, "unit_code": "H87",
                    "unit_price": price, "tax_category": "S" })
        };
        let order = json!({ "supplier": { "name": "Gulf Paper Trading LLC", "trn": "100222333444003" },
            "issue_date": "2026-11-01", "currency": "AED",
            "lines": [line(0, "Red", "100", "10"), line(1, "Blue", "10", "20")] });
        let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
        let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
        ceo.ok("POST", &format!("{po}/receive"), Some(json!({ "date": "2026-11-02", "receive_all": true }))).await;
        let bill = json!({ "date": "2026-11-03", "document_number": format!("D-{n}"),
            "lines": [{ "line": 0, "quantity": "100", "unit_price": "12" }, { "line": 1, "quantity": "10" }] });
        let mut bill = ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"].clone();
        for added in [true, false] {
            let lines = bill["lines"].as_array_mut().unwrap();
            if added {
                let mut delivery = lines[1].clone();
                delivery["description"] = json!("Delivery charge");
                delivery["category"] = json!("other");
                (delivery["net_amount"], delivery["vat_amount"]) = (json!("30.00"), json!("1.50"));
                lines.insert(at, delivery);
            } else {
                lines.remove(at);
            }
            let url = format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
            bill = if reenter {
                ceo.ok("POST", &format!("{url}/reverse"), Some(json!({ "replacement": bill }))).await["replacement"]
                    .clone()
            } else {
                ceo.ok("PUT", &url, Some(bill)).await
            };
            let mut values = Vec::new();
            for id in &ids {
                let item = ceo.ok("GET", &format!("{base}/items/{}", id.as_str().unwrap()), None).await;
                values.push(num(&item["stock"]["value"]));
            }
            assert_eq!(values, [1200.into(), 200.into()], "{n} {added}: 100 at 12 and 10 at 20");
            let billed = ceo.ok("GET", &po, None).await["bills"][0].clone();
            let found: Vec<_> = billed["variances"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| (v["kind"].clone(), num(&v["actual"])))
                .collect();
            let mut expected = vec![(json!("price"), Decimal::from(1200))];
            if added {
                expected.push((json!("unordered"), Decimal::from(30)));
            }
            assert_eq!(found, expected, "{n} {added}");
        }
    }
    // Twice 1,400 in stock and nothing in cost of sales; owed 2,800 and 5% VAT.
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["2800", "0", "140", "-2940"]));
}

/// A bill reversed without a corrected copy, or deleted, is not on its order any more: the order takes the right bill or is
/// cancelled, and the goods meet the bills that are left. Restored, it claims its quantities again if they are free.
#[tokio::test]
async fn a_bill_out_of_the_books_leaves_its_order() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "outofbooks").await;
    let url = |bill: &Value| format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
    let restore = |bill: &Value| format!("{base}/trash/expense/{}/restore", bill["id"].as_str().unwrap());
    // 100 at 10, received and billed under a wrong number, which is reversed.
    let (po, _) = received(&mut ceo, &base).await;
    let numbered = |n: &str| json!({ "date": "2026-11-10", "document_number": n });
    let wrong = ceo.ok("POST", &format!("{po}/bill"), Some(numbered("WRONG"))).await["expense"].clone();
    ceo.ok("POST", &format!("{}/reverse", url(&wrong)), Some(json!({}))).await;
    let order = ceo.ok("GET", &po, None).await;
    assert_eq!((order["status"].as_str(), num(&order["lines"][0]["billed"])), (Some("received"), Decimal::ZERO));
    assert_eq!((&order["expense_id"], &order["bills"][0]["out"]), (&Value::Null, &json!(true)));
    // The goods are here and owed.
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1000", "0", "0", "-1000"]));
    let right = ceo.ok("POST", &format!("{po}/bill"), Some(numbered("RIGHT"))).await;
    assert_eq!(right["purchase_order"]["status"], "billed");
    let billed = aed(["1000", "0", "50", "-1050"]);
    assert_eq!(stock_accounts(&mut ceo, &base).await, billed);
    // Deleted and restored, it bills the order as before.
    let right = right["expense"].clone();
    ceo.ok("DELETE", &url(&right), None).await;
    assert_eq!(ceo.ok("GET", &po, None).await["status"], "received");
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1000", "0", "0", "-1000"]));
    ceo.ok("POST", &restore(&right), None).await;
    let order = ceo.ok("GET", &po, None).await;
    assert_eq!((order["status"].as_str(), &order["expense_id"]), (Some("billed"), &right["id"]));
    assert_eq!(stock_accounts(&mut ceo, &base).await, billed);
    // Not when another bill took its place meanwhile.
    ceo.ok("DELETE", &url(&right), None).await;
    ceo.ok("POST", &format!("{po}/bill"), Some(numbered("OTHER"))).await;
    let (status, err) = ceo.call("POST", &restore(&right), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_billed")));
    assert_eq!(stock_accounts(&mut ceo, &base).await, billed);

    // An order whose only bill is gone can be cancelled; it stays for that bill, which stands on its own when restored.
    let line = json!([{ "description": "Chairs", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }]);
    let order =
        json!({ "supplier": { "name": "Chair World" }, "issue_date": "2026-11-01", "currency": "AED", "lines": line });
    let made = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let chairs = format!("{base}/purchase-orders/{}", made["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{chairs}/mark-sent"), None).await;
    let bill = ceo.ok("POST", &format!("{chairs}/bill"), Some(numbered("C-1"))).await["expense"].clone();
    ceo.ok("DELETE", &url(&bill), None).await;
    assert_eq!(ceo.ok("POST", &format!("{chairs}/cancel"), None).await["status"], "cancelled");
    let (status, err) = ceo.call("DELETE", &chairs, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("has_bills")));
    ceo.ok("POST", &restore(&bill), None).await;
    let order = ceo.ok("GET", &chairs, None).await;
    assert_eq!((order["status"].as_str(), &order["bills"][0]["out"]), (Some("cancelled"), &json!(true)));

    // Two bills of 50 on an order of 100: the first goes, then 50 arrive for the second; or they arrived for the first.
    let item = json!({ "name": "Ink", "item_type": "G", "unit_code": "H87", "price": "30", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone();
    let before = stock_accounts(&mut ceo, &base).await;
    let since = async |b: &mut Browser| {
        let now = stock_accounts(b, &base).await;
        [0, 1, 2, 3].map(|i| now[i] - before[i])
    };
    let mut expected = [Decimal::ZERO; 4];
    for (n, reverse, arrived) in [("1", true, false), ("2", false, true)] {
        let order = json!({ "supplier": { "name": "Gulf Paper Trading LLC", "trn": "100222333444003" }, "issue_date": "2026-11-01",
            "currency": "AED", "lines": [{ "item_id": item, "description": "Ink", "quantity": "100", "unit_code": "H87",
            "unit_price": "10", "tax_category": "S" }] });
        let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
        let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
        let half = json!({ "date": "2026-11-05", "lines": [{ "line": 0, "quantity": "50" }] });
        if arrived {
            ceo.ok("POST", &format!("{po}/receive"), Some(half.clone())).await;
        }
        let mut bills = Vec::new();
        for b in ["a", "b"] {
            let bill = json!({ "date": "2026-11-10", "document_number": format!("H-{n}{b}"),
                               "lines": [{ "line": 0, "quantity": "50" }] });
            bills.push(ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"].clone());
        }
        if reverse {
            ceo.ok("POST", &format!("{}/reverse", url(&bills[0])), Some(json!({}))).await;
        } else {
            ceo.ok("DELETE", &url(&bills[0]), None).await;
        }
        let order = ceo.ok("GET", &po, None).await;
        assert_eq!(
            (order["status"].as_str(), &order["expense_id"]),
            (Some("partially_billed"), &bills[1]["id"]),
            "{n}"
        );
        if !arrived {
            ceo.ok("POST", &format!("{po}/receive"), Some(half.clone())).await;
        }
        // 50 at 10 in stock, billed: 500 and 25 VAT.
        for (sum, x) in expected.iter_mut().zip(aed(["500", "0", "25", "-525"])) {
            *sum += x;
        }
        assert_eq!(since(&mut ceo).await, expected, "{n}");
        if !reverse {
            // Back: its 50 are billed ahead of the goods, and clear them when they come.
            ceo.ok("POST", &restore(&bills[0]), None).await;
            assert_eq!(ceo.ok("GET", &po, None).await["status"], "billed");
            ceo.ok("POST", &format!("{po}/receive"), Some(half)).await;
            for (sum, x) in expected.iter_mut().zip(aed(["500", "0", "25", "-525"])) {
                *sum += x;
            }
            assert_eq!(since(&mut ceo).await, expected, "{n}");
        }
    }

    // An order an earlier version left billed by a deleted bill is put right by the next visit, once. Its receipt met that
    // bill; the books are closed over it, so its goods stay owed and nothing in them moves.
    let (po, _) = received(&mut ceo, &base).await;
    let mut bills = Vec::new();
    for b in ["a", "b"] {
        let bill = json!({ "date": "2026-11-10", "document_number": format!("S-{b}"),
                           "lines": [{ "line": 0, "quantity": "100" }] });
        bills.push(ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"]["id"].clone());
        if b == "a" {
            // The order of 100 takes the second bill of 100 as billed twice (held): the way both were entered.
            sqlx::query("UPDATE purchase_orders SET status = 'partially_billed' WHERE id = $1::uuid")
                .bind(po.rsplit('/').next().unwrap())
                .execute(&db)
                .await
                .unwrap();
        }
    }
    sqlx::query("UPDATE expenses SET deleted_at = now() WHERE id = $1::uuid")
        .bind(bills[0].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    let closed = stock_accounts(&mut ceo, &base).await;
    let run = format!("{base}/automation/run");
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["purchase_orders"], 1);
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["purchase_orders"], 0, "once");
    let order = ceo.ok("GET", &po, None).await;
    assert_eq!((num(&order["lines"][0]["billed"]), &order["expense_id"]), (100.into(), &bills[1]));
    assert_eq!(stock_accounts(&mut ceo, &base).await, closed);
}

/// A bill restored while the visit that repairs its order waits for it keeps its 100 ordered units.
#[tokio::test]
async fn a_repair_leaves_a_bill_restored_meanwhile() {
    let Some((app, inbox, db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "repairrace").await;
    let (po, _) = received(&mut ceo, &base).await;
    let bill = json!({ "date": "2026-11-10", "document_number": "B-1" });
    let bill = ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"]["id"].as_str().unwrap().to_string();
    // As an earlier version left it: in the trash, and still on its order.
    let trash = "UPDATE expenses SET deleted_at = now() WHERE id = $1::uuid";
    sqlx::query(trash).bind(&bill).execute(&db).await.unwrap();
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    let restore = "UPDATE expenses SET deleted_at = NULL WHERE id = $1::uuid";
    sqlx::query(restore).bind(&bill).execute(&mut *hold).await.unwrap();
    let (mut visitor, run) = (ceo.clone(), format!("{base}/automation/run"));
    let visit = tokio::spawn(async move { visitor.ok("POST", &run, None).await });
    common::wait_behind(&db, holder, 1).await;
    hold.commit().await.unwrap();
    assert_eq!(visit.await.unwrap()["repaired"]["purchase_orders"], 0);
    let order = ceo.ok("GET", &po, None).await;
    assert_eq!((order["status"].as_str(), num(&order["lines"][0]["billed"])), (Some("billed"), 100.into()));
}

/// A rejected bill bills nothing of its order; submitted again or approved after all it does, unless another one took its
/// place.
#[tokio::test]
async fn a_rejected_bill_leaves_its_order() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "rejected").await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let rules = json!({ "enabled": true, "threshold_aed": "1000" });
    ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(rules)).await;
    let (po, _) = received(&mut omar, &base).await;
    let status = async |b: &mut Browser| b.ok("GET", &po, None).await["status"].as_str().unwrap().to_string();
    let bill = json!({ "date": "2026-11-10", "document_number": "R-1" });
    let bill = omar.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"].clone();
    assert_eq!((bill["approval"].as_str(), status(&mut ceo).await.as_str()), (Some("pending"), "billed"));
    let url = format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
    let no = json!({ "comment": "Not our invoice" });
    ceo.ok("POST", &format!("{url}/reject"), Some(no.clone())).await;
    assert_eq!(status(&mut ceo).await, "received");
    // Corrected and submitted again, it is on the order again.
    let mut again = omar.ok("GET", &url, None).await;
    again["document_number"] = json!("R-2");
    assert_eq!(omar.ok("PUT", &url, Some(again)).await["approval"], "pending");
    assert_eq!(status(&mut ceo).await, "billed");
    ceo.ok("POST", &format!("{url}/reject"), Some(no)).await;
    // The right invoice takes its place; the rejected one cannot be approved beside it.
    let right = json!({ "date": "2026-11-10", "document_number": "R-3" });
    let right = ceo.ok("POST", &format!("{po}/bill"), Some(right)).await["expense"].clone();
    assert_eq!(status(&mut ceo).await, "billed");
    let approve = format!("{url}/approve");
    let (code, err) = ceo.call("POST", &approve, Some(json!({}))).await;
    assert_eq!((code, err["error"].as_str()), (StatusCode::CONFLICT, Some("order_billed")));
    ceo.ok("DELETE", &format!("{base}/expenses/{}", right["id"].as_str().unwrap()), None).await;
    ceo.ok("POST", &approve, Some(json!({}))).await;
    assert_eq!(status(&mut ceo).await, "billed");
    // 100 at 10 in stock, billed once: 1,000 and 50 VAT.
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["1000", "0", "50", "-1050"]));
}

/// What is marked as sent is what the letter says: an order, a sales order and a quote edited while the mail server took their
/// letter stay as they were and say so; sent again, they are sent.
#[tokio::test]
async fn an_edit_during_sending_leaves_the_document_unsent() {
    let (smtp, inbox, gate) = smtp_gated().await;
    let Some((app, _db)) = start_with(smtp).await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "sending").await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "email": format!("ap-{run}@oasis.ae"),
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let today = fiscenvo::invoices::today();
    let order = json!({ "supplier": { "name": "Gulf Paper Trading LLC", "email": "orders@gulfpaper.ae" },
        "issue_date": today.to_string(), "currency": "AED",
        "lines": [{ "description": "Paper", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] });
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": today.to_string(), "currency": "AED",
        "due_date": (today + time::Duration::days(30)).to_string(), "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100",
                    "tax_category": "S" }] });
    for (path, body) in [("purchase-orders", order), ("sales-orders", sale.clone()), ("quotes", sale)] {
        let doc = ceo.ok("POST", &format!("{base}/{path}"), Some(body.clone())).await;
        let url = format!("{base}/{path}/{}", doc["id"].as_str().unwrap());
        if path == "sales-orders" {
            ceo.ok("POST", &format!("{url}/status"), Some(json!({ "status": "confirmed" }))).await;
        }
        let (before, number) = (ceo.ok("GET", &url, None).await, doc["number"].as_str().unwrap().to_string());
        let mut dearer = body;
        dearer["lines"][0]["unit_price"] = json!("200");
        let hold = gate.write().await;
        let email = format!("{url}/email");
        let ((status, err), _) = tokio::join!(ceo.call("POST", &email, Some(json!({}))), async {
            wait_mail(&inbox, &number).await;
            let edited = omar.call("PUT", &url, Some(dearer)).await;
            drop(hold);
            assert_eq!(edited.0, StatusCode::OK, "{path}: {}", edited.1);
        });
        assert_eq!(
            (status, err["error"].as_str()),
            (StatusCode::CONFLICT, Some("edited_while_sending")),
            "{path}: {err}"
        );
        let after = ceo.ok("GET", &url, None).await;
        assert_eq!((&after["status"], after["sent_at"].is_null()), (&before["status"], true), "{path}: not sent");
        assert_eq!(num(&after["lines"][0]["unit_price"]), 200.into());
        ceo.ok("POST", &email, Some(json!({}))).await;
        let after = ceo.ok("GET", &url, None).await;
        assert!(path == "sales-orders" || after["status"] == "sent", "{path}: {after}");
        assert!(after["sent_at"].is_string(), "{path}: {after}");
    }
}

/// Another wording of a bill's line in its place still bills the same goods: the supplier's price stays in stock, also for
/// what arrives later, and nothing is unordered.
#[tokio::test]
async fn a_reworded_bill_line_keeps_its_price() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "reword").await;
    for (n, reenter) in [("1", false), ("2", true)] {
        let mut ids = Vec::new();
        for name in ["A", "B"] {
            let item = json!({ "name": format!("{name}{n}"), "item_type": "G", "unit_code": "H87", "price": "30",
                               "track_stock": true });
            ids.push(ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone());
        }
        let line = |i: usize, name: &str, quantity: &str, price: &str| {
            json!({ "item_id": ids[i], "description": name, "quantity": quantity, "unit_code": "H87",
                    "unit_price": price, "tax_category": "S" })
        };
        let order = json!({ "supplier": { "name": "Gulf Paper Trading LLC", "trn": "100222333444003" },
            "issue_date": "2026-11-01", "currency": "AED",
            "lines": [line(0, "A", "100", "10"), line(1, "Bleu", "10", "20")] });
        let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
        let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
        let some = json!({ "date": "2026-11-02", "lines": [{ "line": 0, "quantity": "50" }, { "line": 1, "quantity": "10" }] });
        ceo.ok("POST", &format!("{po}/receive"), Some(some)).await;
        let bill = json!({ "date": "2026-11-03", "document_number": format!("W-{n}"),
            "lines": [{ "line": 0, "quantity": "100", "unit_price": "12" }, { "line": 1, "quantity": "10" }] });
        let mut bill = ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await["expense"].clone();
        assert_eq!(bill["lines"][1]["description"], "Bleu");
        bill["lines"][1]["description"] = json!("Blue");
        let url = format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
        if reenter {
            ceo.ok("POST", &format!("{url}/reverse"), Some(json!({ "replacement": bill }))).await;
        } else {
            ceo.ok("PUT", &url, Some(bill)).await;
        }
        ceo.ok("POST", &format!("{po}/receive"), Some(json!({ "date": "2026-11-05", "receive_all": true }))).await;
        let mut values = Vec::new();
        for id in &ids {
            let item = ceo.ok("GET", &format!("{base}/items/{}", id.as_str().unwrap()), None).await;
            values.push(num(&item["stock"]["value"]));
        }
        assert_eq!(values, [1200.into(), 200.into()], "{n}: 100 at 12 and 10 at 20");
        let billed = ceo.ok("GET", &po, None).await["bills"][0].clone();
        let kinds: Vec<_> = billed["variances"].as_array().unwrap().iter().map(|v| v["kind"].clone()).collect();
        assert_eq!((kinds, &billed["regrouped"]), (vec![json!("price")], &Value::Null), "only A's price differs");
    }
    // Twice 1,400 in stock and nothing in cost of sales; owed 2,800 and 5% VAT.
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["2800", "0", "140", "-2940"]));
}

/// A write-down states what a unit is worth: the supplier's bill entered later but dated before it changes the loss, not that
/// value. Only a cost below it does, which the close checklist shows.
#[tokio::test]
async fn a_bill_dated_before_a_write_down_keeps_the_written_down_value() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "writedown").await;
    // 100 at 10 written down by 800 to 200, then billed at 5, 12 and 1.
    for (price, left) in [("5", 200), ("12", 200), ("1", 100)] {
        let (po, item) = received(&mut ceo, &base).await;
        let item = format!("{base}/items/{}", item.as_str().unwrap());
        // The value per unit is the server's: one sent along is not taken.
        let down = json!({ "kind": "value", "date": "2026-11-20", "quantity": "0", "value": "-800", "reason": "NRV",
                           "written_to": "7" });
        ceo.ok("POST", &format!("{item}/movements"), Some(down)).await;
        let bill = json!({ "date": "2026-11-10", "document_number": format!("P-{price}"),
                           "lines": [{ "line": 0, "quantity": "100", "unit_price": price }] });
        ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await;
        let stock = ceo.ok("GET", &item, None).await["stock"].clone();
        assert_eq!(num(&stock["value"]), left.into(), "{price}");
    }
    // Billed 500 + 1,200 + 100 and 5% VAT; 500 in stock, the other 300 + 1,000 + 0 written off.
    assert_eq!(stock_accounts(&mut ceo, &base).await, aed(["500", "0", "90", "-1890"]));
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30"), None).await;
    assert_eq!(tb_amount(&tb, "5100"), 1300.into());
    let close = ceo.ok("GET", &format!("{base}/close/2026-11-30"), None).await;
    let check = find(&close["checks"], "key", "write_down_changed").unwrap();
    assert_eq!((&check["count"], &check["blocking"]), (&json!(1), &json!(false)));
}

/// A company may file a quarter while an earlier one is open here (filed in its previous app). A bill dated in the open one
/// changes neither the filed quarter's cost of sales nor its entries.
#[tokio::test]
async fn a_bill_in_an_open_quarter_keeps_a_later_filed_one() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, _) = company(&app, &inbox, "openquarter").await;
    let mut goods = Vec::new();
    for (name, day) in [("March", "2026-03-20"), ("April", "2026-04-05")] {
        let item = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "30", "track_stock": true });
        let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].clone();
        let order = json!({ "supplier": { "name": "Gulf Paper Trading LLC", "trn": "100222333444003" },
            "issue_date": "2026-03-01", "currency": "AED", "lines": [{ "item_id": item, "description": name,
            "quantity": "100", "unit_code": "H87", "unit_price": "10", "tax_category": "S" }] });
        let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
        let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
        ceo.ok("POST", &format!("{po}/receive"), Some(json!({ "date": day, "receive_all": true }))).await;
        goods.push((po, item));
    }
    let buyer = json!({ "kind": "individual", "name": "Maryam",
        "address": { "street": "Al Wasl", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    let sale = json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2026-04-10", "currency": "AED",
        "payment_means": "10", "transaction_flags": "00000000", "lines": [{ "description": "March", "item_type": "G",
        "quantity": "40", "unit_code": "H87", "unit_price": "30", "tax_category": "S", "item_id": goods[0].1 }] });
    let sale = ceo.ok("POST", &format!("{base}/invoices"), Some(sale)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", sale["id"].as_str().unwrap()), None).await;
    let q2 = format!("{base}/filings/vat/2026-04-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q2}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{q2}/approve"), None).await;
    ceo.ok("POST", &format!("{q2}/mark-filed"), Some(json!({ "reference": "FTA-VAT-Q2", "filed_at": "2026-07-20" })))
        .await;
    let books = async |b: &mut Browser| {
        let l = format!("{base}/ledger/reports");
        let pl = b.ok("GET", &format!("{l}/profit-and-loss?from=2026-04-01&to=2026-06-30"), None).await;
        let tb = b.ok("GET", &format!("{l}/trial-balance?as_of=2026-09-30"), None).await;
        (pl["lines"].clone(), ["1200", "5000"].map(|code| tb_amount(&tb, code)))
    };
    // 40 of 200 sold at 10.
    let (filed, stock) = books(&mut ceo).await;
    assert_eq!(stock, [1600.into(), 400.into()]);

    let bill = |date: &str, number: &str, price: &str| {
        json!({ "date": date, "document_number": number,
                "lines": [{ "line": 0, "quantity": "100", "unit_price": price }] })
    };
    // March's goods at 12 would raise April's cost of sales from 400 to 480; April's would clear on 5 April at any price.
    for (i, price) in [(0, "12"), (1, "12"), (1, "10")] {
        let url = format!("{}/bill", goods[i].0);
        let (status, err) = ceo.call("POST", &url, Some(bill("2026-03-28", "Q-1", price))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{i} {price}");
    }
    // At the order's price it moves nothing after March; the price cannot be edited into it.
    let made = ceo.ok("POST", &format!("{}/bill", goods[0].0), Some(bill("2026-03-28", "Q-1", "10"))).await;
    let made = made["expense"].clone();
    let url = format!("{base}/expenses/{}", made["id"].as_str().unwrap());
    let mut dearer = made;
    (dearer["net_amount"], dearer["vat_amount"]) = (json!("1200"), json!("60"));
    let (status, err) = ceo.call("PUT", &url, Some(dearer.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let again = async |b: &mut Browser, copy: &Value| {
        b.call("POST", &format!("{url}/reverse"), Some(json!({ "replacement": copy }))).await
    };
    let (status, err) = again(&mut ceo, &dearer).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(books(&mut ceo).await, (filed.clone(), stock));
    // Dated in the open third quarter both post there: 60 x 12 + 100 x 12 held, 40 sold for 80 more, booked in July.
    (dearer["date"], dearer["due_date"]) = (json!("2026-07-10"), json!("2026-07-10"));
    let (status, done) = again(&mut ceo, &dearer).await;
    assert_eq!(status, StatusCode::CREATED, "{done}");
    ceo.ok("POST", &format!("{}/bill", goods[1].0), Some(bill("2026-07-10", "Q-2", "12"))).await;
    assert_eq!(books(&mut ceo).await, (filed, [1920.into(), 480.into()]));
    // Without the bill the goods are back at the order's price, from July on.
    let copy = format!("{base}/expenses/{}", done["replacement"]["id"].as_str().unwrap());
    let (status, body) = ceo.call("DELETE", &copy, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(books(&mut ceo).await.1, [1800.into(), 400.into()]);
}

/// The member who entered a corrected bill never releases its hold, also when another member approved the correction.
#[tokio::test]
async fn a_corrected_bill_is_held_from_who_entered_it() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "corrector").await;
    let mut sara = member(&app, &mut ceo, &base, &inbox, ("Sara", "admin", &run)).await;
    let mut layla = member(&app, &mut ceo, &base, &inbox, ("Layla", "admin", &run)).await;
    let rules = json!({ "enabled": true, "threshold_aed": "1000" });
    ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(rules)).await;
    let (po, _) = received(&mut ceo, &base).await;
    // 110 billed of 100 ordered: 1,100 and 55 VAT, held.
    let over = json!({ "date": "2026-11-10", "document_number": "GP-1", "lines": [{ "line": 0, "quantity": "110" }] });
    let mut copy = ceo.ok("POST", &format!("{po}/bill"), Some(over)).await["expense"].clone();
    let reverse = format!("{base}/expenses/{}/reverse", copy["id"].as_str().unwrap());
    copy["document_number"] = json!("GP-10");
    let copy = sara.ok("POST", &reverse, Some(json!({ "replacement": copy }))).await["replacement"].clone();
    assert_eq!(copy["approval"], "pending");
    let id = copy["id"].as_str().unwrap();
    let seen = json!({ "updated_at": copy["updated_at"] });
    layla.ok("POST", &format!("{base}/expenses/{id}/approve"), Some(seen)).await;
    let bill = ceo.ok("GET", &po, None).await["bills"][0].clone();
    assert_eq!((bill["expense_id"].as_str(), bill["hold"].as_str()), (Some(id), Some("pending")));
    // The notice of the hold names Sara and goes to the two who can release it, Layla who approved the copy among them.
    let mut mails = Vec::new();
    for _ in 0..200 {
        mails = inbox.lock().unwrap().clone();
        mails.retain(|m| common::decode_mail(m).contains("Sara sent this for approval"));
        if mails.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let to = |who: &str| mails.iter().filter(|m| m.contains(&format!("{who}-{run}@falcon.ae"))).count();
    assert_eq!((mails.len(), to("layla"), to("sara")), (2, 1, 0), "{mails:?}");
    let release = json!({ "updated_at": bill["hold_request"]["updated_at"] });
    let approve = format!("{po}/bills/{id}/approve");
    let (status, err) = sara.call("POST", &approve, Some(release.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("own_document")));
    layla.ok("POST", &approve, Some(release)).await;
    assert_eq!(ceo.ok("GET", &po, None).await["bills"][0]["hold"], "approved");
}

/// A deletion names the version the person saw, like an edit: of a draft someone else changed since, nothing is deleted.
#[tokio::test]
async fn a_draft_changed_since_it_was_read_is_not_deleted() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("stale-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = b.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let order = |quantity: &str| {
        json!({ "supplier": { "name": "Office Mart" }, "issue_date": "2026-01-05", "currency": "AED",
                "lines": [{ "description": "A4 paper, box", "quantity": quantity, "unit_code": "C62", "unit_price": "10",
                            "tax_category": "S" }] })
    };
    let bill = |text: &str| {
        json!({ "date": "2026-01-05", "supplier_name": "Office Mart", "supplier_country": "AE", "document_number": "OM-1",
                "description": text, "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
                "treatment": "standard", "recoverable_percent": "100" })
    };
    let invoice = |quantity: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-01-05", "due_date": "2026-02-05",
                "currency": "AED", "payment_means": "10", "transaction_flags": "00000000",
                "lines": [{ "description": "Work", "item_type": "S", "quantity": quantity, "unit_code": "C62",
                            "unit_price": "1000", "tax_category": "S" }] })
    };
    for (path, read, change, code) in [
        ("purchase-orders", order("1"), order("2"), "purchase_order_changed"),
        ("expenses", bill("Paper"), bill("Paper and toner"), "expense_changed"),
        ("invoices", invoice("1"), invoice("2"), "invoice_changed"),
        ("claims", json!({ "title": "Taxi" }), json!({ "title": "Taxis in May" }), "claim_changed"),
    ] {
        let seen = b.ok("POST", &format!("{base}/{path}"), Some(read)).await;
        let one = format!("{base}/{path}/{}", seen["id"].as_str().unwrap());
        let now = b.ok("PUT", &one, Some(change)).await;
        let delete = |v: &Value| format!("{one}?updated_at={}", v["updated_at"].as_str().unwrap());
        let (status, err) = b.call("DELETE", &delete(&seen), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some(code)), "{path}: {err}");
        assert!(b.call("DELETE", &delete(&now), None).await.0.is_success(), "{path}");
    }
}

/// What an invoice lacks is said to who issues it, before it waits for anybody: without an IBAN a transfer cannot be asked
/// for. With one it is sent for approval, though the customer is on credit hold, which is the approver's to look at.
#[tokio::test]
async fn an_invoice_that_cannot_be_issued_is_not_sent_for_approval() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "ready").await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(json!({ "invoices": { "enabled": true } }))).await;
    let mut profile = ceo.ok("GET", &base, None).await["profile"].clone();
    let bank = profile["bank"].take();
    ceo.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    // An e-invoice asks for the account a transfer goes to.
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    let customer = json!({ "kind": "business", "name": "Oasis Retail LLC", "legal_name": "Oasis Retail LLC", "trn": "100999888777003",
                           "credit_hold": true, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await;
    let invoice = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": fiscenvo::invoices::today().to_string(),
        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] });
    let id = omar.ok("POST", &format!("{base}/invoices"), Some(invoice)).await["id"].as_str().unwrap().to_string();
    let issue = format!("{base}/invoices/{id}/issue");
    let (status, err) = omar.call("POST", &issue, None).await;
    assert_eq!(
        (status, err["fields"]["payment_means"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("requires_iban")),
        "{err}"
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/approvals"), None).await["requests"], json!([]), "nobody is asked");
    profile["bank"] = bank;
    ceo.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    let (status, out) = omar.call("POST", &issue, None).await;
    assert_eq!((status, &out["number"]), (StatusCode::ACCEPTED, &Value::Null), "{out}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{id}"), None).await["status"], "draft", "nothing is issued");
}

/// Two suppliers of one name: saying which of them an approved order is for leaves it approved, and it goes out.
#[tokio::test]
async fn an_approved_order_stays_approved_when_its_supplier_is_chosen() {
    let Some((app, inbox, _db)) = start().await else { return };
    let (mut ceo, base, run) = company(&app, &inbox, "pick").await;
    let mut omar = member(&app, &mut ceo, &base, &inbox, ("Omar", "accountant", &run)).await;
    ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(json!({ "purchase_orders": { "enabled": true } }))).await;
    let mut ids = Vec::new();
    for trn in ["100222333444003", "100222333555003"] {
        let s = ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": "Al Noor", "trn": trn }))).await;
        ids.push(s["id"].clone());
    }
    let po = json!({ "supplier": { "name": "Al Noor", "country": "AE" }, "issue_date": "2026-11-01", "currency": "AED",
                     "lines": [{ "description": "Paper", "quantity": "1", "unit_code": "C62", "unit_price": "10", "tax_category": "S" }] });
    let po = omar.ok("POST", &format!("{base}/purchase-orders"), Some(po)).await;
    let path = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    omar.ok("POST", &format!("{path}/mark-sent"), None).await;
    ceo.ok("POST", &format!("{path}/approve"), Some(json!({}))).await;
    omar.ok("PUT", &format!("{path}/supplier"), Some(json!({ "supplier_id": ids[1] }))).await;
    let sent = omar.ok("POST", &format!("{path}/mark-sent"), None).await;
    assert_eq!((sent["status"].as_str(), &sent["supplier_id"]), (Some("sent"), &ids[1]), "{sent}");
}
