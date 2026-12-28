//! Bank facilities (B082-B084): a term loan with its schedule, interest accrued and instalments split from the bank;
//! a letter of credit with its margin and charges, settled into a trust receipt that accrues and is repaid; guarantees
//! issued (margin, commission, extension, release, invocation) and received (memo only); the commitments report.
//! `DATABASE_URL_TEST=postgres://… cargo test --test facilities` (skipped when unset).

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

async fn setup(who: &str) -> Option<(Router, sqlx::PgPool, Browser, String, String)> {
    setup_ai(who, None).await
}

/// `setup`, with the assistant's model at `ai` when given.
async fn setup_ai(who: &str, ai: Option<String>) -> Option<(Router, sqlx::PgPool, Browser, String, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    if let Some(ai) = ai {
        cfg.ai_anthropic_url = ai;
    }
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("{who}-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let acc = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE070331234567890123456" })),
        )
        .await;
    Some((app, db, ceo, base, acc["id"].as_str().unwrap().to_string()))
}

fn dec(s: &str) -> rust_decimal::Decimal {
    s.parse().unwrap()
}

/// The debit-less-credit balance of `code` in the accrual trial balance at `as_of`.
async fn balance(b: &mut Browser, base: &str, as_of: &str, code: &str) -> rust_decimal::Decimal {
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
    let d = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    tb["rows"].as_array().unwrap().iter().filter(|r| r["code"] == code).map(|r| d(&r["debit"]) - d(&r["credit"])).sum()
}

/// Imports `csv` (`Date;Description;Reference;Debit;Credit`); the account's lines by reference.
async fn statement(b: &mut Browser, base: &str, acc: &str, csv: &str) -> std::collections::HashMap<String, String> {
    let content = format!("Date;Description;Reference;Debit;Credit\n{csv}");
    b.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(json!({ "content": content }))).await;
    let list = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}&limit=500"), None).await;
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["reference"].as_str().unwrap().to_string(), t["id"].as_str().unwrap().to_string()))
        .collect()
}

/// Matches line `tx` to facility `f` as `part`, after checking the suggestions offer exactly that.
async fn take(b: &mut Browser, base: &str, tx: &str, f: &Value, part: &str) -> Value {
    let s = b.ok("GET", &format!("{base}/bank/transactions/{tx}/suggestions"), None).await;
    assert!(
        s.as_array().unwrap().iter().any(|c| c["kind"] == "facility" && c["id"] == f["id"] && c["part"] == part),
        "{part}: {s}"
    );
    let links = json!([{ "kind": "facility", "id": f["id"], "part": part }]);
    b.ok("POST", &format!("{base}/bank/transactions/{tx}/match"), Some(json!({ "links": links }))).await
}

#[tokio::test]
async fn loan_repayments_are_matched_in_date_order() {
    let Some((_, _, mut b, base, acc)) = setup("loan-order").await else { return };
    let bank = format!("{base}/bank");
    let terms = json!({"method":"equal","every":1,"day_count":"30/360","rate":"10"});
    let loan = b
        .ok(
            "POST",
            &format!("{bank}/facilities"),
            Some(json!({"kind":"loan","name":"Equipment","bank":"ADCB","account_id":acc,
        "amount":"12000","start":"2026-01-01","expiry":"2026-03-01","loan":terms})),
        )
        .await;
    let lines = statement(
        &mut b,
        &base,
        &acc,
        "01/01/2026;Loan;D;;12000.00\n01/02/2026;First;I;6100.00;\n01/03/2026;Last;J;6050.00;\n",
    )
    .await;
    let path = |r: &str, op: &str| format!("{bank}/transactions/{}/{op}", lines[r]);
    let link = |part: &str| json!({"links":[{"kind":"facility","id":loan["id"],"part":part}]});
    b.ok("POST", &path("D", "match"), Some(link("drawdown"))).await;
    // Not the instalment the schedule asks next (6,100): matched with the bank's interest.
    let early = json!({"links":[{"kind":"facility","id":loan["id"],"part":"instalment","interest":"50"}]});
    b.ok("POST", &path("J", "match"), Some(early)).await;
    let (s, err) = b.call("POST", &path("I", "match"), Some(link("instalment"))).await;
    assert_eq!((s, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("repayment_order")));
    b.ok("POST", &path("J", "reset"), None).await;
    for r in ["I", "J"] {
        b.ok("POST", &path(r, "match"), Some(link("instalment"))).await;
    }
    assert_eq!(balance(&mut b, &base, "2026-03-31", "7150").await, dec("150"));
    assert_eq!(balance(&mut b, &base, "2026-03-31", "2620").await, dec("0"));
    assert_eq!(balance(&mut b, &base, "2026-03-31", "2610").await, dec("0"));
}

/// A loan of 12,000 repaid 1,000 a month. The next instalment entered ahead takes the place of the planned one; a payment
/// of 30,000 by hand and a dividend of 20,000 by journal, both dated ahead, leave the forecast that much lower; a second
/// instalment by journal takes the place of the plan too.
#[tokio::test]
async fn the_forecast_holds_what_is_entered_for_a_coming_day_once() {
    let Some((_, _, mut b, base, acc)) = setup("ahead").await else { return };
    let today = fiscenvo::invoices::today();
    let on = |days: i64| (today + time::Duration::days(days)).to_string();
    let entries = format!("{base}/bank/accounts/{acc}/entries");
    let journal = |date: &str, account: &str, amount: &str| json!({ "date": date, "memo": "Journal", "lines": [{ "account": account, "debit": amount }, { "account": "1010", "credit": amount }] });
    let capital = json!({ "date": on(0), "memo": "Capital", "lines": [{ "account": "1010", "debit": "100000" }, { "account": "3000", "credit": "100000" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(capital)).await;
    let loan = b
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Van", "bank": "ADCB", "account_id": acc, "amount": "12000", "start": on(0),
                         "expiry": fiscenvo::expenses::add_months(today, 12).to_string(),
                         "loan": { "rate": "0", "method": "equal", "every": 1, "day_count": "30/360" } })),
        )
        .await;
    let part = |date: &str, amount: &str, part: &str| json!({ "date": date, "amount": amount, "description": "Loan", "facility": { "kind": "facility", "id": loan["id"], "part": part } });
    b.ok("POST", &entries, Some(part(&on(0), "12000", "drawdown"))).await;
    let forecast = async |b: &mut Browser| {
        let f = b.ok("GET", &format!("{base}/ledger/reports/cash-forecast?weeks=13"), None).await;
        let last = f["periods"].as_array().unwrap().last().unwrap()["closing"].as_str().unwrap().parse().unwrap();
        let of = |source: &str| {
            f["flows"].as_array().unwrap().iter().filter(|x| x["source"] == source).cloned().collect::<Vec<Value>>()
        };
        (last, of("loan"), of("booked"))
    };
    let (start, planned, booked): (rust_decimal::Decimal, _, _) = forecast(&mut b).await;
    assert_eq!(start, dec("112000") - dec("1000") * rust_decimal::Decimal::from(planned.len()));
    assert!(planned.len() >= 2 && booked.is_empty(), "{planned:?}");
    let next = planned[0]["date"].as_str().unwrap();
    b.ok("POST", &entries, Some(part(next, "-1000", "instalment"))).await;
    let (last, left, booked) = forecast(&mut b).await;
    assert_eq!((last, left.len(), booked.len()), (start, planned.len() - 1, 1));
    assert_eq!(booked[0]["date"], next);
    let second = journal(planned[1]["date"].as_str().unwrap(), "2610", "1000");
    b.ok("POST", &format!("{base}/ledger/journals"), Some(second)).await;
    let (last, left, _) = forecast(&mut b).await;
    assert_eq!((last, left.len()), (start, planned.len() - 2));
    let deposit = json!({ "date": on(18), "amount": "-30000", "description": "Rent deposit", "account": "7000" });
    b.ok("POST", &entries, Some(deposit)).await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(&on(23), "3200", "20000"))).await;
    assert_eq!(forecast(&mut b).await.0, start - dec("50000"));
}

#[tokio::test]
async fn a_trust_receipt_only_finances_what_the_credit_presented() {
    let Some((_, _, mut b, base, acc)) = setup("trust-limit").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let credit = b
        .ok(
            "POST",
            &facilities,
            Some(json!({"kind":"lc","name":"Import","bank":"ADCB","account_id":acc,
        "currency":"USD","rate":"3.6725","amount":"10000","start":"2026-01-01","expiry":"2026-06-30"})),
        )
        .await;
    let events = format!("{facilities}/{}/events", credit["id"].as_str().unwrap());
    let bill = |currency: &str, rate: &str| {
        json!({"date":"2026-01-02","supplier_name":"Parts","description":"Tools",
        "category":"cost_of_sales","currency":currency,"exchange_rate":rate,"net_amount":"10000","vat_amount":"0",
        "treatment":"out_of_scope","due_date":"2026-02-02"})
    };
    let eur = b.ok("POST", &format!("{base}/expenses"), Some(bill("EUR", "4"))).await;
    let usd = b.ok("POST", &format!("{base}/expenses"), Some(bill("USD", "3.6725"))).await;
    let trust = |e: &Value| {
        json!({"kind":"trust_receipt","date":"2026-01-09","expense_id":e["id"],"expiry":"2026-04-09",
        "loan":{"rate":"6","day_count":"act/360"}})
    };
    for (expense, field_name, expected) in
        [(&eur, "expense_id", "other_currency"), (&usd, "expense_id", "not_presented")]
    {
        let (s, err) = b.call("POST", &events, Some(trust(expense))).await;
        assert_eq!((s, field(&err, field_name)), (StatusCode::UNPROCESSABLE_ENTITY, Some(expected)));
    }
    let documents =
        |amount: &str| json!({"kind":"documents","date":"2026-01-05","expense_id":usd["id"],"amount":amount});
    b.ok("POST", &events, Some(documents("9999.99"))).await;
    let (s, err) = b.call("POST", &events, Some(trust(&usd))).await;
    assert_eq!((s, field(&err, "amount")), (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_open")));
    assert_eq!(balance(&mut b, &base, "2026-01-31", "2610").await, dec("0"));
    assert_eq!(b.ok("GET", &facilities, None).await.as_array().unwrap().len(), 1);
    b.ok("POST", &events, Some(documents("0.01"))).await;
    b.ok("POST", &events, Some(trust(&usd))).await;
    assert_eq!(balance(&mut b, &base, "2026-01-31", "2610").await, dec("-36725"));
    assert_eq!(balance(&mut b, &base, "2026-01-31", "7300").await, dec("0"));
}

#[tokio::test]
async fn loan_bill_events_confirm_the_bill_currency() {
    let Some((_, _, mut b, base, acc)) = setup("loan-currency").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let loan = b
        .ok(
            "POST",
            &facilities,
            Some(json!({"kind":"loan","name":"Import","bank":"ADCB","account_id":acc,
        "amount":"100000","start":"2026-01-01","expiry":"2026-06-30","loan":{"method":"bullet","rate":"0"}})),
        )
        .await;
    let bill = b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({"date":"2026-01-02","supplier_name":"Parts","description":"Tools",
        "category":"cost_of_sales","currency":"USD","exchange_rate":"3.6725","net_amount":"20000","vat_amount":"0",
        "treatment":"out_of_scope","due_date":"2026-02-02"})),
        )
        .await;
    let events = format!("{facilities}/{}/events", loan["id"].as_str().unwrap());
    let mut body = json!({"kind":"bill_paid","date":"2026-01-09","expense_id":bill["id"],"amount":"10000","amount_currency":"AED"});
    let (s, err) = b.call("POST", &events, Some(body.clone())).await;
    assert_eq!((s, field(&err, "amount_currency")), (StatusCode::UNPROCESSABLE_ENTITY, Some("other_currency")));
    body["amount_currency"] = json!(null);
    assert_eq!(b.call("POST", &events, Some(body.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    body["amount_currency"] = json!("USD");
    let saved = b.ok("POST", &events, Some(body)).await;
    assert_eq!(saved["events"][0]["amount_currency"], "USD");
    assert_eq!(dec(saved["drawn"].as_str().unwrap()), dec("36725"));
    assert_eq!(balance(&mut b, &base, "2026-01-31", "2610").await, dec("-36725"));
    let current = b.ok("GET", &format!("{base}/expenses/{}", bill["id"].as_str().unwrap()), None).await;
    assert_eq!(dec(current["open_balance"].as_str().unwrap()), dec("10000"));
}

#[tokio::test]
async fn loan_draws_cannot_be_undone_before_repayments() {
    let Some((_, _, mut b, base, acc)) = setup("draw-undo").await else { return };
    let bank = format!("{base}/bank");
    let loan = b
        .ok(
            "POST",
            &format!("{bank}/facilities"),
            Some(json!({"kind":"loan","name":"Supplier loan","bank":"ADCB","account_id":acc,
        "amount":"10000","start":"2026-01-01","expiry":"2026-03-01","loan":{"method":"bullet","rate":"0"}})),
        )
        .await;
    let bill=b.ok("POST",&format!("{base}/expenses"),Some(json!({"date":"2026-01-02","supplier_name":"Parts","description":"Tools",
        "category":"cost_of_sales","currency":"AED","net_amount":"10000","vat_amount":"0","treatment":"out_of_scope","due_date":"2026-02-02"}))).await;
    let events = format!("{bank}/facilities/{}/events", loan["id"].as_str().unwrap());
    b.ok(
        "POST",
        &events,
        Some(json!({"kind":"bill_paid","date":"2026-01-03","expense_id":bill["id"],"amount":"10000"})),
    )
    .await;
    let lines = statement(&mut b, &base, &acc, "03/01/2026;Loan;D;;10000.00\n01/03/2026;Repaid;R;10000.00;\n").await;
    let path = |r: &str, op: &str| format!("{bank}/transactions/{}/{op}", lines[r]);
    let link = |part: &str| json!({"links":[{"kind":"facility","id":loan["id"],"part":part}]});
    let last = format!("{events}/last");
    b.ok("POST", &path("R", "match"), Some(link("instalment"))).await;
    let (s, err) = b.call("DELETE", &last, None).await;
    assert_eq!((s, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")));
    assert_eq!(balance(&mut b, &base, "2026-03-01", "2610").await, dec("0"));
    assert_eq!(balance(&mut b, &base, "2026-03-01", "2000").await, dec("0"));
    b.ok("POST", &path("R", "reset"), None).await;
    b.ok("DELETE", &last, None).await;
    assert_eq!(balance(&mut b, &base, "2026-03-01", "2000").await, dec("-10000"));
    b.ok("POST", &path("D", "match"), Some(link("drawdown"))).await;
    b.ok("POST", &path("R", "match"), Some(link("instalment"))).await;
    let (s, err) = b.call("POST", &path("D", "reset"), None).await;
    assert_eq!((s, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")));
    let (s, _) = b.call("POST", &path("D", "categorise"), Some(json!({"account":"7900"}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    b.ok("POST", &path("R", "reset"), None).await;
    b.ok("POST", &path("D", "reset"), None).await;
    assert_eq!(balance(&mut b, &base, "2026-03-01", "2610").await, dec("0"));
}

#[tokio::test]
async fn a_cancelled_loan_rejects_a_stale_drawdown() {
    let Some((_, _, mut b, base, acc)) = setup("cancel-draw").await else { return };
    let bank = format!("{base}/bank");
    let loan = b
        .ok(
            "POST",
            &format!("{bank}/facilities"),
            Some(json!({"kind":"loan","name":"Unused loan","bank":"ADCB","account_id":acc,
        "amount":"10000","start":"2026-01-01","expiry":"2026-03-01","loan":{"method":"bullet","rate":"5"}})),
        )
        .await;
    let lines = statement(&mut b, &base, &acc, "01/01/2026;Loan;D;;10000.00\n").await;
    let path = format!("{bank}/transactions/{}", lines["D"]);
    let suggestions = b.ok("GET", &format!("{path}/suggestions"), None).await;
    assert!(suggestions.as_array().unwrap().iter().any(|x| x["id"] == loan["id"] && x["part"] == "drawdown"));
    let events = format!("{bank}/facilities/{}/events", loan["id"].as_str().unwrap());
    b.ok("POST", &events, Some(json!({"kind":"cancelled","date":"2026-01-01"}))).await;
    let link = json!({"links":[{"kind":"facility","id":loan["id"],"part":"drawdown"}]});
    let (s, err) = b.call("POST", &format!("{path}/match"), Some(link.clone())).await;
    assert_eq!((s, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("closed")));
    assert_eq!(balance(&mut b, &base, "2026-03-01", "2610").await, dec("0"));
    b.ok("DELETE", &format!("{events}/last"), None).await;
    b.ok("POST", &format!("{path}/match"), Some(link)).await;
    assert_eq!(balance(&mut b, &base, "2026-03-01", "2610").await, dec("-10000"));
}

/// B082: a 120,000 annuity at 6% over 12 months; its drawdown and two instalments matched from the statement post the
/// principal to 2610 and the interest out of what accrued (Dr 7150, Cr 2620, by month and due date); Corporate Tax
/// reads the interest from 7150.
#[tokio::test]
async fn loans_accrue_interest_and_split_instalments() {
    let Some((_app, _db, mut ceo, base, acc)) = setup("loan").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let facilities = format!("{base}/bank/facilities");
    let terms = json!({ "rate": "6", "method": "annuity", "every": 1, "day_count": "30/360" });
    let (status, err) = ceo
        .call("POST", &facilities, Some(json!({ "kind": "loan", "name": "x", "bank": "Emirates NBD", "amount": "120000", "start": "2026-01-01", "expiry": "2027-01-01", "currency": "USD", "rate": "3.6725", "loan": terms })))
        .await;
    assert_eq!(
        (status, err["fields"]["currency"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "loans in dirhams"
    );
    let loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "ENBD term loan", "bank": "Emirates NBD", "reference": "TL-4471", "account_id": acc,
                         "amount": "120000", "start": "2026-01-01", "expiry": "2027-01-01", "loan": terms })),
        )
        .await;
    let rows = loan["schedule"].as_array().unwrap();
    assert_eq!(rows.len(), 12);
    let sum: rust_decimal::Decimal = rows.iter().map(|r| dec(r["principal"].as_str().unwrap())).sum();
    assert_eq!(sum, dec("120000"), "the schedule repays the principal");
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/01/2026;LOAN DISBURSEMENT TL-4471;L0;;120,000.00\n01/02/2026;LOAN INSTALMENT TL-4471;L1;10,327.97;\n\
         01/03/2026;LOAN INSTALMENT TL-4471;L2;10,327.97;\n",
    )
    .await;
    take(&mut ceo, &base, &lines["L0"], &loan, "drawdown").await;
    let t = take(&mut ceo, &base, &lines["L1"], &loan, "instalment").await;
    assert_eq!(t["splits"][0]["amount"], "9727.97", "{t}");
    take(&mut ceo, &base, &lines["L2"], &loan, "instalment").await;
    assert_eq!(
        balance(&mut ceo, &base, "2026-03-31", "2610").await,
        dec("-100495.42"),
        "120,000 less 9,727.97 and 9,776.61"
    );
    // Accrued by days: January 580.65 + 1 February 19.35; February 531.67 + 1 March 19.69; March 486.27 of April's.
    assert_eq!(
        (balance(&mut ceo, &base, "2026-03-31", "7150").await, balance(&mut ceo, &base, "2026-03-31", "2620").await),
        (dec("1637.63"), dec("-486.27"))
    );
    assert_eq!(balance(&mut ceo, &base, "2026-03-31", "1010").await, dec("99344.06"));
    let f = ceo.ok("GET", &format!("{facilities}/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (f["outstanding"].as_str(), f["current"].as_str()),
        (Some("100495.42"), Some("100495.42")),
        "all due within 12 months"
    );
    // A line for more than the loan was drawn is refused; it cannot be drawn twice.
    let lines = statement(&mut ceo, &base, &acc, "02/03/2026;LOAN DISBURSEMENT TL-4471;L9;;5.00\n").await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/bank/transactions/{}/match", lines["L9"]),
            Some(json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "drawdown" }] })),
        )
        .await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_facility")));
    // Its terms are fixed once lines are matched to it.
    let mut edit = f.clone();
    edit["loan"]["rate"] = json!("7");
    let (status, err) = ceo.call("PUT", &format!("{facilities}/{}", loan["id"].as_str().unwrap()), Some(edit)).await;
    assert_eq!((status, err["fields"]["amount"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("terms_locked")));
    // Corporate Tax: the year's interest expense is what 7150 holds.
    let ct = ceo.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    assert_eq!(
        dec(ct["ct"]["interest"]["expense"].as_str().unwrap()),
        balance(&mut ceo, &base, "2026-12-31", "7150").await,
        "{}",
        ct["ct"]["interest"]
    );
    // Cancelling takes back all its interest: refused for a loan with lines, and for one whose interest is in closed
    // books.
    let cancel = json!({ "kind": "cancelled", "date": "2026-04-01" });
    let (status, err) =
        ceo.call("POST", &format!("{facilities}/{}/events", loan["id"].as_str().unwrap()), Some(cancel.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")));
    let undrawn = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "Undrawn", "bank": "Emirates NBD", "amount": "10000", "start": "2026-02-01",
                         "expiry": "2026-08-01", "loan": terms })),
        )
        .await;
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-03-31" }))).await;
    let (status, err) =
        ceo.call("POST", &format!("{facilities}/{}/events", undrawn["id"].as_str().unwrap()), Some(cancel)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// 600,000 drawn on 1 December 2026 and repaid in 60 equal instalments of 10,000 from 1 January 2027: at the year's end
/// the 12 of 2027 are current and 480,000 is not (IAS 1.69), on the balance sheet, in its files and in the Corporate Tax
/// return's schedule as in the commitments report, together what 2610 holds. A year earlier there is no loan.
#[tokio::test]
async fn the_balance_sheet_splits_a_loan_by_when_it_falls_due() {
    let Some((_app, _db, mut ceo, base, acc)) = setup("loansplit").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let terms = json!({ "rate": "6", "method": "equal", "every": 1, "day_count": "30/360" });
    let loan = json!({ "kind": "loan", "name": "ENBD term loan", "bank": "Emirates NBD", "reference": "TL-6000",
                       "account_id": acc, "amount": "600000", "start": "2026-12-01", "expiry": "2031-12-01", "loan": terms });
    let loan = ceo.ok("POST", &format!("{base}/bank/facilities"), Some(loan)).await;
    let lines = statement(&mut ceo, &base, &acc, "01/12/2026;LOAN DISBURSEMENT TL-6000;L0;;600,000.00\n").await;
    take(&mut ceo, &base, &lines["L0"], &loan, "drawdown").await;
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "2610").await, dec("-600000"));

    let report = format!("{base}/ledger/reports/statement?kind=balance_sheet&to=2026-12-31&compare=previous_year");
    let bs = ceo.ok("GET", &report, None).await;
    let rows: Vec<&Value> = bs["rows"].as_array().unwrap().iter().filter(|r| r["key"] == "2610").collect();
    let amounts = |r: &Value| (dec(r["amounts"][0].as_str().unwrap()), dec(r["amounts"][1].as_str().unwrap()));
    assert_eq!(rows.len(), 2, "{bs}");
    assert_eq!((amounts(rows[0]), amounts(rows[1])), ((dec("480000"), dec("0")), (dec("120000"), dec("0"))));
    let total = |key: &str| {
        let r = bs["rows"].as_array().unwrap().iter().find(|r| r["key"] == key && r["kind"] == "subtotal").unwrap();
        dec(r["amounts"][0].as_str().unwrap())
    };
    // December's interest, 3,000 of which 2,903.23 by 31 December, is current.
    assert_eq!((total("non_current_liabilities"), total("current_liabilities")), (dec("480000"), dec("122903.23")));
    let due = ceo.ok("GET", &format!("{base}/bank/facilities/report?date=2026-12-31"), None).await;
    let part = |name: &str| {
        let r = due["rows"].as_array().unwrap().iter().find(|r| r[0] == name).unwrap_or_else(|| panic!("{due}"));
        dec(r[5].as_str().unwrap())
    };
    assert_eq!((part("Loan: current portion"), part("Loan: non-current portion")), (dec("120000"), dec("480000")));
    let (status, csv) = ceo.call("GET", &format!("{report}&format=csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.as_str().unwrap().contains("480000") && csv.as_str().unwrap().contains("120000"), "{csv}");
    let ct = ceo.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    let schedule = &ct["ct"]["accounting_schedule"];
    let position = schedule["financial_position"].as_array().unwrap_or_else(|| panic!("{schedule}"));
    let line = |key: &str| dec(position.iter().find(|l| l["key"] == key).unwrap()["amount"].as_str().unwrap());
    assert_eq!((line("non_current_liabilities"), line("current_liabilities")), (dec("480000"), dec("122903.23")));
}

/// A repayment beyond the instalment repays principal ahead, split as the bank's statement does: of 60,000 paid on the
/// first due date, January's 600 of interest is interest, 59,400 is principal (2610 60,600, 2620 clear; the cash basis
/// expenses 600); without the bank's interest it is refused. The bank's payoff of the 60,600 left with 303 of interest
/// closes the loan: what accrued on the original schedule and was not charged comes back off the interest expense, so
/// both bases end at the 903 the bank charged.
#[tokio::test]
async fn loans_prepayment_reduces_principal() {
    let Some((_app, _db, mut ceo, base, acc)) = setup("prepay").await else { return };
    let terms = json!({ "rate": "6", "method": "annuity", "every": 1, "day_count": "30/360" });
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "ENBD term loan", "bank": "Emirates NBD", "reference": "TL-4472", "account_id": acc,
                         "amount": "120000", "start": "2026-01-01", "expiry": "2027-01-01", "loan": terms })),
        )
        .await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/01/2026;LOAN DISBURSEMENT TL-4472;L0;;120,000.00\n01/02/2026;LOAN PREPAYMENT TL-4472;L1;60,000.00;\n\
         01/03/2026;LOAN SETTLEMENT TL-4472;L2;60,903.00;\n",
    )
    .await;
    take(&mut ceo, &base, &lines["L0"], &loan, "drawdown").await;
    let link = |interest: Option<&str>| json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "instalment", "interest": interest }] });
    let l1 = format!("{base}/bank/transactions/{}/match", lines["L1"]);
    let (status, err) = ceo.call("POST", &l1, Some(link(None))).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")));
    ceo.ok("POST", &l1, Some(link(Some("600")))).await;
    assert_eq!(
        (balance(&mut ceo, &base, "2026-02-01", "2610").await, balance(&mut ceo, &base, "2026-02-01", "2620").await),
        (dec("-60600"), dec("0")),
        "59,400 repays principal, 600 the interest accrued"
    );
    let cash = |as_of: &str| format!("{base}/ledger/reports/trial-balance?as_of={as_of}&basis=cash");
    let cash_7150 = |tb: &Value| -> rust_decimal::Decimal {
        tb["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["code"] == "7150")
            .map(|r| dec(r["debit"].as_str().unwrap()) - dec(r["credit"].as_str().unwrap()))
            .sum()
    };
    assert_eq!(cash_7150(&ceo.ok("GET", &cash("2026-02-28"), None).await), dec("600"));
    ceo.ok("POST", &format!("{base}/bank/transactions/{}/match", lines["L2"]), Some(link(Some("303")))).await;
    let f = ceo.ok("GET", &format!("{base}/bank/facilities/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!(dec(f["outstanding"].as_str().unwrap()), dec("0"), "{f}");
    assert!(f["schedule"].as_array().unwrap().iter().all(|r| r["paid"] == true), "{f}");
    for code in ["2610", "2620"] {
        assert_eq!(balance(&mut ceo, &base, "2026-12-31", code).await, dec("0"), "{code}");
    }
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "7150").await, dec("903"), "no interest accrues once repaid");
    assert_eq!(cash_7150(&ceo.ok("GET", &cash("2026-12-31"), None).await), dec("903"));
}

/// B083: a USD 100,000 letter of credit at 3.6725 with a 10% margin puts 36,725 in 1190 (no creditor); its 500 charge
/// with 25 VAT is a purchase; the credit line shows what is used; the supplier's bill settled into a 90-day trust receipt
/// at 8% puts 367,250 in 2610, September's 30 days accrue 2,448.33, repaying at maturity clears 2610 and 2620; the margin
/// comes back; closed periods refuse taking it back.
#[tokio::test]
async fn letters_of_credit_and_trust_receipts() {
    let Some((_app, _db, mut ceo, base, acc)) = setup("lc").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let line = ceo
        .ok("POST", &facilities, Some(json!({ "kind": "line", "name": "Trade finance line", "bank": "Emirates NBD", "amount": "1000000", "start": "2026-01-01" })))
        .await;
    let lc = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "lc", "name": "LC 1123/2026", "bank": "Emirates NBD", "reference": "LC1123", "account_id": acc,
                         "line_id": line["id"], "currency": "USD", "rate": "3.6725", "amount": "100000", "start": "2026-08-03",
                         "expiry": "2026-11-30", "supplier": "Shenzhen Parts Co.", "margin_percent": "10" })),
        )
        .await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "03/08/2026;LC MARGIN LC1123;M1;36,725.00;\n03/08/2026;LC ISSUANCE CHARGES LC1123;M2;525.00;\n",
    )
    .await;
    take(&mut ceo, &base, &lines["M1"], &lc, "margin").await;
    assert_eq!(
        (balance(&mut ceo, &base, "2026-08-31", "1190").await, balance(&mut ceo, &base, "2026-08-31", "2000").await),
        (dec("36725.00"), dec("0"))
    );
    let links = json!([{ "kind": "facility", "id": lc["id"], "part": "charge" }]);
    let t = ceo
        .ok("POST", &format!("{base}/bank/transactions/{}/match", lines["M2"]), Some(json!({ "links": links })))
        .await;
    assert_eq!(t["links"][0]["kind"], "expense", "{t}");
    let charge = format!("{base}/bank/transactions/{}", lines["M2"]);
    // Taken back with its line, a charge can be booked again; kept, the next match finds it.
    ceo.undo(&format!("{charge}/reset"), "remove").await;
    let first = t["links"][0]["id"].clone();
    let t = ceo.ok("POST", &format!("{charge}/match"), Some(json!({ "links": links }))).await;
    assert_ne!(t["links"][0]["id"], first);
    ceo.undo(&format!("{charge}/reset"), "keep").await;
    let expense = format!("{base}/expenses/{}", t["links"][0]["id"].as_str().unwrap());
    let mut bill = ceo.ok("GET", &expense, None).await;
    assert_eq!(dec(bill["recoverable_percent"].as_str().unwrap()), dec("0"));
    bill["recoverable_percent"] = json!("100");
    bill["document_number"] = json!("LC-CHARGE");
    ceo.ok("PUT", &expense, Some(bill)).await;
    let again = ceo.ok("POST", &format!("{charge}/match"), Some(json!({"links": links}))).await;
    assert_eq!(again["links"][0]["id"], t["links"][0]["id"]);
    assert_eq!(balance(&mut ceo, &base, "2026-08-31", "1010").await, dec("-37250"));
    assert_eq!(
        (balance(&mut ceo, &base, "2026-08-31", "7100").await, balance(&mut ceo, &base, "2026-08-31", "1300").await),
        (dec("500.00"), dec("25.00"))
    );
    let l = ceo.ok("GET", &format!("{facilities}/{}", line["id"].as_str().unwrap()), None).await;
    assert_eq!((l["utilised"].as_str(), l["available"].as_str()), (Some("367250.00"), Some("632750.00")));
    // A credit line in dollars: its limit counts in AED at its rate, as what draws on it does (USD 100,000 at 3.67
    // less an AED 36,700 credit leaves AED 330,300), on the facility and in the report.
    let usd = json!({ "kind": "line", "name": "Dollar line", "bank": "Emirates NBD", "currency": "USD", "rate": "3.67",
                      "amount": "100000", "start": "2026-01-01" });
    let dollars = ceo.ok("POST", &facilities, Some(usd)).await;
    ceo.ok(
        "POST",
        &facilities,
        Some(json!({ "kind": "lc", "name": "LC 3301", "bank": "Emirates NBD", "line_id": dollars["id"], "amount": "36700",
                     "start": "2026-12-01", "expiry": "2027-03-31" })),
    )
    .await;
    let l = ceo.ok("GET", &format!("{facilities}/{}", dollars["id"].as_str().unwrap()), None).await;
    assert_eq!((l["utilised"].as_str(), l["available"].as_str()), (Some("36700.00"), Some("330300.00")), "{l}");
    let r = ceo.ok("GET", &format!("{facilities}/report?date=2026-12-14"), None).await;
    let row = r["rows"].as_array().unwrap().iter().find(|x| x[1] == "Dollar line").cloned().unwrap_or_default();
    assert_eq!(
        (row[3].as_str(), row[4].as_str(), row[5].as_str()),
        (Some("AED"), Some("330300.00"), Some("330300.00"))
    );

    // The supplier's documents: its bill, drawn on the credit, then settled into a trust receipt.
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-08-31", "supplier_name": "Shenzhen Parts Co.", "supplier_country": "CN", "document_number": "SP-889",
                         "description": "Spare parts", "category": "cost_of_sales", "currency": "USD", "exchange_rate": "3.6725",
                         "net_amount": "100000", "vat_amount": "0", "treatment": "out_of_scope", "due_date": "2026-11-30" })),
        )
        .await;
    let events = format!("{facilities}/{}/events", lc["id"].as_str().unwrap());
    let f = ceo
        .ok(
            "POST",
            &events,
            Some(json!({ "kind": "documents", "date": "2026-08-31", "amount": "100000", "expense_id": bill["id"] })),
        )
        .await;
    assert_eq!(f["open_amount"], "0", "drawn in full");
    let tr = json!({ "kind": "trust_receipt", "date": "2026-08-31", "expense_id": bill["id"], "expiry": "2026-11-29",
                     "loan": { "rate": "8", "day_count": "act/360" } });
    let f = ceo.ok("POST", &events, Some(tr)).await;
    assert_eq!(f["status"], "closed");
    let loan_id = f["events"][1]["loan_id"].as_str().unwrap().to_string();
    let loan = ceo.ok("GET", &format!("{facilities}/{loan_id}"), None).await;
    assert_eq!(
        (loan["amount"].as_str(), loan["schedule"][0]["interest"].as_str()),
        (Some("367250.00"), Some("7345.00"))
    );
    let b = ceo.ok("GET", &format!("{base}/expenses/{}", bill["id"].as_str().unwrap()), None).await;
    assert_eq!(b["open_balance"], "0.00", "paid by the bank: {b}");
    assert_eq!(
        (balance(&mut ceo, &base, "2026-08-31", "2000").await, balance(&mut ceo, &base, "2026-08-31", "2610").await),
        (dec("0.00"), dec("-367250.00"))
    );
    assert_eq!(balance(&mut ceo, &base, "2026-09-30", "7150").await, dec("2448.33"), "30 days at 8% on 360");
    // The line still counts what the trust receipt owes.
    let l = ceo.ok("GET", &format!("{facilities}/{}", line["id"].as_str().unwrap()), None).await;
    assert_eq!(l["utilised"], "367250.00");
    // Repaid at maturity with its interest, and the margin released.
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "29/11/2026;TR REPAYMENT LC1123;M3;374,595.00;\n30/11/2026;LC MARGIN RELEASE LC1123;M4;;36,725.00\n",
    )
    .await;
    let loan = ceo.ok("GET", &format!("{facilities}/{loan_id}"), None).await;
    take(&mut ceo, &base, &lines["M3"], &loan, "instalment").await;
    take(&mut ceo, &base, &lines["M4"], &lc, "release").await;
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "7345.00"), ("1190", "0")] {
        assert_eq!(balance(&mut ceo, &base, "2026-11-30", code).await, dec(want), "{code}");
    }
    let l = ceo.ok("GET", &format!("{facilities}/{}", line["id"].as_str().unwrap()), None).await;
    assert_eq!(l["available"], "1000000.00");
    // Taking back the trust receipt would change the closed August: refused.
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    let (status, _) = ceo.call("DELETE", &format!("{events}/last"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A 100,000 credit drawn 40,000 leaves 60,000; expiring within 30 days it is in the bell.
    let expiry = (fiscenvo::invoices::today() + time::Duration::days(20)).to_string();
    let soon = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "lc", "name": "LC 2201", "bank": "Emirates NBD", "amount": "100000", "start": "2026-12-01",
                         "expiry": expiry, "margin_percent": "10" })),
        )
        .await;
    let f = ceo
        .ok(
            "POST",
            &format!("{facilities}/{}/events", soon["id"].as_str().unwrap()),
            Some(json!({ "kind": "documents", "date": "2026-12-02", "amount": "40000", "expense_id": bill["id"] })),
        )
        .await;
    assert_eq!(f["open_amount"], "60000");
    let n = ceo.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert!(
        n["notices"].as_array().unwrap().iter().any(|x| x["code"] == "facility_expiry" && x["date"] == expiry.as_str()),
        "{n}"
    );
}

async fn member(app: &Router, owner: &mut Browser, base: &str, role: &str) -> Browser {
    let email = format!("{role}-{}@falcon.ae", fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>()));
    let invite = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register("Omar", &email, PW).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    b
}

/// B084: a 50,000 performance bond with a 20% margin puts 10,000 in 1190 and posts no expense; its quarterly commission
/// is a bank charge with VAT; an extension moves its reminder; a partial release lowers what it secures; an invocation
/// uses the margin first and the bank pays the rest, both a loss; a received guarantee never posts; the report lists
/// what is open; another company's id is not found and a viewer only reads.
#[tokio::test]
async fn guarantees_issued_and_received() {
    let Some((app, db, mut ceo, base, acc)) = setup("bg").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let bond = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "performance", "name": "Performance bond · Al Reem tower",
                         "bank": "Mashreq", "reference": "PG-2201", "account_id": acc, "counterparty": "Al Reem Developers",
                         "amount": "50000", "start": "2026-06-01", "expiry": "2026-12-31", "claim_expiry": "2027-01-31",
                         "margin_percent": "20", "commission_percent": "1.5", "commission_months": 3 })),
        )
        .await;
    let id = bond["id"].as_str().unwrap().to_string();
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/06/2026;BG MARGIN PG-2201;G1;10,000.00;\n01/06/2026;BG COMMISSION PG-2201;G2;196.88;\n01/09/2026;BG COMMISSION PG-2201;G3;196.88;\n",
    )
    .await;
    take(&mut ceo, &base, &lines["G1"], &bond, "margin").await;
    assert_eq!(
        (balance(&mut ceo, &base, "2026-06-30", "1190").await, balance(&mut ceo, &base, "2026-06-30", "7100").await),
        (dec("10000.00"), dec("0"))
    );
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12})),
    )
    .await;
    let g2 = take(&mut ceo, &base, &lines["G2"], &bond, "charge").await;
    assert_eq!(balance(&mut ceo, &base, "2026-06-30", "1300").await, dec("0"));
    let expense = format!("{base}/expenses/{}", g2["links"][0]["id"].as_str().unwrap());
    let mut fee = ceo.ok("GET", &expense, None).await;
    fee["received_on"] = json!("2026-07-01");
    fee["recoverable_percent"] = json!("100");
    fee["document_number"] = json!("BG-2026");
    ceo.ok("PUT", &expense, Some(fee)).await;
    for (period, want) in [("2026-04-01", "0"), ("2026-07-01", "9.38")] {
        let v = ceo.ok("GET", &format!("{base}/filings/vat/{period}"), None).await;
        let row = v["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "9").unwrap();
        assert_eq!(dec(row["vat"].as_str().unwrap()), dec(want));
    }
    take(&mut ceo, &base, &lines["G3"], &bond, "charge").await;
    // 1.5% a year on 50,000 for a quarter is 187.50, with 9.38 VAT.
    assert_eq!(
        (balance(&mut ceo, &base, "2026-09-30", "7100").await, balance(&mut ceo, &base, "2026-09-30", "1300").await),
        (dec("384.38"), dec("9.38"))
    );
    // Extended: its reminder moves to the new claim date and comes again.
    let events = format!("{facilities}/{id}/events");
    sqlx::query("UPDATE bank_facilities SET reminded_on = '2026-12-10' WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&id).unwrap())
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("POST", &events, Some(json!({ "kind": "extended", "date": "2026-12-10", "expiry": "2027-03-31" }))).await;
    let (due, reminded): (Option<time::Date>, Option<time::Date>) =
        sqlx::query_as("SELECT expires_on, reminded_on FROM bank_facilities WHERE id = $1")
            .bind(uuid::Uuid::parse_str(&id).unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((due.map(|d| d.to_string()), reminded), (Some("2027-03-31".to_string()), None));
    // Close to its expiry without a mail server: nothing is sent, and the reminder is not spent.
    let near = "UPDATE bank_facilities SET expires_on = $2 WHERE id = $1";
    let fid = uuid::Uuid::parse_str(&id).unwrap();
    let in_ten = fiscenvo::invoices::today() + time::Duration::days(10);
    sqlx::query(near).bind(fid).bind(in_ten).execute(&db).await.unwrap();
    let unmailed = AppState::new(db.clone(), test_config(std::env::var("DATABASE_URL_TEST").unwrap()));
    assert_eq!(fiscenvo::facilities::send_reminders(&unmailed).await.unwrap(), 0);
    let spent: Option<time::Date> = sqlx::query_scalar("SELECT reminded_on FROM bank_facilities WHERE id = $1")
        .bind(fid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(spent, None);
    sqlx::query(near).bind(fid).bind(due).execute(&db).await.unwrap();
    // 20,000 released: 30,000 still secured.
    let f = ceo.ok("POST", &events, Some(json!({ "kind": "released", "date": "2026-12-11", "amount": "20000" }))).await;
    assert_eq!(f["open_amount"], "30000");
    let (status, err) =
        ceo.call("POST", &events, Some(json!({ "kind": "invoked", "date": "2026-12-12", "amount": "30000.01" }))).await;
    assert_eq!((status, err["fields"]["amount"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_open")));
    // Invoked for 15,000: the 10,000 margin, and 5,000 the bank pays from the account.
    ceo.ok("POST", &events, Some(json!({ "kind": "invoked", "date": "2026-12-12", "amount": "15000" }))).await;
    let lines = statement(&mut ceo, &base, &acc, "12/12/2026;BG CLAIM PAID PG-2201;G4;5,000.00;\n").await;
    let links = json!([{ "kind": "facility", "id": id, "part": "invocation" }]);
    ceo.ok("POST", &format!("{base}/bank/transactions/{}/match", lines["G4"]), Some(json!({ "links": links }))).await;
    assert_eq!(
        (balance(&mut ceo, &base, "2026-12-31", "7900").await, balance(&mut ceo, &base, "2026-12-31", "1190").await),
        (dec("15000.00"), dec("0.00"))
    );
    // Margin and earlier debits have used the whole invocation, even one more fils is too much.
    let more = statement(
        &mut ceo,
        &base,
        &acc,
        "13/12/2026;BG CLAIM AGAIN;DUP;5000.00;\n13/12/2026;BG CLAIM ROUNDING;CENT;0.01;\n",
    )
    .await;
    for r in ["DUP", "CENT"] {
        let (s, err) = ceo
            .call("POST", &format!("{base}/bank/transactions/{}/match", more[r]), Some(json!({"links":links})))
            .await;
        assert_eq!((s, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_invocation")));
    }
    let (s, err) = ceo.call("DELETE", &format!("{events}/last"), None).await;
    assert_eq!((s, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")));
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "7900").await, dec("15000"));
    let prior = statement(&mut ceo, &base, &acc, "11/12/2026;BG EXTRA MARGIN;MORE;0.01;\n").await;
    let (s, err) = ceo
        .call(
            "POST",
            &format!("{base}/bank/transactions/{}/match", prior["MORE"]),
            Some(json!({"links":[{"kind":"facility","id":id,"part":"margin"}]})),
        )
        .await;
    assert_eq!((s, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_invocation")));
    // The claim took the margin: none of it comes back.
    let lines = statement(&mut ceo, &base, &acc, "13/12/2026;BG MARGIN RETURN PG-2201;G5;;10,000.00\n").await;
    let links = json!([{ "kind": "facility", "id": id, "part": "release" }]);
    let (status, err) = ceo
        .call("POST", &format!("{base}/bank/transactions/{}/match", lines["G5"]), Some(json!({ "links": links })))
        .await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_margin")));
    assert_eq!(ceo.ok("GET", &format!("{facilities}/{id}"), None).await["margin_held"], "0.00");

    // Received from a supplier: a memo, never posted, even when claimed.
    let before = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    let got = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "guarantee", "direction": "received", "guarantee_kind": "advance_payment", "name": "Advance payment guarantee · Gulf Steel",
                         "bank": "ADCB", "counterparty": "Gulf Steel Trading", "amount": "25000", "start": "2026-10-01", "expiry": "2027-04-30", "margin_percent": "10" })),
        )
        .await;
    assert_eq!(got["margin_percent"], "0");
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{facilities}/{}/events", got["id"].as_str().unwrap()),
            Some(json!({ "kind": "invoked", "date": "2026-12-12", "amount": "1" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "a received guarantee is claimed, not invoked");
    assert_eq!(ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await, before);

    // The report: what each guarantee still secures.
    let r = ceo.ok("GET", &format!("{facilities}/report?date=2026-12-14"), None).await;
    let open: Vec<(String, String)> = r["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x[0].as_str().unwrap().to_string(), x[4].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(
        open,
        [
            ("Guarantee issued (contingent liability)".to_string(), "15000".to_string()),
            ("Guarantee received (contingent asset)".to_string(), "25000".to_string())
        ],
        "{r}"
    );
    let (status, _) = ceo.call("GET", &format!("{facilities}/report?date=2026-12-14&format=xlsx"), None).await;
    assert_eq!(status, StatusCode::OK);

    // Another company's id is not found; a viewer reads and changes nothing.
    let Some((_, _, mut other, other_base, _)) = setup("bg-other").await else { return };
    let (status, _) = other.call("GET", &format!("{other_base}/bank/facilities/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let mut viewer = member(&app, &mut ceo, &base, "viewer").await;
    assert_eq!(viewer.ok("GET", &facilities, None).await.as_array().map(Vec::len), Some(2));
    let (status, _) = viewer.call("POST", &events, Some(json!({ "kind": "expired", "date": "2026-12-13" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn settlement_consumes_only_the_presented_credits_margin() {
    let Some((_, _, mut u, base, acc)) = setup("margin").await else { return };
    let lc=u.ok("POST",&format!("{base}/bank/facilities"),Some(json!({"kind":"lc","name":"LC 200","bank":"ADCB","account_id":acc,"amount":"1000","margin_percent":"10","start":"2026-09-01","expiry":"2026-11-30"}))).await;
    let url = format!("{base}/bank/facilities/{}", lc["id"].as_str().unwrap());
    let bill=u.ok("POST",&format!("{base}/expenses"),Some(json!({"date":"2026-09-02","supplier_name":"Parts","description":"Tools","category":"cost_of_sales","currency":"AED","net_amount":"1000","vat_amount":"0","treatment":"out_of_scope","due_date":"2026-10-01"}))).await;
    u.ok(
        "POST",
        &format!("{url}/events"),
        Some(json!({"kind":"documents","expense_id":bill["id"],"amount":"1000","date":"2026-09-02"})),
    )
    .await;
    let lines=statement(&mut u,&base,&acc,"01/09/2026;MARGIN LC 200;M;100.00;\n03/09/2026;Settlement;S;900.00;\n03/09/2026;Short;X;899.99;\n04/09/2026;Release;R;;0.01\n").await;
    take(&mut u, &base, &lines["M"], &lc, "margin").await;
    let path = |k: &str| format!("{base}/bank/transactions/{}", lines[k]);
    let req = |amount: &str| json!({"links":[{"kind":"expense","id":bill["id"],"amount":"1000"}],"difference":{"account":"1190","amount":amount}});
    let (_, err) = u.call("POST", &format!("{}/match", path("X")), Some(req("100.01"))).await;
    assert_eq!(err["fields"]["links"], "exceeds_margin", "{err}");
    u.ok("POST", &format!("{}/match", path("S")), Some(req("100"))).await;
    let (status, err) = u.call("POST", &format!("{}/reset", path("M")), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")));
    assert_eq!(u.ok("GET", &url, None).await["margin_held"], "0.00");
    for code in ["1190", "2000"] {
        assert_eq!(balance(&mut u, &base, "2026-09-30", code).await, dec("0"));
    }
    let (_, err) = u
        .call(
            "POST",
            &format!("{}/match", path("R")),
            Some(json!({"links":[{"kind":"facility","id":lc["id"],"part":"release"}]})),
        )
        .await;
    assert_eq!(err["fields"]["links"], "exceeds_margin");
    u.ok("POST", &format!("{}/reset", path("S")), None).await;
    assert_eq!(u.ok("GET", &url, None).await["margin_held"], "100.00");
    // A bill no credit presented takes nothing from a margin, nor does one presented after the line's day.
    let other=u.ok("POST",&format!("{base}/expenses"),Some(json!({"date":"2026-09-02","supplier_name":"Parts","description":"Bolts","category":"cost_of_sales","currency":"AED","net_amount":"1000","vat_amount":"0","treatment":"out_of_scope","due_date":"2026-10-01"}))).await;
    u.ok("POST", &format!("{url}/events"), Some(json!({"kind":"amended","date":"2026-09-05","amount":"2000"}))).await;
    u.ok(
        "POST",
        &format!("{url}/events"),
        Some(json!({"kind":"documents","expense_id":other["id"],"amount":"1000","date":"2026-09-05"})),
    )
    .await;
    let more = statement(
        &mut u,
        &base,
        &acc,
        "04/09/2026;Settlement other;U;900.00;
",
    )
    .await;
    let unpresented = json!({"links":[{"kind":"expense","id":other["id"],"amount":"1000"}],"difference":{"account":"1190","amount":"100"}});
    let (status, err) =
        u.call("POST", &format!("{base}/bank/transactions/{}/match", more["U"]), Some(unpresented)).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("facility_part")),
        "{err}"
    );
    assert_eq!(balance(&mut u, &base, "2026-09-30", "1190").await, dec("100"), "the margin stays");
}

/// 120,000 at 6% in 12 equal parts asks 10,600.00, 10,550.00 and 10,500.00. The bank rounds the first two interests
/// down a fils each: neither fils becomes the next instalment, both stay on 2620.
#[tokio::test]
async fn interest_rounding_keeps_the_next_instalment() {
    let Some((_, _, mut u, base, acc)) = setup("rounded-interest").await else { return };
    let path = format!("{base}/bank/facilities");
    let terms = json!({ "method": "equal", "every": 1, "day_count": "30/360", "rate": "6" });
    let loan = json!({ "kind": "loan", "name": "Term loan", "bank": "ADCB", "account_id": acc, "amount": "120000",
                       "start": "2026-01-01", "expiry": "2027-01-01", "loan": terms });
    let loan = u.ok("POST", &path, Some(loan)).await;
    let csv = "01/01/2026;Draw;D;;120000\n01/02/2026;First;I;10599.99;\n01/03/2026;Second;J;10549.99;\n01/04/2026;Third;K;10500;\n";
    let lines = statement(&mut u, &base, &acc, csv).await;
    take(&mut u, &base, &lines["D"], &loan, "drawdown").await;
    for (line, interest) in [("I", "599.99"), ("J", "549.99")] {
        let (status, res) = repay(&mut u, &base, &lines[line], &loan, Some(interest), false).await;
        assert_eq!(status, StatusCode::OK, "{res}");
    }
    assert_eq!(balance(&mut u, &base, "2026-03-01", "2620").await, dec("-0.02"));
    // `take` checks the suggestion first, then matches without the bank's split.
    take(&mut u, &base, &lines["K"], &loan, "instalment").await;
    let f = u.ok("GET", &format!("{path}/{}", loan["id"].as_str().unwrap()), None).await;
    let paid: Vec<_> = f["schedule"].as_array().unwrap()[..4].iter().map(|r| r["paid"] == true).collect();
    assert_eq!(paid, [true, true, true, false]);
    assert_eq!(balance(&mut u, &base, "2026-04-01", "2610").await, dec("-90000"));
    assert_eq!(balance(&mut u, &base, "2026-04-01", "2620").await, dec("-0.02"));
}

/// The annuity of 120,000 at 6% asks 10,327.97 a month (9,727.97 + 600.00, then 9,776.61 + 551.36). The bank prints a
/// fils more or less interest on the first debit: the second is suggested and matched without its split all the same.
#[tokio::test]
async fn principal_rounding_keeps_the_next_annuity_instalment() {
    let Some((_, _, mut u, base, acc)) = setup("rounded-principal").await else { return };
    let path = format!("{base}/bank/facilities");
    for (interest, owed) in [("600.01", "100495.43"), ("599.99", "100495.41")] {
        let name = format!("Loan {interest}");
        let terms = json!({ "method": "annuity", "every": 1, "day_count": "30/360", "rate": "6" });
        let loan = json!({ "kind": "loan", "name": name, "bank": "ADCB", "account_id": acc, "amount": "120000",
                           "start": "2026-01-01", "expiry": "2027-01-01", "loan": terms });
        let loan = u.ok("POST", &path, Some(loan)).await;
        let csv = format!(
            "01/01/2026;Draw;D{interest};;120000\n01/02/2026;First;I{interest};10327.97;\n\
             01/03/2026;Second;J{interest};10327.97;\n"
        );
        let lines = statement(&mut u, &base, &acc, &csv).await;
        let line = |k: &str| &lines[format!("{k}{interest}").as_str()];
        take(&mut u, &base, line("D"), &loan, "drawdown").await;
        let (status, res) = repay(&mut u, &base, line("I"), &loan, Some(interest), false).await;
        assert_eq!(status, StatusCode::OK, "{res}");
        take(&mut u, &base, line("J"), &loan, "instalment").await;
        let f = u.ok("GET", &format!("{path}/{}", loan["id"].as_str().unwrap()), None).await;
        // 120,000 less 9,727.96 (or .98) and 9,776.61.
        assert_eq!(dec(f["outstanding"].as_str().unwrap()), dec(owed));
        let paid: Vec<_> = f["schedule"].as_array().unwrap()[..3].iter().map(|r| r["paid"] == true).collect();
        assert_eq!(paid, [true, true, false]);
    }
}

/// The bank's tax invoice for a June commission arrives in August, with the April-June return filed: the purchase
/// stays as filed, the refusal names box 9's adjustment column, and the VAT is in the July-September return.
#[tokio::test]
async fn a_late_commission_invoice_goes_in_the_open_return() {
    let Some((_, _, mut u, base, acc)) = setup("late-invoice").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-04-01", "ct_year_end_month": 12 });
    u.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let bond = json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "performance", "name": "Bond",
                       "bank": "Mashreq", "reference": "PG-9", "account_id": acc, "counterparty": "Al Reem Developers",
                       "amount": "50000", "start": "2026-06-01", "expiry": "2026-12-31", "commission_percent": "1.5",
                       "commission_months": 3 });
    let bond = u.ok("POST", &format!("{base}/bank/facilities"), Some(bond)).await;
    let lines = statement(&mut u, &base, &acc, "01/06/2026;BG COMMISSION PG-9;G;196.88;\n").await;
    let matched = take(&mut u, &base, &lines["G"], &bond, "charge").await;
    let (q2, q3) = (format!("{base}/filings/vat/2026-04-01"), format!("{base}/filings/vat/2026-07-01"));
    for item in fiscenvo::filings::VAT_CHECKLIST {
        u.ok("POST", &format!("{q2}/confirm"), Some(json!({ "item": item }))).await;
    }
    u.ok("POST", &format!("{q2}/approve"), Some(json!({}))).await;
    let filed = json!({ "reference": "VAT-Q2", "filed_at": "2026-07-20" });
    u.ok("POST", &format!("{q2}/mark-filed"), Some(filed)).await;

    let expense = format!("{base}/expenses/{}", matched["links"][0]["id"].as_str().unwrap());
    let mut fee = u.ok("GET", &expense, None).await;
    fee["document_number"] = json!("BG-2026");
    let (status, err) = u.call("PUT", &expense, Some(fee.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "recovers nothing more");
    (fee["received_on"], fee["recoverable_percent"]) = (json!("2026-08-05"), json!("100"));
    let (status, err) = u.call("PUT", &expense, Some(fee)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("late_tax_invoice")), "{err}");

    // 187.50 at 5% is 9.38 (9.375).
    u.ok("PUT", &q3, Some(json!({ "adjustments": { "9": "9.38" } }))).await;
    for (period, column, want) in [(&q2, "vat", "0"), (&q3, "vat", "0"), (&q3, "adjustment", "9.38")] {
        let v = u.ok("GET", period, None).await;
        let row = v["vat"]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "9").unwrap();
        assert_eq!(dec(row[column].as_str().unwrap()), dec(want), "{column}");
    }
    assert_eq!(balance(&mut u, &base, "2026-06-30", "7100").await, dec("196.88"));
}

/// A custom schedule whose first instalment is interest only: before any repayment nothing is paid; its repayment
/// (AED 40 followed by AED 60) is interest out of what accrued (2620), the
/// principal outstanding stays AED 10,000, and the next instalment repays the principal in full.
#[tokio::test]
async fn an_interest_only_instalment_repays_no_principal() {
    let Some((_, _, mut ceo, base, acc)) = setup("io").await else { return };
    let schedule = json!([{ "date": "2026-02-01", "principal": "0", "interest": "100" },
                          { "date": "2026-03-01", "principal": "10000", "interest": "100" }]);
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Bridge loan", "bank": "ADCB", "reference": "BL-7", "account_id": acc, "amount": "10000",
                         "start": "2026-01-01", "expiry": "2026-03-01", "loan": { "rate": "12", "method": "custom", "schedule": schedule } })),
        )
        .await;
    let paid = |f: &Value| (f["schedule"][0]["paid"].as_bool(), f["schedule"][1]["paid"].as_bool());
    assert_eq!(paid(&loan), (Some(false), Some(false)), "nothing is paid before a repayment: {loan}");
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/01/2026;LOAN BL-7;D;;10,000.00\n01/02/2026;LOAN INSTALMENT BL-7;I;40.00;\n02/02/2026;LOAN BL-7;K;60.00;\n",
    )
    .await;
    take(&mut ceo, &base, &lines["D"], &loan, "drawdown").await;
    // Not the 100 the schedule expects, so matched by hand with the interest the statement shows.
    let link = |interest: Option<&str>| json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "instalment", "interest": interest }] });
    let path = format!("{base}/bank/transactions/{}/match", lines["I"]);
    let (status, err) = ceo.call("POST", &path, Some(link(None))).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")));
    ceo.ok("POST", &path, Some(link(Some("40.00")))).await;
    assert_eq!(
        (balance(&mut ceo, &base, "2026-02-01", "2610").await, balance(&mut ceo, &base, "2026-02-01", "2620").await),
        (dec("-10000"), dec("-60")),
        "only part of the interest is paid, no principal"
    );
    let f = ceo.ok("GET", &format!("{base}/bank/facilities/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!(paid(&f), (Some(false), Some(false)));
    take(&mut ceo, &base, &lines["K"], &loan, "instalment").await;
    let f = ceo.ok("GET", &format!("{base}/bank/facilities/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!((dec(f["outstanding"].as_str().unwrap()), paid(&f)), (dec("10000"), (Some(true), Some(false))), "{f}");
    let lines = statement(&mut ceo, &base, &acc, "01/03/2026;LOAN INSTALMENT BL-7;J;10,100.00;\n").await;
    take(&mut ceo, &base, &lines["J"], &loan, "instalment").await;
    for code in ["2610", "2620"] {
        assert_eq!(balance(&mut ceo, &base, "2026-03-31", code).await, dec("0"), "{code}");
    }
}

/// A variable-rate loan (EIBOR-linked): the bank charged 180, 120 and 60 against the schedule's 150, 100 and 50, so each
/// repayment is matched with the interest its statement shows (refused without it): 10,000 of principal, and of the
/// interest what accrued out of 2620, the excess as the interest expense. 2610 follows the bank's balance and the last
/// debit closes the loan. On a fixed rate the bank's statement split (`interest`) is taken as it is, and an instalment
/// the schedule asks is never the payoff, even when it covers the principal outstanding.
#[tokio::test]
async fn a_variable_rate_repayment_books_the_banks_interest() {
    let Some((_, _, mut ceo, base, acc)) = setup("eibor").await else { return };
    let schedule = json!([{ "date": "2026-02-01", "principal": "10000", "interest": "150" },
                          { "date": "2026-03-01", "principal": "10000", "interest": "100" },
                          { "date": "2026-04-01", "principal": "10000", "interest": "50" }]);
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "EIBOR term loan", "bank": "ADCB", "reference": "VL-9", "account_id": acc, "amount": "30000",
                         "start": "2026-01-01", "expiry": "2026-04-01",
                         "loan": { "rate": "6", "method": "custom", "schedule": schedule, "variable": true } })),
        )
        .await;
    assert_eq!(loan["loan"]["variable"], true, "{loan}");
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/01/2026;LOAN VL-9;D;;30,000.00
01/02/2026;LOAN INSTALMENT VL-9;I1;10,180.00;
         01/03/2026;LOAN INSTALMENT VL-9;I2;10,120.00;
01/04/2026;LOAN INSTALMENT VL-9;I3;10,060.00;
",
    )
    .await;
    take(&mut ceo, &base, &lines["D"], &loan, "drawdown").await;
    let link = |interest: Option<&str>| json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "instalment", "interest": interest }] });
    let (status, err) =
        ceo.call("POST", &format!("{base}/bank/transactions/{}/match", lines["I1"]), Some(link(None))).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")));
    let pay = async |b: &mut Browser, line: &str, interest: &str| {
        b.ok("POST", &format!("{base}/bank/transactions/{line}/match"), Some(link(Some(interest)))).await;
    };
    pay(&mut ceo, &lines["I1"], "180").await;
    let tb = async |b: &mut Browser, on: &str| {
        let mut out = Vec::new();
        for code in ["2610", "2620", "7150"] {
            out.push(balance(b, &base, on, code).await);
        }
        out
    };
    assert_eq!(tb(&mut ceo, "2026-02-01").await, [dec("-20000"), dec("0"), dec("180")], "the bank's 20,000 left");
    pay(&mut ceo, &lines["I2"], "120").await;
    assert_eq!(tb(&mut ceo, "2026-03-01").await, [dec("-10000"), dec("0"), dec("300")]);
    pay(&mut ceo, &lines["I3"], "60").await;
    assert_eq!(tb(&mut ceo, "2026-12-31").await, [dec("0"), dec("0"), dec("360")], "all the bank charged");
    let f = ceo.ok("GET", &format!("{base}/bank/facilities/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!(dec(f["outstanding"].as_str().unwrap()), dec("0"), "{f}");

    // A fixed rate with a small last instalment: the 10,200 the schedule asks first covers the 10,100 outstanding, and
    // is still that instalment.
    let schedule = json!([{ "date": "2026-02-01", "principal": "10000", "interest": "200" },
                          { "date": "2026-03-01", "principal": "100", "interest": "1" }]);
    let fixed = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Fixed loan", "bank": "ADCB", "reference": "FL-3", "account_id": acc, "amount": "10100",
                         "start": "2026-01-01", "expiry": "2026-03-01", "loan": { "rate": "6", "method": "custom", "schedule": schedule } })),
        )
        .await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/01/2026;LOAN FL-3;FD;;10,100.00
01/02/2026;LOAN INSTALMENT FL-3;F1;10,200.00;
         01/03/2026;LOAN INSTALMENT FL-3;F2;101.00;
",
    )
    .await;
    take(&mut ceo, &base, &lines["FD"], &fixed, "drawdown").await;
    take(&mut ceo, &base, &lines["F1"], &fixed, "instalment").await;
    let f = ceo.ok("GET", &format!("{base}/bank/facilities/{}", fixed["id"].as_str().unwrap()), None).await;
    assert_eq!((dec(f["outstanding"].as_str().unwrap()), f["status"].as_str()), (dec("100"), Some("open")), "{f}");
    // The statement's split: more interest than the principal left allows is refused, then 1 of interest closes it.
    let with = |interest: &str| json!({ "links": [{ "kind": "facility", "id": fixed["id"], "part": "instalment", "interest": interest }] });
    let path = format!("{base}/bank/transactions/{}/match", lines["F2"]);
    for (interest, code) in [("0", "exceeds_balance"), ("101.01", "out_of_range"), ("-1", "out_of_range")] {
        let (status, err) = ceo.call("POST", &path, Some(with(interest))).await;
        assert_eq!(
            (status, err["fields"]["links"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{interest}"
        );
    }
    let t = ceo.ok("POST", &path, Some(with("1"))).await;
    assert_eq!(t["splits"][0]["amount"], "100.00", "{t}");
    let f = ceo.ok("GET", &format!("{base}/bank/facilities/{}", fixed["id"].as_str().unwrap()), None).await;
    assert_eq!(dec(f["outstanding"].as_str().unwrap()), dec("0"), "{f}");
    // Only an instalment has interest of its own.
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "02/03/2026;LOAN VL-9;X;;5.00
",
    )
    .await;
    let drawn = json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "drawdown", "interest": "1" }] });
    let (status, err) = ceo.call("POST", &format!("{base}/bank/transactions/{}/match", lines["X"]), Some(drawn)).await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("facility_part")));
}

#[tokio::test]
async fn partial_draw_payoff() {
    let Some((_, _, mut u, base, acc)) = setup("partdraw").await else { return };
    let path = format!("{base}/bank/facilities");
    let loan=u.ok("POST",&path,Some(json!({"kind":"loan","name":"Term loan","bank":"ADCB","account_id":acc,"amount":"10000","start":"2026-01-01","expiry":"2026-04-01","loan":{"method":"bullet","day_count":"30/360","rate":"12"}}))).await;
    let lines = statement(&mut u, &base, &acc, "01/01/2026;Draw;D;;8000\n01/02/2026;Final;F;8080;\n").await;
    let line = |k: &str| format!("{base}/bank/transactions/{}", lines[k]);
    u.ok(
        "POST",
        &format!("{}/match", line("D")),
        Some(json!({"links":[{"kind":"facility","id":loan["id"],"part":"drawdown"}]})),
    )
    .await;
    let (status, res) = repay(&mut u, &base, &lines["F"], &loan, Some("80"), true).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    for (code, v) in [("2610", "0"), ("2620", "0"), ("7150", "80")] {
        assert_eq!(balance(&mut u, &base, "2026-04-01", code).await, dec(v));
    }
    let got = u.ok("GET", &format!("{path}/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!(got["schedule"][0]["paid"], true);
    u.ok("POST", &format!("{}/reset", line("F")), None).await;
    assert_eq!(balance(&mut u, &base, "2026-04-01", "2620").await, dec("-300"));
}

/// A loan with the bank's own schedule (date, principal, interest), drawn in full on 1 January.
async fn bank_loan(b: &mut Browser, base: &str, acc: &str, amount: &str, rows: &[[&str; 3]], variable: bool) -> Value {
    let schedule: Vec<Value> =
        rows.iter().map(|[d, p, i]| json!({ "date": d, "principal": p, "interest": i })).collect();
    let loan = b
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Term loan", "bank": "ADCB", "account_id": acc, "amount": amount,
                         "start": "2026-01-01", "expiry": rows.last().unwrap()[0],
                         "loan": { "rate": "6", "method": "custom", "schedule": schedule, "variable": variable } })),
        )
        .await;
    let lines = statement(b, base, acc, &format!("01/01/2026;LOAN DRAWDOWN;D{amount};;{amount}\n")).await;
    take(b, base, &lines[&format!("D{amount}")], &loan, "drawdown").await;
    loan
}

/// Matches line `tx` to `loan` as an instalment, with the bank's `interest` and final settlement mark when given.
async fn repay(
    b: &mut Browser,
    base: &str,
    tx: &str,
    loan: &Value,
    interest: Option<&str>,
    payoff: bool,
) -> (StatusCode, Value) {
    let link =
        json!({ "kind": "facility", "id": loan["id"], "part": "instalment", "interest": interest, "payoff": payoff });
    b.call("POST", &format!("{base}/bank/transactions/{tx}/match"), Some(json!({ "links": [link] }))).await
}

/// POSTs `body` to `path` with a new API token of the write scope: JSON-RPC when `path` is the MCP server's.
async fn with_token(app: &Router, b: &mut Browser, base: &str, path: &str, body: Value) -> (StatusCode, Value) {
    b.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = b
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Books", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
    let status = res.status();
    let bytes = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// What a matched line posts: account → amount.
fn splits(t: &Value) -> std::collections::BTreeMap<String, rust_decimal::Decimal> {
    t["splits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["account"].as_str().unwrap().into(), dec(x["amount"].as_str().unwrap())))
        .collect()
}

async fn outstanding(b: &mut Browser, base: &str, loan: &Value) -> rust_decimal::Decimal {
    let f = b.ok("GET", &format!("{base}/bank/facilities/{}", loan["id"].as_str().unwrap()), None).await;
    dec(f["outstanding"].as_str().unwrap())
}

/// A variable-rate loan of 30,000 (10,000 with 150, 100 and 50 of scheduled interest) paid off on 1 March with 20,090:
/// EIBOR fell, so 90 of it is interest, not the schedule's 100, and not the 9,990 that guessing the rest as interest
/// would book. Every repayment of a variable rate needs the statement's interest, even one of exactly the scheduled
/// instalment, whose split is only an estimate: suggested at medium confidence as needing it, never accepted by "accept
/// clear matches". Refused until the statement's interest is typed, it then clears 2610
/// and 2620, and the year's interest expense, on the books and in the Corporate Tax return's net interest (Decree-Law
/// 47/2022 Art. 30), is the 240 the bank charged.
#[tokio::test]
async fn a_variable_rate_early_payoff_takes_the_banks_interest() {
    let Some((_, _, mut ceo, base, acc)) = setup("payoff").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let rows = [["2026-02-01", "10000", "150"], ["2026-03-01", "10000", "100"], ["2026-04-01", "10000", "50"]];
    let loan = bank_loan(&mut ceo, &base, &acc, "30000", &rows, true).await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/02/2026;ADCB LOAN INSTALMENT;I1;10,150.00;\n01/03/2026;LOAN SETTLEMENT;P;20,090.00;\n",
    )
    .await;
    // Exactly the instalment the schedule asks, on its day with the bank's name, but at a variable rate: suggested as
    // the schedule's estimate that needs the statement's interest, and never accepted by itself.
    let s = ceo.ok("GET", &format!("{base}/bank/transactions/{}/suggestions", lines["I1"]), None).await;
    let c = s.as_array().unwrap().iter().find(|c| c["kind"] == "facility").cloned().unwrap_or_default();
    assert_eq!((&c["confidence"], &c["interest_required"]), (&json!("medium"), &json!(true)), "{s}");
    let accepted = ceo.ok("POST", &format!("{base}/bank/accept-suggestions"), Some(json!({}))).await;
    assert_eq!(accepted["matched"], 0, "{accepted}");
    let (status, err) = repay(&mut ceo, &base, &lines["I1"], &loan, None, false).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")), "{err}");
    let (status, t) = repay(&mut ceo, &base, &lines["I1"], &loan, Some("150"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(splits(&t), [("2610".into(), dec("10000")), ("2620".into(), dec("150"))].into(), "{t}");
    let (status, err) = repay(&mut ceo, &base, &lines["P"], &loan, None, false).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")), "{err}");
    let (status, t) = repay(&mut ceo, &base, &lines["P"], &loan, Some("90"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(
        splits(&t),
        [("2610".into(), dec("20000")), ("2620".into(), dec("100")), ("7150".into(), dec("-10"))].into()
    );
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0"));
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "240")] {
        assert_eq!(balance(&mut ceo, &base, "2026-12-31", code).await, dec(want), "{code}");
    }
    let ct = ceo.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    assert_eq!(dec(ct["ct"]["interest"]["expense"].as_str().unwrap()), dec("240"), "{}", ct["ct"]["interest"]);
}

/// The bank charges less than a variable rate's schedule: 100 and 70 against 150 and 100. Each repayment settles what
/// accrued to its day, so 2620 is zero and 7150 is what the bank charged: 100, then 170. A principal of 5,000 paid ahead
/// on 10 February with no interest settles none. One of 5,000 on 20 February with 40 of the bank's interest takes them
/// out of the 100 the instalment of 1 March accrues; that instalment, with 30, then leaves 170 in all.
#[tokio::test]
async fn a_variable_rate_that_fell_leaves_no_interest_accrued() {
    let Some((_, _, mut ceo, base, acc)) = setup("rate-fell").await else { return };
    let rows = [["2026-02-01", "10000", "150"], ["2026-03-01", "10000", "100"], ["2026-04-01", "10000", "50"]];
    let loan = bank_loan(&mut ceo, &base, &acc, "30000", &rows, true).await;
    let csv = "01/02/2026;LOAN INSTALMENT;I1;10,100.00;\n10/02/2026;PREPAYMENT;P0;5,000.00;\n\
               20/02/2026;PREPAYMENT;P1;5,040.00;\n01/03/2026;LOAN INSTALMENT;I2;5,030.00;\n";
    let lines = statement(&mut ceo, &base, &acc, csv).await;
    let books =
        async |b: &mut Browser, on: &str| (balance(b, &base, on, "2620").await, balance(b, &base, on, "7150").await);
    let (status, t) = repay(&mut ceo, &base, &lines["I1"], &loan, Some("100"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(
        splits(&t),
        [("2610".into(), dec("10000")), ("2620".into(), dec("150")), ("7150".into(), dec("-50"))].into()
    );
    assert_eq!(books(&mut ceo, "2026-02-01").await, (dec("0"), dec("100")));
    let (status, t) = repay(&mut ceo, &base, &lines["P0"], &loan, Some("0"), false).await;
    // All of it is principal: the line goes to the loan's account whole.
    assert_eq!((status, t["account"].as_str(), splits(&t).is_empty()), (StatusCode::OK, Some("2610"), true), "{t}");
    let (status, t) = repay(&mut ceo, &base, &lines["P1"], &loan, Some("40"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(splits(&t), [("2610".into(), dec("5000")), ("2620".into(), dec("40"))].into());
    let (status, t) = repay(&mut ceo, &base, &lines["I2"], &loan, Some("30"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(books(&mut ceo, "2026-03-01").await, (dec("0"), dec("170")));
}

/// A first instalment of interest alone: 150 by the schedule, 100 debited. The year's interest is the bank's 100 on both
/// bases, and nothing stays accrued.
#[tokio::test]
async fn an_interest_only_instalment_costs_what_the_bank_charged_on_both_bases() {
    let Some((_, _, mut ceo, base, acc)) = setup("interest-only-fell").await else { return };
    let rows = [["2026-02-01", "0", "150"], ["2026-03-01", "30000", "100"]];
    let loan = bank_loan(&mut ceo, &base, &acc, "30000", &rows, true).await;
    let lines = statement(&mut ceo, &base, &acc, "01/02/2026;LOAN INTEREST;I1;100.00;\n").await;
    let (status, t) = repay(&mut ceo, &base, &lines["I1"], &loan, Some("100"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(splits(&t), [("2620".into(), dec("150")), ("7150".into(), dec("-50"))].into());
    for basis in ["accrual", "cash"] {
        let on = format!("2026-02-01&basis={basis}");
        let books = (balance(&mut ceo, &base, &on, "2620").await, balance(&mut ceo, &base, &on, "7150").await);
        assert_eq!(books, (dec("0"), dec("100")), "{basis}");
    }
}

/// Anything but the instalment the schedule asks next needs the bank's interest, on a fixed rate too: 452,500 on a
/// variable-rate loan of 500,000 is its 252,500 instalment and 200,000 paid ahead, all of it principal but the 2,500 of
/// interest; on a fixed-rate 10,100 with a small last instalment (10,000 + 200, then 100 + 1), 10,250 and 10,150 against
/// the 10,200 asked repay 10,050 and 9,950, never the whole loan.
#[tokio::test]
async fn a_prepayment_or_a_short_payment_needs_the_banks_interest() {
    let Some((_, _, mut ceo, base, acc)) = setup("prepay-split").await else { return };
    let rows = [["2026-02-01", "250000", "2500"], ["2026-03-01", "250000", "1250"]];
    let big = bank_loan(&mut ceo, &base, &acc, "500000", &rows, true).await;
    let lines = statement(&mut ceo, &base, &acc, "01/02/2026;LOAN INSTALMENT;X;452,500.00;\n").await;
    let (status, err) = repay(&mut ceo, &base, &lines["X"], &big, None, false).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")), "{err}");
    let (status, t) = repay(&mut ceo, &base, &lines["X"], &big, Some("2500"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(splits(&t), [("2610".into(), dec("450000")), ("2620".into(), dec("2500"))].into());
    assert_eq!(outstanding(&mut ceo, &base, &big).await, dec("50000"));

    let rows = [["2026-02-01", "10000", "200"], ["2026-03-01", "100", "1"]];
    let small = bank_loan(&mut ceo, &base, &acc, "10100", &rows, false).await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/02/2026;LOAN INSTALMENT;OVER;10,250.00;\n01/02/2026;LOAN INSTALMENT;SHORT;10,150.00;\n",
    )
    .await;
    for (line, principal, left) in [("OVER", "10050", "50"), ("SHORT", "9950", "150")] {
        let (status, err) = repay(&mut ceo, &base, &lines[line], &small, None, false).await;
        assert_eq!(
            (status, field(&err, "links")),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")),
            "{line}"
        );
        let (status, t) = repay(&mut ceo, &base, &lines[line], &small, Some("200"), false).await;
        assert_eq!(status, StatusCode::OK, "{t}");
        assert_eq!(splits(&t), [("2610".into(), dec(principal)), ("2620".into(), dec("200"))].into(), "{line}");
        assert_eq!(outstanding(&mut ceo, &base, &small).await, dec(left), "{line}");
        ceo.ok("POST", &format!("{base}/bank/transactions/{}/reset", lines[line]), None).await;
    }
}

/// A variable-rate 10,100 with a small last instalment (10,000 + 200, then 100 + 1): EIBOR rose, the bank debits 10,350
/// on 1 February. Its 350 of interest typed, 10,000 is repaid and the loan stays open for its last 100, which the bank's
/// 101 on 1 March then repays. A loan is repaid only when what is left is a fils or less, or when the payment is marked
/// as the bank's final settlement (with its interest): the bank's 100.50 with 0.60 of interest leaves 0.10 unless so
/// marked, and then closes the loan, the 0.10 its schedule still had going with the interest.
#[tokio::test]
async fn a_loan_is_repaid_only_by_its_last_principal_or_the_banks_settlement() {
    let Some((_, _, mut ceo, base, acc)) = setup("stub").await else { return };
    let rows = [["2026-02-01", "10000", "200"], ["2026-03-01", "100", "1"]];
    let loan = bank_loan(&mut ceo, &base, &acc, "10100", &rows, true).await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/02/2026;LOAN INSTALMENT;S1;10,350.00;\n01/03/2026;LOAN SETTLEMENT;F;100.50;\n01/03/2026;LOAN INSTALMENT;S2;101.00;\n",
    )
    .await;
    let (status, err) = repay(&mut ceo, &base, &lines["S1"], &loan, None, false).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")), "{err}");
    let (status, t) = repay(&mut ceo, &base, &lines["S1"], &loan, Some("350"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(
        splits(&t),
        [("2610".into(), dec("10000")), ("2620".into(), dec("200")), ("7150".into(), dec("150"))].into()
    );
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("100"));

    let reset = format!("{base}/bank/transactions/{}/reset", lines["F"]);
    let (status, err) = repay(&mut ceo, &base, &lines["F"], &loan, None, true).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("interest_required")), "{err}");
    let (status, t) = repay(&mut ceo, &base, &lines["F"], &loan, Some("0.60"), false).await;
    assert_eq!((status, splits(&t)["2610"]), (StatusCode::OK, dec("99.90")), "{t}");
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0.10"));
    ceo.ok("POST", &reset, None).await;
    // A fils short of the app's principal is the payoff.
    let (status, t) = repay(&mut ceo, &base, &lines["F"], &loan, Some("0.51"), false).await;
    assert_eq!((status, splits(&t)["2610"]), (StatusCode::OK, dec("100")), "{t}");
    ceo.ok("POST", &reset, None).await;
    let (status, t) = repay(&mut ceo, &base, &lines["F"], &loan, Some("0.60"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(
        splits(&t),
        [("2610".into(), dec("100")), ("2620".into(), dec("1")), ("7150".into(), dec("-0.50"))].into()
    );
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0"));
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "350.50")] {
        assert_eq!(balance(&mut ceo, &base, "2026-12-31", code).await, dec(want), "{code}");
    }
    let (status, err) = repay(&mut ceo, &base, &lines["S2"], &loan, None, false).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("loan_repaid")), "{err}");
    ceo.ok("POST", &reset, None).await;
    // The bank's last instalment, exactly as the schedule asks it, with its 1 of interest typed (a variable rate).
    let (status, t) = repay(&mut ceo, &base, &lines["S2"], &loan, Some("1"), false).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(splits(&t), [("2610".into(), dec("100")), ("2620".into(), dec("1"))].into());
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0"));
}

/// Before the schedule's last instalment the bank's final settlement closes a loan only when its own split leaves no more
/// than AED 1.00 of the app's principal: the 30,000 variable-rate loan (10,000 with 150, 100 and 50 of interest), its
/// first instalment paid. The ordinary 10,100 of 1 March, its 100 of interest typed and marked as the final settlement,
/// repays 10,000 of the 20,000 owed with an instalment still to come: refused, not closed with 10,000 taken off interest
/// expense (Decree-Law 47/2022 Art. 30). A payoff of 20,098.99 with 100 of interest leaves 1.01, refused; 20,099 leaves
/// 1.00 and closes it.
#[tokio::test]
async fn a_final_settlement_leaving_principal_is_refused() {
    let Some((_, _, mut ceo, base, acc)) = setup("payoff-short").await else { return };
    let rows = [["2026-02-01", "10000", "150"], ["2026-03-01", "10000", "100"], ["2026-04-01", "10000", "50"]];
    let loan = bank_loan(&mut ceo, &base, &acc, "30000", &rows, true).await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/02/2026;LOAN INSTALMENT;I1;10,150.00;\n01/03/2026;LOAN INSTALMENT;I2;10,100.00;\n\
         01/03/2026;LOAN SETTLEMENT;OVER;20,098.99;\n01/03/2026;LOAN SETTLEMENT;F;20,099.00;\n",
    )
    .await;
    assert_eq!(repay(&mut ceo, &base, &lines["I1"], &loan, Some("150"), false).await.0, StatusCode::OK);
    for line in ["I2", "OVER"] {
        let (status, err) = repay(&mut ceo, &base, &lines[line], &loan, Some("100"), true).await;
        assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("principal_left")), "{err}");
        assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("20000"));
    }
    let (status, t) = repay(&mut ceo, &base, &lines["F"], &loan, Some("100"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(splits(&t)["2610"], dec("20000"), "{t}");
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0"));
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "249")] {
        assert_eq!(balance(&mut ceo, &base, "2026-12-31", code).await, dec(want), "{code}");
    }
}

/// The bank's final settlement closes a loan without asking only from 7 days before the last instalment it leaves due:
/// a bullet loan of 1,000,000 at 5% due on 31 December 2025, prepaid with 420,000 on 30 June (20,000 of it interest)
/// and marked as the final settlement by mistake, is refused, not closed with the 600,000 the bank still holds taken off
/// interest expense (Decree-Law 47/2022 Art. 30); so is 1,040,000 (50,000 of interest) on 23 December, 8 days early,
/// while on 24 December it closes the loan, 7150 ending at the 40,000 the bank charged net of the 10,000 its schedule
/// had left. An amortising loan's partial prepayment in its last period, before the last instalment is due, is refused
/// too.
#[tokio::test]
async fn a_final_settlement_before_the_last_instalment_is_due_is_refused() {
    let Some((_, _, mut ceo, base, acc)) = setup("payoff-bullet").await else { return };
    let bullet = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(
                json!({ "kind": "loan", "name": "Bullet loan", "bank": "ADCB", "account_id": acc, "amount": "1000000",
                         "start": "2025-01-01", "expiry": "2025-12-31", "loan": { "rate": "5", "method": "bullet" } }),
            ),
        )
        .await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/01/2025;LOAN DRAWDOWN;BD;;1,000,000.00\n30/06/2025;PARTIAL SETTLEMENT;BP;420,000.00;\n\
         23/12/2025;LOAN SETTLEMENT;BE;1,040,000.00;\n24/12/2025;LOAN SETTLEMENT;BF;1,040,000.00;\n",
    )
    .await;
    take(&mut ceo, &base, &lines["BD"], &bullet, "drawdown").await;
    for (line, interest) in [("BP", "20000"), ("BE", "50000")] {
        let (status, err) = repay(&mut ceo, &base, &lines[line], &bullet, Some(interest), true).await;
        assert_eq!(
            (status, field(&err, "links")),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("principal_left")),
            "{line}"
        );
        assert_eq!(outstanding(&mut ceo, &base, &bullet).await, dec("1000000"), "{line}");
    }
    let (status, t) = repay(&mut ceo, &base, &lines["BF"], &bullet, Some("50000"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(outstanding(&mut ceo, &base, &bullet).await, dec("0"));
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "40000")] {
        assert_eq!(balance(&mut ceo, &base, "2025-12-31", code).await, dec(want), "{code}");
    }

    let rows = [["2026-02-01", "10000", "150"], ["2026-03-01", "10000", "100"], ["2026-04-01", "10000", "50"]];
    let loan = bank_loan(&mut ceo, &base, &acc, "30000", &rows, false).await;
    let csv = "01/02/2026;LOAN INSTALMENT;I1;10,150.00;\n01/03/2026;LOAN INSTALMENT;I2;10,100.00;\n\
               15/03/2026;PARTIAL PREPAYMENT;Q;5,050.00;\n";
    let lines = statement(&mut ceo, &base, &acc, csv).await;
    take(&mut ceo, &base, &lines["I1"], &loan, "instalment").await;
    take(&mut ceo, &base, &lines["I2"], &loan, "instalment").await;
    let (status, err) = repay(&mut ceo, &base, &lines["Q"], &loan, Some("50"), true).await;
    assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("principal_left")), "{err}");
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("10000"));
}

/// Instalments matched at the schedule's split repay less principal than the bank took (of the 10,200 of 1 March the
/// bank took 10,150 of principal and 50 of interest, not 10,000 and 200), so its final settlement leaves 150 of the app's
/// principal. From the last instalment on that is the bank's figure: 9,870 with 20 of interest on 1 April closes the
/// 30,000 loan and books the 150 against interest, which ends at the 370 the bank charged (Decree-Law 47/2022 Art. 30).
/// Paid off early, on 1 March with an instalment still to come, the same gap waits for the user's confirmation of that
/// gap to the fils: the bank screen shows it from the candidate's outstanding principal, and another figure, or a
/// figure the loan no longer leaves, is asked again (`principal_left`).
#[tokio::test]
async fn a_final_settlement_trues_up_interest_the_schedule_split_differently() {
    let rows = [["2026-02-01", "10000", "300"], ["2026-03-01", "10000", "200"], ["2026-04-01", "10000", "100"]];
    let Some((_, _, mut ceo, base, acc)) = setup("payoff-drift").await else { return };
    let loan = bank_loan(&mut ceo, &base, &acc, "30000", &rows, false).await;
    let csv = "01/02/2026;LOAN INSTALMENT;I1;10,300.00;\n01/03/2026;LOAN INSTALMENT;I2;10,200.00;\n\
               01/04/2026;LOAN SETTLEMENT;F;9,870.00;\n";
    let lines = statement(&mut ceo, &base, &acc, csv).await;
    take(&mut ceo, &base, &lines["I1"], &loan, "instalment").await;
    take(&mut ceo, &base, &lines["I2"], &loan, "instalment").await;
    let (status, t) = repay(&mut ceo, &base, &lines["F"], &loan, Some("20"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    let trued = t["splits"].as_array().unwrap().iter().find(|x| x["account"] == "7150").cloned().unwrap();
    assert_eq!(dec(trued["amount"].as_str().unwrap()), dec("-230"), "{t}");
    assert!(trued["note"].as_str().is_some_and(|n| n.contains("AED 150.00")), "{t}");
    assert!(t.get("warnings").is_none(), "one Tax Period: {t}");
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0"));
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "370")] {
        assert_eq!(balance(&mut ceo, &base, "2026-12-31", code).await, dec(want), "{code}");
    }

    let Some((app, _, mut ceo, base, acc)) = setup("payoff-confirmed").await else { return };
    let loan = bank_loan(&mut ceo, &base, &acc, "30000", &rows, false).await;
    let csv = "01/02/2026;LOAN INSTALMENT;I1;10,300.00;\n01/03/2026;LOAN SETTLEMENT;P;19,950.00;\n";
    let lines = statement(&mut ceo, &base, &acc, csv).await;
    take(&mut ceo, &base, &lines["I1"], &loan, "instalment").await;
    let found = ceo.ok("GET", &format!("{base}/bank/transactions/{}/candidates", lines["P"]), None).await;
    let offered =
        found.as_array().unwrap().iter().find(|c| c["id"] == loan["id"] && c["part"] == "instalment").cloned();
    assert_eq!(offered.map(|c| dec(c["outstanding"].as_str().unwrap())), Some(dec("20000")), "{found}");
    let path = format!("{base}/bank/transactions/{}/match", lines["P"]);
    let link = |gap: Value| {
        json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "instalment", "interest": "100",
                            "payoff": true, "book_gap": gap }] })
    };
    for (gap, code) in [
        (Value::Null, "principal_left"),
        (json!("149.99"), "principal_left"),
        (json!("150.01"), "principal_left"),
        (json!(true), "invalid_decimal"),
    ] {
        let (status, err) = ceo.call("POST", &path, Some(link(gap.clone()))).await;
        let refused = field(&err, "links").or(field(&err, "book_gap")).or(err["error"].as_str());
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{gap}: {err}");
        if code == "principal_left" {
            assert_eq!(refused, Some(code), "{gap}: {err}");
        }
        assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("20000"), "{gap}");
    }
    // The user's call: an API token needs the full scope, over REST and MCP alike (an assistant asks in the chat).
    let (status, err) = with_token(&app, &mut ceo, &base, &path, link(json!("150.00"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")), "{err}");
    let mut args = link(json!("150.00"));
    args["transaction_id"] = json!(lines["P"]);
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": { "name": "reconcile_bank_transaction", "arguments": args } });
    let (_, res) = with_token(&app, &mut ceo, &base, "/mcp", call).await;
    assert_eq!(res["result"]["isError"], true, "{res}");
    assert!(res["result"].to_string().contains("full scope"), "{res}");
    // The assistant reads the loan's principal outstanding before it asks: the gap is that less the line's principal.
    let call = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                       "params": { "name": "suggest_bank_matches", "arguments": { "transaction_id": lines["P"] } } });
    let (_, res) = with_token(&app, &mut ceo, &base, "/mcp", call).await;
    let loans = &res["result"]["structuredContent"]["loans"];
    assert_eq!(
        (loans[0]["id"].as_str(), loans[0]["outstanding"].as_str().map(dec)),
        (loan["id"].as_str(), Some(dec("20000"))),
        "{res}"
    );
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("20000"));
    ceo.ok("POST", &path, Some(link(json!("150.00")))).await;
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0"));
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "250")] {
        assert_eq!(balance(&mut ceo, &base, "2026-12-31", code).await, dec(want), "{code}");
    }
}

/// The loan of 20,000 from 1 November 2025: 10,000 with 200 of interest on 1 December 2025, 5,000 with 100 on 1 January
/// 2026 and 5,000 with 50 on 1 February 2026, its drawdown and first instalment matched (and, with `file_2025`, the
/// 2025 Corporate Tax return filed), then its second instalment at the schedule's split: the 1 February settlement is
/// left to match. Returns the company's base path, the loan and the lines.
async fn earlier_loan(
    who: &str,
    file_2025: bool,
) -> Option<(Router, Browser, String, Value, std::collections::HashMap<String, String>)> {
    let (app, _, mut ceo, base, acc) = setup(who).await?;
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let schedule = json!([{ "date": "2025-12-01", "principal": "10000", "interest": "200" },
                          { "date": "2026-01-01", "principal": "5000", "interest": "100" },
                          { "date": "2026-02-01", "principal": "5000", "interest": "50" }]);
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Term loan", "bank": "ADCB", "account_id": acc, "amount": "20000",
                         "start": "2025-11-01", "expiry": "2026-02-01",
                         "loan": { "rate": "6", "method": "custom", "schedule": schedule } })),
        )
        .await;
    let csv = "01/11/2025;LOAN DRAWDOWN;D;;20,000.00\n01/12/2025;LOAN INSTALMENT;I1;10,200.00;\n\
               01/01/2026;LOAN INSTALMENT;I2;5,100.00;\n01/02/2026;LOAN SETTLEMENT;F;4,880.00;\n\
               01/02/2026;LOAN SETTLEMENT;Z;5,050.00;\n";
    let mut lines = statement(&mut ceo, &base, &acc, csv).await;
    lines.insert("account".into(), acc);
    take(&mut ceo, &base, &lines["D"], &loan, "drawdown").await;
    take(&mut ceo, &base, &lines["I1"], &loan, "instalment").await;
    if file_2025 {
        let ct = format!("{base}/filings/ct/2025-01-01");
        for item in fiscenvo::filings::CT_CHECKLIST {
            ceo.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
        }
        ceo.ok("POST", &format!("{ct}/approve"), None).await;
        ceo.ok("POST", &format!("{ct}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-01-15" })))
            .await;
    }
    take(&mut ceo, &base, &lines["I2"], &loan, "instalment").await;
    Some((app, ceo, base, loan, lines))
}

/// A final settlement's true-up of interest that instalments of earlier Tax Periods overstated lands in its own period,
/// while those periods' returns deducted it (Decree-Law 47/2022 Art. 30). Its share of each earlier period is in
/// proportion to the interest that period's instalments booked: of the 150 the 1 February 2026 settlement leaves, 100
/// is 2025's (200 of the 300) and 50 stays with 2026. The match says so, however the line is matched: from the
/// statement, by hand, or netting the 7150 line to nothing (200 of interest of which the 50 accrued, so the 150 true-up
/// and the 150 beyond what accrued cancel out). The Corporate Tax return of 2026 warns with a link to 2025, that of 2025
/// does not; an instalment from before Corporate Tax (a period starting before 1 June 2023) is never named.
#[tokio::test]
async fn a_true_up_of_earlier_tax_periods_interest_is_flagged() {
    let Some((_, mut ceo, base, loan, lines)) = earlier_loan("payoff-periods", false).await else { return };
    let warned = json!([{ "code": "interest_trued_up", "amount": "150.00", "status": "open",
                          "periods": [{ "start": "2025-01-01", "amount": "100.00", "status": "open" }] }]);
    let (status, t) = repay(&mut ceo, &base, &lines["Z"], &loan, Some("200"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(splits(&t), [("2610".into(), dec("5000")), ("2620".into(), dec("50"))].into(), "{t}");
    assert_eq!(t["warnings"], warned, "{t}");
    let ct = ceo.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    let check = ct["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_loan_interest_trued_up").cloned();
    assert_eq!(
        check.map(|c| (c["severity"].clone(), c["refs"].clone())),
        Some((json!("warning"), json!(["2025-01-01"])))
    );
    let shares = &ct["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_loan_interest_trued_up").unwrap()["detail"]
        [0];
    assert_eq!((&shares["amount"], &shares["periods"]), (&warned[0]["amount"], &warned[0]["periods"]), "{shares}");
    let ct = ceo.ok("GET", &format!("{base}/filings/ct/2025-01-01"), None).await;
    assert!(!ct["checks"].as_array().unwrap().iter().any(|c| c["code"] == "ct_loan_interest_trued_up"), "{ct}");

    // By hand: an entry on the account matched to the loan answers the same.
    let Some((_, mut ceo, base, loan, lines)) = earlier_loan("payoff-entry", false).await else { return };
    let entry = json!({ "date": "2026-02-01", "amount": "-4880", "description": "Loan settlement",
                        "facility": { "kind": "facility", "id": loan["id"], "part": "instalment", "interest": "30",
                                      "payoff": true } });
    let t = ceo.ok("POST", &format!("{base}/bank/accounts/{}/entries", lines["account"]), Some(entry)).await;
    assert_eq!(t["warnings"], warned, "{t}");

    // Before Corporate Tax: drawn 1 April 2023, an instalment on 1 May 2023 and one on 1 May 2024, settled on 1 May 2025
    // leaving 150: only 2024 is named, with its share of the 150 (100 of the 300 of interest: 50).
    let Some((_, _, mut ceo, base, acc)) = setup("payoff-pre-ct").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let schedule = json!([{ "date": "2023-05-01", "principal": "10000", "interest": "200" },
                          { "date": "2024-05-01", "principal": "5000", "interest": "100" },
                          { "date": "2025-05-01", "principal": "5000", "interest": "50" }]);
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Term loan", "bank": "ADCB", "account_id": acc, "amount": "20000",
                         "start": "2023-04-01", "expiry": "2025-05-01",
                         "loan": { "rate": "6", "method": "custom", "schedule": schedule } })),
        )
        .await;
    let csv = "01/04/2023;LOAN DRAWDOWN;D;;20,000.00\n01/05/2023;LOAN INSTALMENT;I1;10,200.00;\n\
               01/05/2024;LOAN INSTALMENT;I2;5,100.00;\n01/05/2025;LOAN SETTLEMENT;F;4,880.00;\n";
    let lines = statement(&mut ceo, &base, &acc, csv).await;
    take(&mut ceo, &base, &lines["D"], &loan, "drawdown").await;
    take(&mut ceo, &base, &lines["I1"], &loan, "instalment").await;
    take(&mut ceo, &base, &lines["I2"], &loan, "instalment").await;
    let (status, t) = repay(&mut ceo, &base, &lines["F"], &loan, Some("30"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(
        t["warnings"][0]["periods"],
        json!([{ "start": "2024-01-01", "amount": "50.00", "status": "open" }]),
        "{t}"
    );
}

/// The check and the match name the status of each return a true-up concerns, read live: each earlier period's and the
/// settlement period's own. The 2026 return approved before the settlement is matched still lists the shares under its
/// check, though the figures it approved hold none, and lists 2025 as filed once it is, without that counting as a
/// change of what was approved.
#[tokio::test]
async fn a_true_up_names_the_status_of_each_return() {
    let Some((_, mut ceo, base, loan, lines)) = earlier_loan("payoff-status", false).await else { return };
    let approve = async |ceo: &mut Browser, ct: &str| {
        for item in fiscenvo::filings::CT_CHECKLIST {
            ceo.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
        }
        ceo.ok("POST", &format!("{ct}/approve"), None).await;
    };
    let (ct25, ct26) = (format!("{base}/filings/ct/2025-01-01"), format!("{base}/filings/ct/2026-01-01"));
    approve(&mut ceo, &ct26).await;
    let (status, t) = repay(&mut ceo, &base, &lines["Z"], &loan, Some("200"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    let share = |status: &str| json!([{ "start": "2025-01-01", "amount": "100.00", "status": status }]);
    assert_eq!(
        (&t["warnings"][0]["status"], &t["warnings"][0]["periods"]),
        (&json!("approved"), &share("open")),
        "{t}"
    );
    let detail = |ct: &Value| {
        let c = ct["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_loan_interest_trued_up").cloned();
        c.map(|c| (c["detail"][0]["status"].clone(), c["detail"][0]["periods"].clone()))
    };
    let ct = ceo.ok("GET", &ct26, None).await;
    assert_eq!((&ct["status"], detail(&ct)), (&json!("approved"), Some((json!("approved"), share("open")))), "{ct}");
    assert_eq!(ct["ct"].get("interest_trued_up"), None, "{}", ct["ct"]);

    approve(&mut ceo, &ct25).await;
    ceo.ok("POST", &format!("{ct25}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-02-15" })))
        .await;
    let ct = ceo.ok("GET", &ct26, None).await;
    assert_eq!(detail(&ct), Some((json!("approved"), share("filed"))), "{ct}");
    // The 2026 return reopened and approved again after the settlement: filing 2025 changes nothing it approved.
    let r = ceo.ok("POST", &format!("{ct26}/reopen"), Some(json!({ "revision": ct["revision"] }))).await;
    assert_eq!(r["status"], "open", "{r}");
    approve(&mut ceo, &ct26).await;
    assert_eq!(ceo.ok("GET", &ct26, None).await["changed_since_approval"], false);
}

/// The true-up is a warning: the app changes no Corporate Tax figure for it. The 2026 return's own computation (income,
/// interest, other deductions) is the same before and after a voluntary disclosure of the filed 2025 return adds that
/// year's share back (a row naming the loan is just a row); taking the share out of 2026 is the user's own adjustment.
#[tokio::test]
async fn a_true_up_warning_leaves_the_ct_computation_alone() {
    let Some((_, mut ceo, base, loan, lines)) = earlier_loan("payoff-alone", true).await else { return };
    let (status, t) = repay(&mut ceo, &base, &lines["F"], &loan, Some("30"), true).await;
    assert_eq!(status, StatusCode::OK, "{t}");
    let (ct25, ct26) = (format!("{base}/filings/ct/2025-01-01"), format!("{base}/filings/ct/2026-01-01"));
    let before = ceo.ok("GET", &ct26, None).await;
    assert_eq!(dec(before["ct"]["other_deductions"].as_str().unwrap_or("0")), dec("0"), "{}", before["ct"]);
    let row = json!({ "box": "taxable_income", "amount": "100", "loan": loan["id"] });
    let vd = json!({ "rows": [row], "reason": "The bank charged less interest", "aware_on": "2026-02-02" });
    let vd = ceo.ok("POST", &format!("{ct25}/disclosures"), Some(vd)).await;
    let vid = vd["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/disclosures/{vid}/approve"), None).await;
    ceo.ok(
        "POST",
        &format!("{base}/disclosures/{vid}/submit"),
        Some(json!({ "reference": "VD-25", "submitted_on": "2026-02-03" })),
    )
    .await;
    // The disclosure only lowers the 2025 loss 2026 brings in, as any disclosure would.
    let own = |f: &Value| {
        let keys = ["accounting_profit", "other_deductions", "interest", "income_before_losses"];
        keys.map(|k| f["ct"][k].clone())
    };
    let after = ceo.ok("GET", &ct26, None).await;
    assert_eq!(own(&after), own(&before));
    assert!(
        before["ct"]["interest"].is_object() && before["ct"]["income_before_losses"].is_string(),
        "{}",
        before["ct"]
    );
    let check = after["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_loan_interest_trued_up").cloned();
    assert_eq!(
        check.map(|c| c["detail"][0]["periods"].clone()),
        Some(json!([{ "start": "2025-01-01", "amount": "100.00", "status": "filed" }]))
    );
    assert_eq!(vd["rows"][0].get("loan"), None, "{vd}");
}

/// A loan that pays a supplier's bill draws on it like a bank line: AED 8,000 drawn of 10,000 leaves room for a 2,000
/// bill, not a 5,000 one.
#[tokio::test]
async fn a_loan_pays_bills_within_its_principal() {
    let Some((_, _, mut ceo, base, acc)) = setup("lb").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let terms = json!({ "rate": "0", "method": "equal", "every": 1, "day_count": "30/360" });
    let loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "Supplier finance", "bank": "ADCB", "reference": "SF-1", "account_id": acc,
                         "amount": "10000", "start": "2026-01-01", "expiry": "2027-01-01", "loan": terms })),
        )
        .await;
    let lines = statement(&mut ceo, &base, &acc, "02/02/2026;LOAN SF-1;D;;8,000.00\n").await;
    // A partial drawdown differs from the suggested full amount.
    let link = json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "drawdown" }] });
    ceo.ok("POST", &format!("{base}/bank/transactions/{}/match", lines["D"]), Some(link)).await;
    let bill = json!({ "date": "2026-02-03", "supplier_name": "Parts", "document_number": "P-5", "description": "Tools",
                       "category": "cost_of_sales", "currency": "AED", "net_amount": "5000", "vat_amount": "0",
                       "treatment": "out_of_scope", "due_date": "2026-03-03" });
    let bill = ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let events = format!("{facilities}/{}/events", loan["id"].as_str().unwrap());
    let paid =
        |amount: &str| json!({ "kind": "bill_paid", "date": "2026-02-04", "amount": amount, "expense_id": bill["id"] });
    for amount in ["5000", "2000.01"] {
        let (status, err) = ceo.call("POST", &events, Some(paid(amount))).await;
        assert_eq!(
            (status, err["fields"]["amount"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_facility")),
            "{amount}: {err}"
        );
    }
    ceo.ok("POST", &events, Some(paid("2000"))).await;
    let f = ceo.ok("GET", &format!("{facilities}/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (dec(f["drawn"].as_str().unwrap()), dec(f["outstanding"].as_str().unwrap())),
        (dec("10000"), dec("10000")),
        "{f}"
    );
    assert_eq!(balance(&mut ceo, &base, "2026-02-28", "2610").await, dec("-10000"));
}

/// A loan pays a bill brought over open at a cut-over as an ordinary payment would: after the cut-over only (the
/// opening journal holds what was owed then), so the payable it clears and the borrowing it makes both reach the books.
#[tokio::test]
async fn a_loan_pays_an_imported_bill_after_the_cutover() {
    let Some((_, _, mut ceo, base, acc)) = setup("lcut").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let terms = json!({ "rate": "0", "method": "equal", "every": 1, "day_count": "30/360" });
    let loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "Supplier finance", "bank": "ADCB", "reference": "SF-2", "account_id": acc,
                         "amount": "10000", "start": "2026-01-01", "expiry": "2027-01-01", "loan": terms })),
        )
        .await;
    let line =
        |account: &str, debit: &str, credit: &str| json!({ "account": account, "debit": debit, "credit": credit });
    let opening = json!({ "date": "2026-01-31", "memo": "Opening balances", "lines": [line("3000", "1000", "0"), line("2000", "0", "1000")] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(opening)).await;
    let rows = json!([{ "number": "OB-1", "date": "2026-01-10", "due_date": "2026-02-28", "contact": "Gulf Paper", "open": "1000" }]);
    let import = json!({ "cutover": "2026-01-31", "kind": "bills", "vat": "none", "rows": rows });
    ceo.ok("POST", &format!("{base}/opening-items/import"), Some(import)).await;
    let list = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let items = list.get("items").unwrap_or(&list).as_array().unwrap();
    let old = items.iter().find(|e| e["document_number"] == "OB-1").unwrap()["id"].clone();
    let events = format!("{facilities}/{}/events", loan["id"].as_str().unwrap());
    let paid = |date: &str| json!({ "kind": "bill_paid", "date": date, "amount": "1000", "expense_id": old });
    let (status, err) = ceo.call("POST", &events, Some(paid("2026-01-31"))).await;
    assert_eq!(
        (status, err["fields"]["date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("before_cutover")),
        "{err}"
    );
    ceo.ok("POST", &events, Some(paid("2026-02-01"))).await;
    let jan = ceo.ok("GET", &format!("{facilities}/report?date=2026-01-31"), None).await;
    assert_eq!(jan["rows"], json!([]), "a later financed payment cannot draw in January");
    let feb = ceo.ok("GET", &format!("{facilities}/report?date=2026-02-01"), None).await;
    assert_eq!(dec(feb["rows"][0][4].as_str().unwrap()), dec("1000"));
    assert_eq!(
        (balance(&mut ceo, &base, "2026-02-28", "2000").await, balance(&mut ceo, &base, "2026-02-28", "2610").await),
        (dec("0"), dec("-1000"))
    );
}

/// The commitments report on a past day reads the books of that day: a loan repaid in February still owes all of it on
/// 31 January, and a guarantee released in February was open then.
#[tokio::test]
async fn the_commitments_report_reads_the_books_on_its_date() {
    let Some((_, _, mut ceo, base, acc)) = setup("asof").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let line = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({
                "kind":"line","name":"Credit line","bank":"ADCB","amount":"100000","start":"2026-01-01"
            })),
        )
        .await;
    let terms = json!({ "rate": "0", "method": "equal", "every": 1, "day_count": "30/360" });
    let loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "Term loan", "line_id": line["id"], "bank": "ADCB", "reference": "TL-9", "account_id": acc,
                         "amount": "12000", "start": "2026-01-01", "expiry": "2027-01-01", "loan": terms })),
        )
        .await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "01/01/2026;LOAN TL-9;D;;12,000.00\n01/02/2026;LOAN INSTALMENT TL-9;I;1,000.00;\n",
    )
    .await;
    take(&mut ceo, &base, &lines["D"], &loan, "drawdown").await;
    take(&mut ceo, &base, &lines["I"], &loan, "instalment").await;
    let bond = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "tender", "name": "Bid bond", "bank": "ADCB", "line_id": line["id"],
                         "amount": "50000", "start": "2026-01-05", "expiry": "2026-06-30" })),
        )
        .await;
    ceo.ok(
        "POST",
        &format!("{facilities}/{}/events", bond["id"].as_str().unwrap()),
        Some(json!({ "kind": "released", "date": "2026-02-15", "amount": "50000" })),
    )
    .await;
    let rows = |r: &Value| -> Vec<(String, rust_decimal::Decimal)> {
        r["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| (x[0].as_str().unwrap().to_string(), dec(x[4].as_str().unwrap())))
            .collect()
    };
    let jan = ceo.ok("GET", &format!("{facilities}/report?date=2026-01-31"), None).await;
    assert_eq!(
        rows(&jan),
        [
            ("Loan: current portion".to_string(), dec("12000")),
            ("Loan: non-current portion".to_string(), dec("0")),
            ("Guarantee issued (contingent liability)".to_string(), dec("50000")),
            ("Credit line available".to_string(), dec("38000"))
        ],
        "{jan}"
    );
    let feb = ceo.ok("GET", &format!("{facilities}/report?date=2026-02-28"), None).await;
    assert_eq!(
        rows(&feb),
        [
            ("Loan: current portion".to_string(), dec("11000")),
            ("Loan: non-current portion".to_string(), dec("0")),
            ("Credit line available".to_string(), dec("89000"))
        ],
        "{feb}"
    );
}

/// Terms validation accepts make a schedule, never a panic: equal principal over a century of yearly instalments at
/// 100% a year.
#[tokio::test]
async fn a_century_long_loan_at_a_high_rate_has_a_schedule() {
    let Some((_, _, mut ceo, base, _)) = setup("long").await else { return };
    let terms = json!({ "rate": "100", "method": "equal", "every": 12, "day_count": "30/360" });
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Long", "bank": "ADCB", "amount": "100000", "start": "2026-01-01",
                         "expiry": "2126-01-01", "loan": terms })),
        )
        .await;
    let rows = loan["schedule"].as_array().unwrap();
    assert_eq!((rows.len(), dec(rows[0]["principal"].as_str().unwrap())), (100, dec("1000")), "{loan}");
}

/// A field error's code.
fn field<'a>(err: &'a Value, f: &str) -> Option<&'a str> {
    err["fields"][f].as_str()
}

/// What a facility may be: each term checked on its own (one change from a valid loan or credit), and the record it
/// secures only one of this company's that this member sees: another company's supplier is not found.
#[tokio::test]
async fn facility_terms_are_checked_one_by_one() {
    let Some((_, _, mut ceo, base, _)) = setup("fv").await else { return };
    let Some((_, _, mut other, other_base, _)) = setup("fv-other").await else { return };
    let theirs = other.ok("POST", &format!("{other_base}/suppliers"), Some(json!({ "name": "Their Steel" }))).await;
    let ours = ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": "Gulf Steel" }))).await;
    let facilities = format!("{base}/bank/facilities");
    let loan = json!({ "kind": "loan", "name": "Term", "bank": "ADCB", "amount": "10000", "start": "2026-01-01",
                       "expiry": "2027-01-01", "loan": { "rate": "5", "method": "equal", "every": 1 } });
    let lc = json!({ "kind": "lc", "name": "LC", "bank": "ADCB", "amount": "1000", "start": "2026-01-01", "expiry": "2026-06-30" });
    let random = uuid::Uuid::now_v7().to_string();
    let with = |base: &Value, k: &str, v: Value| {
        let mut x = base.clone();
        match v {
            Value::Null => x.as_object_mut().unwrap().remove(k),
            v => x.as_object_mut().unwrap().insert(k.into(), v),
        };
        x
    };
    let with_terms = |k: &str, v: Value| {
        let mut x = loan.clone();
        x["loan"][k] = v;
        x
    };
    let custom = json!([{ "date": "2026-06-01", "principal": "4000", "interest": "0" },
                        { "date": "2027-01-01", "principal": "5000", "interest": "0" }]);
    let guarantee = json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "performance", "name": "Bond",
                            "bank": "ADCB", "amount": "1000", "start": "2026-01-01", "expiry": "2026-06-30",
                            "commission_percent": "1", "commission_months": 13 });
    let cases = [
        (with(&lc, "currency", json!("USD")), "rate", "required"),
        (with(&loan, "expiry", json!("2025-12-31")), "expiry", "before_start"),
        (guarantee, "commission_months", "out_of_range"),
        (with(&lc, "account_id", json!(random)), "account_id", "invalid"),
        (with(&lc, "line_id", json!(random)), "line_id", "invalid"),
        (with(&loan, "loan", Value::Null), "loan", "required"),
        (with_terms("method", json!("balloon")), "loan.method", "invalid"),
        (with_terms("day_count", json!("act/366")), "loan.day_count", "invalid"),
        (
            with(
                &with_terms("method", json!("custom")),
                "loan",
                json!({ "rate": "5", "method": "custom", "schedule": custom }),
            ),
            "loan.schedule",
            "invalid",
        ),
        (with(&lc, "purchase_order_id", json!(random)), "purchase_order_id", "invalid"),
        (with(&lc, "link", json!({ "kind": "invoice", "id": random })), "link", "invalid"),
        (with(&lc, "link", json!({ "kind": "supplier", "id": theirs["id"] })), "link", "not_found"),
    ];
    for (body, f, code) in cases {
        let (status, err) = ceo.call("POST", &facilities, Some(body.clone())).await;
        assert_eq!((status, field(&err, f)), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{body}: {err}");
    }
    assert_eq!(ceo.ok("GET", &facilities, None).await, json!([]), "nothing was saved");
    let secured =
        ceo.ok("POST", &facilities, Some(with(&lc, "link", json!({ "kind": "supplier", "id": ours["id"] })))).await;
    assert_eq!(
        (secured["link"]["id"].clone(), secured["link"]["label"].as_str()),
        (ours["id"].clone(), Some("Gulf Steel"))
    );
    // Saved again, as the page sends back what it does not show, it still secures it, also once the record is gone.
    let path = format!("{facilities}/{}", secured["id"].as_str().unwrap());
    ceo.ok("DELETE", &format!("{base}/suppliers/{}", ours["id"].as_str().unwrap()), None).await;
    let renamed = ceo.ok("PUT", &path, Some(with(&secured, "name", json!("LC renamed")))).await;
    assert_eq!((renamed["name"].as_str(), &renamed["link"]), (Some("LC renamed"), &secured["link"]));
}

/// Interest by actual days over 365 (act/365): AED 36,500 at 10% accrues 310.00 in January's 31 days and 256.67 on
/// the 33,458.33 left in February's 28. The cash-flow forecast counts an open loan's unpaid instalments (an overdue
/// one today), never a cancelled loan's.
#[tokio::test]
async fn act_365_interest_and_the_forecast_counts_unpaid_instalments() {
    let Some((_, _, mut ceo, base, _)) = setup("f365").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let terms = json!({ "rate": "10", "method": "equal", "every": 1, "day_count": "act/365" });
    let loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "Act 365", "bank": "ADCB", "amount": "36500", "start": "2026-01-01",
                         "expiry": "2027-01-01", "loan": terms })),
        )
        .await;
    let rows = loan["schedule"].as_array().unwrap();
    let row = |i: usize| (rows[i]["principal"].as_str().unwrap(), rows[i]["interest"].as_str().unwrap());
    assert_eq!((rows.len(), row(0), row(1)), (12, ("3041.67", "310.00"), ("3041.67", "256.67")), "{loan}");

    // A loan started 45 days ago repays 1,000 a month without interest: every instalment up to the forecast's end is
    // an outflow, the one already due counted today.
    let today = fiscenvo::invoices::today();
    let start = today - time::Duration::days(45);
    let monthly = |name: &str| {
        json!({ "kind": "loan", "name": name, "bank": "ADCB", "amount": "12000", "start": start.to_string(),
                "expiry": (start + time::Duration::days(365)).to_string(),
                "loan": { "rate": "0", "method": "equal", "every": 1, "day_count": "30/360" } })
    };
    let open = ceo.ok("POST", &facilities, Some(monthly("Open loan"))).await;
    let cancelled = ceo.ok("POST", &facilities, Some(monthly("Cancelled loan"))).await;
    ceo.ok(
        "POST",
        &format!("{facilities}/{}/events", cancelled["id"].as_str().unwrap()),
        Some(json!({ "kind": "cancelled", "date": today.to_string() })),
    )
    .await;
    let f = ceo.ok("GET", &format!("{base}/ledger/reports/cash-forecast"), None).await;
    let to = f["periods"].as_array().unwrap().last().unwrap()["end"].as_str().unwrap().to_string();
    let due: Vec<String> = open["schedule"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["date"].as_str().unwrap().to_string())
        .filter(|d| *d <= to)
        .map(|d| d.max(today.to_string()))
        .collect();
    let flows = |label: &str| -> Vec<(String, rust_decimal::Decimal)> {
        f["flows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x["source"] == "loan" && x["label"] == label)
            .map(|x| (x["date"].as_str().unwrap().to_string(), dec(x["amount"].as_str().unwrap())))
            .collect()
    };
    assert!(due.len() >= 3 && due[0] == today.to_string(), "{due:?}");
    assert_eq!(flows("Open loan"), due.iter().map(|d| (d.clone(), dec("-1000"))).collect::<Vec<_>>(), "{f}");
    assert_eq!(flows("Cancelled loan"), [], "a cancelled loan pays nothing");
}

/// A bank line fits a facility only as a part it can be: an instalment is money out and needs the drawdown matched
/// first, a drawdown belongs to a loan, a margin stays within the guarantee's face, an invocation needs the guarantee
/// invoked. Each refused line stays unmatched and posts nothing.
#[tokio::test]
async fn bank_lines_fit_only_their_facility_part() {
    let Some((_, _, mut ceo, base, acc)) = setup("fpart").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "Undrawn", "bank": "ADCB", "account_id": acc, "amount": "10000",
                         "start": "2026-01-01", "expiry": "2027-01-01",
                         "loan": { "rate": "0", "method": "equal", "every": 1 } })),
        )
        .await;
    let bond = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "performance", "name": "Bond",
                         "bank": "ADCB", "account_id": acc, "amount": "50000", "start": "2026-01-01", "expiry": "2026-12-31",
                         "margin_percent": "20" })),
        )
        .await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "02/02/2026;LOAN INSTALMENT;X1;100.00;\n03/02/2026;LOAN CREDIT;X2;;100.00\n04/02/2026;BG MARGIN;X3;50,000.01;\n\
         05/02/2026;BG CLAIM;X4;100.00;\n",
    )
    .await;
    let before = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    for (line, f, part, code) in [
        ("X1", &loan, "instalment", "not_drawn"),
        ("X2", &loan, "instalment", "facility_part"),
        ("X1", &bond, "drawdown", "facility_part"),
        ("X3", &bond, "margin", "exceeds_facility"),
        ("X4", &bond, "invocation", "not_invoked"),
    ] {
        let links = json!({ "links": [{ "kind": "facility", "id": f["id"], "part": part }] });
        let (status, err) =
            ceo.call("POST", &format!("{base}/bank/transactions/{}/match", lines[line]), Some(links)).await;
        assert_eq!(
            (status, field(&err, "links")),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{line} {part}: {err}"
        );
    }
    assert_eq!(ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await, before);
    let open = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={acc}&status=unmatched"), None).await;
    assert_eq!(open["items"].as_array().unwrap().len(), 4, "{open}");
}

/// Events are checked (date, kind, amount, the bill presented); a trust receipt taken back takes its bill payment and
/// its loan with it, once no bank line is matched to that loan; a bill paid by a loan for more than it owes is refused;
/// an invocation or the cancellation of a loan whose interest is in closed books stays.
#[tokio::test]
async fn events_are_checked_and_a_trust_receipt_is_taken_back_whole() {
    let Some((_, _, mut ceo, base, acc)) = setup("fev").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let lc = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "lc", "name": "LC 77", "bank": "ADCB", "reference": "LC77", "account_id": acc,
                         "amount": "100000", "start": "2026-06-01", "expiry": "2026-12-31" })),
        )
        .await;
    let credit_line = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "line", "name": "Overdraft", "bank": "ADCB", "amount": "50000", "start": "2026-01-01" })),
        )
        .await;
    let bill = json!({ "date": "2026-06-05", "supplier_name": "Shanghai Steel", "document_number": "SS-1", "description": "Steel",
                       "category": "cost_of_sales", "currency": "AED", "net_amount": "100000", "vat_amount": "0",
                       "treatment": "out_of_scope", "due_date": "2026-07-05" });
    let bill = ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let events = format!("{facilities}/{}/events", lc["id"].as_str().unwrap());
    let random = uuid::Uuid::now_v7().to_string();
    for (url, body, status, f, code) in [
        (
            &events,
            json!({ "kind": "documents", "date": "2026-13-01", "amount": "1", "expense_id": bill["id"] }),
            422,
            "date",
            "invalid_date",
        ),
        (&events, json!({ "kind": "amended", "date": "2026-06-10", "expiry": "soon" }), 422, "expiry", "invalid_date"),
        (
            &events,
            json!({ "kind": "documents", "date": "2026-06-10", "expense_id": bill["id"] }),
            422,
            "amount",
            "required",
        ),
        (&events, json!({ "kind": "documents", "date": "2026-06-10", "amount": "10" }), 422, "expense_id", "required"),
        (
            &events,
            json!({ "kind": "documents", "date": "2026-06-10", "amount": "10", "expense_id": random }),
            422,
            "expense_id",
            "invalid",
        ),
        (
            &events,
            json!({ "kind": "trust_receipt", "date": "2026-06-10", "expiry": "2026-09-08", "expense_id": random }),
            422,
            "expense_id",
            "invalid",
        ),
        (
            &format!("{facilities}/{}/events", credit_line["id"].as_str().unwrap()),
            json!({ "kind": "amended", "date": "2026-06-10" }),
            422,
            "kind",
            "invalid",
        ),
    ] {
        let (got, err) = ceo.call("POST", url, Some(body.clone())).await;
        assert_eq!((got.as_u16(), field(&err, f)), (status, Some(code)), "{body}: {err}");
    }

    // Presented and settled into a trust receipt: the bank pays the supplier, the company owes the bank.
    ceo.ok(
        "POST",
        &events,
        Some(json!({ "kind": "documents", "date": "2026-06-10", "amount": "100000", "expense_id": bill["id"] })),
    )
    .await;
    let tr = json!({ "kind": "trust_receipt", "date": "2026-06-10", "expense_id": bill["id"], "expiry": "2026-09-08",
                     "loan": { "rate": "8", "day_count": "act/360" } });
    let f = ceo.ok("POST", &events, Some(tr)).await;
    let loan = ceo.ok("GET", &format!("{facilities}/{}", f["events"][1]["loan_id"].as_str().unwrap()), None).await;
    let bill_url = format!("{base}/expenses/{}", bill["id"].as_str().unwrap());
    assert_eq!(ceo.ok("GET", &bill_url, None).await["open_balance"], "0.00");
    assert_eq!(balance(&mut ceo, &base, "2026-06-30", "2610").await, dec("-100000"));
    // A repayment matched to the trust receipt keeps it (principal only, as the bank's statement says).
    let lines = statement(&mut ceo, &base, &acc, "15/07/2026;TR REPAYMENT LC77;T1;1,000.00;\n").await;
    let links = json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "instalment", "interest": "0" }] });
    ceo.ok("POST", &format!("{base}/bank/transactions/{}/match", lines["T1"]), Some(links)).await;
    let (status, err) = ceo.call("DELETE", &format!("{events}/last"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")), "{err}");
    ceo.ok("POST", &format!("{base}/bank/transactions/{}/reset", lines["T1"]), None).await;
    let f = ceo.ok("DELETE", &format!("{events}/last"), None).await;
    assert_eq!((f["status"].as_str(), f["events"].as_array().unwrap().len()), (Some("open"), 1), "{f}");
    let (status, _) = ceo.call("GET", &format!("{facilities}/{}", loan["id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "the trust receipt's loan went with it");
    assert_eq!(ceo.ok("GET", &bill_url, None).await["open_balance"], "100000.00", "the bill is owed again");
    for (code, want) in [("2610", "0"), ("2620", "0"), ("7150", "0"), ("2000", "-100000")] {
        assert_eq!(balance(&mut ceo, &base, "2026-12-31", code).await, dec(want), "{code}");
    }
    // Once cancelled the credit takes no more events.
    ceo.ok("POST", &events, Some(json!({ "kind": "cancelled", "date": "2026-07-01" }))).await;
    let (status, err) = ceo.call("POST", &events, Some(json!({ "kind": "amended", "date": "2026-07-02" }))).await;
    assert_eq!((status, field(&err, "kind")), (StatusCode::UNPROCESSABLE_ENTITY, Some("closed")));

    // A loan pays at most what a bill still owes.
    let small = json!({ "date": "2026-06-05", "supplier_name": "Parts", "document_number": "P-9", "description": "Tools",
                        "category": "cost_of_sales", "currency": "AED", "net_amount": "5000", "vat_amount": "0",
                        "treatment": "out_of_scope", "due_date": "2026-07-05" });
    let small = ceo.ok("POST", &format!("{base}/expenses"), Some(small)).await;
    let terms = json!({ "rate": "0", "method": "equal", "every": 1 });
    let supplier_loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "loan", "name": "Supplier finance", "bank": "ADCB", "amount": "50000", "start": "2026-01-01",
                         "expiry": "2027-01-01", "loan": terms })),
        )
        .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{facilities}/{}/events", supplier_loan["id"].as_str().unwrap()),
            Some(json!({ "kind": "bill_paid", "date": "2026-06-06", "amount": "5000.01", "expense_id": small["id"] })),
        )
        .await;
    assert_eq!(
        (status, field(&err, "amount")),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("amount_exceeds_due")),
        "{err}"
    );

    // An invocation and a loan's cancellation, then the books close over them: neither is taken back.
    let bond = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "performance", "name": "Bond",
                         "bank": "ADCB", "amount": "5000", "start": "2026-01-01", "expiry": "2026-12-31" })),
        )
        .await;
    let bond_events = format!("{facilities}/{}/events", bond["id"].as_str().unwrap());
    ceo.ok("POST", &bond_events, Some(json!({ "kind": "invoked", "date": "2026-07-01", "amount": "1000" }))).await;
    let accruing = ceo
        .ok(
            "POST",
            &facilities,
            Some(
                json!({ "kind": "loan", "name": "Never drawn", "bank": "ADCB", "amount": "50000", "start": "2026-01-01",
                         "expiry": "2027-01-01", "loan": { "rate": "6", "method": "equal", "every": 1 } }),
            ),
        )
        .await;
    let loan_events = format!("{facilities}/{}/events", accruing["id"].as_str().unwrap());
    ceo.ok("POST", &loan_events, Some(json!({ "kind": "cancelled", "date": "2026-07-01" }))).await;
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-07-31" }))).await;
    for url in [&bond_events, &loan_events] {
        let (status, err) = ceo.call("DELETE", &format!("{url}/last"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{url}: {err}");
    }
}

/// A facility's terms change while nothing refers to it and its interest is in open books; it is deleted only then:
/// not with events, not while a loan draws on a credit line, not with interest in closed books.
#[tokio::test]
async fn facility_edits_and_deletes_respect_use_and_closed_books() {
    let Some((_, _, mut ceo, base, _)) = setup("fed").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let credit_line = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "line", "name": "Revolving", "bank": "ADCB", "amount": "500000", "start": "2026-01-01" })),
        )
        .await;
    let loan = ceo
        .ok(
            "POST",
            &facilities,
            Some(
                json!({ "kind": "loan", "name": "Term", "bank": "ADCB", "line_id": credit_line["id"], "amount": "12000",
                         "start": "2026-01-01", "expiry": "2027-01-01",
                         "loan": { "rate": "6", "method": "equal", "every": 1, "day_count": "30/360" } }),
            ),
        )
        .await;
    let url = |f: &Value| format!("{facilities}/{}", f["id"].as_str().unwrap());
    assert_eq!(loan["schedule"][0]["interest"], "60.00", "12,000 at 6% for a month");
    let (status, err) = ceo.call("DELETE", &url(&credit_line), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")), "a loan draws on it");
    let mut edit = ceo.ok("GET", &url(&loan), None).await;
    edit["line_id"] = loan["id"].clone();
    let (status, err) = ceo.call("PUT", &url(&loan), Some(edit.clone())).await;
    assert_eq!(
        (status, field(&err, "line_id")),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "not its own line"
    );
    edit["line_id"] = credit_line["id"].clone();
    edit["loan"]["rate"] = json!("12");
    let changed = ceo.ok("PUT", &url(&loan), Some(edit.clone())).await;
    assert_eq!(changed["schedule"][0]["interest"], "120.00", "nothing refers to it: new terms, new schedule");

    let lc = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "lc", "name": "LC", "bank": "ADCB", "amount": "1000", "start": "2026-01-01", "expiry": "2026-06-30" })),
        )
        .await;
    ceo.ok(
        "POST",
        &format!("{}/events", url(&lc)),
        Some(json!({ "kind": "amended", "date": "2026-02-01", "amount": "2000" })),
    )
    .await;
    let (status, err) = ceo.call("DELETE", &url(&lc), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")), "it has events");
    let spare = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "lc", "name": "Spare", "bank": "ADCB", "amount": "1000", "start": "2026-01-01", "expiry": "2026-06-30" })),
        )
        .await;
    assert_eq!(ceo.call("DELETE", &url(&spare), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ceo.call("GET", &url(&spare), None).await.0, StatusCode::NOT_FOUND);

    // January's interest is in closed books: the terms stay and the loan stays.
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-01-31" }))).await;
    edit["loan"]["rate"] = json!("7");
    let (status, err) = ceo.call("PUT", &url(&loan), Some(edit)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    let (status, err) = ceo.call("DELETE", &url(&loan), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    assert_eq!(ceo.ok("GET", &url(&loan), None).await["schedule"][0]["interest"], "120.00");
}

/// A model that, asked "settle <line> <loan>", books the loan's early payoff of 9,880 with 30 of interest and the 150 of
/// principal it leaves against interest; anything else it answers in words.
async fn settling_model() -> String {
    let router = Router::new().route(
        "/v1/messages",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            let last = body["messages"].as_array().unwrap().last().unwrap().clone();
            let text = last["content"].as_str().unwrap_or_default().to_string();
            if let Some(rest) = text.strip_prefix("settle ") {
                let (tx, loan) = rest.split_once(' ').unwrap();
                let link = json!({ "kind": "facility", "id": loan, "part": "instalment", "interest": "30",
                                   "payoff": true, "book_gap": "150.00" });
                let call = json!({ "type": "tool_use", "id": "s1", "name": "reconcile_bank_transaction",
                                   "input": { "transaction_id": tx, "links": [link] } });
                return axum::Json(json!({ "stop_reason": "tool_use", "content": [call] }));
            }
            axum::Json(json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Done." }] }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

/// Through the assistant, an early payoff that books the principal it leaves against interest is confirmed by the user,
/// and what the chat keeps of it, its card, names the earlier Tax Periods it trued up with their shares: the 150 left on
/// 1 January 2026 is all 2025's, whose instalment booked the only interest before it. The card states the rule for a
/// return submitted to the FTA and for one not submitted yet, whatever the app records of it.
#[tokio::test]
async fn the_assistant_says_what_a_confirmed_settlement_trued_up() {
    let Some((_, _, mut ceo, base, acc)) = setup_ai("payoff-chat", Some(settling_model().await)).await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let schedule = json!([{ "date": "2025-12-01", "principal": "10000", "interest": "200" },
                          { "date": "2026-02-01", "principal": "10000", "interest": "100" }]);
    let loan = ceo
        .ok(
            "POST",
            &format!("{base}/bank/facilities"),
            Some(json!({ "kind": "loan", "name": "Term loan", "bank": "ADCB", "account_id": acc, "amount": "20000",
                         "start": "2025-11-01", "expiry": "2026-02-01",
                         "loan": { "rate": "6", "method": "custom", "schedule": schedule } })),
        )
        .await;
    let csv = "01/11/2025;LOAN DRAWDOWN;D;;20,000.00\n01/12/2025;LOAN INSTALMENT;I1;10,200.00;\n\
               01/01/2026;LOAN SETTLEMENT;P;9,880.00;\n";
    let lines = statement(&mut ceo, &base, &acc, csv).await;
    take(&mut ceo, &base, &lines["D"], &loan, "drawdown").await;
    take(&mut ceo, &base, &lines["I1"], &loan, "instalment").await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let key = json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true });
    ceo.ok("PUT", &format!("{base}/ai"), Some(key)).await;
    let ask = json!({ "message": format!("settle {} {}", lines["P"], loan["id"].as_str().unwrap()) });
    let chat = ceo.ok("POST", &format!("{base}/chats"), Some(ask)).await;
    let action = chat["messages"][1]["pending"][0]["id"].as_str().unwrap_or_else(|| panic!("{chat}")).to_string();
    let decide = format!("{base}/chats/{}/actions/{action}", chat["id"].as_str().unwrap());
    let after = ceo.ok("POST", &decide, Some(json!({ "confirm": true }))).await;
    assert_eq!(outstanding(&mut ceo, &base, &loan).await, dec("0"));
    let said = after.to_string();
    assert!(
        said.contains(
            "AED 150.00 of principal booked against interest trues up interest these earlier Tax Periods \
                       deducted: from 2025-01-01 AED 150.00 (return not marked filed here)"
        ),
        "{after}"
    );
    // Both cases, whatever the app records: the return may have been submitted outside it.
    for part in [
        "only where you add it back",
        "If an earlier return has been submitted to the FTA and correcting it raises",
        "If the Taxable Person is obligated to submit a Tax Return to the Authority, correct the error",
        "(Art. 10(1)(b)(2)). To prepare a Voluntary Disclosure in the app, mark that return filed here first. If it has \
         not been submitted yet, correct it before you submit it",
        "(Corporate Tax Law, Art. 30)",
    ] {
        assert!(said.contains(part), "{part}: {after}");
    }
    assert!(!said.contains("Tax Group"), "{after}");
}

/// Of a loan of 100,000 only 40,000 was drawn by 28 December: the 60,000 of 5 January repay nothing before they come.
#[tokio::test]
async fn a_repayment_never_exceeds_what_was_drawn_by_its_day() {
    let Some((_, _, mut u, base, acc)) = setup("draw-days").await else { return };
    let loan = json!({ "kind": "loan", "name": "Term loan", "bank": "ADCB", "account_id": acc, "amount": "100000",
                       "start": "2025-12-01", "expiry": "2026-12-01", "loan": { "method": "bullet", "rate": "0" } });
    let loan = u.ok("POST", &format!("{base}/bank/facilities"), Some(loan)).await;
    let lines = statement(
        &mut u,
        &base,
        &acc,
        "01/12/2025;Draw 1;D1;;40000.00\n05/01/2026;Draw 2;D2;;60000.00\n28/12/2025;Repaid;R1;50000.00;\n\
         29/12/2025;Repaid;R2;40000.00;\n06/01/2026;Repaid;R3;50000.00;\n",
    )
    .await;
    let draw = json!({ "links": [{ "kind": "facility", "id": loan["id"], "part": "drawdown" }] });
    for line in ["D1", "D2"] {
        u.ok("POST", &format!("{base}/bank/transactions/{}/match", lines[line]), Some(draw.clone())).await;
    }
    for payoff in [false, true] {
        let (status, err) = repay(&mut u, &base, &lines["R1"], &loan, Some("0"), payoff).await;
        assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_balance")));
    }
    let (status, res) = repay(&mut u, &base, &lines["R2"], &loan, Some("0"), false).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(balance(&mut u, &base, "2025-12-31", "2610").await, dec("0"));
    let (status, res) = repay(&mut u, &base, &lines["R3"], &loan, Some("0"), false).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(balance(&mut u, &base, "2026-01-31", "2610").await, dec("-10000"));
}

/// The margin of a credit paid 200 of its bill: the bill's documents stay until that line is undone. Only a guarantee the
/// company had issued is invoked, never a credit or a guarantee received.
#[tokio::test]
async fn documents_stay_while_the_margin_paid_their_bill() {
    let Some((_, _, mut u, base, acc)) = setup("lc-undo").await else { return };
    let facilities = format!("{base}/bank/facilities");
    let lc = json!({ "kind": "lc", "name": "LC 300", "bank": "ADCB", "account_id": acc, "amount": "1000", "margin_percent": "20",
                     "start": "2026-09-01", "expiry": "2026-11-30" });
    let lc = u.ok("POST", &facilities, Some(lc)).await;
    let url = format!("{facilities}/{}", lc["id"].as_str().unwrap());
    let bill = json!({ "date": "2026-09-02", "supplier_name": "Parts", "description": "Tools", "category": "cost_of_sales",
                       "currency": "AED", "net_amount": "1000", "vat_amount": "0", "treatment": "out_of_scope",
                       "due_date": "2026-10-01" });
    let bill = u.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let shown = json!({ "kind": "documents", "expense_id": bill["id"], "amount": "1000", "date": "2026-09-02" });
    u.ok("POST", &format!("{url}/events"), Some(shown.clone())).await;
    let lines = statement(
        &mut u,
        &base,
        &acc,
        "01/09/2026;MARGIN LC 300;M;200.00;\n03/09/2026;Settlement;S;800.00;\n04/09/2026;Claim;C;5000.00;\n",
    )
    .await;
    take(&mut u, &base, &lines["M"], &lc, "margin").await;
    let paid = json!({ "links": [{ "kind": "expense", "id": bill["id"], "amount": "1000" }],
                       "difference": { "account": "1190", "amount": "200" } });
    let settlement = format!("{base}/bank/transactions/{}", lines["S"]);
    u.ok("POST", &format!("{settlement}/match"), Some(paid)).await;
    let last = format!("{url}/events/last");
    let (status, err) = u.call("DELETE", &last, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("facility_used")), "{err}");
    u.ok("POST", &format!("{settlement}/reset"), None).await;
    let open = u.ok("DELETE", &last, None).await;
    assert_eq!(open["events"].as_array().map(Vec::len), Some(0), "{open}");

    let received = json!({ "kind": "guarantee", "direction": "received", "guarantee_kind": "performance", "name": "Theirs",
                           "bank": "ADCB", "account_id": acc, "amount": "5000", "start": "2026-01-01", "expiry": "2026-12-31" });
    let received = u.ok("POST", &facilities, Some(received)).await;
    for f in [&lc, &received] {
        let links = json!({ "links": [{ "kind": "facility", "id": f["id"], "part": "invocation" }] });
        let (status, err) =
            u.call("POST", &format!("{base}/bank/transactions/{}/match", lines["C"]), Some(links)).await;
        assert_eq!((status, field(&err, "links")), (StatusCode::UNPROCESSABLE_ENTITY, Some("facility_part")), "{err}");
    }
}
