//! Purchasing end to end: a purchase order emailed to the supplier, partly received into stock and
//! billed; expense approvals keeping pending and rejected expenses out of the VAT return until an
//! admin approves them. `DATABASE_URL_TEST=postgres://… cargo test --test purchasing`.
mod common;

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email, wait_mail};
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

#[tokio::test]
async fn purchase_orders_and_approvals() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    assert_eq!(billed["purchase_order"]["status"], "billed");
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
