//! Scenario: a trading company's supplier month. Bills with lines of different VAT treatments and accounts (B001),
//! a supplier credit note applied to one bill and an advance to another, part payments by hand and by bank lines
//! (B006). After each phase both trial balances balance, 2000 equals the open bills and the VAT return equals what
//! the ledger booked in 1300 and 2100 (with the FAF's own check).

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

const TRN_GULF: &str = "100222333444003";
const TRN_NINGBO: &str = "100333444555003";

fn line(description: &str, net: &str, vat: &str, treatment: &str, extra: Value) -> Value {
    let mut l = json!({ "description": description, "category": "office", "net_amount": net, "vat_amount": vat,
                        "treatment": treatment });
    for (k, v) in extra.as_object().unwrap() {
        l[k] = v.clone();
    }
    l
}

fn document(supplier: &str, trn: Option<&str>, country: &str, number: &str, date: &str, extra: Value) -> Value {
    let mut e = json!({ "date": date, "supplier_name": supplier, "supplier_trn": trn, "supplier_country": country,
                        "document_number": number, "description": format!("{supplier} {number}"), "category": "office",
                        "currency": "AED", "net_amount": "0", "vat_amount": "0", "treatment": "standard",
                        "payment_method": "bank_transfer" });
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

#[tokio::test]
async fn purchase_recovery_uses_the_registration_on_its_tax_date() {
    let mut profile = profile("Falcon Trading LLC", "", "100123456700003");
    profile["vat_registered"] = json!(false);
    let Some(mut co) = Co::start("Owner", profile).await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let cal = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","vat_final_period_end":"2026-11-30","ct_year_end_month":12});
    u.put(&format!("{base}/tax-settings"), cal).await;
    let path = format!("{base}/expenses");
    let row = |number: &str, on: &str| {
        document(
            "Gulf",
            Some(TRN_GULF),
            "AE",
            number,
            on,
            json!({"category":"other","net_amount":"10000","vat_amount":"500"}),
        )
    };
    let late = u.post(&path, row("G1", "2026-11-20")).await;
    assert_eq!(d(&late["recoverable_percent"]), dec("100"));
    let close = u.get(&format!("{base}/close/2026-11-30")).await;
    let check = close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "input_vat_not_registered").unwrap();
    assert_eq!(check["count"], 0);
    let ret = check_vat(u, &base, "2026-10-01", "2026-11-30", "late bill").await;
    assert_eq!(vat_box(&ret, "9"), (dec("10000"), dec("500"), Decimal::ZERO));
    let after = u.post(&path, row("G2", "2026-12-05")).await;
    assert_eq!(d(&after["recoverable_percent"]), Decimal::ZERO);
    let tb = check_books(u, &base, "2026-12-31", "after deregistration", Expect::default()).await;
    assert_eq!(tb.get("1300"), dec("500"));
    assert_eq!(tb.get("7900"), dec("20500"));
}

/// Registered on 15 January 2026 with an assigned first period to 31 March.
fn first_period() -> Value {
    json!({"vat_period_months":3,"vat_first_period_start":"2026-01-15","vat_first_period_end":"2026-03-31","ct_year_end_month":12})
}

#[tokio::test]
async fn a_company_no_longer_registered_books_input_vat_as_cost() {
    let mut profile = profile("Falcon Trading LLC", "", "100123456700003");
    profile["vat_registered"] = json!(false);
    let Some(mut co) = Co::start("Owner", profile).await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    // Its last day of registration was never entered: the profile alone says it ended.
    u.put(&format!("{base}/tax-settings"), first_period()).await;
    let amounts = json!({"category":"other","net_amount":"10000","vat_amount":"500"});
    let bought = document("Gulf", Some(TRN_GULF), "AE", "G1", "2026-12-10", amounts);
    let e = u.post(&format!("{base}/expenses"), bought).await;
    assert_eq!(d(&e["recoverable_percent"]), Decimal::ZERO);
    let tb = check_books(u, &base, "2026-12-31", "no longer registered", Expect::default()).await;
    assert_eq!((tb.get("7900"), tb.get("1300")), (dec("10500"), Decimal::ZERO));
}

/// Input tax paid before registering (Decree-Law Art. 56) is claimed in the first return, by the purchase's VAT return
/// date: a larger share without it is refused.
#[tokio::test]
async fn tax_paid_before_registering_is_claimed_by_its_vat_return_date() {
    let Some(mut co) = Co::start("Owner", profile("Falcon Trading LLC", "", "100123456700003")).await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    u.put(&format!("{base}/tax-settings"), first_period()).await;
    let amounts = json!({"category":"other","net_amount":"1000","vat_amount":"50"});
    let bought = document("Gulf", Some(TRN_GULF), "AE", "G1", "2026-01-10", amounts);
    let mut e = u.post(&format!("{base}/expenses"), bought).await;
    assert_eq!(d(&e["recoverable_percent"]), Decimal::ZERO);
    let path = format!("{base}/expenses/{}", id(&e));
    e["recoverable_percent"] = json!("100");
    let (status, err) = u.call("PUT", &path, Some(e.clone())).await;
    let refused = (status, err["fields"]["recoverable_percent"].as_str());
    assert_eq!(refused, (StatusCode::UNPROCESSABLE_ENTITY, Some("vat_date_needed")), "{err}");
    // In lines, each line that asks for more says so.
    let mut lined = e.clone();
    lined["lines"] = json!([
        line("Desk", "600", "30", "standard", json!({"recoverable_percent":"0"})),
        line("Lamp", "400", "20", "standard", json!({"recoverable_percent":"100"}))
    ]);
    let (status, err) = u.call("PUT", &path, Some(lined)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"], json!({"lines.1.recoverable_percent":"vat_date_needed"}), "{err}");
    e["vat_date"] = json!("2026-01-15");
    let saved = u.put(&path, e).await;
    assert_eq!(d(&saved["recoverable_percent"]), dec("100"));
    let ret = check_vat(u, &base, "2026-01-15", "2026-03-31", "claimed on registering").await;
    assert_eq!(vat_box(&ret, "9"), (dec("1000"), dec("50"), Decimal::ZERO));
}

#[tokio::test]
async fn credit_cancels_the_taxable_part_of_an_unpaid_bill() {
    let Some(mut co) = Co::start("Owner", profile("Falcon Trading LLC", "", "100123456700003")).await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let now = today();
    let old = (now - time::Duration::days(240)).to_string();
    let day = now.to_string();
    let first = now.replace_day(1).unwrap();
    let last = first.replace_day(first.month().length(first.year())).unwrap();
    u.put(
        &format!("{base}/tax-settings"),
        json!({"vat_period_months":1,"vat_first_period_start":first.to_string(),"ct_year_end_month":12}),
    )
    .await;
    let path = format!("{base}/expenses");
    let bill = u
        .post(
            &path,
            document(
                "Gulf",
                Some(TRN_GULF),
                "AE",
                "G1",
                &old,
                json!({"due_date":old,
        "lines":[line("Work","1000","50","standard",json!({})),line("Transport","1050","0","zero",json!({}))]}),
            ),
        )
        .await;
    let note = u
        .post(
            &path,
            document(
                "Gulf",
                Some(TRN_GULF),
                "AE",
                "CN1",
                &day,
                json!({"due_date":day,
        "credit_note":true,"original_document":"G1","net_amount":"1000","vat_amount":"50"}),
            ),
        )
        .await;
    let applied = u.post(&format!("{path}/{}/apply-credit", id(&bill)), json!({"credit_note_id":id(&note)})).await;
    assert_eq!(d(&applied["open_balance"]), dec("1050"));
    let tb = check_books(u, &base, &day, "only zero-rated outstanding", Expect::default()).await;
    assert_eq!(tb.get("1310"), Decimal::ZERO);
    assert_eq!(tb.get("1300"), Decimal::ZERO);
    let ret = check_vat(u, &base, &first.to_string(), &last.to_string(), "credited").await;
    assert_eq!(vat_box(&ret, "9"), (dec("-1000"), dec("-50"), dec("50")));
}

async fn opening_bill(u: &mut User, base: &str, cut: &str) -> Value {
    u.post(
        &format!("{base}/ledger/journals"),
        json!({"date":cut,"memo":"Opening balances",
            "lines":[{"account":"3000","debit":"1000","credit":"0"},{"account":"2000","debit":"0","credit":"1000"}]
        }),
    )
    .await;
    let result = u
        .post(
            &format!("{base}/opening-items/import"),
            json!({"cutover":cut,"kind":"bills","vat":"none",
                "rows":[{"number":"G-10","date":cut,"due_date":cut,"contact":"Gulf","trn":TRN_GULF,"open":"1000"}]
            }),
        )
        .await;
    assert_eq!(result["checks"]["matches"], true);
    u.get(&format!("{base}/expenses")).await[0].clone()
}

#[tokio::test]
async fn an_opening_bill_keeps_its_principal_and_payments() {
    let Some(mut co) = Co::start("Owner", profile("Falcon Trading LLC", "", "100123456700003")).await else { return };
    let u = &mut co.owner;
    let day = today().to_string();
    let mut bill = opening_bill(u, &co.base, &(today() - time::Duration::days(1)).to_string()).await;
    let path = format!("{}/expenses/{}", co.base, id(&bill));
    // Notes and settlement terms remain editable.
    bill["notes"] = json!("Pay in full");
    bill["due_date"] = json!(day);
    let mut edit = u.put(&path, bill).await;
    assert_eq!(edit["notes"], "Pay in full");
    edit["net_amount"] = json!("1300");
    let changed = u.call("PUT", &path, Some(edit)).await;
    u.post(&format!("{path}/payments"), json!({"date":day,"amount":"1000","method":"cash"})).await;
    let removed = u.call("DELETE", &path, None).await;
    assert_eq!((changed.0, removed.0), (StatusCode::CONFLICT, StatusCode::CONFLICT));
    assert_eq!(changed.1["error"], "opening_balance");
    assert_eq!(removed.1["error"], "opening_balance");
    let tb = check_books(u, &co.base, &day, "settled opening payable", Expect::default()).await;
    assert_eq!(tb.get("2000"), Decimal::ZERO);
    let paid = u.get(&format!("{}/expenses", co.base)).await[0].clone();
    assert_eq!(d(&paid["open_balance"]), Decimal::ZERO);
    assert_eq!(paid["payments"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn an_imported_credit_cannot_clear_a_bill_on_cutover() {
    let Some(mut co) = Co::start("Owner", profile("Falcon Trading LLC", "", "100123456700003")).await else { return };
    let u = &mut co.owner;
    let day = today().to_string();
    let base = &co.base;
    u.post(
        &format!("{base}/ledger/journals"),
        json!({"date":day,"memo":"Opening supplier credit",
            "lines":[{"account":"2000","debit":"1000","credit":"0"},{"account":"3000","debit":"0","credit":"1000"}]
        }),
    )
    .await;
    let result = u
        .post(
            &format!("{base}/opening-items/import"),
            json!({"cutover":day,"kind":"bills","vat":"none",
                "rows":[{"number":"G-CR","date":day,"contact":"Gulf","trn":TRN_GULF,"credit":true,"open":"1000"}]
            }),
        )
        .await;
    assert_eq!(result["checks"]["matches"], true);
    let path = format!("{base}/expenses");
    let credit = u.get(&path).await[0].clone();
    let bill = u
        .post(
            &path,
            document(
                "Gulf",
                Some(TRN_GULF),
                "AE",
                "G-11",
                &day,
                json!({"net_amount":"1000","treatment":"out_of_scope","due_date":day}),
            ),
        )
        .await;
    let (status, r) = u
        .call("POST", &format!("{path}/{}/apply-credit", id(&bill)), Some(json!({"credit_note_id":id(&credit)})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r["fields"]["date"], "before_cutover");
    for doc in u.get(&path).await.as_array().unwrap() {
        assert_eq!(d(&doc["open_balance"]), dec("1000"));
    }
    let tb = check_books(u, base, &day, "unapplied opening credit", Expect::default()).await;
    assert_eq!(tb.get("2000"), Decimal::ZERO);
}

#[tokio::test]
async fn an_advance_settles_an_opening_bill_only_after_cutover() {
    let day = today().to_string();
    for (cut, allowed) in [(today(), false), (today() - time::Duration::days(1), true)] {
        let Some(mut co) = Co::start("Owner", profile("Falcon Trading LLC", "", "100123456700003")).await else {
            return;
        };
        let u = &mut co.owner;
        let bill = opening_bill(u, &co.base, &cut.to_string()).await;
        let path = format!("{}/expenses", co.base);
        let advance = u
            .post(
                &path,
                document(
                    "Gulf",
                    Some(TRN_GULF),
                    "AE",
                    "A-10",
                    &day,
                    json!({"category":"supplier_advance", "treatment":"out_of_scope","net_amount":"1000"}),
                ),
            )
            .await;
        let apply = format!("{path}/{}/apply-credit", id(&bill));
        let (status, r) = u.call("POST", &apply, Some(json!({"credit_note_id":id(&advance)}))).await;
        if allowed {
            assert!(status.is_success(), "{r}");
        } else {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(r["fields"]["date"], "before_cutover");
        }
        let open = if allowed { Decimal::ZERO } else { dec("1000") };
        let tb = check_books(u, &co.base, &day, "advance against opening payable", Expect::default()).await;
        assert_eq!((tb.get("1450"), tb.get("2000")), (open, -open));
        for doc in u.get(&path).await.as_array().unwrap() {
            assert_eq!(d(&doc["open_balance"]), open);
        }
    }
}

#[tokio::test]
async fn an_opening_bill_cannot_be_set_off_by_a_batch_on_cutover() {
    let Some(mut co) = Co::start("Owner", profile("Falcon Trading LLC", "", "100123456700003")).await else { return };
    let u = &mut co.owner;
    let base = &co.base;
    let day = today().to_string();
    u.post(&format!("{base}/suppliers"), json!({"name":"Gulf","trn":TRN_GULF, "iban":"AE750350000000123456789"})).await;
    let bill = opening_bill(u, base, &day).await;
    u.post(
        &format!("{base}/expenses"),
        document(
            "Gulf",
            Some(TRN_GULF),
            "AE",
            "G-C1",
            &day,
            json!({"credit_note":true,"net_amount":"1000","treatment":"out_of_scope","due_date":day}),
        ),
    )
    .await;
    let bank =
        u.post(&format!("{base}/bank/accounts"), json!({"name":"Current","iban":"AE950210000000693123456"})).await;
    let path = format!("{base}/payment-batches");
    let batch = u.post(&path, json!({"account_id":id(&bank),"expense_ids":[id(&bill)]})).await;
    assert_eq!(d(&batch["total"]), Decimal::ZERO);
    let (status, r) = u.call("POST", &format!("{path}/{}/mark-sent", id(&batch)), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r["fields"]["date"], "before_cutover");
    for doc in u.get(&format!("{base}/expenses")).await.as_array().unwrap() {
        assert_eq!(d(&doc["open_balance"]), dec("1000"));
    }
}

#[tokio::test]
async fn supplier_month_with_lines_and_part_payments() {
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
    u.post(&p("ledger/accounts"), json!({ "code": "6450", "name": "Insurance", "type": "expense" })).await;
    let bank = id(&u.post(&p("bank/accounts"), json!({ "name": "ENBD Current" })).await);

    // --- November: bills, a credit note and an advance ---------------------------------------------------------
    // Gulf: stock standard rated and its transit insurance exempt (on 6450), due at the end of December.
    let b1 = u
        .post(
            &p("expenses"),
            document(
                "Gulf Supplies LLC",
                Some(TRN_GULF),
                "AE",
                "GS-41",
                "2026-11-05",
                json!({ "due_date": "2026-12-31", "lines": [
                line("Shelving", "10000", "500", "standard", json!({})),
                line("Transit insurance", "2000", "0", "exempt", json!({ "account": "6450" }))] }),
            ),
        )
        .await;
    assert_eq!(d(&b1["open_balance"]), dec("12500"));
    // A German consultant: services under the reverse charge, samples zero rated.
    let b2 = u
        .post(
            &p("expenses"),
            document(
                "Berlin Consulting GmbH",
                None,
                "DE",
                "BC-7",
                "2026-11-12",
                json!({ "due_date": "2026-12-15", "lines": [
                line("Market study", "4000", "200", "reverse_charge", json!({})),
                line("Samples", "1000", "0", "zero", json!({}))] }),
            ),
        )
        .await;
    assert_eq!(d(&b2["open_balance"]), dec("5000"), "the reverse-charge VAT is owed to the FTA");
    // Gulf credits 1,000 + VAT of the shelving (damaged), received on the 28th.
    let credit = u
        .post(
            &p("expenses"),
            document("Gulf Supplies LLC", Some(TRN_GULF), "AE", "GS-CN-3", "2026-11-26",
                     json!({ "credit_note": true, "original_document": "GS-41", "received_on": "2026-11-28", "due_date": "2026-11-28",
                             "net_amount": "1000", "vat_amount": "50" })),
        )
        .await;
    // Ningbo is paid 3,000 ahead of its bill, then bills 5,000 + VAT.
    let advance = u
        .post(
            &p("expenses"),
            document(
                "Ningbo Trading FZE",
                Some(TRN_NINGBO),
                "AE",
                "ADV-1",
                "2026-11-10",
                json!({ "category": "supplier_advance", "treatment": "out_of_scope", "net_amount": "3000" }),
            ),
        )
        .await;
    let b4 = u
        .post(
            &p("expenses"),
            document(
                "Ningbo Trading FZE",
                Some(TRN_NINGBO),
                "AE",
                "NT-88",
                "2026-11-20",
                json!({ "due_date": "2026-12-20", "net_amount": "5000", "vat_amount": "250" }),
            ),
        )
        .await;
    let t = check_books(u, &base, "2026-11-30", "November bills", Expect::default()).await;
    assert_eq!((t.get("6100"), t.get("6450"), t.get("1450")), (Decimal::ZERO, dec("2000"), dec("3000")));
    assert_eq!(
        t.get("2000"),
        -(dec("12500") + dec("5000") + dec("5250") - dec("1050")),
        "the bills less the open credit"
    );
    let f = check_vat(u, &base, "2026-11-01", "2026-11-30", "November").await;
    // Box 9: 10,000 + 5,000 less the 1,000 credit; the exempt and zero-rated lines in none; boxes 3 and 10 the study.
    assert_eq!((vat_box(&f, "9").0, vat_box(&f, "9").1), (dec("14000"), dec("700")));
    assert_eq!((vat_box(&f, "3").0, vat_box(&f, "3").1, vat_box(&f, "10").1), (dec("4000"), dec("200"), dec("200")));

    // --- December: credit and advance applied, part paid by hand, the rest by the bank ---------------------------
    let b1 = u.post(&p(&format!("expenses/{}/apply-credit", id(&b1))), json!({ "credit_note_id": id(&credit) })).await;
    assert_eq!(d(&b1["open_balance"]), dec("11450"));
    let b4 = u.post(&p(&format!("expenses/{}/apply-credit", id(&b4))), json!({ "credit_note_id": id(&advance) })).await;
    assert_eq!(d(&b4["open_balance"]), dec("2250"));
    let b2 = u
        .post(
            &p(&format!("expenses/{}/payments", id(&b2))),
            json!({ "date": "2026-12-01", "amount": "2000", "method": "cheque", "reference": "CHQ 117" }),
        )
        .await;
    assert_eq!(d(&b2["open_balance"]), dec("3000"));
    check_books(u, &base, "2026-12-02", "credit, advance and a cheque", Expect::default()).await;
    let statement = "Date,Description,Amount\n05/12/2026,GULF SUPPLIES GS-41,-11450.00\n06/12/2026,BERLIN CONSULTING,-3000.00\n\
                     07/12/2026,NINGBO NT-88,-2250.00\n";
    u.post(&p(&format!("bank/accounts/{bank}/import")), json!({ "content": statement, "filename": "dec.csv" })).await;
    let lines = u.get(&p(&format!("bank/transactions?account_id={bank}"))).await;
    for (amount, bill) in [("-11450.00", &b1), ("-3000.00", &b2), ("-2250.00", &b4)] {
        let l = lines["items"].as_array().unwrap().iter().find(|l| l["amount"] == amount).unwrap().clone();
        u.post(
            &p(&format!("bank/transactions/{}/match", id(&l))),
            json!({ "links": [{ "kind": "expense", "id": id(bill) }] }),
        )
        .await;
        let e = u.get(&p(&format!("expenses/{}", id(bill)))).await;
        assert_eq!(d(&e["open_balance"]), Decimal::ZERO, "{e}");
    }
    // Applying the advance books on the day it is applied (`apply-credit`: today), so read the books from then on.
    let as_of = fiscenvo::invoices::today().max(time::macros::date!(2026 - 12 - 14)).to_string();
    let t = check_books(u, &base, &as_of, "all paid", Expect::default()).await;
    assert_eq!((t.get("2000"), t.get("1450")), (Decimal::ZERO, Decimal::ZERO), "nothing owed, the advance used up");
    assert_eq!(t.get("1010"), -(dec("3000") + dec("2000") + dec("11450") + dec("3000") + dec("2250")));
    // December books no VAT: payments move money only.
    let f = check_vat(u, &base, "2026-12-01", "2026-12-14", "December").await;
    assert_eq!((vat_box(&f, "12").1, vat_box(&f, "13").1), (Decimal::ZERO, Decimal::ZERO));
}

/// Scenario B040/B041: a trading company's bills unpaid for months and a purchase paid in cash above AED 100,000. The
/// unpaid bill gives its input tax back in the return holding the first day after six months past its due date and
/// recovers it in the month it is paid (Executive Regulation Art. 54(2)); a supplier's bad-debt notice gives it back
/// from its day, once (Decree-Law Art. 64(2)); the cash purchase never recovers it (Art. 54(3); MD 256/2026). After each
/// phase both trial balances balance, 2000 equals the open bills, 1310 holds what is taken back, and each VAT return
/// equals what 1300 and 2100 booked, with the FAF's own check.
#[tokio::test]
async fn bills_left_unpaid_and_cash_above_the_limit() {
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
        json!({ "vat_period_months": 1, "vat_first_period_start": "2027-01-01", "ct_year_end_month": 12 }),
    )
    .await;
    let bill = |n: &str, date: &str, net: &str, vat: &str, due: &str| {
        let mut e = document("Gulf Supplies LLC", Some(TRN_GULF), "AE", n, date, json!({ "due_date": due }));
        (e["net_amount"], e["vat_amount"], e["payment_method"]) = (json!(net), json!(vat), Value::Null);
        e
    };
    // --- January: two bills to pay later and a cash purchase of 120,000 ------------------------------------------
    let a = id(&u.post(&p("expenses"), bill("GS-1", "2027-01-10", "10000", "500", "2027-01-31")).await);
    let b = id(&u.post(&p("expenses"), bill("GS-2", "2027-01-20", "2000", "100", "2027-02-28")).await);
    let mut cash = document("Souk Metals", None, "AE", "SM-1", "2027-01-15", json!({ "payment_method": "cash" }));
    (cash["net_amount"], cash["vat_amount"]) = (json!("120000"), json!("6000"));
    let cash = u.post(&p("expenses"), cash).await;
    assert_eq!(
        (cash["cash_blocked"].as_bool(), d(&cash["totals"]["recoverable_vat_aed"])),
        (Some(true), Decimal::ZERO)
    );
    let t = check_books(u, &base, "2027-01-31", "January", Expect::default()).await;
    assert_eq!(t.get("7000"), dec("138000"), "10,000 + 2,000 + 120,000 and its 6,000 of VAT");
    let f = check_vat(u, &base, "2027-01-01", "2027-01-31", "January").await;
    assert_eq!(vat_box(&f, "9"), (dec("12000"), dec("600"), Decimal::ZERO));

    // A residual bill recovers 25 of its 50 in February. Its own percentage follows it
    // through the September reduction and October payment (Art. 54(2), VATP017).
    u.put(&p("tax-settings/recovery"), json!({ "exempt_supplies": true })).await;
    for usage in ["taxable", "exempt"] {
        let mut e = document(
            "Gulf Supplies LLC",
            Some(TRN_GULF),
            "AE",
            usage,
            "2027-02-01",
            json!({ "net_amount": "1000", "vat_amount": "50" }),
        );
        e["attribution"] = json!(usage);
        u.post(&p("expenses"), e).await;
    }
    let mut residual = bill("GS-3", "2027-02-02", "1000", "50", "2027-03-01");
    residual["attribution"] = json!("residual");
    let c = id(&u.post(&p("expenses"), residual).await);
    // A residual bill of 120,000 to be paid in cash recovers none of its 6,000 in February (Art. 54(3)).
    let mut in_cash = bill("GS-4", "2027-02-03", "120000", "6000", "2027-03-31");
    (in_cash["attribution"], in_cash["intended_payment_method"]) = (json!("residual"), json!("cash"));
    let cash_bill = id(&u.post(&p("expenses"), in_cash).await);
    let feb = check_vat(u, &base, "2027-02-01", "2027-02-28", "February").await;
    assert_eq!(vat_box(&feb, "9").1, dec("75"));
    let cash = tb_basis(u, &base, "2027-02-28", "cash").await;
    assert_eq!((cash.get("7260"), cash.get("1300")), (Decimal::ZERO, dec("50")), "GS-3 is unpaid");

    // --- August: the six months of GS-1 ended on 31 July; Gulf writes GS-2 off on 5 August ------------------------
    let notice = json!({ "date": "2027-08-05", "amount": "2100" });
    u.post(&p(&format!("expenses/{b}/bad-debt-notice")), notice).await;
    let t = check_books(u, &base, "2027-08-31", "August", Expect::default()).await;
    assert_eq!(t.get("1310"), dec("600"), "both bills' input tax is suspended");
    let f = check_vat(u, &base, "2027-08-01", "2027-08-31", "August").await;
    assert_eq!(vat_box(&f, "9").2, dec("-600"), "GS-1 on 1 August, GS-2 on 5 August; its own six months add nothing");

    let sept = check_vat(u, &base, "2027-09-01", "2027-09-30", "September").await;
    assert_eq!(vat_box(&sept, "9").2, dec("-25"));
    // October. Bank transfers and a loan disbursed directly to the supplier all restore input VAT.
    // GS-4 paid by bank: February's 50% of its 6,000 is recovered on the day.
    for (bill, amount, day) in [
        (&a, "10500", "2027-10-12"),
        (&c, "525", "2027-10-20"),
        (&c, "525", "2027-10-21"),
        (&cash_bill, "126000", "2027-10-22"),
    ] {
        let pay = json!({ "date": day, "amount": amount, "method": "bank_transfer", "reference": "TT" });
        u.post(&p(&format!("expenses/{bill}/payments")), pay).await;
    }
    let loan = u
        .post(
            &p("bank/facilities"),
            json!({
                "kind": "loan", "name": "Supplier loan", "bank": "ADCB", "amount": "2100",
                "start": "2027-10-20", "expiry": "2028-01-20", "loan": { "method": "bullet", "rate": "0" }
            }),
        )
        .await;
    u.post(
        &p(&format!("bank/facilities/{}/events", id(&loan))),
        json!({ "kind": "bill_paid", "date": "2027-10-20", "amount": "2100", "expense_id": b }),
    )
    .await;
    let t = check_books(u, &base, "2027-10-31", "October", Expect::default()).await;
    for (day, lost) in [("2027-10-19", "0"), ("2027-10-20", "12.5"), ("2027-10-21", "25")] {
        assert_eq!(tb_basis(u, &base, day, "cash").await.get("7260"), dec(lost), "{day}");
    }
    assert_eq!((t.get("1310"), t.get("2000"), t.get("2610")), (Decimal::ZERO, Decimal::ZERO, dec("-2100")));
    let f = check_vat(u, &base, "2027-10-01", "2027-10-31", "October").await;
    assert_eq!(vat_box(&f, "9").2, dec("3625"));
}

#[tokio::test]
async fn bank_settlement_releases_only_the_tax_of_each_eligible_line() {
    let Some(mut co) =
        Co::start("Omar Haddad", profile("Falcon Events LLC", "فالكون للفعاليات ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({ "vat_period_months": 1, "vat_first_period_start": "2027-01-01", "ct_year_end_month": 12 }),
    )
    .await;
    // The first two lines share a ledger account but have different CT treatment.
    let bill = document(
        "Gulf Supplies LLC",
        Some(TRN_GULF),
        "AE",
        "GS-13",
        "2027-01-02",
        json!({
            "due_date": "2027-01-31", "payment_method": null, "intended_payment_method": "cash",
            "lines": [
                line("Client lunch", "10000", "500", "standard", json!({"category":"entertainment","recoverable_percent":"0"})),
                line("Exhibition", "50000", "2500", "standard", json!({"account":"6500","recoverable_percent":"100","deductibility":"normal"})),
                line("Rent", "70000", "3500", "standard", json!({"category":"rent","recoverable_percent":"100"}))
            ]
        }),
    );
    let bill = id(&u.post(&p("expenses"), bill).await);
    let jan = check_vat(u, &base, "2027-01-01", "2027-01-31", "January").await;
    assert_eq!(vat_box(&jan, "9").1, Decimal::ZERO);
    let t = check_books(u, &base, "2027-01-31", "January", Expect::default()).await;
    assert_eq!((t.get("6500"), t.get("6100")), (dec("63000"), dec("73500")));

    let pay = json!({ "date": "2027-02-01", "amount": "136500", "method": "bank_transfer" });
    u.post(&p(&format!("expenses/{bill}/payments")), pay).await;
    let feb = check_vat(u, &base, "2027-02-01", "2027-02-28", "February").await;
    assert_eq!(vat_box(&feb, "9").2, dec("6000"));
    let t = check_books(u, &base, "2027-02-28", "February", Expect::default()).await;
    assert_eq!((t.get("6500"), t.get("6100")), (dec("60500"), dec("70000")));
    let ct = u.get(&p("filings/ct/2027-01-01")).await;
    assert_eq!(d(&ct["ct"]["add_backs"]["client_entertainment_addback"]), dec("5250"));
}
