//! Scenario: a trading company's treasury month, November 2026, monthly VAT. A customer's transfer short by the bank's
//! fee (B077, the difference to bank charges), a petty cash float topped up from the bank and spent, with a cash count
//! (B080), a term loan drawn and its first instalment with a prepayment split as the bank says (B082), money back on a
//! supplier's credit note, and the month's bank reconciliation signed off (B078). After each phase both trial balances
//! balance, 1100 and 2000 equal their documents, the VAT return equals the ledger and the FAF, and at the end the bank
//! equals its statement.

use axum::http::StatusCode;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn a_foreign_card_purchase_and_bank_fee_are_revalued_at_their_book_values() {
    let Some(mut co) =
        Co::start("Omar Haddad", profile("Falcon Trading LLC", "فالكون للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({"vat_period_months":1,"vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
    )
    .await;
    let a = u
        .post(&p("bank/accounts"), json!({"name":"Euro card","kind":"card","currency":"EUR","exchange_rate":"3.9"}))
        .await;
    let card = a["ledger_code"].as_str().unwrap();
    let purchase = u.post(&p("expenses"),json!({"date":"2026-11-02","supplier_name":"Hotel","description":"Paris stay",
        "category":"travel","currency":"EUR","exchange_rate":"4.2","net_amount":"1000","vat_amount":"0","treatment":"out_of_scope"})).await;
    u.post(
        &p(&format!("bank/accounts/{}/import", id(&a))),
        json!({"content":"Date,Description,Amount\n2026-11-03,Hotel,-1000.20\n"}),
    )
    .await;
    let list = u.get(&p(&format!("bank/transactions?account_id={}", id(&a)))).await;
    let link = p(&format!("bank/transactions/{}/match", id(&list["items"][0])));
    u.post(
        &link,
        json!({"links":[{"kind":"expense","id":id(&purchase)}],"difference":{"account":"7100","amount":"0.20"}}),
    )
    .await;
    let before = check_books(u, &base, "2026-11-30", "card and fee", Expect::default()).await;
    assert_eq!(before.get(card), dec("-4200.78"));
    let run = u.post(&p("ledger/fx-revaluations"), json!({"date":"2026-11-30","rates":{"EUR":"4.1"}})).await;
    assert_eq!(d(&run["effect"]["EUR"]), dec("99.96"));
    let closed = check_books(u, &base, "2026-11-30", "card at closing rate", Expect::default()).await;
    assert_eq!(closed.get(card), dec("-4100.82"));
    assert_eq!(closed.get("7100"), dec("0.78"));
    let back = check_books(u, &base, "2026-12-01", "reversal", Expect::default()).await;
    assert_eq!(back.get(card), before.get(card));
    check_vat(u, &base, "2026-11-01", "2026-11-30", "card").await;
}

#[tokio::test]
async fn a_small_exempt_bank_share_keeps_its_sign() {
    let Some(mut co) =
        Co::start("Omar Haddad", profile("Falcon Trading LLC", "فالكون للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({"vat_period_months":1,"vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
    )
    .await;
    let a = u.post(&p("bank/accounts"), json!({"name":"Rupees","currency":"INR","exchange_rate":"0.0441"})).await;
    let mut splits = vec![json!({"account":"4100","amount":"1000.12","vat":"out_of_scope"}); 6];
    splits.push(json!({"account":"4150","amount":"0.20","vat":"exempt"}));
    u.post(
        &p(&format!("bank/accounts/{}/entries", id(&a))),
        json!({"date":"2026-11-01","amount":"6000.92","description":"Settlement and interest","lines":splits}),
    )
    .await;
    let tb = check_books(u, &base, "2026-11-30", "INR settlement", Expect::default()).await;
    assert_eq!(tb.get("1010"), dec("264.64"));
    assert_eq!(tb.get("4150"), dec("-0.01"));
    assert_eq!(tb.get("4100"), dec("-264.63"));
    let filing = check_vat(u, &base, "2026-11-01", "2026-11-30", "interest").await;
    assert_eq!(vat_box(&filing, "5").0, dec("0.01"));
}

#[tokio::test]
async fn treasury_month_reconciles_to_the_books() {
    let Some(mut co) =
        Co::start("Omar Haddad", profile("Falcon Trading LLC", "فالكون للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
    )
    .await;
    let bank = id(&u
        .post(
            &p("bank/accounts"),
            json!({ "name": "ENBD Current", "opening_balance": "50000", "opening_date": "2026-11-01" }),
        )
        .await);
    u.post(
        &p("ledger/journals"),
        json!({ "date": "2026-10-31", "memo": "Opening balance", "lines": [{ "account": "1010", "debit": "50000" }, { "account": "3000", "credit": "50000" }] }),
    )
    .await;
    let customer = id(&u
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                    "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
        )
        .await);
    let sale = async |u: &mut User, price: &str| {
        let d = u
            .post(
                &p("invoices"),
                json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-11-03", "currency": "AED", "payment_means": "30",
                        "transaction_flags": "00000000", "lines": [{ "description": "Spare parts", "item_type": "S", "quantity": "1",
                        "unit_code": "C62", "unit_price": price, "tax_category": "S" }] }),
            )
            .await;
        u.post(&p(&format!("invoices/{}/issue", id(&d))), json!({})).await
    };
    let a = sale(u, "952.38").await;
    let b = sale(u, "1904.76").await;
    let csv = "Date;Description;Reference;Debit;Credit\n\
               05/11/2026;TT OASIS RETAIL;R1;;2,985.00\n\
               06/11/2026;CASH WITHDRAWAL PETTY;R2;2,000.00;\n\
               08/11/2026;LOAN DISBURSEMENT TL-9;R3;;60,000.00\n\
               10/11/2026;REFUND GULF SUPPLIES CN-12;R4;;315.00\n\
               25/11/2026;ACCOUNT FEE;R5;26.25;\n";
    u.post(&p(&format!("bank/accounts/{bank}/import")), json!({ "content": csv })).await;
    let lines = u.get(&p(&format!("bank/transactions?account_id={bank}"))).await;
    let line = |r: &str| {
        lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == r).map(id).unwrap_or_else(|| panic!("{r}"))
    };

    // --- 1. A customer's transfer 15 short: both invoices paid, the fee to 7100, VAT unchanged ----------------------
    let links = json!([{ "kind": "invoice", "id": a["id"], "amount": "1000" }, { "kind": "invoice", "id": b["id"], "amount": "2000" }]);
    u.post(
        &p(&format!("bank/transactions/{}/match", line("R1"))),
        json!({ "links": links, "difference": { "account": "7100", "amount": "15" } }),
    )
    .await;
    // A receipt the line recorded stays in both the receivables ledger and the bank until reset.
    let paid = u.get(&p(&format!("invoices/{}", id(&a)))).await;
    let receipt = p(&format!("invoices/{}/payments/{}", id(&a), id(&paid["payments"][0])));
    assert_eq!(u.fails(StatusCode::CONFLICT, "DELETE", &receipt, None).await["error"], "payment_linked");
    let t = check_books(u, &base, "2026-11-30", "transfer short", Expect::default()).await;
    assert_eq!((t.get("1100"), t.get("7100")), (dec("0"), dec("15.00")));

    // --- 2. Petty cash: topped up from the bank, spent, counted ------------------------------------------------------
    let float =
        id(&u.post(&p("bank/accounts"), json!({ "name": "Petty cash", "kind": "cash", "custodian": "Lina" })).await);
    let entries = p(&format!("bank/accounts/{float}/entries"));
    u.post(
        &entries,
        json!({ "date": "2026-11-06", "amount": "2000", "description": "Top-up", "transfer_account_id": bank }),
    )
    .await;
    u.post(&p(&format!("bank/transactions/{}/categorise", line("R2"))), json!({ "account": "1001" })).await;
    let stationery = json!({ "date": "2026-11-07", "supplier_name": "Al Futtaim Stationery", "supplier_trn": "100333444555003",
                             "document_number": "AF-71", "description": "Stationery", "category": "office", "currency": "AED",
                             "net_amount": "200", "vat_amount": "10", "treatment": "standard" });
    u.post(
        &entries,
        json!({ "date": "2026-11-07", "amount": "-210", "description": "Stationery", "expense": stationery }),
    )
    .await;
    u.post(
        &p("expenses"),
        json!({ "date": "2026-11-12", "supplier_name": "Shine Car Wash", "description": "Van wash", "category": "vehicles",
                "currency": "AED", "net_amount": "90", "vat_amount": "0", "treatment": "out_of_scope", "paid_account": "1001" }),
    )
    .await;
    let c =
        u.post(&p(&format!("bank/accounts/{float}/count")), json!({ "date": "2026-11-15", "counted": "1690" })).await;
    assert_eq!(d(&c["difference"]), dec("-10.00"), "2,000 less 210 and 90 is 1,700: 10 short");
    let t = check_books(u, &base, "2026-11-30", "petty cash", Expect::default()).await;
    assert_eq!(
        (t.get("1001"), t.get("7350"), t.get("1010") - dec("50000")),
        (dec("1690.00"), dec("10.00"), dec("985.00"))
    );

    // --- 3. A 60,000 term loan drawn on 8 November, its first instalment and 10,000 paid ahead split by the facility --
    let loan = u
        .post(
            &p("bank/facilities"),
            json!({ "kind": "loan", "name": "Working capital loan", "bank": "Emirates NBD", "reference": "TL-9", "account_id": bank,
                    "amount": "60000", "start": "2026-11-08", "expiry": "2027-11-08",
                    "loan": { "rate": "6", "method": "annuity", "every": 1, "day_count": "30/360" } }),
        )
        .await;
    let drawdown = json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "drawdown" }] });
    u.post(&p(&format!("bank/transactions/{}/match", line("R3"))), drawdown).await;
    let first = &loan["schedule"][0];
    let instalment = d(&first["principal"]) + d(&first["interest"]) + dec("10000");
    let csv = format!("Date;Description;Reference;Debit;Credit\n08/12/2026;LOAN INSTALMENT TL-9;R6;{instalment};\n");
    u.post(&p(&format!("bank/accounts/{bank}/import")), json!({ "content": csv })).await;
    let all = u.get(&p(&format!("bank/transactions?account_id={bank}&limit=50"))).await;
    let r6 = all["items"].as_array().unwrap().iter().find(|t| t["reference"] == "R6").map(id).unwrap();
    // More than the instalment: split with the interest the bank's statement shows.
    let paid = json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "instalment", "interest": first["interest"] }] });
    u.post(&p(&format!("bank/transactions/{r6}/match")), paid).await;
    let t = check_books(u, &base, "2026-12-08", "loan", Expect::default()).await;
    assert_eq!(t.get("2610"), -(dec("50000") - d(&first["principal"])), "the principal repaid, 10,000 of it ahead");
    assert_eq!(t.get("2620"), dec("0.00"), "the first instalment's interest accrued and paid, no more");
    assert_eq!(t.get("7150"), d(&first["interest"]));

    // --- 4. Money back on a supplier's credit note settles it ---------------------------------------------------------
    let note = u
        .post(
            &p("expenses"),
            json!({ "date": "2026-11-09", "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100222333444003", "document_number": "CN-12",
                    "description": "Returned shelves", "category": "office", "currency": "AED", "net_amount": "300", "vat_amount": "15",
                    "treatment": "standard", "credit_note": true, "due_date": "2026-11-30" }),
        )
        .await;
    let back = json!({ "links": [{ "kind": "expense", "id": note["id"] }] });
    u.post(&p(&format!("bank/transactions/{}/match", line("R4"))), back).await;
    check_books(u, &base, "2026-11-30", "credit note refunded", Expect::default()).await;

    // --- 4b. A printer bought from petty cash and depreciated, and the owner's drawing: the cash flow statement adds up
    // on both bases with the loan drawn (B114; `check_books` checks every phase) ------------------------------------
    let printer = json!({ "name": "Label printer", "acquired": "2026-11-16", "cost": "1200", "residual": "0",
                          "useful_life_months": 24, "paid_from": "1001" });
    u.post(&p("ledger/fixed-assets"), printer).await;
    let drawing = json!({ "date": "2026-11-20", "memo": "Owner drawing", "lines": [{ "account": "3200", "debit": "300" },
                          { "account": "1001", "credit": "300" }] });
    u.post(&p("ledger/journals"), drawing).await;
    let t = check_books(u, &base, "2026-12-31", "printer and drawing", Expect::default()).await;
    let cf = u.get(&p("ledger/reports/statement?kind=cash_flow&from=2026-11-01&to=2026-12-31")).await;
    // A loan has a row for what came in and one for what was repaid.
    let row = |key: &str| {
        let rows = cf["rows"].as_array().unwrap().iter().filter(|r| r["key"] == key && r["kind"] != "heading");
        rows.map(|r| d(&r["amounts"][0])).sum::<rust_decimal::Decimal>()
    };
    assert_eq!(row("purchases"), dec("-1200"), "{cf}");
    assert_eq!((row("2610"), row("3200")), (-t.get("2610"), dec("-300")), "the loan less what was repaid; the drawing");
    assert_eq!(row("non_cash"), t.get("7200"), "the printer's depreciation added back");

    // --- 5. The month: VAT return = ledger = FAF; the bank reconciled and signed off -----------------------------------
    check_vat(u, &base, "2026-11-01", "2026-11-30", "November").await;
    u.post(&p(&format!("bank/transactions/{}/categorise", line("R5"))), json!({ "account": "7100" })).await;
    // The statement: 50,000 + 2,985 − 2,000 + 60,000 + 315 − 26.25.
    let statement = dec("111273.75");
    let r =
        u.get(&p(&format!("bank/accounts/{bank}/reconciliation?date=2026-11-30&statement_balance={statement}"))).await;
    assert_eq!(d(&r["difference"]), dec("0"), "{r}");
    u.post(
        &p(&format!("bank/accounts/{bank}/reconciliations")),
        json!({ "date": "2026-11-30", "statement_balance": statement }),
    )
    .await;
    let t = tb(u, &base, "2026-11-30").await;
    assert_eq!(t.get("1010"), statement, "the bank's code equals its statement");
}

#[tokio::test]
async fn one_bank_payment_cannot_settle_two_provisions() {
    let Some(mut co) =
        Co::start("Omar Haddad", profile("Falcon Trading LLC", "فالكون للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let journals = co.p("ledger/journals");
    co.owner
        .post(
            &journals,
            json!({
                "date": "2026-03-01", "memo": "Pay gratuity and transfer pension to accruals",
                "lines": [{"account":"2300","debit":"1000"}, {"account":"2310","debit":"1000"},
                          {"account":"1010","credit":"1000"}, {"account":"2500","credit":"1000"}]
            }),
        )
        .await;
    let cash = tb_basis(&mut co.owner, &co.base, "2026-03-01", "cash").await;
    assert_eq!(cash.get("6310") + cash.get("6305"), dec("1000"));
    co.owner
        .post(
            &journals,
            json!({
                "date":"2026-03-02", "memo":"Pay the remaining accrual",
                "lines":[{"account":"2500","debit":"1000"},{"account":"1010","credit":"1000"}]
            }),
        )
        .await;
    let cash = tb_basis(&mut co.owner, &co.base, "2026-03-02", "cash").await;
    assert_eq!((cash.get("6310"), cash.get("6305")), (dec("1000"), dec("1000")));
}

async fn foreign_bill(co: &mut Co, currency: &str, rate: &str, net: &str) -> String {
    let b = co
        .owner
        .post(
            &co.p("expenses"),
            json!({"date":"2026-01-05","supplier_name":"Cloud Co","description":"Hosting",
        "category":"software","currency":currency,"exchange_rate":rate,"net_amount":net,"vat_amount":"0",
        "treatment":"out_of_scope","due_date":"2026-01-31"}),
        )
        .await;
    co.p(&format!("expenses/{}", id(&b)))
}

/// On the dashboard a part-paid document in another currency is what the books still carry for it, and retention released on
/// a bill is due from its release, as in the aged reports of the day.
#[tokio::test]
async fn the_dashboard_ages_foreign_documents_and_released_retention() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let bill = foreign_bill(&mut co, "USD", "3.6725", "2").await;
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let day = |n: i64| (today() + time::Duration::days(n)).to_string();
    let u = &mut co.owner;
    // 2.00 at 3.6725 is 7.35; one dollar settled takes 3.67 and leaves 3.68, not the 3.67 of another conversion.
    let one = |method: &str| json!({ "amount": "1", "date": "2026-01-10", "method": method });
    u.post(&format!("{bill}/payments"), one("bank_transfer")).await;
    let buyer = json!({ "kind": "business", "name": "Bavaria", "legal_name": "Bavaria GmbH",
        "address": { "street": "Leopoldstr. 1", "city": "Munich", "region": "Bavaria", "country": "DE" } });
    let buyer = u.post(&p("customers"), buyer).await;
    let sale = json!({ "kind": "invoice", "customer_id": buyer["id"], "issue_date": "2026-01-05", "currency": "USD",
        "exchange_rate": "3.6725", "payment_means": "30", "transaction_flags": "00000001", "due_date": "2026-01-31",
        "lines": [{ "description": "Study", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "2", "tax_category": "Z" }] });
    let sale = id(&u.post(&p("invoices"), sale).await);
    u.post(&p(&format!("invoices/{sale}/issue")), json!({})).await;
    u.post(&p(&format!("invoices/{sale}/payments")), one("30")).await;
    // 1,050 due a month ago: 100 held back, the rest paid.
    let held = json!({ "date": day(-60), "supplier_name": "Fit-out Co", "description": "Partitions", "category": "other",
        "currency": "AED", "net_amount": "1050", "vat_amount": "0", "treatment": "out_of_scope", "due_date": day(-30) });
    let held = p(&format!("expenses/{}", id(&u.post(&p("expenses"), held).await)));
    u.post(&format!("{held}/retention"), json!({ "amount": "100" })).await;
    let rest = json!({ "amount": "950", "date": day(-30), "method": "bank_transfer" });
    u.post(&format!("{held}/payments"), rest).await;
    let seen = async |u: &mut User| {
        let dash = u.get(&p("dashboard")).await;
        for (shown, report) in [(&dash["receivable"], "aged-receivables"), (&dash["payable"]["total"], "aged-payables")]
        {
            assert_eq!(d(shown), d(&u.get(&p(&format!("ledger/reports/{report}"))).await["total"]), "{report}");
        }
        [&dash["receivable"], &dash["payable"]["total"], &dash["payable"]["overdue"], &dash["payable"]["due_soon"]]
            .map(d)
    };
    assert_eq!(seen(u).await, ["3.68", "3.68", "3.68", "0"].map(dec));
    u.post(&format!("{held}/retention/release"), json!({ "date": day(0) })).await;
    assert_eq!(seen(u).await, ["3.68", "103.68", "3.68", "100"].map(dec));
    // The purchase itself and the bills to pay give the same day.
    let bill = u.get(&held).await;
    assert_eq!((&bill["overdue"], d(&bill["open_balance"])), (&json!(false), dec("100")), "{bill}");
    let current = id(&u.post(&p("bank/accounts"), json!({ "name": "Current" })).await);
    let bills = u.get(&p(&format!("payment-batches/bills?account_id={current}"))).await;
    let bill = bills["bills"].as_array().unwrap().iter().find(|b| held.ends_with(b["id"].as_str().unwrap())).unwrap();
    assert_eq!((bill["due_date"].as_str(), &bill["overdue"]), (Some(day(0).as_str()), &json!(false)), "{bill}");
}

#[tokio::test]
async fn revalue_supplier_retention_until_released() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let bill = foreign_bill(&mut co, "EUR", "4", "10000").await;
    co.owner.post(&format!("{bill}/retention"), json!({"percent":"10"})).await;
    co.owner
        .post(&format!("{bill}/payments"), json!({"amount":"9000","date":"2026-01-10","method":"bank_transfer"}))
        .await;
    let before = tb(&mut co.owner, &co.base, "2026-01-30").await;
    assert_eq!((before.get("2010"), before.get("2000")), (dec("-4000"), dec("0")));
    co.owner.post(&co.p("ledger/fx-revaluations"), json!({"date":"2026-01-31","rates":{"EUR":"4.2"}})).await;
    let t = tb(&mut co.owner, &co.base, "2026-01-31").await;
    assert_eq!((t.get("2010"), t.get("7310")), (dec("-4200"), dec("200")));
    co.owner.post(&format!("{bill}/retention/release"), json!({"date":"2026-02-10"})).await;
    co.owner.post(&co.p("ledger/fx-revaluations"), json!({"date":"2026-02-28","rates":{"EUR":"4.1"}})).await;
    let t = tb(&mut co.owner, &co.base, "2026-02-28").await;
    assert_eq!((t.get("2010"), t.get("2000")), (dec("0"), dec("-4100")));
}

#[tokio::test]
async fn revalue_the_posted_balance_of_a_part_paid_bill() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let bill = foreign_bill(&mut co, "USD", "3.6725", "2").await;
    co.owner
        .post(&format!("{bill}/payments"), json!({"amount":"1","date":"2026-01-10","method":"bank_transfer"}))
        .await;
    assert_eq!(tb(&mut co.owner, &co.base, "2026-01-30").await.get("2000"), dec("-3.68"));
    co.owner.post(&co.p("ledger/fx-revaluations"), json!({"date":"2026-01-31","rates":{"USD":"3.7"}})).await;
    let t = tb(&mut co.owner, &co.base, "2026-01-31").await;
    assert_eq!((t.get("2000"), t.get("7310")), (dec("-3.70"), dec("0.02")));
    for (day, fx) in [("2026-01-30", "0.00"), ("2026-01-31", "0.02")] {
        let aged = co.owner.get(&co.p(&format!("ledger/reports/aged-payables?as_of={day}"))).await;
        assert_eq!(aged["total"], "3.68");
        assert_eq!(aged["reconciliation"]["revaluation"], fx);
        assert_eq!(aged["reconciliation"]["difference"], "0.00");
    }
}

#[tokio::test]
async fn closing_checks_coverage_of_a_completed_run() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    foreign_bill(&mut co, "USD", "3.6725", "100").await;
    co.owner.post(&co.p("ledger/fx-revaluations"), json!({"date":"2026-01-31","rates":{"USD":"3.7"}})).await;
    let missing = async |co: &mut Co| {
        let close = co.owner.get(&co.p("close/2026-01-31")).await;
        close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "fx_not_revalued").unwrap()["count"].clone()
    };
    assert_eq!(missing(&mut co).await, 0);
    foreign_bill(&mut co, "EUR", "4", "10000").await;
    assert_eq!(missing(&mut co).await, 1);
}

#[tokio::test]
async fn payments_report_counts_only_cash_at_its_received_rate() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    co.owner
        .post(
            &co.p("ledger/journals"),
            json!({"date":"2026-01-01","memo":"Opening balances","lines":[
        {"account":"1100","debit":"400"},{"account":"3000","credit":"400"}]}),
        )
        .await;
    co.owner.post(&co.p("opening-items/import"),json!({"cutover":"2026-01-01","kind":"invoices","vat":"none","rows":[
        {"number":"OLD-1","date":"2025-12-10","due_date":"2026-01-10","contact":"Gulf","currency":"EUR","rate":"4","total":"200","open":"100"}]})).await;
    let inv = id(&co.owner.get(&co.p("invoices")).await[0]);
    co.owner
        .post(
            &co.p(&format!("invoices/{inv}/payments")),
            json!({"amount":"100","date":"2026-01-04","method":"30","rate":"4.1"}),
        )
        .await;
    let t = tb(&mut co.owner, &co.base, "2026-01-31").await;
    assert_eq!(t.get("1010"), dec("410"));
    let out = co
        .owner
        .post(
            &co.p("custom-reports/preview"),
            json!({"name":"Receipts","source":"payments","columns":["date","amount_aed"],"filters":{"period":"all"}}),
        )
        .await;
    assert_eq!(out["rows"], json!([["2026-01-04", "410.00"]]));
}

#[tokio::test]
async fn forecast_uses_the_representatives_vat_return_with_customs_adjustments() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let (u, base) = (&mut co.owner, &co.base);
    let member =
        id(&u.post("/api/companies", json!({"profile":profile("Buyer LLC","","100765432100003")})).await["company"]);
    let other = format!("/api/companies/{member}");
    let first = today().replace_day(1).unwrap().to_string();
    for company in [base, &other] {
        u.put(
            &format!("{company}/tax-settings"),
            json!({"vat_period_months":1,"vat_first_period_start":first,"ct_year_end_month":12}),
        )
        .await;
    }
    let g = id(&u.post("/api/groups", json!({"name":"Trading","companies":[co.cid,member]})).await);
    u.put(
        &format!("/api/groups/{g}/vat-group"),
        json!({"trn":"100444444400003","representative":co.cid,"members":[
        {"company":co.cid,"joined":first},{"company":member,"joined":first}]}),
    )
    .await;
    let buyer = id(&u
        .post(
            &format!("{other}/customers"),
            json!({"kind":"business","name":"Logistics","legal_name":"Logistics LLC", "trn":"100999888700003",
        "address":{"street":"Khalifa St","city":"Dubai","emirate":"DXB","country":"AE"}}),
        )
        .await);
    let inv=id(&u.post(&format!("{other}/invoices"),json!({"kind":"invoice","customer_id":buyer,"issue_date":today().to_string(),"currency":"AED","payment_means":"30",
        "lines":[{"description":"Freight","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"100000","tax_category":"S"}]})).await);
    u.post(&format!("{other}/invoices/{inv}/issue"), json!({})).await;
    let filing = u
        .put(
            &format!("{base}/filings/vat/{first}"),
            json!({"box7":{"amount":"2000","vat":"100","reference":"101-1","note":"Import missing from customs data"}}),
        )
        .await;
    assert_eq!(d(&filing["vat"]["payable"]), dec("5100"));
    let mut tax = Vec::new();
    for company in [base, &other] {
        let f = u.get(&format!("{company}/ledger/reports/cash-forecast")).await;
        tax.push(
            f["flows"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["source"] == "tax")
                .map(|r| d(&r["amount"]))
                .sum::<rust_decimal::Decimal>(),
        );
    }
    assert_eq!(tax, [dec("-5100"), dec("0")]);
}

#[tokio::test]
async fn forecast_includes_recorded_future_cash_once_on_its_payment_date() {
    let Some(mut co) = Co::start("Huda", profile("Falcon Services LLC", "Falcon", "100123456700003")).await else {
        return;
    };
    let day = |n| (today() + time::Duration::days(n)).to_string();
    let (u, base) = (&mut co.owner, &co.base);
    let buyer = id(&u
        .post(
            &format!("{base}/customers"),
            json!({"kind":"business","name":"Logistics","legal_name":"Logistics LLC", "trn":"100999888700003",
        "address":{"street":"Khalifa St","city":"Dubai","emirate":"DXB","country":"AE"}}),
        )
        .await);
    let inv=id(&u.post(&format!("{base}/invoices"),json!({"kind":"invoice","customer_id":buyer,"issue_date":day(0),"currency":"EUR","exchange_rate":"4","payment_means":"30",
        "lines":[{"description":"Freight","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"100","tax_category":"S"}]})).await);
    u.post(&format!("{base}/invoices/{inv}/issue"), json!({})).await;
    u.post(
        &format!("{base}/invoices/{inv}/payments"),
        json!({"date":day(1),"amount":"105","method":"30","rate":"4.1"}),
    )
    .await;
    let bill=id(&u.post(&format!("{base}/expenses"),json!({"date":day(0),"supplier_name":"Cloud Co","description":"Hosting",
        "category":"software","currency":"AED","net_amount":"100","vat_amount":"0","treatment":"out_of_scope","due_date":day(14)})).await);
    u.post(&format!("{base}/expenses/{bill}/payments"), json!({"date":day(8),"amount":"70","method":"bank_transfer"}))
        .await;
    let f = u.get(&format!("{base}/ledger/reports/cash-forecast")).await;
    assert_eq!(d(&f["opening"]), dec("0"));
    let flows: Vec<_> = f["flows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["date"].as_str().unwrap().to_string(), d(&r["amount"])))
        .collect();
    assert_eq!(flows, [(day(1), dec("430.50")), (day(8), dec("-70")), (day(14), dec("-30"))]);
    assert_eq!(d(&f["periods"][2]["closing"]), dec("330.50"));
}

#[tokio::test]
async fn card_credit_sign() {
    let Some(mut co) =
        Co::start("Omar Haddad", profile("Falcon Trading LLC", "فالكون للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({"vat_period_months":1,"vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
    )
    .await;
    let a = u
        .post(&p("bank/accounts"), json!({"name":"Euro card","kind":"card","currency":"EUR","exchange_rate":"3.9"}))
        .await;
    let card = a["ledger_code"].as_str().unwrap();
    let buy = |amount: &str, credit: bool| {
        json!({"date":"2026-11-02","supplier_name":"Hotel","description":"Paris stay",
        "category":"travel","currency":"EUR","exchange_rate":"4","net_amount":amount,"vat_amount":"0","treatment":"out_of_scope","credit_note":credit})
    };
    let purchase = u.post(&p("expenses"), buy("1000", false)).await;
    let credit = u.post(&p("expenses"), buy("100", true)).await;
    u.post(
        &p(&format!("bank/accounts/{}/import", id(&a))),
        json!({"content":"Date,Description,Amount\n2026-11-03,Hotel,-900\n"}),
    )
    .await;
    let list = u.get(&p(&format!("bank/transactions?account_id={}", id(&a)))).await;
    u.post(
        &p(&format!("bank/transactions/{}/match", id(&list["items"][0]))),
        json!({"links":[{"kind":"expense","id":id(&purchase)},{"kind":"expense","id":id(&credit)}]}),
    )
    .await;
    let run = u.post(&p("ledger/fx-revaluations"), json!({"date":"2026-11-30","rates":{"EUR":"4.1"}})).await;
    assert_eq!(d(&run["effect"]["EUR"]), dec("-90"));
    let closed = check_books(u, &base, "2026-11-30", "net card credit", Expect::default()).await;
    assert_eq!(closed.get(card), dec("-3690"));
}
