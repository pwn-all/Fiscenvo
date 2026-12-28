//! Employee expense claims end to end: a viewer and an accountant submit receipts, see only their own
//! claims, an admin rejects and approves; approval books the receipts (input VAT only with a valid tax
//! invoice) against 2210, and the claims are reimbursed by a matched bank payment and with a payroll
//! run outside the WPS file. `DATABASE_URL_TEST=postgres://… cargo test --test claims`.
mod common;

use axum::http::StatusCode;
use base64::Engine;
use common::{Browser, edit_sealed, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

#[test]
fn self_assessment_keeps_tax_apart_from_the_card_charge() {
    use fiscenvo::claims::Receipt;
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let read = |kind: &str, doc: &str| {
        serde_json::from_value::<Receipt>(json!({"date":"2026-11-12","supplier_name":"Consultant",
                "supplier_country":"GB","category":"software","currency":"USD","exchange_rate":"3.75",
                "tax_exchange_rate":"3.6725","amount":"100","treatment":kind,"vat_document":doc}))
        .unwrap()
    };
    for treatment in ["reverse_charge", "import_goods"] {
        let r = read(treatment, "full");
        let e = r.expense("EC-1", "Omar", true);
        assert!(e.self_assessed());
        assert_eq!(r.total_aed(), d("375"));
        assert_eq!((e.totals().total_aed, e.totals().recoverable_vat_aed), (d("367.25"), d("18.36")));
        assert!(!r.recoverable(false));
        assert!(!Receipt { category: "entertainment".into(), ..r.clone() }.recoverable(true));
        let unsupported = read(treatment, "none").expense("EC-1", "Omar", true).totals();
        assert_eq!((unsupported.vat_aed, unsupported.recoverable_vat_aed), (d("18.36"), d("0")));
    }
}

fn num(v: &Value) -> Decimal {
    v.as_str().map(|s| s.parse().unwrap()).unwrap_or_default()
}

fn amount(lines: &Value, code: &str) -> Decimal {
    lines.as_array().unwrap().iter().find(|l| l["code"] == code).map(|l| num(&l["amount"])).unwrap_or_default()
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn receipt(merchant: &str, amount: &str, vat: &str, trn: Option<&str>, doc: &str, category: &str) -> Value {
    json!({ "date": "2026-11-10", "supplier_name": merchant, "supplier_trn": trn, "amount": amount, "vat_amount": vat,
            "vat_document": doc, "category": category, "notes": format!("{merchant} for the Abu Dhabi visit") })
}

#[tokio::test]
async fn expense_claims_end_to_end() {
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
    let ceo_email = format!("ceo-{run}@claims.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let recovery = made["recovery_key"].as_str().unwrap().to_string();
    let base = format!("/api/companies/{}", id(&made["company"]));
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    let mut members = Vec::new();
    for (name, role) in [("Lina", "viewer"), ("Omar", "accountant"), ("Sara", "admin")] {
        let email = format!("{}-{run}@claims.ae", name.to_lowercase());
        let invite =
            ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &email, pw).await;
        verify_email(&mut b, &inbox, &email).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        members.push(b);
    }
    let [mut lina, mut omar, mut sara] = members.try_into().ok().unwrap();
    let claims = format!("{base}/claims");

    // --- A viewer fills a claim from receipt photos -----------------------------------------------
    let c1 = lina.call("POST", &claims, Some(json!({ "title": "Abu Dhabi client visit" }))).await;
    assert_eq!(c1.0, StatusCode::CREATED, "{}", c1.1);
    let c1 = c1.1;
    assert_eq!((c1["number"].as_str(), c1["status"].as_str()), (Some("EC-00001"), Some("draft")));
    let c1_id = id(&c1);
    let png = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nnot really a picture")
    );
    let trn = Some("100111222333003");
    let mut with_file = receipt("Office Mart", "105", "5", trn, "simplified", "office");
    with_file["file"] = json!(png);
    let (status, err) = lina
        .call("POST", &format!("{claims}/{c1_id}/receipts"), Some(json!({ "amount": "10", "vat_amount": "20" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    lina.ok("POST", &format!("{claims}/{c1_id}/receipts"), Some(with_file)).await;
    // Blocked input tax (entertainment), no tax invoice (a taxi slip), and a simplified invoice over AED 10,000.
    lina.ok(
        "POST",
        &format!("{claims}/{c1_id}/receipts"),
        Some(receipt("Emirates Palace", "210", "10", trn, "full", "entertainment")),
    )
    .await;
    lina.ok(
        "POST",
        &format!("{claims}/{c1_id}/receipts"),
        Some(receipt("Taxi", "52.50", "2.50", None, "none", "travel")),
    )
    .await;
    let c1 = lina
        .ok(
            "POST",
            &format!("{claims}/{c1_id}/receipts"),
            Some(receipt("Hotel", "12600", "600", trn, "simplified", "other")),
        )
        .await;
    let recoverable: Vec<bool> =
        c1["receipts"].as_array().unwrap().iter().map(|r| r["vat_recoverable"].as_bool().unwrap()).collect();
    assert_eq!(recoverable, [true, false, false, false]);
    assert_eq!(c1["total_aed"], "12967.50");
    let first_receipt = id(&c1["receipts"][0]);
    let (status, _) = lina.call("GET", &format!("{claims}/{c1_id}/receipts/{first_receipt}/file"), None).await;
    assert_eq!(status, StatusCode::OK);

    // --- Each claimant sees only their own claims ------------------------------------------------------
    let c2 = omar.ok("POST", &claims, Some(json!({ "title": "Printer ink" }))).await;
    let c2_id = id(&c2);
    omar.ok("POST", &format!("{claims}/{c2_id}/receipts"), Some(receipt("Jumbo", "315", "15", trn, "full", "office")))
        .await;
    let mine = omar.ok("GET", &claims, None).await;
    assert_eq!(mine.as_array().unwrap().len(), 1, "an accountant sees only their own claims");
    assert_eq!(omar.call("GET", &format!("{claims}/{c1_id}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        omar.call("GET", &format!("{claims}/{c1_id}/receipts/{first_receipt}/file"), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        omar.call("POST", &format!("{claims}/{c1_id}/receipts"), Some(receipt("X", "1", "0", None, "none", "other")))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(lina.ok("GET", &claims, None).await.as_array().unwrap().len(), 1);
    assert_eq!(sara.ok("GET", &claims, None).await.as_array().unwrap().len(), 2, "approvers see every claim");
    assert_eq!(
        sara.call("PUT", &format!("{claims}/{c1_id}"), Some(json!({ "title": "x" }))).await.0,
        StatusCode::FORBIDDEN
    );
    // Nothing is booked before approval.
    assert!(ceo.ok("GET", &format!("{base}/expenses"), None).await.as_array().unwrap().is_empty());

    // --- Submit, reject with a reason, resubmit -----------------------------------------------------
    let empty = lina.ok("POST", &claims, Some(json!({}))).await;
    let (status, err) = lina.call("POST", &format!("{claims}/{}/submit", id(&empty)), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(lina.call("DELETE", &format!("{claims}/{}", id(&empty)), None).await.0, StatusCode::NO_CONTENT);
    // The last receipt deleted while the claim is submitted: the submission sees it gone.
    let racing = id(&lina.ok("POST", &claims, Some(json!({ "title": "Race" }))).await);
    lina.ok("POST", &format!("{claims}/{racing}/receipts"), Some(receipt("Taxi", "10", "0", None, "none", "travel")))
        .await;
    let mut deleting = db.begin().await.unwrap();
    sqlx::query("UPDATE expense_claims SET updated_at = now() WHERE id = $1::uuid")
        .bind(&racing)
        .execute(&mut *deleting)
        .await
        .unwrap();
    sqlx::query("DELETE FROM expense_claim_receipts WHERE claim_id = $1::uuid")
        .bind(&racing)
        .execute(&mut *deleting)
        .await
        .unwrap();
    let mut tab = lina.clone();
    let path = format!("{claims}/{racing}/submit");
    let submitting = tokio::spawn(async move { tab.call("POST", &path, None).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    deleting.commit().await.unwrap();
    let (status, err) = submitting.await.unwrap();
    assert_eq!((status, err["fields"]["receipts"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    assert_eq!(lina.call("DELETE", &format!("{claims}/{racing}"), None).await.0, StatusCode::NO_CONTENT);
    let c1 = lina.ok("POST", &format!("{claims}/{c1_id}/submit"), None).await;
    assert_eq!(c1["status"], "submitted");
    wait_mail(&inbox, "EC-00001 for AED 12,967.50").await;
    assert_eq!(
        lina.call("POST", &format!("{claims}/{c1_id}/receipts"), Some(receipt("X", "1", "0", None, "none", "other")))
            .await
            .0,
        StatusCode::CONFLICT,
        "a submitted claim is locked"
    );
    assert_eq!(lina.call("POST", &format!("{claims}/{c1_id}/approve"), Some(json!({}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(omar.call("POST", &format!("{claims}/{c1_id}/approve"), Some(json!({}))).await.0, StatusCode::FORBIDDEN);
    let count = sara.ok("GET", &format!("{claims}/count"), None).await;
    assert_eq!(count["to_decide"], 1);
    let (status, _) = sara
        .call(
            "POST",
            &format!("{claims}/{c1_id}/reject"),
            Some(json!({ "updated_at": c1["updated_at"], "comment": " " })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "rejecting needs a reason");
    let c1 = sara
        .ok(
            "POST",
            &format!("{claims}/{c1_id}/reject"),
            Some(json!({ "updated_at": c1["updated_at"], "comment": "Add the hotel folio" })),
        )
        .await;
    assert_eq!(
        (c1["status"].as_str(), c1["decision"]["comment"].as_str()),
        (Some("rejected"), Some("Add the hotel folio"))
    );
    wait_mail(&inbox, "Add the hotel folio").await;
    assert_eq!(lina.ok("GET", &format!("{claims}/count"), None).await["rejected"], 1);
    lina.ok("PUT", &format!("{claims}/{c1_id}"), Some(json!({ "title": "Abu Dhabi client visit (with folio)" }))).await;
    let c1 = lina.ok("POST", &format!("{claims}/{c1_id}/submit"), None).await;
    common::handed_in(&db, &base, &recovery, &c1_id, "2026-11-10").await;

    // An admin never decides on their own claim; the owner does.
    let c3 = sara.ok("POST", &claims, Some(json!({ "title": "Parking" }))).await;
    let c3_id = id(&c3);
    sara.ok(
        "POST",
        &format!("{claims}/{c3_id}/receipts"),
        Some(receipt("RTA parking", "20", "0", None, "none", "travel")),
    )
    .await;
    let c3 = sara.ok("POST", &format!("{claims}/{c3_id}/submit"), None).await;
    common::handed_in(&db, &base, &recovery, &c3_id, "2026-11-10").await;
    let (status, err) = sara.call("POST", &format!("{claims}/{c3_id}/approve"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("own_claim")));

    // --- Approval books the receipts: input VAT only on the valid tax invoice ---------------------
    let c1 = sara
        .ok(
            "POST",
            &format!("{claims}/{c1_id}/approve"),
            Some(json!({ "updated_at": c1["updated_at"], "comment": "OK" })),
        )
        .await;
    assert_eq!((c1["status"].as_str(), c1["total_aed"].as_str()), (Some("approved"), Some("12967.50")));
    wait_mail(&inbox, "approved your expense claim EC-00001").await;
    let booked = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let booked = booked.as_array().unwrap();
    assert_eq!(booked.len(), 4);
    assert!(booked.iter().all(|e| e["payment_method"] == "employee" && e["approval"].is_null()));
    let office = booked.iter().find(|e| e["supplier_name"] == "Office Mart").unwrap();
    assert_eq!(
        (office["has_attachment"].as_bool(), office["totals"]["recoverable_vat_aed"].as_str()),
        (Some(true), Some("5.00"))
    );
    let (status, _) = lina.call("GET", &format!("{claims}/{c1_id}/receipts/{first_receipt}/file"), None).await;
    assert_eq!(status, StatusCode::OK, "the photo moved to the expense and is still reachable from the claim");
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let box9 = vat["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap().clone();
    assert_eq!((box9["amount"].as_str(), box9["vat"].as_str()), (Some("100.00"), Some("5.00")), "{box9}");
    let l = format!("{base}/ledger/reports");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-11-30"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::new(1296750, 2), "owed to Lina");
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(num(&pl["operating_expenses"]), Decimal::new(1296250, 2), "everything but the recoverable VAT: {pl}");
    let cash = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-11-01&to=2026-12-31&basis=cash"), None).await;
    assert_eq!(num(&cash["operating_expenses"]), Decimal::ZERO, "cash basis: a cost once reimbursed");

    // --- Reimbursed by a bank payment matched in reconciliation ----------------------------------------
    let bank = format!("{base}/bank");
    let acct = ceo
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current", "opening_balance": "50000" })))
        .await;
    let csv = "Date;Description;Reference;Debit;Credit\n\
               05/12/2026;TRANSFER LINA EC-00001;T1;12,967.50;\n\
               06/12/2026;TRANSFER LINA;T2;100.00;\n\
               28/01/2027;WPS PAYROLL;T3;6000.00;\n\
               29/01/2027;TRANSFER SARA;T4;20.00;\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", id(&acct)),
        Some(json!({ "content": csv, "filename": "dec" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions?account_id={}", id(&acct)), None).await;
    let line = |r: &str| id(lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == r).unwrap());
    let s = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", line("T1")), None).await;
    assert_eq!((s[0]["kind"].as_str(), s[0]["id"].as_str()), (Some("claim"), Some(c1_id.as_str())), "{s}");
    let claim_link = json!({ "links": [{ "kind": "claim", "id": c1_id }] });
    let (status, err) =
        omar.call("POST", &format!("{bank}/transactions/{}/match", line("T2")), Some(claim_link.clone())).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount"))
    );
    let mixed = json!({ "links": [{ "kind": "claim", "id": c1_id }, { "kind": "expense", "id": office["id"] }] });
    let (status, err) = omar.call("POST", &format!("{bank}/transactions/{}/match", line("T1")), Some(mixed)).await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("claims_only")));
    omar.ok("POST", &format!("{bank}/transactions/{}/match", line("T1")), Some(claim_link.clone())).await;
    let c1 = lina.ok("GET", &format!("{claims}/{c1_id}"), None).await;
    assert_eq!((c1["status"].as_str(), c1["reimbursement"]["via"].as_str()), (Some("reimbursed"), Some("bank")));
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-12-31"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::ZERO, "nothing owed any more");
    let cash = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-12-01&to=2026-12-31&basis=cash"), None).await;
    assert_eq!(num(&cash["operating_expenses"]), Decimal::new(1296250, 2), "cash basis: costs on the day reimbursed");
    // An employee's outlay has no supplier payment voucher (docs/SALES.md "Vouchers"): the bank paid the employee.
    let voucher = format!("{base}/expenses/{}/voucher?format=json", id(office));
    assert_eq!(ceo.call("GET", &voucher, None).await.1["error"], "not_paid");
    // Undoing the match owes it again; matching again settles it.
    omar.ok("POST", &format!("{bank}/transactions/{}/reset", line("T1")), None).await;
    assert_eq!(lina.ok("GET", &format!("{claims}/{c1_id}"), None).await["status"], "approved");
    assert_eq!(ceo.call("GET", &voucher, None).await.0, StatusCode::CONFLICT);
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-12-31"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::new(1296750, 2));
    omar.ok("POST", &format!("{bank}/transactions/{}/match", line("T1")), Some(claim_link)).await;
    assert_eq!(lina.ok("GET", &format!("{claims}/{c1_id}"), None).await["status"], "reimbursed");

    // --- Reimbursed with a payroll run, outside the WPS file -------------------------------------------
    let c2 = omar.ok("POST", &format!("{claims}/{c2_id}/submit"), None).await;
    common::handed_in(&db, &base, &recovery, &c2_id, "2026-11-10").await;
    ceo.ok("POST", &format!("{claims}/{c3_id}/approve"), Some(json!({"updated_at":c3["updated_at"]}))).await;
    let c2 = ceo.ok("POST", &format!("{claims}/{c2_id}/approve"), Some(json!({"updated_at":c2["updated_at"]}))).await;
    assert_eq!(c2["total_aed"], "315.00");
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "1234567", "routing_code": "803320101" })),
    )
    .await;
    let employee = ceo
        .ok(
            "POST",
            &format!("{base}/employees"),
            Some(json!({ "name": "Omar Saleh", "person_id": "12345678", "nationality": "EG", "joining_date": "2025-01-01",
                         "routing_code": "803320101", "iban": "AE070331234567890123456", "basic": "6000", "housing": "0",
                         "transport": "0", "other_allowances": "0" })),
        )
        .await;
    let run_ = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let rid = id(&run_);
    let to_run = json!({ "run_id": rid, "employee_id": employee["id"] });
    assert_eq!(
        omar.call("PUT", &format!("{claims}/{c2_id}/payroll"), Some(to_run.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, _) = ceo
        .call("PUT", &format!("{claims}/{c2_id}/payroll"), Some(json!({ "run_id": rid, "employee_id": c1_id })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "the employee must be on the run");
    // The run approved while the claim is put on it: the claim stays out of it.
    let mut approving = db.begin().await.unwrap();
    sqlx::query("UPDATE payroll_runs SET status = 'approved' WHERE id = $1::uuid")
        .bind(&rid)
        .execute(&mut *approving)
        .await
        .unwrap();
    let mut tab = ceo.clone();
    let (path, body) = (format!("{claims}/{c2_id}/payroll"), to_run.clone());
    let putting = tokio::spawn(async move { tab.call("PUT", &path, Some(body)).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    approving.commit().await.unwrap();
    let (status, err) = putting.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_draft")), "{err}");
    sqlx::query("UPDATE payroll_runs SET status = 'draft' WHERE id = $1::uuid").bind(&rid).execute(&db).await.unwrap();
    ceo.ok("PUT", &format!("{claims}/{c2_id}/payroll"), Some(to_run)).await;
    let r = ceo.ok("GET", &format!("{base}/payroll/runs/{rid}"), None).await;
    assert_eq!(
        (r["totals"]["reimbursements"].as_str(), r["totals"]["net"].as_str()),
        (Some("315.00"), Some("6000.00"))
    );
    // A claim in a run is not for the bank any more.
    let s = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", line("T2")), None).await;
    assert!(!s.as_array().unwrap().iter().any(|c| c["id"] == c2_id.as_str()));
    ceo.approve_payroll(&format!("{base}/payroll/runs/{rid}")).await;
    let sif = ceo.ok("GET", &format!("{base}/payroll/runs/{rid}/sif"), None).await;
    let sif = sif["content"].as_str().unwrap();
    assert!(sif.contains(",6000.00,0.00,") && sif.contains(",1,6000.00,AED,"), "WPS pays salaries only: {sif}");
    let paid = ceo.ok("POST", &format!("{base}/payroll/runs/{rid}/paid"), Some(json!({ "date": "2026-12-28" }))).await;
    assert_eq!(paid["reimbursements"][0]["status"], "reimbursed");
    let c2 = omar.ok("GET", &format!("{claims}/{c2_id}"), None).await;
    assert_eq!((c2["status"].as_str(), c2["reimbursement"]["date"].as_str()), (Some("reimbursed"), Some("2026-12-28")));
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-12-31"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::from(20), "only Sara's parking is still owed");
    // An accountant's books clear the payroll reimbursement too, without the payroll postings (not granted).
    let bs = omar.ok("GET", &format!("{l}/balance-sheet?as_of=2026-12-31"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::from(20));

    // Deleting a draft run gives its claims back.
    let jan = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2027-01" }))).await;
    let to_jan = json!({ "run_id": jan["id"], "employee_id": employee["id"] });
    ceo.ok("PUT", &format!("{claims}/{c3_id}/payroll"), Some(to_jan)).await;
    ceo.ok("DELETE", &format!("{base}/payroll/runs/{}", id(&jan)), None).await;
    let c3 = sara.ok("GET", &format!("{claims}/{c3_id}"), None).await;
    assert_eq!((c3["status"].as_str(), c3["payroll_run_id"].is_null()), (Some("approved"), true));

    // The WPS debit contains only salary. Sara's transfer is a separate payment.
    let jan = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2027-01" }))).await;
    let to_jan = json!({ "run_id": jan["id"], "employee_id": employee["id"] });
    ceo.ok("PUT", &format!("{claims}/{c3_id}/payroll"), Some(to_jan)).await;
    // The reimbursement was added after the approver opened this draft.
    let jan_path = format!("{base}/payroll/runs/{}", id(&jan));
    let (status, err) =
        ceo.call("POST", &format!("{jan_path}/approve"), Some(json!({ "updated_at": jan["updated_at"] }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"], "run_changed");
    ceo.approve_payroll(&jan_path).await;
    let wps = json!({ "links": [{ "kind": "payroll_run", "id": jan["id"] }] });
    ceo.ok("POST", &format!("{bank}/transactions/{}/match", line("T3")), Some(wps)).await;
    assert_eq!(sara.ok("GET", &format!("{claims}/{c3_id}"), None).await["status"], "approved");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2027-01-28"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::from(20));
    let claim = json!({ "links": [{ "kind": "claim", "id": c3_id }] });
    ceo.ok("POST", &format!("{bank}/transactions/{}/match", line("T4")), Some(claim)).await;
    ceo.ok("POST", &format!("{bank}/transactions/{}/reset", line("T3")), None).await;
    let c3 = sara.ok("GET", &format!("{claims}/{c3_id}"), None).await;
    assert_eq!(c3["reimbursement"]["date"], "2027-01-29");
}

/// The `employee` role reaches the company's name and their own claims, nothing else.
#[tokio::test]
async fn employee_role_only_claims() {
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
    let ceo_email = format!("ceo-{run}@staff.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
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
    let email = format!("eva-{run}@staff.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": "employee" }))).await;
    assert_eq!(invite["invitation"]["role"], "employee");
    let mut eva = Browser::new(&app);
    eva.register("Eva", &email, pw).await;
    verify_email(&mut eva, &inbox, &email).await;
    eva.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;

    // The company's name only: no address, bank or tax details.
    let company = eva.ok("GET", &base, None).await;
    assert_eq!(
        (company["role"].as_str(), company["profile"]["legal_name"].as_str()),
        (Some("employee"), Some("Falcon Trading LLC"))
    );
    assert!(company["profile"]["trn"].is_null() && company["profile"]["bank"]["iban"].is_null(), "{company}");
    assert_eq!(eva.call("PUT", &base, Some(json!({ "profile": profile }))).await.0, StatusCode::FORBIDDEN);
    for (method, path) in [
        ("GET", "customers"),
        ("GET", "invoices"),
        ("GET", "expenses"),
        ("GET", "ledger/reports/profit-and-loss"),
        ("GET", "ledger/accounts"),
        ("GET", "payroll/runs"),
        ("GET", "employees"),
        ("GET", "bank/accounts"),
        ("GET", "custom-reports"),
        ("GET", "documents"),
        ("GET", "members"),
        ("GET", "tokens"),
        ("POST", "tokens"),
        ("GET", "chats"),
        ("POST", "chats"),
        ("GET", "ai"),
        ("GET", "projects"),
        ("GET", "filings"),
        ("GET", "expense-approvals/count"),
        ("POST", "automation/run"),
        ("POST", "export"),
        ("POST", "invitations"),
        ("POST", "claims/extract"),
        // The other role below viewer has its own routes (feat/pos): the till is not an employee's.
        ("GET", "pos"),
        ("GET", "pos/sessions"),
    ] {
        let (status, _) = eva.call(method, &format!("{base}/{path}"), Some(json!({}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    let practice = eva.ok("GET", "/api/practice", None).await;
    let row = practice["companies"].as_array().unwrap().iter().find(|c| c["id"] == cid.as_str()).unwrap().clone();
    assert_eq!((row["available"].as_bool(), row["receivable"].is_null()), (Some(false), true), "no figures: {row}");

    // Their own claims, from photo to submission; the owner's claim stays invisible.
    let theirs = ceo.ok("POST", &format!("{base}/claims"), Some(json!({ "title": "Owner's trip" }))).await;
    assert_eq!(eva.call("GET", &format!("{base}/claims/{}", id(&theirs)), None).await.0, StatusCode::NOT_FOUND);
    let c = eva.ok("POST", &format!("{base}/claims"), Some(json!({ "title": "Site visit" }))).await;
    let mut r = receipt("ENOC", "210", "10", Some("100111222333003"), "simplified", "vehicles");
    r["file"] = json!(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(b"\xFF\xD8\xFFfuel receipt")
    ));
    eva.ok("POST", &format!("{base}/claims/{}/receipts", id(&c)), Some(r)).await;
    let c = eva.ok("POST", &format!("{base}/claims/{}/submit", id(&c)), None).await;
    assert_eq!(c["status"], "submitted");
    let mine = eva.ok("GET", &format!("{base}/claims"), None).await;
    assert_eq!(mine.as_array().unwrap().len(), 1);
    assert_eq!(eva.ok("GET", &format!("{base}/claims/count"), None).await["to_decide"], 0);
    ceo.ok("POST", &format!("{base}/claims/{}/approve", id(&c)), Some(json!({"updated_at":c["updated_at"]}))).await;
    assert_eq!(eva.ok("GET", &format!("{base}/claims/{}", id(&c)), None).await["status"], "approved");
    // The booked expense stays out of reach.
    let expense = ceo.ok("GET", &format!("{base}/expenses"), None).await[0]["id"].as_str().unwrap().to_string();
    assert_eq!(eva.call("GET", &format!("{base}/expenses/{expense}"), None).await.0, StatusCode::FORBIDDEN);
}

/// An approved claim fixes what the employee is owed: its booked expenses keep their amount, payment
/// and existence, or 2210 would no longer clear when the claim's total is reimbursed.
#[tokio::test]
async fn booked_claim_expense_keeps_what_is_owed() {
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
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("ceo-{run}@owed.ae");
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let recovery = made["recovery_key"].as_str().unwrap().to_string();
    let base = format!("/api/companies/{}", id(&made["company"]));
    let c = ceo.ok("POST", &format!("{base}/claims"), Some(json!({}))).await;
    let r = receipt("Office Mart", "105", "5", Some("100111222333003"), "simplified", "office");
    ceo.ok("POST", &format!("{base}/claims/{}/receipts", id(&c)), Some(r)).await;
    let c = ceo.ok("POST", &format!("{base}/claims/{}/submit", id(&c)), None).await;
    common::handed_in(&db, &base, &recovery, &id(&c), "2026-11-10").await;
    ceo.ok("POST", &format!("{base}/claims/{}/approve", id(&c)), Some(json!({"updated_at":c["updated_at"]}))).await;
    let mut e = ceo.ok("GET", &format!("{base}/expenses"), None).await[0].clone();
    let path = format!("{base}/expenses/{}", id(&e));
    let claim_id = id(&c);
    let expense_id = id(&e);
    let original: Vec<u8> = sqlx::query_scalar("SELECT data FROM expenses WHERE id = $1::uuid")
        .bind(&expense_id)
        .fetch_one(&db)
        .await
        .unwrap();

    for (field, value) in
        [("net_amount", json!("200")), ("vat_amount", json!("10")), ("payment_method", json!("bank_transfer"))]
    {
        let mut changed = e.clone();
        changed[field] = value;
        let (status, err) = ceo.call("PUT", &path, Some(changed)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("claim_expense")), "{field}: {err}");
    }
    let (status, err) = ceo.call("DELETE", &path, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("claim_expense")));
    // Anything that leaves the amount owed alone stays editable: here the category and the VAT split.
    e["category"] = json!("software");
    (e["net_amount"], e["vat_amount"], e["recoverable_percent"]) = (json!("105"), json!("0"), json!("0"));
    (e["treatment"], e["paid_at"]) = (json!("out_of_scope"), json!("2026-12-01"));
    let saved = ceo.ok("PUT", &path, Some(e)).await;
    assert!(saved["paid_at"].is_null(), "the reimbursement, not the form, dates the payment: {saved}");
    let bs = ceo.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of=2026-11-30"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::from(105), "still what the claim reimburses");

    // With approvals on, an accountant's edit does not send it back to the approvers (out of the books).
    let email = format!("acc-{run}@owed.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": "accountant" }))).await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &email, pw).await;
    verify_email(&mut acc, &inbox, &email).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    let mut e = acc.ok("GET", &path, None).await;
    e["category"] = json!("office");
    assert!(acc.ok("PUT", &path, Some(e)).await["approval"].is_null());

    // A foreign-currency receipt: VAT at the rate the tax invoice states, the card's spread to 7300;
    // a simplified one in another currency recovers nothing (its tax is not stated in AED).
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    let c = ceo.ok("POST", &format!("{base}/claims"), Some(json!({}))).await;
    let mut usd = receipt("Gulf Tech", "1050", "50", Some("100111222333003"), "full", "software");
    (usd["currency"], usd["exchange_rate"], usd["tax_exchange_rate"]) = (json!("USD"), json!("3.78"), json!("3.6725"));
    ceo.ok("POST", &format!("{base}/claims/{}/receipts", id(&c)), Some(usd.clone())).await;
    (usd["vat_document"], usd["tax_exchange_rate"]) = (json!("simplified"), Value::Null);
    let c = ceo.ok("POST", &format!("{base}/claims/{}/receipts", id(&c)), Some(usd)).await;
    let recoverable: Vec<bool> =
        c["receipts"].as_array().unwrap().iter().map(|r| r["vat_recoverable"].as_bool().unwrap()).collect();
    assert_eq!(recoverable, [true, false]);
    let c = ceo.ok("POST", &format!("{base}/claims/{}/submit", id(&c)), None).await;
    common::handed_in(&db, &base, &recovery, &id(&c), "2026-11-10").await;
    let c =
        ceo.ok("POST", &format!("{base}/claims/{}/approve", id(&c)), Some(json!({"updated_at":c["updated_at"]}))).await;
    assert_eq!(c["total_aed"], "7938.00", "2 × USD 1,050 at the card's 3.78");
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let box9 = vat["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap().clone();
    assert_eq!(box9["vat"], "183.63", "USD 50 at 3.6725: {box9}");
    let pl = ceo.ok("GET", &format!("{base}/ledger/reports/profit-and-loss"), None).await;
    let fx = pl["lines"].as_array().unwrap().iter().find(|l| l["code"] == "7300").map(|l| num(&l["amount"]));
    // Card 7,938.00 against booked 3,856.13 (full, at 3.6725) + 3,969.00 (simplified, at the card's rate).
    assert_eq!(fx, Some(Decimal::new(11287, 2)), "{pl}");
    for (basis, want) in [("accrual", -11287), ("cash", 0)] {
        let report = ceo.ok("GET", &format!("{base}/ledger/reports/fx?basis={basis}"), None).await;
        assert_eq!(num(&report["total"]), Decimal::new(want, 2), "{report}");
        if basis == "accrual" {
            assert_eq!(report["currencies"][0]["currency"], "USD");
            assert_eq!(report["currencies"][0]["items"][0]["source_id"], c["id"]);
        }
    }
    let bs = ceo.ok("GET", &format!("{base}/ledger/reports/balance-sheet"), None).await;
    assert_eq!(amount(&bs["liabilities"], "2210"), Decimal::new(804300, 2), "105 + 7,938 owed");

    // An accountant restores the original VAT split while the same receipt is being reimbursed.
    let account = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({"name":"Current","opening_balance":"50000"})))
        .await;
    let csv = "Date;Description;Reference;Debit;Credit\n05/12/2026;TRANSFER;T1;105.00;\n";
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", id(&account)),
        Some(json!({"content":csv,"filename":"dec"})),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={}", id(&account)), None).await;
    let bank = format!("{base}/bank/transactions/{}/match", id(&lines["items"][0]));
    let link = json!({"links":[{"kind":"claim","id":claim_id}]});
    let mut tx = db.begin().await.unwrap();
    sqlx::query("UPDATE expenses SET data = $1, updated_at = now() WHERE id = $2::uuid")
        .bind(original)
        .bind(&expense_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let _ = tokio::join!(ceo.ok("POST", &bank, Some(link)), async {
        common::wait_blocked(&db, 1, "expenses").await;
        tx.commit().await.unwrap();
    });
    let paid = acc.ok("GET", &path, None).await;
    assert_eq!(paid["paid_at"], "2026-12-05");
    assert_eq!(num(&paid["totals"]["recoverable_vat_aed"]), Decimal::from(5));
}

/// A reimbursement whose purchase got a payment voucher before employee outlays stopped getting one (docs/SALES.md
/// "Vouchers"): undoing it retires the number, as removing a payment does, and the books are as before. A purchase's
/// own payment keeps its voucher locked against the same undo of a bank match.
#[tokio::test]
async fn undone_reimbursement_retires_an_earlier_voucher() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@voucher.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let recovery = made["recovery_key"].as_str().unwrap().to_string();
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let c = ceo.ok("POST", &format!("{base}/claims"), Some(json!({}))).await;
    let r = receipt("Office Mart", "105", "5", Some("100111222333003"), "simplified", "office");
    ceo.ok("POST", &format!("{base}/claims/{}/receipts", id(&c)), Some(r)).await;
    let c = ceo.ok("POST", &format!("{base}/claims/{}/submit", id(&c)), None).await;
    common::handed_in(&db, &base, &recovery, &id(&c), "2026-11-10").await;
    ceo.ok("POST", &format!("{base}/claims/{}/approve", id(&c)), Some(json!({"updated_at":c["updated_at"]}))).await;
    let claimed = id(&ceo.ok("GET", &format!("{base}/expenses"), None).await[0]);
    let bought = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({"date":"2026-11-01","supplier_name":"Depot","description":"Paper","category":"office",
                "currency":"AED","net_amount":"100","vat_amount":"0","treatment":"out_of_scope",
                "payment_method":"bank_transfer","paid_at":"2026-11-10"})),
        )
        .await;
    let account = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({"name":"Current","opening_balance":"50000"})))
        .await;
    let csv = "Date;Description;Reference;Debit;Credit\n05/11/2026;DEPOT;T1;100.00;\n05/12/2026;TRANSFER;T2;105.00;\n";
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", id(&account)),
        Some(json!({"content":csv,"filename":"dec"})),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={}", id(&account)), None).await;
    let line = |r: &str| id(lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == r).unwrap());
    let tx = |l: &str, action: &str| format!("{base}/bank/transactions/{}/{action}", line(l));
    let books = async |u: &mut Browser| {
        let tb = format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31");
        (u.ok("GET", &tb, None).await, u.ok("GET", &format!("{tb}&basis=cash"), None).await)
    };
    let owed = books(&mut ceo).await;

    let link = json!({"links":[{"kind":"claim","id":c["id"]}]});
    ceo.ok("POST", &tx("T2", "match"), Some(link)).await;
    let path = format!("{base}/expenses/{claimed}");
    assert_eq!(ceo.ok("GET", &path, None).await["paid_at"], "2026-12-05");
    // Numbered when it was still printed for an employee's outlay.
    edit_sealed(&db, &base, &recovery, "expenses", &claimed, |d| d["voucher"] = json!("PV-00001")).await;
    sqlx::query("UPDATE companies SET payment_voucher_seq = 1 WHERE id = $1::uuid")
        .bind(made["company"]["id"].as_str())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(ceo.ok("GET", &path, None).await["voucher"], "PV-00001");
    ceo.ok("POST", &tx("T2", "reset"), None).await;
    let undone = ceo.ok("GET", &path, None).await;
    assert_eq!((undone["paid_at"].as_str(), undone["voucher"].as_str()), (None, None), "{undone}");
    assert_eq!(ceo.ok("GET", &format!("{base}/claims/{}", id(&c)), None).await["status"], "approved");
    assert_eq!(books(&mut ceo).await, owed, "the books are back to the claim owed");

    // A bank line that paid a purchase earlier than recorded moved its payment; its voucher now proves that payment.
    let link = json!({"links":[{"kind":"expense","id":bought["id"]}]});
    ceo.ok("POST", &tx("T1", "match"), Some(link)).await;
    let path = format!("{base}/expenses/{}", id(&bought));
    let voucher = ceo.ok("GET", &format!("{path}/voucher?format=json"), None).await;
    assert_eq!((voucher["number"].as_str(), voucher["date"].as_str()), (Some("PV-00002"), Some("2026-11-05")));
    let (status, err) = ceo.call("POST", &tx("T1", "reset"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("voucher_locked")), "{err}");
    let kept = ceo.ok("GET", &path, None).await;
    assert_eq!((kept["paid_at"].as_str(), kept["voucher"].as_str()), (Some("2026-11-05"), Some("PV-00002")));
}

/// A hotel receipt typed 5,250 instead of 525 and approved: taken back, corrected and approved again, the books and the
/// input tax are those of a claim right at once (500 of cost, 25 of VAT, 525 owed). Refused once a bank payment
/// reimbursed it or its pay run is approved.
#[tokio::test]
async fn an_approval_given_by_mistake_is_taken_back() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@back.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let base = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", id(&base["company"]));
    let today = fiscenvo::invoices::today().to_string();
    let png = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nnot really a picture")
    );
    let hotel = |amount: &str, vat: &str| {
        json!({ "date": today, "supplier_name": "Hotel", "supplier_trn": "100111222333003", "amount": amount,
                "vat_amount": vat, "vat_document": "full", "category": "travel", "document_number": "H-1" })
    };
    let c = ceo.ok("POST", &format!("{base}/claims"), Some(json!({}))).await;
    let claim = format!("{base}/claims/{}", id(&c));
    let mut wrong = hotel("5250", "250");
    wrong["file"] = json!(png);
    let c = ceo.ok("POST", &format!("{claim}/receipts"), Some(wrong)).await;
    let receipt = format!("{claim}/receipts/{}", id(&c["receipts"][0]));
    let approve = async |b: &mut Browser| {
        let c = b.ok("POST", &format!("{claim}/submit"), None).await;
        b.ok("POST", &format!("{claim}/approve"), Some(json!({ "updated_at": c["updated_at"] }))).await
    };
    let books = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={today}"), None).await;
        let of = |code: &str| -> Decimal {
            let rows = tb["rows"].as_array().unwrap().iter().filter(|r| r["code"] == code);
            rows.map(|r| num(&r["debit"]) - num(&r["credit"])).sum()
        };
        [of("1300"), of("2210")]
    };
    let c = approve(&mut ceo).await;
    assert_eq!(books(&mut ceo).await, [Decimal::from(250), Decimal::from(-5250)]);
    let expense = c["receipts"][0]["expense_id"].as_str().unwrap().to_string();
    let back = |c: &Value, why: &str| json!({ "updated_at": c["updated_at"], "comment": why });
    let reopen = format!("{claim}/reopen");
    // For services of last December, its cost is in last year's books: their approved Corporate Tax return holds it.
    let last = fiscenvo::invoices::today().year() - 1;
    let purchase = format!("{base}/expenses/{expense}");
    let mut december = ceo.ok("GET", &purchase, None).await;
    december["service_start"] = json!(format!("{last}-12-01"));
    december["service_end"] = json!(format!("{last}-12-31"));
    ceo.ok("PUT", &purchase, Some(december)).await;
    let approved = "INSERT INTO filings (company_id, kind, period_start, period_end, due_date, status, data) \
                    VALUES ($1::uuid, 'ct', make_date($2, 1, 1), make_date($2, 12, 31), make_date($2 + 1, 9, 30), 'approved', '\\x')";
    let cid = base.rsplit('/').next().unwrap();
    sqlx::query(approved).bind(cid).bind(last).execute(&db).await.unwrap();
    let (status, err) = ceo.call("POST", &reopen, Some(back(&c, "525, not 5,250"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("ct_return_approved")), "{err}");
    sqlx::query("DELETE FROM filings WHERE company_id = $1::uuid").bind(cid).execute(&db).await.unwrap();
    let (status, err) = ceo.call("POST", &reopen, Some(back(&c, " "))).await;
    assert_eq!((status, err["fields"]["comment"].is_string()), (StatusCode::UNPROCESSABLE_ENTITY, true), "{err}");
    // In an approved pay run it stays, and the run is named; a draft lets it go.
    let employer = json!({ "employer_id": "1234567", "routing_code": "803320101" });
    ceo.ok("PUT", &format!("{base}/payroll/settings"), Some(employer)).await;
    let staff = json!({ "name": "Omar Saleh", "person_id": "12345678", "nationality": "EG", "joining_date": "2025-01-01",
        "routing_code": "803320101", "iban": "AE070331234567890123456", "basic": "6000", "housing": "0", "transport": "0",
        "other_allowances": "0" });
    let staff = ceo.ok("POST", &format!("{base}/employees"), Some(staff)).await;
    let pay = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": &today[..7] }))).await;
    let pay = format!("{base}/payroll/runs/{}", id(&pay));
    let link = json!({ "run_id": pay.rsplit('/').next(), "employee_id": staff["id"] });
    ceo.ok("PUT", &format!("{claim}/payroll"), Some(link)).await;
    ceo.approve_payroll(&pay).await;
    let c = ceo.ok("GET", &claim, None).await;
    let (status, err) = ceo.call("POST", &reopen, Some(back(&c, "525, not 5,250"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("claim_in_run")));
    assert!(err["message"].as_str().unwrap().ends_with(&today[..7]), "{err}");
    ceo.ok("POST", &format!("{pay}/reopen"), Some(json!({ "reason": "A wrong claim in it" }))).await;
    let c = ceo.ok("GET", &claim, None).await;
    let c = ceo.ok("POST", &reopen, Some(back(&c, "525, not 5,250"))).await;
    assert_eq!(
        (c["status"].as_str(), c["decision"]["comment"].as_str(), c["total_aed"].as_str()),
        (Some("rejected"), Some("525, not 5,250"), Some("5250.00"))
    );
    assert!(c["receipts"][0]["expense_id"].is_null() && c["payroll_run_id"].is_null(), "{c}");
    assert_eq!(books(&mut ceo).await, [Decimal::ZERO, Decimal::ZERO]);
    // The photo is the receipt's again; the purchase cannot come back from the trash beside the corrected one.
    assert_eq!(ceo.call("GET", &format!("{receipt}/file"), None).await.0, StatusCode::OK);
    let (status, err) = ceo.call("POST", &format!("{base}/trash/expense/{expense}/restore"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("claim_expense")));
    let (status, err) = ceo.call("POST", &reopen, Some(back(&c, "again"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("claim_not_approved")));

    ceo.ok("PUT", &receipt, Some(hotel("525", "25"))).await;
    let c = approve(&mut ceo).await;
    assert_eq!(
        (c["total_aed"].as_str(), books(&mut ceo).await),
        (Some("525.00"), [Decimal::from(25), Decimal::from(-525)])
    );

    // Reimbursed by a bank line: that match is undone first.
    let account = json!({ "name": "Current", "opening_balance": "50000" });
    let account = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(account)).await;
    let d: Vec<&str> = today.split('-').collect();
    let csv = format!("Date;Description;Reference;Debit;Credit\n{}/{}/{};TRANSFER;T1;525.00;\n", d[2], d[1], d[0]);
    let import = format!("{base}/bank/accounts/{}/import", id(&account));
    ceo.ok("POST", &import, Some(json!({ "content": csv }))).await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={}", id(&account)), None).await;
    let link = json!({ "links": [{ "kind": "claim", "id": id(&c) }] });
    ceo.ok("POST", &format!("{base}/bank/transactions/{}/match", id(&lines["items"][0])), Some(link)).await;
    let c = ceo.ok("GET", &claim, None).await;
    let (status, err) = ceo.call("POST", &reopen, Some(back(&c, "paid already"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("claim_paid_by_bank")));
    assert!(err["message"].as_str().unwrap().ends_with(&today), "{err}");
}
