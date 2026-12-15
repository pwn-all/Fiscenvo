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
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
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
    let soon = ceo
        .ok(
            "POST",
            &facilities,
            Some(json!({ "kind": "lc", "name": "LC 2201", "bank": "Emirates NBD", "amount": "100000", "start": "2026-12-01",
                         "expiry": "2027-01-05", "margin_percent": "10" })),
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
        n["notices"].as_array().unwrap().iter().any(|x| x["code"] == "facility_expiry" && x["date"] == "2027-01-05"),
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
    take(&mut ceo, &base, &lines["G2"], &bond, "charge").await;
    take(&mut ceo, &base, &lines["G3"], &bond, "charge").await;
    // 1.5% a year on 50,000 for a quarter is 187.50, with 9.38 VAT.
    assert_eq!(
        (balance(&mut ceo, &base, "2026-09-30", "7100").await, balance(&mut ceo, &base, "2026-09-30", "1300").await),
        (dec("375.00"), dec("18.76"))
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
}
