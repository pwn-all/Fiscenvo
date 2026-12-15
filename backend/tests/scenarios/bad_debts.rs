//! Scenario: a services company writes off two customers' debts (Decree-Law Art. 64) and is later paid part of one.
//! After each phase both trial balances balance, 1100 equals the open invoices, and the VAT return of the month equals
//! what 2100 booked (with the FAF's own check): the relief in box 1b's adjustment column, the VAT due again in its VAT
//! column.

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn bad_debts_written_off_and_partly_recovered() {
    let Some(mut co) =
        Co::start("Huda Karim", profile("Falcon Services LLC", "فالكون للخدمات ذ.م.م", "100123456700003")).await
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
    let oasis = id(&u
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                    "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
        )
        .await);
    let sale = |date: &str, price: &str| {
        json!({ "kind": "invoice", "customer_id": oasis, "issue_date": date, "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1",
                "unit_code": "C62", "unit_price": price, "tax_category": "S" }] })
    };
    let mut issue = async |body| {
        let d = id(&u.post(&p("invoices"), body).await);
        u.post(&p(&format!("invoices/{d}/issue")), json!({})).await;
        d
    };

    // --- January: two invoices, one paid by half --------------------------------------------------------------------
    let a = issue(sale("2026-01-10", "10000")).await;
    let b = issue(sale("2026-01-12", "2000")).await;
    let u = &mut co.owner;
    u.post(&p(&format!("invoices/{b}/payments")), json!({ "date": "2026-01-30", "amount": "1050", "method": "30" }))
        .await;
    check_books(u, &base, "2026-01-31", "January", Expect::default()).await;
    check_vat(u, &base, "2026-01-01", "2026-01-31", "January").await;
    file_vat(u, &base, "2026-01-01", "FTA-JAN", "2026-02-20").await;
    u.post(
        &p("tax-account/entries"),
        json!({"entry":"payment","kind":"vat","amount":"600","on_date":"2026-02-20","period_start":"2026-01-01"}),
    )
    .await;

    // --- July: both debts written off after six months, the customer told first ---------------------------------
    let off = |date: &str, notified: &str| json!({ "date": date, "notified_on": notified, "reason": "Insolvent" });
    u.post(&p(&format!("invoices/{a}/write-offs")), off("2026-07-15", "2026-07-14")).await;
    u.post(&p(&format!("invoices/{b}/write-offs")), off("2026-07-20", "2026-07-20")).await;
    let t = check_books(u, &base, "2026-07-31", "July", Expect::default()).await;
    assert_eq!(t.get("6950"), dec("11000"), "July: bad debts take the net of what was written off");
    assert_eq!(t.get("1100"), Decimal::ZERO, "July: nothing is receivable any more");
    let july = check_vat(u, &base, "2026-07-01", "2026-07-31", "July").await;
    assert_eq!(vat_box(&july, "1b"), (dec("0"), dec("0"), dec("-550")), "July: 500 and 50 relieved in Dubai's box");

    // --- October: half of the first debt is paid after all -------------------------------------------------------
    u.post(&p(&format!("invoices/{a}/payments")), json!({ "date": "2026-10-05", "amount": "5250", "method": "30" }))
        .await;
    let t = check_books(u, &base, "2026-10-31", "October", Expect::default()).await;
    assert_eq!(t.get("6950"), dec("6000"), "October: the recovered 5,000 leaves bad debts");
    let october = check_vat(u, &base, "2026-10-01", "2026-10-31", "October").await;
    assert_eq!(vat_box(&october, "1b"), (dec("0"), dec("250"), dec("0")), "October: the VAT of the 5,250 is due again");
}

/// Retention withheld upfront (B151) and a bad debt: of 10,500 with 1,000 held back, the 9,500 owed is written off in
/// July (VAT 452.38 relieved). 1,000 paid in October while the retention is still held recovers 1,000 of it (VAT 47.62
/// due again): 1100 stays at what the customer owes, the retention waits in 1105.
#[tokio::test]
async fn a_payment_while_retention_is_held_recovers_the_bad_debt() {
    let Some(mut co) =
        Co::start("Huda Karim", profile("Falcon Contracting LLC", "فالكون للمقاولات ذ.م.م", "100123456700003")).await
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
    let oasis = id(&u
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                    "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
        )
        .await);
    let works = json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2026-01-10", "currency": "AED",
                        "payment_means": "30", "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "upfront" },
                        "lines": [{ "description": "Fit-out works", "item_type": "S", "quantity": "1", "unit_code": "LS",
                                    "unit_price": "10000", "tax_category": "S" }] });
    let a = id(&u.post(&p("invoices"), works).await);
    let issued = u.post(&p(&format!("invoices/{a}/issue")), json!({})).await;
    assert_eq!(d(&issued["totals"]["due"]), dec("9500"));
    check_books(u, &base, "2026-01-31", "January", Expect::default()).await;
    file_vat(u, &base, "2026-01-01", "FTA-JAN", "2026-02-20").await;
    // Relief needs the return's VAT paid (Decree-Law Art. 64(1)(a)): recorded in the FTA account.
    let paid = json!({ "entry": "payment", "kind": "vat", "amount": "500", "on_date": "2026-02-25", "period_start": "2026-01-01" });
    u.post(&p("tax-account/entries"), paid).await;

    let off = json!({ "date": "2026-07-15", "notified_on": "2026-07-14", "reason": "Insolvent" });
    u.post(&p(&format!("invoices/{a}/write-offs")), off).await;
    let t = check_books(u, &base, "2026-07-31", "July", Expect::default()).await;
    assert_eq!((t.get("1100"), t.get("1105"), t.get("6950")), (Decimal::ZERO, dec("1000"), dec("9047.62")));
    let july = check_vat(u, &base, "2026-07-01", "2026-07-31", "July").await;
    assert_eq!(vat_box(&july, "1b"), (dec("0"), dec("0"), dec("-452.38")), "July: the VAT of the 9,500 relieved");

    u.post(&p(&format!("invoices/{a}/payments")), json!({ "date": "2026-10-05", "amount": "1000", "method": "30" }))
        .await;
    let t = check_books(u, &base, "2026-10-31", "October", Expect::default()).await;
    assert_eq!((t.get("1100"), t.get("1105"), t.get("6950")), (Decimal::ZERO, dec("1000"), dec("8095.24")));
    let october = check_vat(u, &base, "2026-10-01", "2026-10-31", "October").await;
    assert_eq!(
        vat_box(&october, "1b"),
        (dec("0"), dec("47.62"), dec("0")),
        "October: the VAT of the 1,000 is due again"
    );
}

/// Retention released in parts around a bad debt (B151, Art. 64): of 10,500 with 1,000 held back, 500 released in June
/// makes 10,000 due, all written off in July; the other 500 is released in August. Taking June's release back would
/// leave July's write-off above the 9,500 owed then (and its VAT relief too high): refused while the write-off stands.
/// On a second invoice 9,000 is written off and 1,000 paid in September; taken back, June's release would make 500 of
/// that payment a recovery in September's filed return: refused too.
#[tokio::test]
async fn a_release_a_write_off_or_a_filed_recovery_rests_on_stays() {
    let Some(mut co) =
        Co::start("Huda Karim", profile("Falcon Contracting LLC", "فالكون للمقاولات ذ.م.م", "100123456700003")).await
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
    let oasis = id(&u
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                    "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
        )
        .await);
    let works = json!({ "kind": "invoice", "customer_id": oasis, "issue_date": "2026-01-10", "currency": "AED",
                        "payment_means": "30", "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "upfront" },
                        "lines": [{ "description": "Fit-out works", "item_type": "S", "quantity": "1", "unit_code": "LS",
                                    "unit_price": "10000", "tax_category": "S" }] });
    let mut issued = Vec::new();
    for _ in 0..2 {
        let x = id(&u.post(&p("invoices"), works.clone()).await);
        u.post(&p(&format!("invoices/{x}/issue")), json!({})).await;
        issued.push(x);
    }
    let (a, b) = (&issued[0], &issued[1]);
    file_vat(u, &base, "2026-01-01", "FTA-JAN", "2026-02-20").await;
    // Relief needs the return settled by the claim (Decree-Law Art. 64(1)(a)): its VAT paid on time.
    let account = u.get(&p("tax-account")).await;
    let owed = account["obligations"].as_array().unwrap().iter().find(|o| o["period_start"] == "2026-01-01").unwrap()
        ["outstanding"]
        .clone();
    let paid = json!({ "entry": "payment", "kind": "vat", "period_start": "2026-01-01", "on_date": "2026-02-25", "amount": owed });
    u.post(&p("tax-account/entries"), paid).await;
    let release = |x: &str, date: &str| {
        (format!("{base}/invoices/{x}/retention/release"), json!({ "amount": "500", "date": date }))
    };
    let off = |amount: &str| json!({ "date": "2026-07-15", "amount": amount, "notified_on": "2026-07-14", "reason": "Insolvent" });

    let (path, body) = release(a, "2026-06-01");
    let june = u.post(&path, body).await;
    assert_eq!(d(&june["totals"]["due"]), dec("10000"));
    let june_a = id(&june["retention_events"][0]);
    u.post(&p(&format!("invoices/{a}/write-offs")), off("10000")).await;
    let (path, body) = release(a, "2026-08-01");
    let august = u.post(&path, body).await;
    assert_eq!(d(&august["totals"]["due"]), dec("500"));
    let err = u.fails(StatusCode::CONFLICT, "DELETE", &p(&format!("invoices/{a}/retention/{june_a}")), None).await;
    assert_eq!(err["error"], "bad_debt_written_off", "{err}");
    check_books(u, &base, "2026-08-31", "August", Expect::default()).await;
    // August's release is no write-off's: it may go.
    let august_a = id(&august["retention_events"][1]);
    u.ok("DELETE", &p(&format!("invoices/{a}/retention/{august_a}")), None).await;

    let (path, body) = release(b, "2026-06-01");
    let june_b = id(&u.post(&path, body).await["retention_events"][0]);
    u.post(&p(&format!("invoices/{b}/write-offs")), off("9000")).await;
    u.post(&p(&format!("invoices/{b}/payments")), json!({ "date": "2026-09-10", "amount": "1000", "method": "30" }))
        .await;
    let (path, body) = release(b, "2026-10-01");
    u.post(&path, body).await;
    file_vat(u, &base, "2026-09-01", "FTA-SEP", "2026-10-20").await;
    let err = u.fails(StatusCode::CONFLICT, "DELETE", &p(&format!("invoices/{b}/retention/{june_b}")), None).await;
    assert_eq!(err["error"], "period_locked", "{err}");
}
