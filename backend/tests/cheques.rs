//! The cheque register (docs/BANK.md "Cheques"): post-dated cheques received against an invoice and issued against a
//! bill, cleared by bank lines on or after their date, bounced, replaced, partly paid, in closed periods, security
//! cheques; cheque books, printing and voided leaves; a supplier payment batch paid by cheque. The books are checked
//! after each step on both bases (trial balance, receivables against 1100).
//! `DATABASE_URL_TEST=postgres://… cargo test --test cheques` (skipped when unset).

mod common;
#[path = "scenarios/support.rs"]
mod support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::*;

/// A trading company with a current account, a customer and an issued invoice of AED 105,000 (100,000 + 5% VAT).
async fn start(name: &str) -> Option<(Co, String, String, String)> {
    let mut co = Co::start("Hessa Al Suwaidi", profile(name, "شركة الواحة للتجارة ذ.م.م", "100123456700003")).await?;
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let account = id(&u.post(&p("bank/accounts"), json!({ "name": "Current", "bank": "Emirates NBD" })).await);
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = id(&u.post(&p("customers"), customer).await);
    let invoice = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-06-01", "currency": "AED",
                          "payment_means": "20", "transaction_flags": "00000000",
                          "lines": [{ "description": "Shop fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                      "unit_price": "100000", "tax_category": "S" }] });
    let draft = id(&u.post(&p("invoices"), invoice).await);
    u.post(&p(&format!("invoices/{draft}/issue")), json!({})).await;
    Some((co, account, customer, draft))
}

fn statement(lines: &[(&str, &str, &str, &str)]) -> Value {
    let mut csv = String::from("Transaction Date;Description;Ref No.;Debit;Credit\n");
    for (date, text, debit, credit) in lines {
        let d: Vec<&str> = date.split('-').collect();
        csv.push_str(&format!("{}/{}/{};{text};{text};{debit};{credit}\n", d[2], d[1], d[0]));
    }
    json!({ "content": csv, "filename": "statement" })
}

/// The bank line whose text contains `needle`.
async fn line(u: &mut User, base: &str, needle: &str) -> String {
    let all = u.get(&format!("{base}/bank/transactions?status=unmatched")).await;
    let l = all["items"].as_array().unwrap().iter().find(|t| t["description"].as_str().unwrap().contains(needle));
    id(l.unwrap_or_else(|| panic!("no line {needle}: {all}")))
}

async fn due(u: &mut User, base: &str, invoice: &str) -> String {
    u.get(&format!("{base}/invoices/{invoice}")).await["totals"]["due"].as_str().unwrap().to_string()
}

/// Receivables by document equal 1100 on the day.
async fn receivables_match(u: &mut User, base: &str, as_of: &str) {
    let t = tb(u, base, as_of).await;
    assert_eq!(receivables(u, base).await, t.get("1100"), "receivables = 1100 at {as_of}");
}

#[tokio::test]
async fn received_and_issued_pdcs_through_their_life() {
    let Some((mut co, account, customer, invoice)) = start("Oasis PDC Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;

    // Four PDCs for the invoice: AED 26,250 each, numbered on from 000101, a month apart from 1 July (the last one far
    // ahead), received on 5 June.
    let schedule = json!({ "direction": "in", "number": "000101", "bank": "ADCB", "contact_id": customer, "amount": "26250",
                           "date": "2026-06-05", "cheque_date": "2026-07-01", "count": 4, "every_months": 2,
                           "links": [{ "id": invoice }] });
    let mut five = schedule.clone();
    five["count"] = json!(5);
    let (status, err) = u.call("POST", &p("cheques/schedule"), Some(five)).await;
    assert_eq!(
        (status, err["fields"]["links.0.amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("amount_exceeds_due")),
        "five cheques would settle more than the invoice: {err}"
    );
    let cheques = u.post(&p("cheques/schedule"), schedule).await;
    let ids: Vec<String> = cheques.as_array().unwrap().iter().map(id).collect();
    let numbers: Vec<&str> = cheques.as_array().unwrap().iter().map(|c| c["number"].as_str().unwrap()).collect();
    assert_eq!(numbers, ["000101", "000102", "000103", "000104"]);
    let dates: Vec<&str> = cheques.as_array().unwrap().iter().map(|c| c["cheque_date"].as_str().unwrap()).collect();
    assert_eq!(dates, ["2026-07-01", "2026-09-01", "2026-11-01", "2027-01-01"]);
    // The receivable moved to the cheques in hand on the day they were received; the bank did not move.
    assert_eq!(due(u, &base, &invoice).await, "0.00");
    let t = tb(u, &base, "2026-06-30").await;
    assert_eq!((t.get("1120"), t.get("1100"), t.get("1010")), (dec("105000"), dec("0"), dec("0")));
    receivables_match(u, &base, "2026-06-30").await;
    // The cash basis counts nothing before a cheque clears.
    let cash = tb_basis(u, &base, "2026-06-30", "cash").await;
    assert_eq!((cash.get("4000"), cash.get("1120")), (dec("0"), dec("0")));

    // The bank statement: cheque 1 deposited and paid on 2 July; a line naming cheque 3 before its date.
    let lines = statement(&[
        ("2026-07-02", "CHQ DEP 000101 OASIS RETAIL", "", "26,250.00"),
        ("2026-07-03", "CLEARING CHQ 000103", "", "26,250.00"),
        ("2026-11-03", "CHQ 000103 PART PAYMENT", "", "10,000.00"),
        ("2026-07-16", "CHQ 000555 PAID", "21,000.00", ""),
    ]);
    // The deposit naming cheque 000101, of its exact amount on or after its date, is matched on import.
    let imported = u.post(&p(&format!("bank/accounts/{account}/import")), lines).await;
    assert_eq!(imported["automation"]["invoices"], 1, "{imported}");
    // Cheque 3 cannot be presented before its date (Decree-Law 50/2022 Art. 648): never suggested, refused.
    let early = line(u, &base, "CLEARING CHQ 000103").await;
    let s = u.get(&p(&format!("bank/transactions/{early}/suggestions"))).await;
    assert!(s.as_array().unwrap().iter().all(|c| c["kind"] != "cheque"), "{s}");
    let link = |c: &str| json!({ "links": [{ "kind": "cheque", "id": c }] });
    let err = u
        .fails(
            StatusCode::UNPROCESSABLE_ENTITY,
            "POST",
            &p(&format!("bank/transactions/{early}/match")),
            Some(link(&ids[2])),
        )
        .await;
    assert_eq!(err["fields"]["links"], "before_cheque_date");
    let c1 = u.get(&p(&format!("cheques/{}", ids[0]))).await;
    assert_eq!((c1["status"].as_str(), c1["cleared"]["date"].as_str()), (Some("cleared"), Some("2026-07-02")));
    let t = tb(u, &base, "2026-07-31").await;
    assert_eq!((t.get("1010"), t.get("1120")), (dec("26250"), dec("78750")));
    // On the cash basis cheque 1 is revenue on the day it cleared: 25,000 and its 1,250 of VAT.
    let cash = tb_basis(u, &base, "2026-07-31", "cash").await;
    assert_eq!((cash.get("4000"), cash.get("2100"), cash.get("1010")), (dec("-25000"), dec("-1250"), dec("26250")));
    let err = u
        .fails(StatusCode::CONFLICT, "POST", &p(&format!("bank/transactions/{early}/match")), Some(link(&ids[0])))
        .await;
    assert_eq!(err["error"], "already_reconciled", "a cheque clears once: {err}");

    // Cheque 2 bounces: the invoice owes it again, the history keeps it; earlier months do not move.
    let bounce = json!({ "date": "2026-09-03", "reason": "Insufficient funds (code 01)" });
    let err = u
        .fails(
            StatusCode::UNPROCESSABLE_ENTITY,
            "POST",
            &p(&format!("cheques/{}/bounce", ids[1])),
            Some(json!({ "date": "2026-08-30" })),
        )
        .await;
    assert_eq!(err["fields"]["date"], "before_cheque_date");
    let c2 = u.post(&p(&format!("cheques/{}/bounce", ids[1])), bounce).await;
    assert_eq!(c2["status"], "bounced");
    let last = c2["history"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (last["status"].as_str(), last["reason"].as_str()),
        (Some("bounced"), Some("Insufficient funds (code 01)"))
    );
    assert_eq!(due(u, &base, &invoice).await, "26250.00");
    let inv = u.get(&p(&format!("invoices/{invoice}"))).await;
    let returned: Vec<&Value> =
        inv["payments"].as_array().unwrap().iter().filter(|p| p["amount"] == "-26250.00").collect();
    assert_eq!(returned.len(), 1, "the return is its own entry, the receipt stays: {inv}");
    let err = u
        .fails(StatusCode::CONFLICT, "DELETE", &p(&format!("invoices/{invoice}/payments/{}", id(returned[0]))), None)
        .await;
    assert_eq!(err["error"], "cheque_payment");
    let t = tb(u, &base, "2026-09-30").await;
    assert_eq!((t.get("1100"), t.get("1120")), (dec("26250"), dec("52500")));
    assert_eq!(tb(u, &base, "2026-08-31").await.get("1100"), dec("0"), "August keeps the cheque in hand");
    receivables_match(u, &base, "2026-09-30").await;

    // Its replacement settles the invoice again and links to it; the bounced cheque stays, replaced.
    let replacement = json!({ "number": "000201", "cheque_date": "2026-09-20", "date": "2026-09-10" });
    let r = u.post(&p(&format!("cheques/{}/replace", ids[1])), replacement).await;
    assert_eq!((r["replaces"].as_str(), r["status"].as_str()), (Some(ids[1].as_str()), Some("in_hand")));
    let old = u.get(&p(&format!("cheques/{}", ids[1]))).await;
    assert_eq!((old["status"].as_str(), old["replaced_by"].as_str()), (Some("replaced"), r["id"].as_str()));
    assert_eq!(due(u, &base, &invoice).await, "0.00");

    // The drawee pays 10,000 of cheque 3 (Art. 648(2)): 16,250 goes back to the invoice, 10,000 clears by its line.
    let partial = json!({ "date": "2026-11-02", "amount": "10000" });
    let c3 = u.post(&p(&format!("cheques/{}/partial", ids[2])), partial).await;
    assert_eq!((c3["status"].as_str(), d(&c3["paid"])), (Some("partly_paid"), dec("10000")));
    assert_eq!(due(u, &base, &invoice).await, "16250.00");
    let part = line(u, &base, "PART PAYMENT").await;
    u.post(&p(&format!("bank/transactions/{part}/match")), link(&ids[2])).await;
    let t = tb(u, &base, "2026-11-30").await;
    // In hand: cheque 4 and the replacement; in the bank: cheque 1 and the part of cheque 3.
    assert_eq!((t.get("1120"), t.get("1100"), t.get("1010")), (dec("52500"), dec("16250"), dec("36250")));
    receivables_match(u, &base, "2026-11-30").await;
    // Undoing the line takes the clearing back; matching it again clears it again.
    u.post(&p(&format!("bank/transactions/{part}/reset")), json!({})).await;
    assert_eq!(u.get(&p(&format!("cheques/{}", ids[2]))).await["status"], "partly_paid");
    assert_eq!(tb(u, &base, "2026-11-30").await.get("1120"), dec("62500"));
    u.post(&p(&format!("bank/transactions/{part}/match")), link(&ids[2])).await;

    // An issued PDC against a bill: 2060 holds it until the bank's debit; the bill is settled by it.
    let bill = json!({ "date": "2026-06-10", "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100222333444003",
                       "document_number": "GS-77", "description": "Shelving", "category": "office", "currency": "AED",
                       "net_amount": "20000", "vat_amount": "1000", "treatment": "standard", "due_date": "2026-07-10" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    let issued = json!({ "direction": "out", "number": "000555", "party": "Gulf Supplies LLC", "amount": "21000",
                         "date": "2026-07-01", "cheque_date": "2026-07-15", "account_id": account,
                         "links": [{ "kind": "expense", "id": bill }] });
    let out = u.post(&p("cheques"), issued).await;
    assert_eq!((out["status"].as_str(), out["payee_only"].as_bool()), (Some("issued"), Some(true)));
    let b = u.get(&p(&format!("expenses/{bill}"))).await;
    assert_eq!(b["open_balance"], "0.00", "{b}");
    let t = tb(u, &base, "2026-07-10").await;
    assert_eq!((t.get("2060"), t.get("2000")), (dec("-21000"), dec("0")));
    let cash = tb_basis(u, &base, "2026-07-10", "cash").await;
    assert_eq!(cash.get("7000"), dec("0"), "the cash basis waits for the bank");
    let other = id(&u.post(&p("bank/accounts"), json!({"name":"Other"})).await);
    let wrong = statement(&[("2026-07-16", "OTHER 000555", "21,000.00", "")]);
    u.post(&p(&format!("bank/accounts/{other}/import")), wrong).await;
    let wrong = line(u, &base, "OTHER 000555").await;
    let path = p(&format!("bank/transactions/{wrong}"));
    let candidates = u.get(&format!("{path}/suggestions")).await;
    assert!(candidates.as_array().unwrap().iter().all(|c| c["id"] != out["id"]));
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &format!("{path}/match"), Some(link(&id(&out)))).await;
    assert_eq!(err["fields"]["links"], "wrong_account");
    u.fails(
        StatusCode::UNPROCESSABLE_ENTITY,
        "POST",
        &p(&format!("cheques/{}/clear", id(&out))),
        Some(json!({"date":"2026-07-16","account_id":other})),
    )
    .await;
    let debit = line(u, &base, "CHQ 000555").await;
    let s = u.get(&p(&format!("bank/transactions/{debit}/suggestions"))).await;
    assert_eq!((s[0]["kind"].as_str(), s[0]["id"].as_str()), (Some("cheque"), out["id"].as_str()), "{s}");
    u.post(&p(&format!("bank/transactions/{debit}/match")), link(out["id"].as_str().unwrap())).await;
    let t = tb(u, &base, "2026-07-31").await;
    assert_eq!((t.get("2060"), t.get("1010")), (dec("0"), dec("5250")));
    let cash = tb_basis(u, &base, "2026-07-31", "cash").await;
    assert_eq!((cash.get("7000"), cash.get("1300")), (dec("20000"), dec("1000")));
    let preview =
        u.get(&p(&format!("bank/accounts/{account}/reconciliation?date=2026-07-16&statement_balance=31500"))).await;
    assert_eq!(preview["outstanding"], json!([]), "{preview}");
    assert_eq!(preview["difference"], "0.00");
    // The bank's payment of the cheque is the bill's payment leaving the bank (the FAF's "Cash Disbursement").
    let day = u.get(&p("ledger/postings?from=2026-07-16&to=2026-07-16")).await;
    let paid = day.as_array().unwrap().iter().find(|e| e["lines"].to_string().contains("2060")).expect("its entry");
    assert_eq!(paid["source"], "expense_payment", "{paid}");
    // Receivables by document are today's (cheque 3's part payment in November), so only the rest as of July.
    check_books(u, &base, "2026-07-31", "issued cheque paid", Expect { ar: false, ..Expect::default() }).await;

    // Security cheques post nothing; they settle nothing.
    let security = json!({ "direction": "in", "number": "990001", "bank": "FAB", "party": "Oasis Retail LLC",
                           "amount": "50000", "date": "2026-06-05", "cheque_date": "2026-12-31", "security": true });
    let before = tb(u, &base, "2026-12-31").await;
    let sec = u.post(&p("cheques"), security.clone()).await;
    assert_eq!(tb(u, &base, "2026-12-31").await.bal, before.bal, "a security cheque posts nothing");
    let mut linked = security.clone();
    linked["links"] = json!([{ "id": invoice }]);
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &p("cheques"), Some(linked)).await;
    assert_eq!(err["fields"]["links"], "invalid");
    assert_eq!(sec["status"], "held", "a guarantee is held, never reminded of or deposited");
    let err = u
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &p(&format!("cheques/{}/clear", id(&sec))),
            Some(json!({ "date": "2026-12-31", "account_id": account })),
        )
        .await;
    assert_eq!(err["error"], "cheque_status");
    u.post(&p(&format!("cheques/{}/return", id(&sec))), json!({ "date": "2026-12-01", "reason": "Lease ended" })).await;

    // Closed books: nothing of the cheque register moves into them.
    u.put(&p("ledger/settings"), json!({ "books_closed_until": "2026-09-30" })).await;
    let err = u
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &p(&format!("cheques/{}/bounce", id(&r))),
            Some(json!({ "date": "2026-09-25" })),
        )
        .await;
    assert_eq!(err["error"], "period_locked");
    let in_closed = json!({ "direction": "in", "number": "777", "bank": "ADCB", "contact_id": customer, "amount": "100",
                            "date": "2026-09-15", "cheque_date": "2026-10-15", "links": [{ "id": invoice, "amount": "100" }] });
    let err = u.fails(StatusCode::CONFLICT, "POST", &p("cheques"), Some(in_closed)).await;
    assert_eq!(err["error"], "period_locked");
    u.put(&p("ledger/settings"), json!({ "books_closed_until": null, "reason": "Test over" })).await;

    // The register's report: in hand by bank, by month; issued none outstanding.
    let list = u.get(&p("cheques?direction=in")).await;
    let sum = &list["summary"]["received"];
    assert_eq!((sum["count"].as_u64(), d(&sum["amount"])), (Some(2), dec("52500")), "{sum}");
    assert_eq!(list["summary"]["issued"]["count"], 0);
    check_books(u, &base, "2027-12-31", "the register's year", Expect::default()).await;
}

/// A cheque only marked cleared by hand still bounces when the bank returns it: the marking leaves its day (never one
/// in closed books) and the invoice is owed again. A bank line that took the marking over gives it back on its undo,
/// which, writing the invoice, needs the sales area as the match did.
#[tokio::test]
async fn a_cheque_cleared_by_hand_still_bounces() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Hand Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let cheque = json!({ "direction": "in", "number": "000301", "bank": "RAKBANK", "contact_id": customer,
                         "amount": "105000", "date": "2026-06-05", "cheque_date": "2026-07-01", "links": [{ "id": invoice }] });
    let c = id(&u.post(&p("cheques"), cheque).await);
    u.post(&p(&format!("cheques/{c}/clear")), json!({ "date": "2026-07-02", "account_id": account })).await;
    let t = tb(u, &base, "2026-07-31").await;
    assert_eq!((t.get("1010"), t.get("1120")), (dec("105000"), dec("0")));
    assert_eq!(tb_basis(u, &base, "2026-07-31", "cash").await.get("4000"), dec("-100000"));

    let bounce = json!({ "date": "2026-07-06", "reason": "Signature differs" });
    let b = u.post(&p(&format!("cheques/{c}/bounce")), bounce).await;
    assert_eq!((b["status"].as_str(), b["cleared"].is_null()), (Some("bounced"), true), "{b}");
    assert_eq!(due(u, &base, &invoice).await, "105000.00");
    let t = tb(u, &base, "2026-07-31").await;
    assert_eq!((t.get("1010"), t.get("1120"), t.get("1100")), (dec("0"), dec("0"), dec("105000")));
    let t = tb(u, &base, "2026-07-03").await;
    assert_eq!((t.get("1010"), t.get("1120")), (dec("0"), dec("105000")), "the marking left its day");
    let cash = tb_basis(u, &base, "2026-07-31", "cash").await;
    assert_eq!((cash.get("4000"), cash.get("1010")), (dec("0"), dec("0")));
    receivables_match(u, &base, "2026-07-31").await;

    // Its replacement, marked cleared in what are then closed books, cannot bounce out of them.
    let r = json!({ "number": "000302", "cheque_date": "2026-08-01", "date": "2026-07-07" });
    let r = id(&u.post(&p(&format!("cheques/{c}/replace")), r).await);
    u.post(&p(&format!("cheques/{r}/clear")), json!({ "date": "2026-08-02", "account_id": account })).await;
    u.put(&p("ledger/settings"), json!({ "books_closed_until": "2026-08-31" })).await;
    let err = u
        .fails(StatusCode::CONFLICT, "POST", &p(&format!("cheques/{r}/bounce")), Some(json!({ "date": "2026-09-03" })))
        .await;
    assert_eq!(err["error"], "period_locked");
    u.put(&p("ledger/settings"), json!({ "books_closed_until": null, "reason": "Test over" })).await;

    // The deposit line takes the marking over on import.
    let lines = statement(&[("2026-09-10", "CHQ DEP 000302 OASIS", "", "105,000.00")]);
    u.post(&p(&format!("bank/accounts/{account}/import")), lines).await;
    let taken = u.get(&p(&format!("cheques/{r}"))).await;
    let line = taken["cleared"]["line"].as_str().unwrap_or_else(|| panic!("taken over: {taken}")).to_string();
    let mut bank_only = co.member("Bank Bee", "accountant", Some(json!({ "sales": "none" }))).await;
    let reset = p(&format!("bank/transactions/{line}/reset"));
    let err = bank_only.fails(StatusCode::FORBIDDEN, "POST", &reset, Some(json!({}))).await;
    assert_eq!(err["error"], "area_restricted");
    let u = &mut co.owner;
    assert_eq!(u.get(&p(&format!("cheques/{r}"))).await["cleared"]["line"].as_str(), Some(line.as_str()));
    u.post(&reset, json!({})).await;
    let back = u.get(&p(&format!("cheques/{r}"))).await;
    assert_eq!((back["status"].as_str(), back["cleared"]["date"].as_str()), (Some("cleared"), Some("2026-08-02")));
    assert!(back["cleared"]["line"].is_null(), "the marking by hand is back: {back}");
    check_books(u, &base, "2026-12-31", "a cheque cleared by hand", Expect::default()).await;
}

#[tokio::test]
async fn cheques_are_the_companys_own_and_viewers_only_read() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Access Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let soon = (today() + time::Duration::days(5)).to_string();
    let cheque = json!({ "direction": "in", "number": "123456", "bank": "Mashreq", "contact_id": customer, "amount": "1000",
                         "date": today().to_string(), "cheque_date": soon, "links": [{ "id": invoice }] });
    let c = co.owner.post(&p("cheques"), cheque).await;
    let cid = id(&c);
    // The bell counts what is due within a week.
    let bell = co.owner.get(&p("notifications?notices=true")).await;
    assert_eq!(bell["cheques"]["to_deposit"], 1, "{}", bell["cheques"]);
    let mut viewer = co.member("Viewer Vee", "viewer", None).await;
    viewer.get(&p(&format!("cheques/{cid}"))).await;
    let deposit = json!({ "date": soon, "account_id": account });
    viewer.fails(StatusCode::FORBIDDEN, "POST", &p(&format!("cheques/{cid}/deposit")), Some(deposit.clone())).await;
    viewer.fails(StatusCode::FORBIDDEN, "POST", &p("cheques/print"), Some(json!({ "ids": [cid] }))).await;
    // A member without sales does not see received cheques.
    let mut bank_only = co.member("Bank Bee", "accountant", Some(json!({ "sales": "none" }))).await;
    assert_eq!(bank_only.get(&p("cheques")).await["items"].as_array().unwrap().len(), 0);
    bank_only.fails(StatusCode::FORBIDDEN, "POST", &p(&format!("cheques/{cid}/deposit")), Some(deposit)).await;
    // Another company's cheque is not found.
    let Some(other) = Co::start("Other Owner", profile("Other Trading LLC", "شركة أخرى", "100123456700003")).await
    else {
        return;
    };
    let mut owner2 = other.owner;
    owner2.fails(StatusCode::NOT_FOUND, "GET", &format!("{}/cheques/{cid}", other.base), None).await;
    owner2
        .fails(
            StatusCode::NOT_FOUND,
            "POST",
            &format!("{}/cheques/{cid}/bounce", other.base),
            Some(json!({ "date": soon })),
        )
        .await;
}

#[tokio::test]
async fn cheque_books_print_and_batches_pay_by_cheque() {
    let Some((mut co, account, _, _)) = start("Oasis Books Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let book =
        u.post(&p("bank/cheque-books"), json!({ "account_id": account, "first": "000550", "last": "000599" })).await;
    let book_id = id(&book);
    assert_eq!((book["next"].as_str(), book["left"].as_u64()), (Some("000550"), Some(50)));
    let bad = json!({ "account_id": account, "first": "10", "last": "5" });
    u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &p("bank/cheque-books"), Some(bad)).await;

    // Three suppliers with a bill each, paid by a batch of cheques: one cheque per supplier from the book.
    let mut bills = Vec::new();
    for (k, name) in ["Alpha Trading", "Bravo Trading", "Charlie Trading"].iter().enumerate() {
        let trn = format!("10000000000{}003", k + 1);
        u.post(&p("suppliers"), json!({ "name": name, "trn": trn, "address": { "street": "Al Quoz", "city": "Dubai", "emirate": "DXB", "country": "AE" } })).await;
        let bill = json!({ "date": "2026-11-01", "supplier_name": name, "supplier_trn": trn, "document_number": format!("B-{k}"),
                           "description": "Stock", "category": "office", "currency": "AED", "net_amount": "1000",
                           "vat_amount": "50", "treatment": "standard", "due_date": "2026-12-01" });
        bills.push(id(&u.post(&p("expenses"), bill).await));
    }
    // A leaf spoilt in the printer is voided: its number is never used, the reason is kept.
    let voided = u
        .post(&p(&format!("bank/cheque-books/{book_id}/void")), json!({ "number": "000550", "reason": "Jammed" }))
        .await;
    assert_eq!(voided["next"], "000551");
    u.fails(
        StatusCode::UNPROCESSABLE_ENTITY,
        "POST",
        &p(&format!("bank/cheque-books/{book_id}/void")),
        Some(json!({ "number": "000550", "reason": "Again" })),
    )
    .await;
    let batch = json!({ "account_id": account, "expense_ids": bills, "method": "cheque" });
    let b = u.post(&p("payment-batches"), batch).await;
    let sent = u.post(&p(&format!("payment-batches/{}/mark-sent", id(&b))), json!({})).await;
    assert_eq!(sent["status"], "paid", "{sent}");
    let out = u.get(&p("cheques?direction=out")).await;
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "a cheque per supplier: {out}");
    let mut numbers: Vec<&str> = items.iter().map(|c| c["number"].as_str().unwrap()).collect();
    numbers.sort();
    assert_eq!(numbers, ["000551", "000552", "000553"], "leaves in order, the voided one skipped");
    for c in items {
        assert_eq!(c["links"].as_array().unwrap().len(), 1);
        assert_eq!(c["batch"].as_str(), b["id"].as_str());
        assert!(bills.contains(&c["links"][0]["id"].as_str().unwrap().to_string()));
    }
    for bill in &bills {
        assert_eq!(u.get(&p(&format!("expenses/{bill}"))).await["open_balance"], "0.00");
    }
    // The batch's cheques are dated the day it is marked sent.
    let t = check_books(u, &base, &today().to_string(), "a batch paid by cheque", Expect::default()).await;
    assert_eq!((t.get("2060"), t.get("2000")), (dec("-3150"), dec("0")));
    // A batch paid by cheque makes no bank file.
    let (status, err) = u.call("GET", &p(&format!("payment-batches/{}/file?format=csv", id(&b))), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cheque_batch")));

    // Printing: a PDF the size of the leaf; again only with a reason.
    let first = items[0]["id"].as_str().unwrap().to_string();
    let (status, _) = u.b.call("POST", &p("cheques/print"), Some(json!({ "ids": [first] }))).await;
    assert_eq!(status, StatusCode::OK);
    let err = u.fails(StatusCode::CONFLICT, "POST", &p("cheques/print"), Some(json!({ "ids": [first] }))).await;
    assert_eq!(err["error"], "reprint");
    let (status, _) =
        u.b.call("POST", &p("cheques/print"), Some(json!({ "ids": [first], "reprint_reason": "Leaf torn" }))).await;
    assert_eq!(status, StatusCode::OK);
    let c = u.get(&p(&format!("cheques/{first}"))).await;
    assert_eq!(c["printed"], 2);
    let (status, _) = u.b.call("GET", &p(&format!("bank/cheque-books/{book_id}/calibration")), None).await;
    assert_eq!(status, StatusCode::OK);
    // The layout moves by millimetres, within the leaf.
    let mut layout = book["layout"].clone();
    layout["payee"]["x"] = json!(30.5);
    let saved = u.put(&p(&format!("bank/cheque-books/{book_id}")), json!({ "layout": layout })).await;
    assert_eq!(saved["layout"]["payee"]["x"], 30.5);
    layout["payee"]["x"] = json!(400);
    let err = u
        .fails(
            StatusCode::UNPROCESSABLE_ENTITY,
            "PUT",
            &p(&format!("bank/cheque-books/{book_id}")),
            Some(json!({ "layout": layout })),
        )
        .await;
    assert_eq!(err["fields"]["layout.payee"], "out_of_range");
    // The audit trail names the voided leaf.
    let audit = u.get(&p("audit?action=cheque_book.leaf_voided")).await;
    assert!(audit.to_string().contains("000550"), "{audit}");

    let bill = &items[0]["links"][0]["id"];
    u.post(&p(&format!("cheques/{first}/bounce")), json!({"date":today().to_string(),"reason":"Returned"})).await;
    let due = u.get(&p(&format!("payment-batches/bills?account_id={account}"))).await;
    assert!(due["bills"].as_array().unwrap().iter().any(|r| r["id"] == *bill && r["state"] == "unpaid"), "{due}");
    let replacement =
        u.post(&p("payment-batches"), json!({"account_id":account,"expense_ids":[bill],"method":"cheque"})).await;
    assert_eq!(replacement["total"], "1050.00");
    assert_eq!(u.get(&p(&format!("payment-batches/{}", id(&b)))).await["items"], sent["items"]);
}

#[tokio::test]
async fn returning_a_settling_cheque_keeps_the_closed_fils() {
    let Some((mut co, _, customer, _)) = start("Returned Cheques LLC").await else { return };
    let p = |s: &str| format!("{}/{s}", co.base);
    let u = &mut co.owner;
    let inv=id(&u.post(&p("invoices"),json!({"kind":"invoice","customer_id":customer,"issue_date":"2026-06-02","currency":"USD","exchange_rate":"3.6725","payment_means":"20","transaction_flags":"00000000","lines":[{"description":"Fittings","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"2","tax_category":"S"}]})).await);
    u.post(&p(&format!("invoices/{inv}/issue")), json!({})).await;
    // 2.10 x 3.6725 = 7.71. The two halves each round to 3.86.
    let payments=u.post(&p("cheques/schedule"),json!({"direction":"in","currency":"USD","number":"123400","bank":"ADCB","contact_id":customer,"amount":"1.05","count":2,"every_months":1,"date":"2026-06-05","cheque_date":"2026-07-01","links":[{"id":inv}]})).await;
    let end = "2026-07-31";
    let before = tb(u, &co.base, end).await;
    assert_eq!(before.get("1120"), dec("7.71"));
    u.put(&p("ledger/settings"), json!({"books_closed_until":end})).await;
    u.post(&p(&format!("cheques/{}/bounce", id(&payments[1]))), json!({"date":"2026-08-01","reason":"Returned"})).await;
    let closed = tb(u, &co.base, end).await;
    for code in ["1120", "1100", "4000", "2100"] {
        assert_eq!(closed.get(code), before.get(code));
    }
    let after = tb(u, &co.base, "2026-08-01").await;
    assert_eq!(after.get("1120"), dec("3.86"));
    assert_eq!(after.get("1100") - before.get("1100"), dec("3.86"));
    assert_eq!(after.get("7300"), dec("-0.01"));
}

#[tokio::test]
async fn cheque_reconciliation_distinguishes_same_day_receipts() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Deposits LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    for number in ["000111", "000112"] {
        let c = u.post(&format!("{base}/cheques"),json!({"direction":"in","number":number,"bank":"ADCB",
            "contact_id":customer,"amount":"500","date":"2026-06-05","cheque_date":"2026-07-01","links":[{"id":invoice}]})).await;
        u.post(&format!("{base}/cheques/{}/clear", id(&c)), json!({"date":"2026-07-02","account_id":account})).await;
    }
    let one = statement(&[("2026-07-02", "CHQ DEP 000111", "", "500.00")]);
    u.post(&format!("{base}/bank/accounts/{account}/import"), one).await;
    for basis in ["accrual", "cash"] {
        u.put(&format!("{base}/ledger/settings"), json!({ "basis": basis })).await;
        let preview = u
            .get(&format!("{base}/bank/accounts/{account}/reconciliation?date=2026-07-02&statement_balance=500"))
            .await;
        assert_eq!(preview["outstanding"].as_array().unwrap().len(), 1, "{basis}: {preview}");
        assert_eq!(preview["expected"], "500.00");
    }
}

/// Two same-day transfers paying one invoice, one recorded by hand into the bank (its line not imported yet) and one by
/// matching its line: the hand-recorded payment stays outstanding, the matched line stands for its own payment only.
#[tokio::test]
async fn same_day_transfers_on_one_invoice_reconcile_one_by_one() {
    let Some((mut co, account, _, invoice)) = start("Oasis Transfers LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let accounts = u.get(&format!("{base}/bank/accounts")).await;
    let code =
        accounts["accounts"].as_array().unwrap().iter().find(|a| a["id"] == account.as_str()).unwrap()["ledger_code"]
            .clone();
    let by_hand = json!({"date":"2026-07-02","amount":"500","method":"30","reference":"TT-1","account":code});
    u.post(&format!("{base}/invoices/{invoice}/payments"), by_hand).await;
    u.post(&format!("{base}/bank/accounts/{account}/import"), statement(&[("2026-07-02", "TT-2 OASIS", "", "700.00")]))
        .await;
    let line = line(u, &base, "TT-2").await;
    let link = json!({ "links": [{ "kind": "invoice", "id": invoice, "amount": "700" }] });
    u.post(&format!("{base}/bank/transactions/{line}/match"), link).await;
    for basis in ["accrual", "cash"] {
        u.put(&format!("{base}/ledger/settings"), json!({ "basis": basis })).await;
        let r = u
            .get(&format!("{base}/bank/accounts/{account}/reconciliation?date=2026-07-02&statement_balance=700"))
            .await;
        let outstanding: Vec<&str> =
            r["outstanding"].as_array().unwrap().iter().map(|i| i["amount"].as_str().unwrap()).collect();
        assert_eq!(outstanding, ["500.00"], "{basis}: {r}");
        assert_eq!(dec(r["difference"].as_str().unwrap()), dec("0"), "{basis}: {r}");
    }
}

#[tokio::test]
async fn cheque_batch_checks_each_payees_link_limit() {
    let Some((mut co, account, _, _)) = start("Oasis Large Batch LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    u.post(&format!("{base}/suppliers"), json!({"name":"Alpha Trading"})).await;
    let mut bills = Vec::new();
    for n in 0..51 {
        let bill = json!({"date":"2026-11-01","supplier_name":"Alpha Trading","document_number":format!("A-{n}"),
           "description":"Paper","category":"office","currency":"AED","net_amount":"100","vat_amount":"5",
           "treatment":"standard","due_date":"2026-12-01"});
        bills.push(id(&u.post(&format!("{base}/expenses"), bill).await));
    }
    let path = format!("{base}/payment-batches");
    let batch = |ids: &[String]| json!({"method":"cheque","expense_ids":ids,"account_id":account});
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(batch(&bills))).await;
    assert_eq!(err["fields"]["expense_ids"], "too_many");
    // A 51st bill for another supplier has a separate cheque.
    u.post(&format!("{base}/suppliers"), json!({ "name": "Beta Trading" })).await;
    let other = json!({ "date": "2026-11-01", "supplier_name": "Beta Trading", "document_number": "B-1",
        "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5",
        "treatment": "standard", "due_date": "2026-12-01" });
    bills[50] = id(&u.post(&format!("{base}/expenses"), other).await);
    let valid = u.post(&path, batch(&bills)).await;
    let sent = u.post(&format!("{path}/{}/mark-sent", id(&valid)), json!({})).await;
    assert_eq!(sent["status"], "paid");
}
