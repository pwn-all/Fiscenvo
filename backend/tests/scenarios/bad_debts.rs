//! Scenario: a services company writes off two customers' debts (Decree-Law Art. 64) and is later paid part of one.
//! After each phase both trial balances balance, 1100 equals the open invoices, and the VAT return of the month equals
//! what 2100 booked (with the FAF's own check): the relief in box 1b's adjustment column, the VAT due again in its VAT
//! column.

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
