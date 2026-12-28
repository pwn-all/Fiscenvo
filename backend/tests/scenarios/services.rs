//! Scenario 2: a services company. A Dubai consultancy that also lets a residential flat (exempt) recovers
//! input tax by attribution through 2025, gets its yearly partial exemption correction in the first return of
//! 2026, computes Corporate Tax for 2025 (9% against Small Business Relief), then runs a month of projects with
//! time tracking, a foreign-currency retainer billed ahead, an order deposit, recurring invoices and employee
//! expense claims reimbursed through the bank.

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

const TRN_LOGISTICS: &str = "100765432100003";
const TRN_SUPPLIER: &str = "100222333444003";
const TRN_HOTEL: &str = "100333444555003";

#[tokio::test]
async fn claim_decision_is_for_the_submission_seen() {
    let Some(mut co) = Co::start("Fatima", profile("Falcon Services LLC", "فالكون للخدمات", TRN_LOGISTICS)).await
    else {
        return;
    };
    let base = co.base.clone();
    let mut employee = co.member("Saeed", "employee", None).await;
    let u = &mut co.owner;
    let id = id(&employee.post(&format!("{base}/claims"), json!({})).await);
    let path = format!("{base}/claims/{id}");
    let receipt =
        |amount: &str| json!({"date":"2026-10-12","supplier_name":"Taxi","category":"travel","amount":amount});
    let c = employee.post(&format!("{path}/receipts"), receipt("100")).await;
    let rid = c["receipts"][0]["id"].as_str().unwrap();
    let submit = format!("{path}/submit");
    let seen = employee.post(&submit, json!({})).await;
    let reject = format!("{path}/reject");
    let decision = json!({"updated_at":seen["updated_at"],"comment":"Check amount"});
    u.post(&reject, decision.clone()).await;
    employee.put(&format!("{path}/receipts/{rid}"), receipt("1000")).await;
    let current = employee.post(&submit, json!({})).await;
    let approve = format!("{path}/approve");
    for url in [&approve, &reject] {
        let err = u.fails(StatusCode::CONFLICT, "POST", url, Some(decision.clone())).await;
        assert_eq!(err["error"], "claim_changed");
    }
    u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &approve, Some(json!({}))).await;
    assert!(u.get(&format!("{base}/expenses")).await.as_array().unwrap().is_empty());
    let saved = u.post(&approve, json!({"updated_at":current["updated_at"]})).await;
    assert_eq!(d(&saved["total_aed"]), dec("1000"));
}

#[tokio::test]
async fn claim_exchange_difference_cannot_enter_a_closed_day() {
    let Some(mut co) = Co::start("Fatima", profile("Falcon Services LLC", "فالكون للخدمات", TRN_LOGISTICS)).await
    else {
        return;
    };
    let base = co.base.clone();
    let u = &mut co.owner;
    let day = today();
    let next = day.next_day().unwrap().to_string();
    let claim = u.post(&format!("{base}/claims"), json!({})).await;
    let path = format!("{base}/claims/{}", id(&claim));
    let receipt = json!({"date":next,"supplier_name":"Taxi","category":"travel","amount":"100",
        "currency":"USD","exchange_rate":"3.75","tax_exchange_rate":"3.6725"});
    u.post(&format!("{path}/receipts"), receipt).await;
    let c = u.post(&format!("{path}/submit"), json!({})).await;
    u.put(&format!("{base}/ledger/settings"), json!({"books_closed_until":day.to_string()})).await;
    let err = u
        .fails(StatusCode::CONFLICT, "POST", &format!("{path}/approve"), Some(json!({"updated_at":c["updated_at"]})))
        .await;
    assert_eq!(err["error"], "period_locked");
    assert_eq!(u.get(&path).await["status"], "submitted");
}

#[tokio::test]
async fn reverse_charged_claim_keeps_the_receipt_total_and_both_vat_boxes() {
    let Some(mut co) = Co::start("Fatima", profile("Falcon Services LLC", "فالكون للخدمات", TRN_LOGISTICS)).await
    else {
        return;
    };
    let base = co.base.clone();
    let u = &mut co.owner;
    u.put(
        &format!("{base}/tax-settings"),
        json!({"vat_period_months":1,"vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
    )
    .await;
    let claim = u.post(&format!("{base}/claims"), json!({})).await;
    let path = format!("{base}/claims/{}", id(&claim));
    let receipt = json!({"date":"2026-11-12","supplier_name":"Consultant","supplier_country":"GB",
        "category":"software","currency":"AED","amount":"1000","vat_amount":"0","vat_document":"full",
        "treatment":"reverse_charge","document_number":"INV-1"});
    let receipts = format!("{path}/receipts");
    for (field, value) in [("treatment", "unknown"), ("vat_document", "simplified"), ("vat_amount", "5")] {
        let mut bad = receipt.clone();
        bad[field] = json!(value);
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &receipts, Some(bad)).await;
        assert!(err["fields"][field].is_string());
    }
    let mut usd = receipt.clone();
    usd["currency"] = json!("USD");
    usd["exchange_rate"] = json!("3.75");
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &receipts, Some(usd)).await;
    assert_eq!(err["fields"]["tax_exchange_rate"], "required");
    u.post(&receipts, receipt).await;
    let c = u.post(&format!("{path}/submit"), json!({})).await;
    crate::common::handed_in(&co.db, &base, &co.recovery_key, &id(&claim), "2026-11-12").await;
    let approved = u.post(&format!("{path}/approve"), json!({"updated_at":c["updated_at"]})).await;
    assert_eq!(d(&approved["total_aed"]), dec("1000"));
    let t = check_books(u, &base, "2026-11-30", "Claim with imported services", Expect::default()).await;
    assert_eq!(t.get("2210"), dec("-1000"));
    let f = check_vat(u, &base, "2026-11-01", "2026-11-30", "Claim with imported services").await;
    for b in ["3", "10"] {
        assert_eq!((vat_box(&f, b).0, vat_box(&f, b).1), (dec("1000"), dec("50")));
    }
}

#[tokio::test]
async fn reverse_charge_rounds_to_fils_after_currency_conversion() {
    let Some(mut co) = Co::start("Fatima", profile("Falcon Services LLC", "فالكون للخدمات", TRN_LOGISTICS)).await
    else {
        return;
    };
    let base = co.base.clone();
    // The bill from the order takes the publication of its own date (VAT Law Art. 69).
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate) \
                 VALUES ('cbuae', '2026-11-13', 'USD', 'AED', 3.6725) ON CONFLICT DO NOTHING",
    )
    .execute(&co.db)
    .await
    .unwrap();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({"vat_period_months":1,"vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
    )
    .await;
    let claim = u.post(&p("claims"), json!({})).await;
    let path = p(&format!("claims/{}", id(&claim)));
    u.post(
        &format!("{path}/receipts"),
        json!({"date":"2026-11-12","supplier_name":"Consultant","supplier_country":"GB",
        "category":"software","currency":"USD","exchange_rate":"3.6725","tax_exchange_rate":"3.6725",
        "amount":"100.10","vat_document":"full","treatment":"reverse_charge","document_number":"INV-1"}),
    )
    .await;
    let c = u.post(&format!("{path}/submit"), json!({})).await;
    crate::common::handed_in(&co.db, &base, &co.recovery_key, &id(&claim), "2026-11-12").await;
    let approved = u.post(&format!("{path}/approve"), json!({"updated_at":c["updated_at"]})).await;
    assert_eq!(d(&approved["total_aed"]), dec("367.62"));

    let po = u.post(&p("purchase-orders"),json!({
        "supplier":{"name":"Studio","country":"GB"},"issue_date":"2026-11-12","currency":"USD","exchange_rate":"3.6725",
        "lines":[{"description":"Photo","quantity":"1","unit_code":"C62","unit_price":"100.10","tax_category":"S"}]
    })).await;
    let po = p(&format!("purchase-orders/{}", id(&po)));
    u.post(&format!("{po}/mark-sent"), json!({})).await;
    u.post(&format!("{po}/bill"), json!({"date":"2026-11-13","document_number":"INV-2"})).await;

    let bank = u.post(&p("bank/accounts"), json!({"name":"USD","currency":"USD","exchange_rate":"3.6725"})).await;
    u.post(&p("bank/rules"),json!({"contains":"cloud services","direction":"out","supplier":"Cloud Services","category":"software","treatment":"reverse_charge","auto":true})).await;
    u.post(&p(&format!("bank/accounts/{}/import",id(&bank))),json!({
        "filename":"fees","content":"Transaction Date;Description;Ref No.;Debit;Credit\n14/11/2026;CLOUD SERVICES;A1;100.10;\n"
    })).await;

    // USD 5.005 at 3.6725 is AED 18.38. Rounding first to USD 5.01 would charge AED 18.40.
    let purchases = u.get(&p("expenses")).await;
    let tax: Vec<_> = purchases.as_array().unwrap().iter().map(|e| d(&e["totals"]["vat_aed"])).collect();
    assert_eq!(tax, vec![dec("18.38"); 3]);
    let t = check_books(u, &base, "2026-11-30", "Imported services in USD", Expect::default()).await;
    assert_eq!(t.get("2210"), dec("-367.62"));
    let f = check_vat(u, &base, "2026-11-01", "2026-11-30", "Imported services in USD").await;
    for b in ["3", "10"] {
        assert_eq!((vat_box(&f, b).0, vat_box(&f, b).1), (dec("1102.86"), dec("55.14")));
    }
}

fn line(desc: &str, qty: &str, price: &str, tax: &str) -> Value {
    let mut l = json!({ "description": desc, "item_type": "S", "quantity": qty, "unit_code": "C62", "unit_price": price,
                        "tax_category": tax });
    if tax == "E" {
        l["exemption_code"] = json!("DL8.46.2"); // residential rent
    }
    l
}

fn invoice(customer: &Value, date: &str, currency: &str, lines: Value) -> Value {
    json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": currency,
            "payment_means": "30", "transaction_flags": "00000000", "lines": lines })
}

/// Creates and issues an invoice; returns it as issued.
async fn issue(u: &mut User, base: &str, body: Value) -> Value {
    let d = u.post(&format!("{base}/invoices"), body).await;
    issue_draft(u, base, d["id"].as_str().unwrap()).await
}

async fn issue_draft(u: &mut User, base: &str, id: &str) -> Value {
    u.post(&format!("{base}/invoices/{id}/issue"), json!({})).await
}

/// A standard-rated purchase from a UAE supplier, paid on its date unless `paid_at` says otherwise.
fn purchase(date: &str, desc: &str, category: &str, net: &str, vat: &str, attribution: &str) -> Value {
    json!({ "date": date, "supplier_name": "Gulf Business Services LLC", "supplier_trn": TRN_SUPPLIER,
            "supplier_country": "AE", "document_number": format!("GBS-{date}-{net}"), "description": desc,
            "category": category, "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
            "recoverable_percent": "100", "attribution": attribution })
}

#[tokio::test]
async fn services_company_year() {
    let Some(mut co) =
        Co::start("عائشة المنصوري", profile("Al Noor Consulting LLC", "النور للاستشارات ذ.م.م", "100123456700003"))
            .await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");

    // --- Setup: monthly VAT (tax years are calendar years), exempt supplies, the team ---------------------
    co.owner
        .put(
            &p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    co.owner.put(&p("tax-settings/recovery"), json!({ "exempt_supplies": true })).await;
    // Omar keeps the books but only looks at the bank; Layla consults and logs her time; Khalid claims expenses.
    let mut omar = co.member("Omar Haddad عمر حداد", "accountant", Some(json!({ "bank": "view" }))).await;
    let mut layla = co.member("Layla Al Suwaidi ليلى السويدي", "viewer", None).await;
    let mut khalid = co.member("Khalid Rahman خالد رحمن", "employee", None).await;
    // The general account takes payments recorded by hand (1010); the statement account is reconciled (1011).
    co.owner.post(&p("bank/accounts"), json!({ "name": "Mashreq Business", "opening_balance": "0" })).await;

    let logistics = omar
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Emirates Logistics", "legal_name": "Emirates Logistics LLC",
                    "legal_name_ar": "الإمارات للخدمات اللوجستية ذ.م.م", "trn": TRN_LOGISTICS, "email": "ap@emlog.ae",
                    "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
        )
        .await;
    let tenant = omar
        .post(
            &p("customers"),
            json!({ "kind": "individual", "name": "Mariam Al Falasi مريم الفلاسي",
                    "address": { "street": "Marina Walk", "city": "Dubai", "emirate": "DXB", "country": "AE" } }),
        )
        .await;
    let bavaria = omar
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Bavaria Engineering", "legal_name": "Bavaria Engineering GmbH",
                    "peppol_endpoint": "9900000099",
                    "address": { "street": "Leopoldstrasse 1", "city": "Munich", "region": "Bavaria", "country": "DE" } }),
        )
        .await;

    // --- Phase 1: the 2025 tax year with taxable and exempt supplies ------------------------------------
    // March: input tax 2,000 taxable, 500 exempt, 1,000 shared → 2,000 / 2,500 = 80% of 1,000 recovered.
    let march = issue(
        &mut omar,
        &base,
        invoice(&logistics, "2025-03-10", "AED", json!([line("Warehouse process review", "1", "100000", "S")])),
    )
    .await;
    let rent = issue(
        &mut omar,
        &base,
        invoice(&tenant, "2025-03-01", "AED", json!([line("Flat 1204 rent, 2025", "1", "30000", "E")])),
    )
    .await;
    for (net, vat, attr, desc) in [
        ("40000", "2000", "taxable", "Subcontracted analysts"),
        ("10000", "500", "exempt", "Flat 1204 maintenance"),
        ("20000", "1000", "residual", "Office rent Q1"),
    ] {
        omar.post(&p("expenses"), purchase("2025-03-20", desc, "professional_fees", net, vat, attr)).await;
    }
    // September: 300 taxable, 700 exempt, 1,000 shared less a 50 credit note on March's rent (recovered at 80%
    // there) → 30% of 950. A USD project for Bavaria (zero-rated export).
    for (net, vat, attr, desc) in [
        ("6000", "300", "taxable", "Software licences"),
        ("14000", "700", "exempt", "Flat 1204 refurbishment"),
        ("20000", "1000", "residual", "Office rent Q3"),
    ] {
        omar.post(&p("expenses"), purchase("2025-09-15", desc, "office", net, vat, attr)).await;
    }
    let mut rebate = purchase("2025-09-18", "Rent rebate on Q1", "professional_fees", "1000", "50", "residual");
    rebate["credit_note"] = json!(true);
    rebate["original_document"] = json!("GBS-2025-03-20-20000");
    rebate["document_number"] = json!("GBS-CN-7");
    omar.post(&p("expenses"), rebate).await;
    let usd = issue(
        &mut omar,
        &base,
        json!({ "kind": "invoice", "customer_id": bavaria["id"], "issue_date": "2025-09-25", "currency": "USD",
                "exchange_rate": "3.6725", "payment_means": "30", "transaction_flags": "00000001",
                "lines": [line("Plant digitisation study", "1", "150000", "Z")] }),
    )
    .await;
    assert_eq!(usd["totals"]["tax_inclusive_aed"], "550875.00");
    // Paid: March's invoice and the rent in full, the USD study half.
    for (inv, amount, date) in
        [(&march, "105000", "2025-04-05"), (&rent, "30000", "2025-03-01"), (&usd, "75000", "2025-10-20")]
    {
        omar.post(
            &p(&format!("invoices/{}/payments", id(inv))),
            json!({ "date": date, "amount": amount, "method": "30" }),
        )
        .await;
    }
    let as_2025 = "2025-12-31";
    check_books(&mut omar, &base, as_2025, "2025 trading", Expect::default()).await;

    let m = check_vat(&mut omar, &base, "2025-03-01", "2025-03-31", "March 2025").await;
    let r = &m["vat"]["recovery"];
    assert_eq!((d(&r["percent"]), d(&r["recoverable"])), (dec("80"), dec("800")), "{r}");
    assert_eq!(vat_box(&m, "1b"), (dec("100000"), dec("5000"), dec("0")));
    assert_eq!(vat_box(&m, "5").0, dec("30000"), "exempt rent");
    // The amount column holds the full net value behind the VAT recovered (FTA VAT Returns User Guide, box 9).
    assert_eq!(vat_box(&m, "9"), (dec("60000"), dec("2800"), dec("0")), "40,000 + 20,000; 2,000 + 80% of 1,000");
    let s = check_vat(&mut omar, &base, "2025-09-01", "2025-09-30", "September 2025").await;
    assert_eq!(d(&s["vat"]["recovery"]["percent"]), dec("30"));
    assert_eq!(vat_box(&s, "4").0, dec("550875"), "zero-rated export of services");
    assert_eq!(d(&s["vat"]["recovery"]["recoverable"]), dec("285"), "30% of 950");
    assert_eq!(vat_box(&s, "9"), (dec("25000"), dec("585"), dec("0")), "6,000 + 19,000; 300 + 285");
    for (start, reference) in [("2025-03-01", "FTA-VAT-2025-03"), ("2025-09-01", "FTA-VAT-2025-09")] {
        let f = file_vat(&mut co.owner, &base, start, reference, "2025-10-25").await;
        assert_eq!(f["status"], "filed");
    }
    // Filed periods are locked.
    let late = purchase("2025-03-25", "Late invoice", "office", "100", "5", "taxable");
    let err = omar.fails(StatusCode::CONFLICT, "POST", &p("expenses"), Some(late)).await;
    assert_eq!(err["error"], "period_locked");
    let t = tb(&mut omar, &base, as_2025).await;
    assert_eq!(t.get("7260"), dec("865"), "200 not recovered in March, 665 in September");

    // --- Phase 2: the yearly correction in January 2026's return -----------------------------------------
    // The year: 2,300 / 3,500 = 65.7% → 66% of 1,950 = 1,287 against 1,085 recovered: 202 more.
    omar.post(&p("expenses"), purchase("2026-01-12", "Office rent Jan", "rent", "8000", "400", "residual")).await;
    let jan = check_vat(&mut omar, &base, "2026-01-01", "2026-01-31", "January 2026 with the wash-up").await;
    let w = &jan["vat"]["recovery"]["annual"];
    assert_eq!(
        [&w["percent"], &w["recovered"], &w["recoverable"], &w["adjustment"]].map(d),
        [dec("66"), dec("1085"), dec("1287"), dec("202")],
        "{w}"
    );
    assert_eq!(vat_box(&jan, "9").2, dec("202"));
    let before = tb(&mut omar, &base, "2025-12-31").await;
    let after = tb(&mut omar, &base, "2026-01-01").await;
    assert_eq!(before.get("7260") - after.get("7260"), dec("202"), "the correction posts on the next year's first day");
    check_books(&mut omar, &base, "2026-01-31", "wash-up", Expect::default()).await;

    // --- Phase 3: Corporate Tax for 2025, at 9% and with Small Business Relief ----------------------------
    let ct = p("filings/ct/2025-01-01");
    let c = omar.get(&ct).await["ct"].clone();
    let pl = omar.get(&p("ledger/reports/profit-and-loss?from=2025-01-01&to=2025-12-31")).await;
    assert_eq!(
        d(&c["accounting_profit"]),
        d(&pl["net_profit"]) + d(&pl["corporate_tax"]),
        "CT starts from the books: {c}"
    );
    // 680,875 revenue less 109,000 net costs, 1,200 exempt-only input tax and 865 unrecovered residual tax.
    assert_eq!(d(&c["accounting_profit"]), dec("569810"), "{c}");
    assert_eq!(d(&c["tax_due"]), dec("17532.90"), "9% × (569,810 − 375,000)");
    assert_eq!(c["sbr_eligible"], true, "revenue under AED 3m");
    let c = co.owner.put(&ct, json!({ "sbr_elected": true, "adjustments": {} })).await["ct"].clone();
    assert_eq!((d(&c["tax_due"]), d(&c["tax_without_sbr"])), (dec("0"), dec("17532.90")), "{c}");
    for item in fiscenvo::filings::CT_CHECKLIST {
        co.owner.post(&format!("{ct}/confirm"), json!({ "item": item })).await;
    }
    co.owner.post(&format!("{ct}/approve"), json!({})).await;
    let filed = co
        .owner
        .post(&format!("{ct}/mark-filed"), json!({ "reference": "FTA-CT-2025", "filed_at": "2026-06-30" }))
        .await;
    assert_eq!(filed["status"], "filed");
    check_books(&mut omar, &base, "2026-06-30", "Corporate Tax filed", Expect::default()).await;

    // --- Phase 4: November 2026, projects and time ----------------------------------------------------
    let erp = omar
        .post(
            &p("projects"),
            json!({ "name": "ERP rollout", "code": "EL-ERP", "customer_id": logistics["id"], "billing": "project_rate",
                    "hourly_rate": "450", "budget_hours": "40",
                    "members": [{ "user_id": co.owner.id, "cost_rate": "250" }, { "user_id": layla.id, "cost_rate": "150" }] }),
        )
        .await;
    let erp_id = id(&erp);
    // Layla fills her own week in the timesheet and logs a workshop; the owner logs the steering meeting.
    for (date, minutes) in [("2026-11-02", 240), ("2026-11-03", 180)] {
        layla.put(&p("timesheet"), json!({ "project_id": erp_id, "date": date, "minutes": minutes })).await;
    }
    let week = layla.get(&p("timesheet?week=2026-11-02")).await;
    assert_eq!(week["minutes"], 420, "{week}");
    layla
        .post(
            &p("time-entries"),
            json!({ "project_id": erp_id, "date": "2026-11-04", "minutes": 120, "task": "Workshop" }),
        )
        .await;
    co.owner
        .post(
            &p("time-entries"),
            json!({ "project_id": erp_id, "date": "2026-11-05", "minutes": 300, "task": "Steering" }),
        )
        .await;
    // A viewer logs time but does not bill it.
    layla.fails(StatusCode::FORBIDDEN, "POST", &p(&format!("projects/{erp_id}/invoice")), Some(json!({}))).await;
    let detail = omar.get(&p(&format!("projects/{erp_id}"))).await;
    assert_eq!(
        (d(&detail["figures"]["unbilled_hours"]), d(&detail["figures"]["unbilled_time"])),
        (dec("14"), dec("6300"))
    );
    let entries: Vec<Value> = detail["entries"].as_array().unwrap().iter().map(|e| e["id"].clone()).collect();
    let billed = omar
        .post(&p(&format!("projects/{erp_id}/invoice")), json!({ "entry_ids": entries, "issue_date": "2026-11-10" }))
        .await;
    let erp_inv = issue_draft(&mut omar, &base, &id(&billed)).await;
    assert_eq!(erp_inv["totals"]["tax_inclusive"], "6615.00");
    let f = omar.get(&p(&format!("projects/{erp_id}"))).await["figures"].clone();
    assert_eq!(
        [&f["revenue"], &f["time_cost"], &f["margin"]].map(d),
        [dec("6300"), dec("2600"), dec("3700")],
        "9 h × 150 + 5 h × 250 of cost: {f}"
    );
    check_books(&mut omar, &base, "2026-11-30", "project billed", Expect::default()).await;

    // --- Recurring support invoices, October and November --------------------------------------------
    let schedule = omar
        .post(
            &p("recurring"),
            json!({ "name": "Support retainer", "frequency": "monthly", "interval": 1, "start_date": "2026-10-01",
                    "end_date": "2026-11-30", "auto_issue": true, "auto_send": false, "send_to": [],
                    "template": invoice(&logistics, "2026-10-01", "AED", json!([line("Monthly support", "1", "5000", "S")])) }),
        )
        .await;
    // Automation runs for members who see every area: Omar's bank restriction skips it.
    assert_eq!(omar.post(&p("automation/run"), json!({})).await["skipped"], "access");
    co.owner.post(&p("automation/run"), json!({})).await;
    co.owner.post(&p("automation/run"), json!({})).await; // a second call bills nothing twice
    let history = omar.get(&p(&format!("recurring/{}", id(&schedule)))).await["history"].clone();
    assert_eq!(history.as_array().unwrap().len(), 2, "{history}");
    let support: Vec<Value> = omar
        .get(&p("invoices"))
        .await
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["total"] == "5250.00" && i["status"] == "issued")
        .cloned()
        .collect();
    assert_eq!(support.len(), 2, "both runs issued");
    check_books(&mut omar, &base, "2026-11-30", "recurring", Expect::default()).await;

    // --- A fixed-fee order with a 25% deposit, then the final invoice deducts it ----------------------
    let order = omar
        .post(
            &p("sales-orders"),
            invoice(&logistics, "2026-11-01", "AED", json!([line("Data migration, fixed fee", "1", "20000", "S")])),
        )
        .await;
    let so = format!("{base}/sales-orders/{}", id(&order));
    omar.post(&format!("{so}/status"), json!({ "status": "confirmed" })).await;
    let dep = id(&omar.post(&format!("{so}/deposit"), json!({ "percent": "25" })).await);
    redate(&mut omar, &base, &dep, "2026-11-02").await;
    let dep_doc = issue_draft(&mut omar, &base, &dep).await;
    assert_eq!((d(&dep_doc["totals"]["tax_exclusive"]), d(&dep_doc["totals"]["tax_total"])), (dec("5000"), dec("250")));
    let t = check_books(&mut omar, &base, "2026-11-30", "deposit issued", Expect::default()).await;
    assert_eq!(t.get("2400"), dec("-5000"));

    // --- A EUR retainer for December to February, billed ahead (zero-rated export) ---------------------
    let retainer = issue(
        &mut omar,
        &base,
        json!({ "kind": "invoice", "customer_id": bavaria["id"], "issue_date": "2026-11-25", "currency": "EUR",
                "exchange_rate": "4.0", "payment_means": "30", "transaction_flags": "00000001",
                "period_start": "2026-12-01", "period_end": "2027-02-28",
                "lines": [line("Advisory retainer, Dec 2026 to Feb 2027", "3", "10000", "Z")] }),
    )
    .await;
    assert_eq!(retainer["totals"]["tax_inclusive_aed"], "120000.00");
    let deferred = Expect { deposits: false, ..Expect::default() };
    let t = check_books(&mut omar, &base, "2026-11-30", "retainer billed ahead", deferred).await;
    let advances_held = advances(&mut omar, &base).await;
    assert_eq!(
        t.get("2400"),
        -(advances_held + dec("120000")),
        "the order deposit and the whole retainer wait in 2400"
    );
    // Spread by days over 90 days: December and January take 41,333.33 each, February the rest.
    assert_eq!(tb(&mut omar, &base, "2027-01-31").await.get("2400"), -(advances_held + dec("37333.34")));

    // The order is invoiced: the deduction takes the advance back out of 2400.
    let fin = id(&omar.post(&format!("{so}/invoice"), json!({})).await);
    redate(&mut omar, &base, &fin, "2026-11-28").await;
    let fin_doc = issue_draft(&mut omar, &base, &fin).await;
    assert_eq!(
        (d(&fin_doc["totals"]["tax_exclusive"]), d(&fin_doc["totals"]["tax_total"])),
        (dec("15000"), dec("750"))
    );
    let t = check_books(&mut omar, &base, "2026-11-30", "order invoiced", deferred).await;
    assert_eq!(advances(&mut omar, &base).await, Decimal::ZERO);
    assert_eq!(t.get("2400"), dec("-120000"), "only the retainer is deferred now");

    // --- Expense claims: Khalid's client visit, approved by the owner ----------------------------------
    let claim = khalid.post(&p("claims"), json!({ "title": "Client visit, Abu Dhabi" })).await;
    let c = format!("{base}/claims/{}", id(&claim));
    for r in [
        json!({ "date": "2026-11-11", "supplier_name": "Corniche Hotel", "supplier_trn": TRN_HOTEL, "document_number": "H-881",
                "amount": "1050", "vat_amount": "50", "vat_document": "full", "category": "travel", "currency": "AED",
                "notes": "Two nights" }),
        json!({ "date": "2026-11-12", "supplier_name": "Careem", "amount": "105", "vat_amount": "5",
                "vat_document": "simplified", "category": "travel", "currency": "AED" }),
        json!({ "date": "2026-11-12", "supplier_name": "Miro", "supplier_country": "US", "amount": "16", "vat_amount": "0",
                "vat_document": "none", "category": "software", "currency": "USD", "exchange_rate": "3.6725" }),
    ] {
        khalid.post(&format!("{c}/receipts"), r).await;
    }
    let submitted = khalid.post(&format!("{c}/submit"), json!({})).await;
    crate::common::handed_in(&co.db, &base, &co.recovery_key, &id(&claim), "2026-11-12").await;
    omar.fails(StatusCode::FORBIDDEN, "POST", &format!("{c}/approve"), Some(json!({}))).await;
    let approved = co
        .owner
        .post(&format!("{c}/approve"), json!({ "updated_at":submitted["updated_at"], "comment": "موافق" }))
        .await;
    let claim_total = d(&approved["total_aed"]);
    assert_eq!(claim_total, dec("1213.76"), "1,050 + 105 + 16 × 3.6725");
    let t = check_books(&mut omar, &base, "2026-11-30", "claim approved", deferred).await;
    assert_eq!(t.get("2210"), -claim_total, "owed to Khalid");

    // --- The bank statement, reconciled by the owner (Omar only views the bank) ------------------------
    let acct =
        co.owner.post(&p("bank/accounts"), json!({ "name": "Emirates NBD Current", "opening_balance": "0" })).await;
    let acct_id = id(&acct);
    let rows = [
        ("05/11/2026", "EMIRATES LOGISTICS SUPPORT OCT", "S1", "", "5250.00"),
        ("12/11/2026", "EMIRATES LOGISTICS ERP", "S2", "", "6615.00"),
        ("15/11/2026", "EMIRATES LOGISTICS DEPOSIT", "S3", "", "5250.00"),
        ("20/11/2026", "TRANSFER KHALID RAHMAN CLAIM", "S4", "1213.76", ""),
        ("28/11/2026", "MONTHLY ACCOUNT FEE", "S5", "52.50", ""),
    ];
    let mut csv = String::from("Date;Description;Reference;Debit;Credit;Balance\n");
    let mut balance = Decimal::ZERO;
    for (date, text, r, debit, credit) in rows {
        let amount = |s: &str| if s.is_empty() { Decimal::ZERO } else { dec(s) };
        balance += amount(credit) - amount(debit);
        csv += &format!("{date};{text};{r};{debit};{credit};{balance}\n");
    }
    let import = json!({ "content": csv, "filename": "enbd-nov" });
    let err = omar
        .fails(StatusCode::FORBIDDEN, "POST", &p(&format!("bank/accounts/{acct_id}/import")), Some(import.clone()))
        .await;
    assert_eq!(err["error"], "area_restricted");
    co.owner.post(&p(&format!("bank/accounts/{acct_id}/import")), import).await;
    let lines = co.owner.get(&p(&format!("bank/transactions?account_id={acct_id}"))).await;
    let line_id = |r: &str| id(lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == r).unwrap());
    let oct = support.iter().find(|i| i["issue_date"] == "2026-10-01").unwrap();
    for (r, kind, doc) in [
        ("S1", "invoice", id(oct)),
        ("S2", "invoice", id(&erp_inv)),
        ("S3", "invoice", dep.clone()),
        ("S4", "claim", id(&claim)),
    ] {
        let link = json!({ "links": [{ "kind": kind, "id": doc }] });
        let path = p(&format!("bank/transactions/{}/match", line_id(r)));
        let err = omar.fails(StatusCode::FORBIDDEN, "POST", &path, Some(link.clone())).await;
        assert_eq!(err["error"], "area_restricted");
        co.owner.post(&path, link).await;
    }
    co.owner.post(&p(&format!("bank/transactions/{}/categorise", line_id("S5"))), json!({ "account": "7100" })).await;
    assert_eq!(khalid.get(&c).await["status"], "reimbursed");
    check_bank(&mut omar, &base, &acct_id, "2026-11-30", balance, "November statement").await;
    let t = check_books(&mut omar, &base, "2026-11-30", "reconciled", deferred).await;
    assert_eq!(t.get("2210"), Decimal::ZERO, "Khalid is paid back");

    // --- VAT for October and November 2026, filed -------------------------------------------------------
    let oct_vat = check_vat(&mut omar, &base, "2026-10-01", "2026-10-31", "October 2026").await;
    assert_eq!(
        vat_box(&oct_vat, "1b"),
        (dec("5000"), dec("250"), dec("0")),
        "by our establishment (Dubai), not the customer's"
    );
    let nov = check_vat(&mut omar, &base, "2026-11-01", "2026-11-30", "November 2026").await;
    // Support 5,000 + ERP 6,300 + deposit 5,000 + final 15,000 at 5%; the retainer zero-rated.
    assert_eq!(vat_box(&nov, "8").1, dec("1565"), "{nov}");
    assert_eq!(vat_box(&nov, "4").0, dec("120000"));
    for (start, reference) in [("2026-10-01", "FTA-VAT-2026-10"), ("2026-11-01", "FTA-VAT-2026-11")] {
        assert_eq!(file_vat(&mut co.owner, &base, start, reference, "2026-12-10").await["status"], "filed");
    }
    check_books(&mut omar, &base, "2026-11-30", "November filed", deferred).await;
}

/// Moves a draft drafted from an order to `date` (drafts start on today's date).
async fn redate(u: &mut User, base: &str, id: &str, date: &str) {
    let mut doc = u.get(&format!("{base}/invoices/{id}")).await;
    doc["issue_date"] = json!(date);
    u.put(&format!("{base}/invoices/{id}"), doc).await;
}

async fn sold_van() -> Option<(Co, Value)> {
    van_sale(false, false).await
}

async fn van_sale(mixed: bool, foreign: bool) -> Option<(Co, Value)> {
    let mut co = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await?;
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({"vat_period_months":3, "vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
    )
    .await;
    let buyer = u
        .post(
            &p("customers"),
            json!({"kind":"business","name":"Logistics","legal_name":"Logistics LLC", "trn":TRN_LOGISTICS,
        "address":{"street":"Khalifa St","city":"Dubai","emirate":"DXB","country":"AE"}}),
        )
        .await;
    let assets = p("ledger/fixed-assets");
    let van = u.post(&assets,json!({"name":"Van", "acquired":"2026-01-01","cost":"60000","residual":"60000","useful_life_months":60,"paid_from":"1010"})).await;
    let mut sale = invoice(
        &buyer,
        "2026-07-01",
        "AED",
        json!([{"asset_id":van["id"],"description":"Van","item_type":"G","hs_code":"870421",
        "unit_code":"H87","quantity":"1","unit_price":"65000","tax_category":"S"}]),
    );
    if mixed || foreign {
        sale["lines"][0]["unit_price"] = json!("10000");
    }
    if mixed {
        sale["lines"].as_array_mut().unwrap().push(line("Training", "1", "1000", "S"));
    }
    if foreign {
        sale["currency"] = json!("EUR");
        sale["exchange_rate"] = json!("4");
    }
    sale["supply_date"] = json!("2026-06-30");
    let issued = issue(u, &base, sale).await;
    Some((co, issued))
}

#[tokio::test]
async fn mixed_asset_cash() {
    let Some((mut co, sale)) = van_sale(true, false).await else { return };
    let path = co.p(&format!("invoices/{}/payments", id(&sale)));
    for (date, amount) in [("2026-07-01", "3850"), ("2026-07-12", "7700")] {
        co.owner.post(&path, json!({"date":date,"amount":amount,"method":"30"})).await;
    }
    for basis in ["cash", "accrual"] {
        for (to, invest, op) in [("2026-07-01", "3500", "350"), ("2026-07-31", "10500", "1050")] {
            let cf = co
                .owner
                .get(&co.p(&format!("ledger/reports/statement?kind=cash_flow&basis={basis}&from=2026-07-01&to={to}")))
                .await;
            assert_eq!(
                (flow(&cf, "disposals"), flow(&cf, "operating_activities")),
                (dec(invest), dec(op)),
                "{basis} {cf}"
            );
        }
    }
}

#[tokio::test]
async fn asset_receipt_fx() {
    let Some((mut co, sale)) = van_sale(false, true).await else { return };
    let path = co.p(&format!("invoices/{}/payments", id(&sale)));
    co.owner.post(&path, json!({"date":"2026-07-10","amount":"10500","method":"30","rate":"4.10"})).await;
    for basis in ["cash", "accrual"] {
        let cf = co
            .owner
            .get(&co.p(&format!("ledger/reports/statement?kind=cash_flow&basis={basis}&from=2026-07-01&to=2026-07-31")))
            .await;
        assert_eq!(
            (flow(&cf, "disposals"), flow(&cf, "operating_activities"), flow(&cf, "net_change")),
            (dec("43050"), Decimal::ZERO, dec("43050")),
            "{basis} {cf}"
        );
    }
}

/// B037: an asset handed over on the last day of the quarter, invoiced the next day (VAT Law Art. 25).
#[tokio::test]
async fn asset_sale_across_vat_periods() {
    let Some((mut co, issued)) = sold_van().await else { return };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let assets = p("ledger/fixed-assets");
    let u = &mut co.owner;
    assert_eq!(issued["booked_on_supply"], true);
    let disposed = &u.get(&assets).await[0];
    assert_eq!(disposed["disposed"], "2026-06-30");
    assert_eq!(disposed["sale"]["invoice_id"], issued["id"]);
    assert_eq!(d(&disposed["proceeds"]), dec("65000"));
    let before = tb(u, &base, "2026-06-29").await;
    assert_eq!((before.get("4100"), before.get("1500")), (Decimal::ZERO, dec("60000")));
    for (from, to, vat) in [("2026-04-01", "2026-06-30", "3250"), ("2026-07-01", "2026-09-30", "0")] {
        let t = check_books(u, &base, to, to, Expect::default()).await;
        assert_eq!(t.get("4100"), dec("-5000"));
        assert_eq!(t.get("1100"), dec("68250"));
        assert_eq!(t.get("1150"), Decimal::ZERO);
        // The register's disposal on the date of supply takes the van out of the books then.
        assert_eq!((t.get("1500"), t.get("1590")), (Decimal::ZERO, Decimal::ZERO));
        let f = check_vat(u, &base, from, to, to).await;
        assert_eq!(vat_box(&f, "12").1, dec(vat));
    }
    u.post(
        &p(&format!("invoices/{}/payments", id(&issued))),
        json!({"date":"2026-07-10","amount":"68250","method":"30"}),
    )
    .await;
    for basis in ["accrual", "cash"] {
        let cf = u
            .get(&p(&format!("ledger/reports/statement?kind=cash_flow&basis={basis}&from=2026-07-01&to=2026-07-31")))
            .await;
        let row = |key: &str| {
            cf["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["key"] == key && r["kind"] != "heading")
                .map_or(Decimal::ZERO, |r| d(&r["amounts"][0]))
        };
        assert_eq!(
            (row("disposals"), row("operating_activities"), row("net_change")),
            (dec("68250"), Decimal::ZERO, dec("68250")),
            "{basis}"
        );
    }
}

#[tokio::test]
async fn reissue_cannot_leave_an_asset_without_its_disposal() {
    let Some((mut co, issued)) = sold_van().await else { return };
    let path = co.p(&format!("invoices/{}/reissue", id(&issued)));
    let err = co.owner.fails(StatusCode::CONFLICT, "POST", &path, Some(json!({}))).await;
    assert_eq!(err["error"], "linked_invoice");
    assert_eq!(co.owner.get(&co.p("ledger/fixed-assets")).await[0]["disposed"], "2026-06-30");
}

#[tokio::test]
async fn a_full_price_reduction_does_not_return_the_asset() {
    let Some((mut co, issued)) = sold_van().await else { return };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let assets = p("ledger/fixed-assets");
    let u = &mut co.owner;
    // A price adjustment (Art. 61(1)(c)) moves no goods, even for the full sale price.
    let mut note = u.post(&p(&format!("invoices/{}/credit-note", id(&issued))), json!({})).await;
    note["issue_date"] = json!("2026-08-01");
    note["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    let path = p(&format!("invoices/{}", id(&note)));
    u.put(&path, note).await;
    u.post(&format!("{path}/issue"), json!({})).await;
    assert_eq!(u.get(&assets).await[0]["disposed"], "2026-06-30");
    assert_eq!(tb(u, &base, "2026-08-01").await.get("1500"), Decimal::ZERO);
}

#[tokio::test]
async fn a_lease_settles_only_its_vat_exclusive_payment() {
    let Some(mut co) =
        Co::start("Aisha", profile("Al Noor Consulting LLC", "النور للاستشارات ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    co.owner.put(&co.p("ledger/settings"), json!({"framework":"ifrs"})).await;
    let lease = co
        .owner
        .post(
            &co.p("ledger/leases"),
            json!({
                "name":"Office", "start":"2026-01-01", "term_months":12, "payment":"1000", "annual_rate":"0"
            }),
        )
        .await;
    let mut rent = purchase("2026-12-31", "Annual rent", "rent", "1000", "50", "exempt");
    rent["lease_id"] = lease["id"].clone();
    co.owner.post(&co.p("expenses"), rent).await;
    let accrual = tb(&mut co.owner, &co.base, "2026-12-31").await;
    assert_eq!((accrual.get("2630"), accrual.get("7260")), (dec("0"), dec("50")));
    let cash = tb_basis(&mut co.owner, &co.base, "2026-12-31", "cash").await;
    assert_eq!((cash.get("6100"), cash.get("2630")), (dec("1050"), dec("0")));
}

fn flow(cf: &Value, key: &str) -> Decimal {
    cf["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == key && r["kind"] != "heading")
        .map_or(Decimal::ZERO, |r| d(&r["amounts"][0]))
}

#[tokio::test]
async fn rent_free_year() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    co.owner.put(&co.p("ledger/settings"), json!({"framework":"ifrs"})).await;
    let lease=co.owner.post(&co.p("ledger/leases"),json!({"name":"Office","start":"2026-01-01","term_months":24,"payment":"12544","annual_rate":"12","incentive":"12544"})).await;
    let schedule = lease["plan"]["schedule"].as_array().unwrap();
    assert!(schedule.iter().all(|m| d(&m["current"]) >= Decimal::ZERO));
    for (date, current, long) in
        [("2026-01-01", "0", "-10000"), ("2026-01-31", "0", "-10100"), ("2026-12-31", "-11200", "0")]
    {
        let t = tb(&mut co.owner, &co.base, date).await;
        assert_eq!((t.get("2630"), t.get("2640")), (dec(current), dec(long)));
    }
}

#[tokio::test]
async fn lease_bill_cash() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    co.owner.put(&co.p("ledger/settings"), json!({"framework":"ifrs"})).await;
    let lease = co
        .owner
        .post(
            &co.p("ledger/leases"),
            json!({"name":"Office","start":"2026-01-01","term_months":12,"payment":"12000","annual_rate":"0"}),
        )
        .await;
    let mut rent = purchase("2026-12-31", "Annual rent", "rent", "12000", "600", "taxable");
    rent["lease_id"] = lease["id"].clone();
    rent["due_date"] = json!("2027-01-31");
    let bill = co.owner.post(&co.p("expenses"), rent).await;
    let payments = co.p(&format!("expenses/{}/payments", id(&bill)));
    for (date, amount) in [("2027-01-05", "4200"), ("2027-01-10", "8400")] {
        co.owner.post(&payments, json!({"date":date,"amount":amount,"method":"bank_transfer"})).await;
    }
    for (to, op, fin, net) in [("2027-01-05", "-200", "-4000", "-4200"), ("2027-01-31", "-600", "-12000", "-12600")] {
        let cf = co
            .owner
            .get(&co.p(&format!("ledger/reports/statement?kind=cash_flow&basis=accrual&from=2027-01-01&to={to}")))
            .await;
        assert_eq!(
            (flow(&cf, "operating_activities"), flow(&cf, "financing_activities"), flow(&cf, "net_change")),
            (dec(op), dec(fin), dec(net)),
            "{cf}"
        );
        assert_eq!(tb(&mut co.owner, &co.base, to).await.get("1010"), dec(net));
    }
}

#[tokio::test]
async fn asset_allowance_stays_in_its_tax_category() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    co.owner
        .put(
            &co.p("tax-settings"),
            json!({"vat_period_months":3, "vat_first_period_start":"2027-01-01","ct_year_end_month":12}),
        )
        .await;
    co.owner.put(&co.p("tax-settings/recovery"), json!({"exempt_supplies":true})).await;
    let buyer = co
        .owner
        .post(
            &co.p("customers"),
            json!({"kind":"business","name":"Logistics","legal_name":"Logistics LLC", "trn":TRN_LOGISTICS,
        "address":{"street":"Khalifa St","city":"Dubai","emirate":"DXB","country":"AE"}}),
        )
        .await;
    let assets = co.p("ledger/fixed-assets");
    let van = co.owner.post(&assets,json!({"name":"Van", "acquired":"2028-01-01","cost":"8000","residual":"8000","useful_life_months":60,"paid_from":"1010"})).await;
    let mut vehicle = line("Van", "1", "10000", "S");
    vehicle["asset_id"] = van["id"].clone();
    let mut sale = invoice(
        &buyer,
        "2028-05-01",
        "AED",
        json!([vehicle, line("Maintenance", "1", "2000", "S"), line("Residential rent", "1", "5000", "E")]),
    );
    sale["issue_date_reason"] = json!("Paper invoice during an outage");
    sale["adjustments"] = json!([{"amount":"1200","reason":"Discount","tax_category":"S"}]);
    issue(&mut co.owner, &co.base, sale).await;
    // The vehicle takes 1,000 of the discount. Exempt rent is unaffected.
    let books = tb(&mut co.owner, &co.base, "2028-06-30").await;
    assert_eq!((books.get("4000"), books.get("4100")), (dec("-6800"), dec("-1000")));
    assert_eq!(d(&co.owner.get(&assets).await[0]["proceeds"]), dec("9000"));
    let vat = check_vat(&mut co.owner, &co.base, "2028-04-01", "2028-06-30", "asset allowance").await;
    let supplies = &vat["vat"]["recovery"]["supplies"];
    assert_eq!(
        (d(&supplies["taxable"]), d(&supplies["total"]), d(&supplies["capital_assets"])),
        (dec("1800"), dec("6800"), dec("9000"))
    );
}

#[tokio::test]
async fn credit_takes_the_last_fils_on_its_own_date() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let customer=co.owner.post(&co.p("customers"),json!({"kind":"business","name":"Bavaria","legal_name":"Bavaria GmbH",
        "peppol_endpoint":"9900000099","address":{"street":"Leopoldstrasse 1","city":"Munich","region":"Bavaria","country":"DE"}})).await;
    let mut sale = invoice(&customer, "2026-01-03", "USD", json!([line("Study", "1", "2", "Z")]));
    sale["exchange_rate"] = json!("3.6725");
    sale["transaction_flags"] = json!("00000001");
    let inv = issue(&mut co.owner, &co.base, sale).await;
    let p = co.p(&format!("invoices/{}", id(&inv)));
    co.owner.post(&format!("{p}/payments"), json!({"amount":"1","date":"2026-01-04","method":"30"})).await;
    assert_eq!(tb(&mut co.owner, &co.base, "2026-01-31").await.get("1010"), dec("3.67"));
    let mut cn = co.owner.post(&format!("{p}/credit-note"), json!({})).await;
    let credit = id(&cn);
    cn["lines"][0]["unit_price"] = json!("1");
    cn["issue_date"] = json!("2026-02-01");
    co.owner.put(&co.p(&format!("invoices/{credit}")), cn).await;
    issue_draft(&mut co.owner, &co.base, &credit).await;
    for basis in ["accrual", "cash"] {
        let jan = tb_basis(&mut co.owner, &co.base, "2026-01-31", basis).await;
        assert_eq!(jan.get("1010"), dec("3.67"), "{basis}");
    }
    let feb = tb(&mut co.owner, &co.base, "2026-02-28").await;
    assert_eq!((feb.get("1100"), feb.get("7300")), (Decimal::ZERO, dec("0.01")));
}

#[tokio::test]
async fn payment_clears_the_actual_opening_receivable() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    co.owner
        .post(
            &co.p("ledger/journals"),
            json!({"date":"2026-01-01","memo":"Opening balances","lines":[
        {"account":"1100","debit":"3.67","credit":"0"},{"account":"2000","credit":"3.67","debit":"0"}]}),
        )
        .await;
    co.owner.post(&co.p("opening-items/import"),json!({"cutover":"2026-01-01","kind":"invoices","vat":"none","rows":[
        {"number":"OLD-1","date":"2025-12-10","due_date":"2026-01-10","contact":"Gulf","currency":"USD","rate":"3.6725","total":"2","open":"1"}]})).await;
    let inv = id(&co.owner.get(&co.p("invoices")).await[0]);
    co.owner
        .post(&co.p(&format!("invoices/{inv}/payments")), json!({"amount":"1","date":"2026-01-04","method":"30"}))
        .await;
    let t = tb(&mut co.owner, &co.base, "2026-01-31").await;
    assert_eq!((t.get("1100"), t.get("1010")), (Decimal::ZERO, dec("3.67")));
    co.owner.post(&co.p("opening-items/import"),json!({"cutover":"2026-01-01","kind":"bills","vat":"none","rows":[
        {"number":"OLD-2","date":"2025-12-10","due_date":"2026-01-10","contact":"Gulf Supplies","currency":"USD","rate":"3.6725","total":"2","open":"1"}]})).await;
    let bill = id(&co.owner.get(&co.p("expenses")).await[0]);
    co.owner
        .post(
            &co.p(&format!("expenses/{bill}/payments")),
            json!({"amount":"1","date":"2026-01-04","method":"bank_transfer"}),
        )
        .await;
    let after = tb(&mut co.owner, &co.base, "2026-01-31").await;
    assert_eq!((after.get("2000"), after.get("1010")), (Decimal::ZERO, Decimal::ZERO));
    for code in ["1100", "2000", "1010"] {
        let path = co.p(&format!("ledger/reports/general-ledger?account={code}&from=2026-01-04&to=2026-01-04"));
        let gl = co.owner.get(&path).await;
        let lines = gl["lines"].as_array().unwrap();
        assert_eq!(lines.len(), if code == "1010" { 2 } else { 1 });
        for line in lines {
            assert_eq!(line["fcy"]["currency"], "USD");
            assert_eq!(d(&line["fcy"]["amount"]), dec("1"));
        }
        let csv = co.owner.get(&format!("{path}&format=csv")).await.as_str().unwrap().replace('"', "");
        assert_eq!(csv.matches(",USD,1").count(), lines.len(), "{csv}");
    }
}

#[tokio::test]
async fn dashboard_earns_deposits_on_supply_and_ignores_supplier_advances() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let (u, base) = (&mut co.owner, &co.base);
    let this = today().to_string();
    let prev = (today().replace_day(1).unwrap() - time::Duration::DAY).to_string();
    let buyer = u
        .post(
            &format!("{base}/customers"),
            json!({"kind":"business","name":"Logistics","legal_name":"Logistics LLC", "trn":TRN_LOGISTICS,
        "address":{"street":"Khalifa St","city":"Dubai","emirate":"DXB","country":"AE"}}),
        )
        .await;
    let order = u
        .post(&format!("{base}/sales-orders"), invoice(&buyer, &prev, "AED", json!([line("Advice", "1", "650", "S")])))
        .await;
    let so = format!("{base}/sales-orders/{}", id(&order));
    u.post(&format!("{so}/status"), json!({"status":"confirmed"})).await;
    let dep = id(&u.post(&format!("{so}/deposit"), json!({"amount":"150"})).await);
    let mut doc = u.get(&format!("{base}/invoices/{dep}")).await;
    doc["issue_date"] = json!(prev);
    doc["issue_date_reason"] = json!("Paper invoice during an outage");
    u.put(&format!("{base}/invoices/{dep}"), doc).await;
    issue_draft(u, base, &dep).await;
    let before = report_sum(u, base, "customers", "revenue_aed").await;
    let fin = id(&u.post(&format!("{so}/invoice"), json!({})).await);
    issue_draft(u, base, &fin).await;
    let mut gift = invoice(&buyer, &this, "AED", json!([line("Complimentary service", "1", "1000", "S")]));
    gift["transaction_flags"] = json!("01000000");
    issue(u, base, gift).await;
    let mut advance = purchase(&this, "Advance", "supplier_advance", "5000", "0", "taxable");
    advance["treatment"] = json!("out_of_scope");
    let expenses = format!("{base}/expenses");
    let a = id(&u.post(&expenses, advance).await);
    let mut bill = purchase(&this, "Hosting", "software", "8000", "400", "taxable");
    bill["due_date"] = json!(this);
    let b = id(&u.post(&expenses, bill).await);
    u.post(&format!("{expenses}/{b}/apply-credit"), json!({"credit_note_id":a})).await;
    let dash = u.get(&format!("{base}/dashboard")).await;
    // The month's costs are the profit and loss's: the hosting, and the VAT of the gift (50), which nobody pays back.
    assert_eq!(
        (before, d(&dash["monthly"][10]["revenue"]), d(&dash["revenue_month"]), d(&dash["expenses_month"])),
        (dec("0"), dec("0"), dec("650"), dec("8050"))
    );
    assert_eq!(d(&dash["vat_month"]), dec("75"));
    assert_eq!(report_sum(u, base, "customers", "revenue_aed").await, dec("650"));
    // Both service periods straddle the month boundary, so each month takes one day.
    let first = today().replace_day(1).unwrap().to_string();
    let mut service = invoice(&buyer, &this, "AED", json!([line("Support", "1", "120", "S")]));
    service["period_start"] = json!(prev);
    service["period_end"] = json!(first);
    issue(u, base, service).await;
    let mut cost = purchase(&this, "Cloud service", "software", "200", "10", "taxable");
    cost["service_start"] = json!(prev);
    cost["service_end"] = json!(first);
    u.post(&expenses, cost).await;
    let dash = u.get(&format!("{base}/dashboard")).await;
    assert_eq!((d(&dash["revenue_month"]), d(&dash["expenses_month"])), (dec("710"), dec("8150")));
    assert_eq!((d(&dash["monthly"][10]["revenue"]), d(&dash["monthly"][10]["expenses"])), (dec("60"), dec("100")));
}

/// Every figure of the dashboard is a report's of the same day: receivables, overdue and credits as the aged receivables
/// have them (a receipt dated ahead has not come yet), bills as the aged payables, revenue, expenses and profit as the
/// profit and loss, salaries included. A member whose books leave payroll out is told so, on screen and in the files; one
/// without the books sees sales and purchases.
#[tokio::test]
async fn the_dashboard_agrees_with_the_reports() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Studio LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let day = |n: i64| (today() + time::Duration::days(n)).to_string();
    let mut omar = co.member("Omar", "accountant", None).await;
    let mut sara = co.member("Sara", "viewer", Some(json!({ "accounting": "none" }))).await;
    let u = &mut co.owner;
    let buyer = u
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Logistics", "legal_name": "Logistics LLC", "trn": TRN_LOGISTICS,
                    "address": { "street": "Khalifa St", "city": "Dubai", "emirate": "DXB", "country": "AE" } }),
        )
        .await;
    // 1,050 due 20 days ago, its receipt dated in three days; 2,100 paid and then credited by 420.
    let mut late = invoice(&buyer, &day(-40), "AED", json!([line("Advice", "1", "1000", "S")]));
    late["due_date"] = json!(day(-20));
    let late = id(&issue(u, &base, late).await);
    let receipt = |date: String, amount: &str| json!({ "date": date, "amount": amount, "method": "30" });
    u.post(&p(&format!("invoices/{late}/payments")), receipt(day(3), "1050")).await;
    let mut paid = invoice(&buyer, &day(-10), "AED", json!([line("Study", "1", "2000", "S")]));
    paid["due_date"] = json!(day(20));
    let paid = id(&issue(u, &base, paid).await);
    u.post(&p(&format!("invoices/{paid}/payments")), receipt(day(-5), "2100")).await;
    let mut note = u.post(&p(&format!("invoices/{paid}/credit-note")), json!({})).await;
    note["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    note["lines"][0]["unit_price"] = json!("400");
    let note_id = id(&note);
    u.put(&p(&format!("invoices/{note_id}")), note).await;
    issue_draft(u, &base, &note_id).await;
    // Bills: 1,050 overdue, 2,100 due in five days, 525 in thirty; a supplier's credit of 210.
    for (at, due, net, vat) in [(-30, -2, "1000", "50"), (-9, 5, "2000", "100"), (-8, 30, "500", "25")] {
        let mut bill = purchase(&day(at), "Hosting", "software", net, vat, "taxable");
        bill["due_date"] = json!(day(due));
        u.post(&p("expenses"), bill).await;
    }
    let mut credit = purchase(&day(-1), "Hosting rebate", "software", "200", "10", "taxable");
    (credit["credit_note"], credit["due_date"]) = (json!(true), json!(day(-1)));
    credit["original_document"] = json!(format!("GBS-{}-1000", day(-30)));
    u.post(&p("expenses"), credit).await;
    // Last month's salaries, approved: 10,500 a month, joined on its first day.
    let before = (today().replace_day(1).unwrap() - time::Duration::DAY).replace_day(1).unwrap().to_string();
    let employee = json!({ "name": "Omar Haddad", "nationality": "JO", "person_id": "12345678", "joining_date": before,
        "routing_code": "302620101", "iban": "AE070331234567890123456", "basic": "7000", "housing": "3000",
        "transport": "500", "other_allowances": "0" });
    u.post(&p("employees"), employee).await;
    let run = id(&u.post(&p("payroll/runs"), json!({ "month": before[..7] })).await);
    u.b.approve_payroll(&p(&format!("payroll/runs/{run}"))).await;

    let dash = u.get(&p("dashboard")).await;
    let figures = |v: &Value, keys: &[&str]| keys.iter().map(|k| d(&v[k])).collect::<Vec<_>>();
    assert_eq!(figures(&dash, &["receivable", "credits", "overdue"]), ["1050", "420", "1050"].map(dec));
    assert_eq!(figures(&dash["aging"], &["current", "days_1_30", "days_31_60"]), ["0", "1050", "0"].map(dec));
    assert_eq!((&dash["overdue_count"], &dash["payable"]["overdue_count"]), (&json!(1), &json!(1)));
    let list = u.get(&p("invoices")).await;
    let row = list.as_array().unwrap().iter().find(|i| i["id"] == late.as_str()).unwrap();
    assert_eq!(
        (row["payment_status"].as_str(), &row["overdue"], d(&row["due"])),
        (Some("unpaid"), &json!(true), dec("1050"))
    );
    let owed = figures(&dash["payable"], &["total", "credits", "overdue", "due_soon"]);
    assert_eq!(owed, ["3675", "210", "1050", "2100"].map(dec));
    let ar = u.get(&p("ledger/reports/aged-receivables")).await;
    let ap = u.get(&p("ledger/reports/aged-payables")).await;
    assert_eq!((d(&ar["total"]), d(&ar["reconciliation"]["difference"])), (dec("630"), dec("0")));
    assert_eq!((d(&ap["total"]), d(&ap["reconciliation"]["difference"])), (dec("3465"), dec("0")));

    // The profit and loss of the same days.
    let first = today().replace_day(1).unwrap().to_string();
    let last = (today().replace_day(1).unwrap() - time::Duration::DAY).to_string();
    let year = format!("{}-01-01", today().year());
    let pl = |from: &str, to: &str| p(&format!("ledger/reports/profit-and-loss?from={from}&to={to}"));
    let cost = |v: &Value| d(&v["cost_of_sales"]) + d(&v["operating_expenses"]);
    let (month, ytd) = (u.get(&pl(&first, &day(0))).await, u.get(&pl(&year, &day(0))).await);
    let salaries = u.get(&pl(&before, &last)).await;
    let shown = figures(&dash, &["revenue_month", "expenses_month", "profit_month", "revenue_year", "profit_year"]);
    let booked = [
        d(&month["revenue"]),
        cost(&month),
        d(&month["profit_before_tax"]),
        d(&ytd["revenue"]),
        d(&ytd["profit_before_tax"]),
    ];
    assert_eq!(shown, booked);
    let was = &dash["monthly"][10];
    assert_eq!((d(&was["expenses"]), d(&was["profit"])), (cost(&salaries), d(&salaries["profit_before_tax"])));
    assert!(cost(&salaries) >= dec("10500"), "the salaries are in the month: {salaries}");
    assert_eq!((dash["source"].as_str(), u.get(&base).await["payroll_hidden"].as_bool()), (Some("books"), None));

    // An accountant without payroll totals: the salaries are missing, and every report says so.
    let hidden = omar.get(&p("dashboard")).await;
    assert_eq!(
        d(&was["expenses"]) - d(&hidden["monthly"][10]["expenses"]),
        d(&salaries["operating_expenses"]) - {
            let own = omar.get(&pl(&before, &last)).await;
            d(&own["operating_expenses"])
        }
    );
    assert!(d(&was["expenses"]) - d(&hidden["monthly"][10]["expenses"]) >= dec("10500"));
    assert_eq!(omar.get(&base).await["payroll_hidden"], json!(true));
    for path in [
        "ledger/reports/statement?kind=profit_and_loss&format=xlsx",
        "ledger/reports/general-ledger?account=6300&format=xlsx",
        "ledger/reports/cash-forecast?format=xlsx",
    ] {
        let (mine, theirs) = (omar.get(&p(path)).await, co.owner.get(&p(path)).await);
        let says = |v: &Value| v.as_str().unwrap().contains("Payroll is left out");
        assert_eq!((says(&mine), says(&theirs)), (true, false), "{path}");
    }

    // Without the accounting area: the member's documents, under their own names, and no profit.
    let own = sara.get(&p("dashboard")).await;
    assert_eq!(
        (own["source"].as_str(), &own["profit_month"], &own["profit_year"]),
        (Some("documents"), &Value::Null, &Value::Null)
    );
    assert_eq!(d(&own["receivable"]), dec("1050"));
}
