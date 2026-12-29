//! The cheque register (docs/BANK.md "Cheques"): post-dated cheques received against an invoice and issued against a
//! bill, cleared by bank lines on or after their date, bounced, replaced, partly paid, in closed periods, security
//! cheques; cheque books, printing and voided leaves; a supplier payment batch paid by cheque. The books are checked
//! after each step on both bases (trial balance, receivables against 1100).
//! `DATABASE_URL_TEST=postgres://… cargo test --test cheques` (skipped when unset).

mod common;
#[path = "scenarios/support.rs"]
mod support;

use axum::http::StatusCode;
use rust_decimal::Decimal;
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
    assert_eq!(receivables(u, base, as_of).await, t.get("1100"), "receivables = 1100 at {as_of}");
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
    let f = u.post(&p("justification"), json!({"invoice_id":invoice})).await;
    let en = f["letter_en"].as_str().unwrap();
    assert!(en.contains("cheque reversal") && !en.contains("received") && !en.contains("AED -"), "{en}");
    assert_eq!(f["invoices"][0]["due"], "26250.00");
    let inv = u.get(&p(&format!("invoices/{invoice}"))).await;
    let first = inv["payments"].as_array().unwrap().iter().find(|p| p["cheque"] == ids[0]).unwrap();
    let f = u.post(&p("justification"), json!({"invoice_id":invoice, "payment_id":first["id"]})).await;
    assert_eq!(f["payment"]["date"], "2026-07-02");
    assert_eq!(f["payment"]["direction"], "in");
    let held = inv["payments"].as_array().unwrap().iter().find(|p| p["cheque"] == ids[3]).unwrap();
    let f = u.post(&p("justification"), json!({"invoice_id":invoice, "payment_id":held["id"]})).await;
    assert_eq!(f["payment"]["direction"], "cheque");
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

    // A further collection on the original instrument, and its own clearing.
    let cheque = format!("{base}/cheques/{}", ids[2]);
    let extra = statement(&[("2026-11-06", "SECOND COLLECTION", "", "5,000.00")]);
    u.post(&p(&format!("bank/accounts/{account}/import")), extra).await;
    let second = line(u, &base, "SECOND COLLECTION").await;
    let more = u.post(&format!("{cheque}/partial"), json!({"date":"2026-11-05","amount":"5000"})).await;
    assert_eq!(d(&more["residual"]), dec("11250"));
    assert_eq!(more["prior"][0]["clearing"]["line"], part);
    u.post(&format!("{base}/bank/transactions/{second}/match"), link(&ids[2])).await;
    assert_eq!(due(u, &base, &invoice).await, "11250.00");
    assert_eq!(tb(u, &base, "2026-11-30").await.get("1010"), dec("41250"));
    u.fails(StatusCode::CONFLICT, "POST", &format!("{base}/bank/transactions/{part}/reset"), Some(json!({}))).await;
    u.post(&format!("{base}/bank/transactions/{second}/reset"), json!({})).await;
    let restored = u.post(&format!("{cheque}/undo_partial"), json!({"date":"2026-11-07"})).await;
    assert_eq!(restored["cleared"]["line"], part);
    assert_eq!(due(u, &base, &invoice).await, "16250.00");
    assert_eq!(tb(u, &base, "2026-11-30").await.get("1010"), dec("36250"));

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
    u.post(
        &p("automation-rules"),
        json!({"name":"Paid in full","object":"invoice","event":"paid",
        "actions":[{"kind":"task","text":"Send receipt"}]}),
    )
    .await;
    let settled = async || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM automation_events WHERE object='invoice' AND event='paid' AND record_id=$1::uuid",
        )
        .bind(&invoice)
        .fetch_one(&co.db)
        .await
        .unwrap()
    };
    let cheque = json!({ "direction": "in", "number": "000301", "bank": "RAKBANK", "contact_id": customer,
                         "amount": "105000", "date": "2026-06-05", "cheque_date": "2026-07-01", "links": [{ "id": invoice }] });
    let c = id(&u.post(&p("cheques"), cheque).await);
    u.post(&p(&format!("cheques/{c}/clear")), json!({ "date": "2026-07-02", "account_id": account })).await;
    assert_eq!(settled().await, 1, "taking the cheque pays the invoice once, clearing does not pay it again");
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
    assert_eq!(settled().await, 2, "replacement after the bounce settles the invoice again");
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

/// Cheques of a euro account marked cleared by hand: EUR 1,050 received at 4.00 on 10 November and EUR 200 paid out on the
/// 12th. The account holds 1,050 and then 850 from those days, at 4.10 worth 105.00 and 85.00 more than booked. The bank's
/// lines of the 16th and 17th take the markings over, and the money is there once.
#[tokio::test]
async fn foreign_cheques_cleared_by_hand_are_money_of_their_account_once() {
    let Some((mut co, _, customer, _)) = start("Oasis Euro Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let bank = u.post(&p("bank/accounts"), json!({ "name": "Euros", "currency": "EUR", "exchange_rate": "3.9" })).await;
    let (account, code) = (id(&bank), bank["ledger_code"].as_str().unwrap().to_string());
    let invoice = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-11-01", "currency": "EUR",
                          "exchange_rate": "4", "payment_means": "20", "transaction_flags": "00000000",
                          "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                      "unit_price": "1000", "tax_category": "S" }] });
    let invoice = id(&u.post(&p("invoices"), invoice).await);
    u.post(&p(&format!("invoices/{invoice}/issue")), json!({})).await;
    let bill = json!({ "date": "2026-11-02", "supplier_name": "Hotel", "description": "Paris stay", "category": "travel",
                       "currency": "EUR", "exchange_rate": "4", "net_amount": "200", "vat_amount": "0",
                       "treatment": "out_of_scope", "due_date": "2026-11-20" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    let received = json!({ "direction": "in", "number": "000301", "bank": "RAKBANK", "contact_id": customer, "currency": "EUR",
                           "amount": "1050", "date": "2026-11-05", "cheque_date": "2026-11-10",
                           "links": [{ "id": invoice }] });
    let issued = json!({ "direction": "out", "number": "000555", "party": "Hotel", "currency": "EUR", "amount": "200",
                         "date": "2026-11-05", "cheque_date": "2026-11-12", "account_id": account,
                         "links": [{ "kind": "expense", "id": bill }] });
    let mut cheques = Vec::new();
    for (cheque, day) in [(received, "2026-11-10"), (issued, "2026-11-12")] {
        let c = id(&u.post(&p("cheques"), cheque).await);
        u.post(&p(&format!("cheques/{c}/clear")), json!({ "date": day, "account_id": account })).await;
        cheques.push(c);
    }
    let gain = async |u: &mut User, day: &str| {
        let run = json!({ "date": day, "rates": { "EUR": "4.1" } });
        d(&u.post(&p("ledger/fx-revaluations"), run).await["effect"]["EUR"])
    };
    let held = async |u: &mut User| {
        let all = u.get(&p("bank/balances")).await;
        d(&all["accounts"].as_array().unwrap().iter().find(|a| a["id"] == json!(account)).unwrap()["balance"])
    };
    assert_eq!(gain(u, "2026-11-11").await, dec("105"));
    assert_eq!(gain(u, "2026-11-13").await, dec("85"));
    assert_eq!(tb(u, &base, "2026-11-12").await.get(&code), dec("3400"));
    assert_eq!(held(u).await, dec("850"));

    let lines =
        statement(&[("2026-11-16", "CHQ DEP 000301", "", "1050.00"), ("2026-11-17", "CHQ 000555", "200.00", "")]);
    u.post(&p(&format!("bank/accounts/{account}/import")), lines).await;
    for (cheque, text) in cheques.iter().zip(["CHQ DEP 000301", "CHQ 000555"]) {
        // On import a deposit naming its cheque is matched to it already.
        if u.get(&p(&format!("cheques/{cheque}"))).await["cleared"]["line"].is_null() {
            let line = line(u, &base, text).await;
            let links = json!({ "links": [{ "kind": "cheque", "id": cheque }] });
            u.post(&p(&format!("bank/transactions/{line}/match")), links).await;
        }
    }
    assert_eq!(tb(u, &base, "2026-11-17").await.get(&code), dec("3400"));
    assert_eq!(gain(u, "2026-11-30").await, dec("85"));
    assert_eq!(held(u).await, dec("850"));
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

/// One tool of the company's assistant over MCP with an API token; the JSON-RPC answer.
async fn mcp(app: &axum::Router, token: &str, tool: &str, args: Value) -> Value {
    use tower::ServiceExt;
    let rpc =
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(axum::body::Body::from(rpc.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap()
}

/// What a cheque may settle is checked before anything posts: its currency, party, bank account and cheque book, and
/// each allocation (an issued invoice or an open bill, of that party, in its currency, within what it owes, together
/// the cheque's amount).
#[tokio::test]
async fn cheque_allocations_are_checked_before_anything_posts() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Checks Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    // Another customer's invoice, a draft, a supplier's bill and a cheque book of a second account.
    let other = json!({ "kind": "business", "name": "Dune Retail", "legal_name": "Dune Retail LLC", "trn": "100765432200003",
                        "address": { "street": "Corniche", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let other = id(&u.post(&p("customers"), other).await);
    let doc = |customer: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-06-01", "currency": "AED",
                "payment_means": "20", "transaction_flags": "00000000",
                "lines": [{ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62",
                            "unit_price": "1000", "tax_category": "S" }] })
    };
    let theirs = id(&u.post(&p("invoices"), doc(&other)).await);
    u.post(&p(&format!("invoices/{theirs}/issue")), json!({})).await;
    let draft = id(&u.post(&p("invoices"), doc(&customer)).await);
    let supplier = id(&u.post(&p("suppliers"), json!({ "name": "Delta Supplies" })).await);
    let bill = json!({ "date": "2026-06-01", "supplier_name": "Delta Supplies", "document_number": "D-1",
                       "description": "Paper", "category": "office", "currency": "AED", "net_amount": "1000",
                       "vat_amount": "50", "treatment": "standard", "due_date": "2026-07-01" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    let second = id(&u.post(&p("bank/accounts"), json!({ "name": "Payroll", "bank": "ADCB" })).await);
    let book = json!({ "account_id": second, "first": "000100", "last": "000149" });
    let book = id(&u.post(&p("bank/cheque-books"), book).await);
    let nobody = "00000000-0000-7000-8000-000000000001";

    let received = json!({ "direction": "in", "number": "000901", "bank": "ADCB", "contact_id": customer, "amount": "1000",
                           "date": "2026-06-05", "cheque_date": "2026-07-01", "links": [{ "id": invoice, "amount": "1000" }] });
    let issued = json!({ "direction": "out", "number": "000901", "contact_id": supplier, "amount": "1050",
                         "date": "2026-06-05", "cheque_date": "2026-07-01", "account_id": account, "links": [{ "id": bill }] });
    let pair = |a: &str, b: &str| json!([{ "id": invoice, "amount": a }, { "id": invoice, "amount": b }]);
    let cases = [
        (&received, json!({ "currency": "DIRHAM" }), "currency", "invalid"),
        (&received, json!({ "contact_id": nobody }), "contact_id", "invalid"),
        (&received, json!({ "links": [{ "id": draft }] }), "links.0", "invoice_not_payable"),
        (&received, json!({ "links": [{ "id": theirs }] }), "links.0", "other_party"),
        (
            &received,
            json!({ "links": [{ "id": invoice, "amount": "200000" }] }),
            "links.0.amount",
            "amount_exceeds_due",
        ),
        (&received, json!({ "links": [{ "id": invoice, "amount": "400" }] }), "links", "allocations_must_equal_amount"),
        (&received, json!({ "links": [{ "kind": "expense", "id": invoice }] }), "links.0", "invalid"),
        (&received, json!({ "links": pair("500", "500") }), "links.1", "invalid"),
        (&issued, json!({ "account_id": null }), "account_id", "required"),
        (&issued, json!({ "currency": "USD" }), "account_id", "invalid"),
        (&issued, json!({ "book_id": book }), "book_id", "invalid"),
        (&issued, json!({ "contact_id": nobody }), "contact_id", "invalid"),
        (&issued, json!({ "links": [{ "id": nobody }] }), "links.0", "bill_not_payable"),
    ];
    for (req, patch, field, code) in cases {
        let mut req = req.clone();
        for (k, v) in patch.as_object().unwrap() {
            req[k] = v.clone();
        }
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &p("cheques"), Some(req)).await;
        assert_eq!(err["fields"][field], code, "{patch}: {err}");
    }
    // Nothing posted: the invoice and the bill owe everything, the register is empty.
    assert_eq!(due(u, &base, &invoice).await, "105000.00");
    assert_eq!(u.get(&p(&format!("expenses/{bill}"))).await["open_balance"], "1050.00");
    assert_eq!(u.get(&p("cheques")).await["items"], json!([]));
    check_books(u, &base, "2026-12-31", "refused cheques", Expect::default()).await;
}

#[tokio::test]
async fn late_honour() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Late LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let c = u
        .post(
            &format!("{base}/cheques"),
            json!({"direction":"in","number":"000456","bank":"ADCB",
        "contact_id":customer,"amount":"5000","date":"2026-07-02","cheque_date":"2026-01-01","links":[{"id":invoice}]}),
        )
        .await;
    let path = format!("{base}/cheques/{}", id(&c));
    u.put(&path, json!({"cheque_date":"2025-12-31"})).await;
    u.post(
        &format!("{base}/bank/accounts/{account}/import"),
        statement(&[("2026-07-03", "LATE HONOUR", "", "5,000.00")]),
    )
    .await;
    let l = line(u, &base, "LATE HONOUR").await;
    u.post(&format!("{base}/bank/transactions/{l}/match"), json!({"links":[{"kind":"cheque","id":c["id"]}]})).await;
    assert_eq!(u.get(&path).await["status"], "cleared");
    assert_eq!(tb(u, &base, "2026-07-31").await.get("1010"), dec("5000"));
}

#[tokio::test]
async fn cheque_returns_cannot_predate_the_current_allocation() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Timing LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let c = u
        .post(
            &format!("{base}/cheques"),
            json!({ "direction": "in", "number":"000204",
        "bank":"ADCB","contact_id":customer,"amount":"1000","date":"2026-06-05","cheque_date":"2026-06-20" }),
        )
        .await;
    let path = format!("{base}/cheques/{}", id(&c));
    u.post(&format!("{path}/allocate"), json!({"date":"2026-07-01","links":[{"id":invoice}]})).await;
    for action in ["bounce", "return", "partial", "clear"] {
        let back = json!({"date":"2026-06-30","amount":"500","account_id":account});
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &format!("{path}/{action}"), Some(back)).await;
        assert_eq!(err["fields"]["date"], "before_allocation", "{action}");
    }
    let lines = statement(&[("2026-06-30", "CLEARING CHQ 000204", "", "1,000.00")]);
    u.post(&format!("{base}/bank/accounts/{account}/import"), lines).await;
    let early = line(u, &base, "CLEARING CHQ 000204").await;
    let tx = format!("{base}/bank/transactions/{early}");
    let choices = u.get(&format!("{tx}/suggestions")).await;
    assert!(choices.as_array().unwrap().iter().all(|l| l["kind"] != "cheque"));
    let links = json!({"links":[{"kind":"cheque","id":c["id"]}]});
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &format!("{tx}/match"), Some(links)).await;
    assert_eq!(err["fields"]["links"], "before_allocation");
    u.post(&format!("{path}/bounce"), json!({"date":"2026-07-01"})).await;
    u.post(&format!("{path}/deposit"), json!({"date":"2026-07-03","account_id":account})).await;
    let err = u
        .fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &format!("{path}/bounce"), Some(json!({"date":"2026-07-02"})))
        .await;
    assert_eq!(err["fields"]["date"], "before_allocation");
    u.post(&format!("{path}/bounce"), json!({"date":"2026-07-03"})).await;
    assert_eq!(due(u, &base, &invoice).await, "105000.00");
    assert_eq!(tb(u, &base, "2026-06-30").await.get("1120"), dec("0"));
}

/// A cheque recorded before anyone knew what it pays (or a security cheque later called on) is allocated afterwards:
/// it neither clears nor is partly paid before, settles its invoice from the day it is allocated, and once bounced and
/// replaced it cannot settle the invoice again when presented anew. A returned cheque is not edited; issued cheques
/// cancelled or received ones are never printed; one without a cheque book prints on the default layout.
#[tokio::test]
async fn cheques_without_documents_are_allocated_later() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Later Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let act = |c: &str, action: &str| format!("{base}/cheques/{c}/{action}");
    let u = &mut co.owner;
    let usd = json!({ "name": "Dollar", "bank": "ADCB", "currency": "USD", "exchange_rate": "3.6725" });
    let usd = id(&u.post(&p("bank/accounts"), usd).await);
    let a = json!({ "direction": "in", "number": "000201", "bank": "ADCB", "contact_id": customer, "amount": "52500",
                    "date": "2026-06-05", "cheque_date": "2026-07-01" });
    let a = id(&u.post(&p("cheques"), a).await);
    // Nothing settles before it is allocated: no clearing, no part payment.
    for action in ["clear", "partial"] {
        let body = json!({ "date": "2026-07-02", "account_id": account, "amount": "100" });
        let err = u.fails(StatusCode::CONFLICT, "POST", &act(&a, action), Some(body)).await;
        assert_eq!(err["error"], "cheque_unallocated", "{action}");
    }
    u.fails(StatusCode::NOT_FOUND, "POST", &act(&a, "endorse"), Some(json!({}))).await;
    let refusals = [
        ("deposit", json!({ "date": "2026-07-32", "account_id": account }), "date", "invalid_date"),
        ("deposit", json!({ "date": "2026-07-02" }), "account_id", "required"),
        ("deposit", json!({ "date": "2026-07-02", "account_id": usd }), "account_id", "invalid"),
        ("allocate", json!({ "date": "2026-06-10", "links": [] }), "links", "required"),
    ];
    for (action, body, field, code) in refusals {
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &act(&a, action), Some(body)).await;
        assert_eq!(err["fields"][field], code, "{action}: {err}");
    }
    let t = tb(u, &base, "2026-06-30").await;
    assert_eq!((t.get("1120"), t.get("1100")), (dec("0"), dec("105000")), "an unallocated cheque posts nothing");

    // Allocated on 10 June: half the invoice moves to the cheques in hand from that day.
    let c = u.post(&act(&a, "allocate"), json!({ "date": "2026-06-10", "links": [{ "id": invoice }] })).await;
    assert_eq!((c["status"].as_str(), c["links"][0]["amount"].as_str()), (Some("in_hand"), Some("52500.00")), "{c}");
    assert_eq!(due(u, &base, &invoice).await, "52500.00");
    assert_eq!(tb(u, &base, "2026-06-09").await.get("1120"), dec("0"));
    let t = tb(u, &base, "2026-06-30").await;
    assert_eq!((t.get("1120"), t.get("1100")), (dec("52500"), dec("52500")));
    let again = json!({ "date": "2026-06-11", "links": [{ "id": invoice }] });
    let err = u.fails(StatusCode::CONFLICT, "POST", &act(&a, "allocate"), Some(again)).await;
    assert_eq!(err["error"], "cheque_allocated");
    let all = json!({ "date": "2026-07-02", "amount": "52500" });
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &act(&a, "partial"), Some(all)).await;
    assert_eq!(err["fields"]["amount"], "out_of_range", "a part payment is less than the cheque");

    // A security cheque called on settles the rest like any cheque from then on.
    let s = json!({ "direction": "in", "number": "000202", "bank": "ADCB", "contact_id": customer, "amount": "52500",
                    "date": "2026-06-05", "cheque_date": "2026-07-01", "security": true });
    let s = u.post(&p("cheques"), s).await;
    assert_eq!(s["status"], "held");
    let s = id(&s);
    let called = u.post(&act(&s, "allocate"), json!({ "date": "2026-06-20", "links": [{ "id": invoice }] })).await;
    assert_eq!((called["status"].as_str(), called["security"].as_bool()), (Some("in_hand"), Some(false)));
    assert_eq!(due(u, &base, &invoice).await, "0.00");

    // Cheque 000201 bounces and a new cheque pays the invoice instead: presented again, the bounced one would settle
    // more than the invoice owes. Returned to the customer, it gives back nothing: it holds nothing there any more.
    u.post(&act(&a, "bounce"), json!({ "date": "2026-07-03", "reason": "Insufficient funds" })).await;
    assert_eq!(due(u, &base, &invoice).await, "52500.00");
    let later = (today() + time::Duration::days(60)).to_string();
    let b = json!({ "direction": "in", "number": "000203", "bank": "ADCB", "contact_id": customer, "amount": "52500",
                    "date": "2026-07-04", "cheque_date": later, "links": [{ "id": invoice }] });
    let b = id(&u.post(&p("cheques"), b).await);
    assert_eq!(due(u, &base, &invoice).await, "0.00");
    let presented = json!({ "date": "2026-07-05", "account_id": account });
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &act(&a, "deposit"), Some(presented)).await;
    assert_eq!(err["fields"]["links"], "amount_exceeds_due", "{err}");
    let back = u.post(&act(&a, "return"), json!({ "date": "2026-07-06", "reason": "Replaced" })).await;
    assert_eq!(back["status"], "returned");
    assert_eq!(due(u, &base, &invoice).await, "0.00");
    let t = check_books(u, &base, "2026-07-31", "cheques allocated later", Expect::default()).await;
    assert_eq!((t.get("1120"), t.get("1100")), (dec("105000"), dec("0")));
    let summary = u.get(&p("cheques?direction=in")).await["summary"]["received"].clone();
    assert_eq!((d(&summary["amount"]), d(&summary["buckets"]["later"])), (dec("105000"), dec("52500")), "{summary}");

    let foreign = json!({"direction":"in","currency":"USD","number":"000204","bank":"ADCB","contact_id":customer,
        "amount":"1000","date":today().to_string(),"cheque_date":later});
    u.post(&p("cheques"), foreign).await;
    let summary = &u.get(&p("cheques?direction=in")).await["summary"]["received"];
    assert!(summary["amount"].is_null());
    let sides = &summary["currencies"];
    assert_eq!(d(&sides[0]["amount"]), dec("105000"));
    assert_eq!(sides[1]["currency"], "USD");
    for amount in [
        &sides[1]["amount"],
        &sides[1]["buckets"]["later"],
        &sides[1]["by_bank"][0]["amount"],
        &sides[1]["by_month"][0]["amount"],
    ] {
        assert_eq!(d(amount), dec("1000"));
    }

    // Corrections: not of a returned cheque; of one in hand its number and note, never an impossible date; a cheque
    // in hand is not replaced.
    let err = u.fails(StatusCode::CONFLICT, "PUT", &p(&format!("cheques/{a}")), Some(json!({ "memo": "x" }))).await;
    assert_eq!(err["error"], "cheque_status");
    let edited = u.put(&p(&format!("cheques/{s}")), json!({ "number": "000777", "memo": " Guarantee called " })).await;
    assert_eq!((edited["number"].as_str(), edited["memo"].as_str()), (Some("000777"), Some("Guarantee called")));
    let bad_day = Some(json!({ "cheque_date": "2026-02-30" }));
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "PUT", &p(&format!("cheques/{s}")), bad_day).await;
    assert_eq!(err["fields"]["cheque_date"], "invalid_date");
    let err =
        u.fails(StatusCode::CONFLICT, "POST", &act(&s, "replace"), Some(json!({ "cheque_date": "2026-08-01" }))).await;
    assert_eq!(err["error"], "cheque_status");

    // Printing: a cancelled or a received cheque never; an issued one without a book on the default layout.
    let out = |n: &str| {
        json!({ "direction": "out", "number": n, "party": "Delta Supplies", "amount": "500", "date": "2026-06-05",
                "cheque_date": "2026-07-01", "account_id": account })
    };
    let cancelled = id(&u.post(&p("cheques"), out("000301")).await);
    let c = u.post(&act(&cancelled, "cancel"), json!({ "date": "2026-06-06", "reason": "Wrong payee" })).await;
    assert_eq!(c["status"], "cancelled");
    for not_printed in [&cancelled, &b] {
        let err =
            u.fails(StatusCode::CONFLICT, "POST", &p("cheques/print"), Some(json!({ "ids": [not_printed] }))).await;
        assert_eq!(err["error"], "cheque_status");
    }
    let mut rent = out("000303");
    rent["amount"] = json!("12000");
    rent["date"] = json!(today().to_string());
    rent["cheque_date"] = json!((today() + time::Duration::days(7)).to_string());
    let rent = id(&u.post(&p("cheques"), rent).await);
    let forecast = u.get(&p("ledger/reports/cash-forecast")).await;
    let flows: Vec<_> = forecast["flows"].as_array().unwrap().iter().filter(|x| x["id"] == rent).collect();
    assert_eq!(flows.len(), 1);
    assert_eq!(d(&flows[0]["amount"]), dec("-12000"));
    let bill = id(&u.post(&p("expenses"),json!({"date":today().to_string(),"supplier_name":"Delta Supplies",
        "document_number":"RENT-1","description":"Office rent","category":"office","currency":"AED",
        "net_amount":"12000","vat_amount":"0","treatment":"exempt","due_date":(today()+time::Duration::days(7)).to_string()})).await);
    // The rent once, before the allocation too: by the cheque, not also by the bill it will pay.
    let forecast = u.get(&p("ledger/reports/cash-forecast")).await;
    let flows = forecast["flows"].as_array().unwrap();
    let rents: Vec<_> = flows.iter().filter(|x| x["id"] == rent || x["id"] == bill).collect();
    assert_eq!((rents.len(), d(&rents[0]["amount"])), (1, dec("-12000")), "{rents:?}");
    // 5,250.00 owed with a cheque of 5,000.00 recorded for the customer: 5,000.00 by cheque and 250.00 still to come.
    let day = (today() + time::Duration::days(10)).to_string();
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": today().to_string(), "due_date": day,
                       "currency": "AED", "payment_means": "20", "transaction_flags": "00000000",
                       "lines": [{ "description": "Shelves", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                   "unit_price": "5000", "tax_category": "S" }] });
    let sale = id(&u.post(&p("invoices"), sale).await);
    u.post(&p(&format!("invoices/{sale}/issue")), json!({})).await;
    let got = json!({ "direction": "in", "number": "000205", "bank": "ADCB", "contact_id": customer, "amount": "5000",
                      "date": today().to_string(), "cheque_date": day });
    let got = id(&u.post(&p("cheques"), got).await);
    let forecast = u.get(&p("ledger/reports/cash-forecast")).await;
    for (flow, want) in [(&sale, "250"), (&got, "5000")] {
        let amounts: Vec<_> = forecast["flows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|x| x["id"] == *flow)
            .map(|x| d(&x["amount"]))
            .collect();
        assert_eq!(amounts, [dec(want)], "{forecast}");
    }
    u.post(&act(&rent, "allocate"), json!({"date":today().to_string(),"links":[{"id":bill}]})).await;
    let forecast = u.get(&p("ledger/reports/cash-forecast")).await;
    let flows = forecast["flows"].as_array().unwrap();
    assert_eq!(flows.iter().filter(|x| x["id"] == rent).count(), 1);
    assert!(!flows.iter().any(|x| x["id"] == bill));
    let printable = id(&u.post(&p("cheques"), out("000302")).await);
    let (status, _) = u.b.call("POST", &p("cheques/print"), Some(json!({ "ids": [printable] }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(u.get(&p(&format!("cheques/{printable}"))).await["printed"], 1);
}

/// Rent of AED 10,000 a month as a recurring bill with the landlord's three cheques recorded, and a customer's retainer
/// of AED 10,500 with its three: 13 weeks count each payment once, by its cheque.
#[tokio::test]
async fn cheques_take_the_place_of_recurring_documents_in_the_forecast() {
    let Some((mut co, account, _, _)) = start("Oasis Rent Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let day = |n: i64| (today() + time::Duration::days(n)).to_string();
    let bill = json!({ "supplier_name": "Marina Towers", "description": "Office rent", "category": "rent",
                       "currency": "AED", "net_amount": "10000", "vat_amount": "0", "treatment": "exempt" });
    let bill = json!({ "frequency": "monthly", "start_date": day(10), "bill": bill });
    u.post(&p("recurring-bills"), bill).await;
    let tenant = json!({ "kind": "business", "name": "Tenant", "legal_name": "Tenant LLC", "trn": "100222333400003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let tenant = id(&u.post(&p("customers"), tenant).await);
    let template = json!({ "kind": "invoice", "customer_id": tenant, "issue_date": day(10), "currency": "AED",
                           "payment_means": "20", "transaction_flags": "00000000",
                           "lines": [{ "description": "Retainer", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                       "unit_price": "10000", "tax_category": "S" }] });
    let schedule = json!({ "template": template, "frequency": "monthly", "start_date": day(10), "due_days": 0,
                           "name": "Retainer" });
    u.post(&p("recurring"), schedule).await;
    let recurring = async |u: &mut User| -> Vec<Decimal> {
        let f = u.get(&p("ledger/reports/cash-forecast")).await;
        f["flows"].as_array().unwrap().iter().filter(|x| x["source"] == "recurring").map(|x| d(&x["amount"])).collect()
    };
    let (rent, retainer) = (dec("-10000"), dec("10500"));
    assert_eq!(recurring(u).await, [retainer, rent, retainer, rent, retainer, rent]);
    // The second month's cheque first: it takes the second run, not the first.
    for (n, days) in [(2, 41), (1, 10), (3, 71)] {
        let out = json!({ "direction": "out", "number": format!("00040{n}"), "party": "Marina Towers", "amount": "10000",
                          "date": day(0), "cheque_date": day(days), "account_id": account });
        u.post(&p("cheques"), out).await;
        if n == 2 {
            assert_eq!(recurring(u).await, [retainer, rent, retainer, retainer, rent]);
        }
        let got = json!({ "direction": "in", "number": format!("00050{n}"), "bank": "ADCB", "contact_id": tenant,
                          "amount": "10500", "date": day(0), "cheque_date": day(days) });
        u.post(&p("cheques"), got).await;
    }
    assert!(recurring(u).await.is_empty());
    let f = u.get(&p("ledger/reports/cash-forecast")).await;
    let sum = |key: &str| f["periods"].as_array().unwrap().iter().map(|x| d(&x[key])).sum::<Decimal>();
    // In: the open invoice of 105,000.00 and three cheques of 10,500.00.
    assert_eq!((sum("outflows"), sum("inflows")), (dec("30000"), dec("136500")), "{f}");
}

/// Bank lines clear cheques only for what they hold, in their direction, one cheque per line, never on a card; the
/// line's undo puts each cheque back where it was (deposited, in hand, issued) and takes its entries out of the books.
#[tokio::test]
async fn a_bank_lines_undo_puts_its_cheque_back() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Undo Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let received = |n: &str, amount: &str| {
        json!({ "direction": "in", "number": n, "bank": "ADCB", "contact_id": customer, "amount": amount,
                "date": "2026-06-05", "cheque_date": "2026-07-01", "links": [{ "id": invoice }] })
    };
    let x = id(&u.post(&p("cheques"), received("000401", "26250")).await);
    let deposited =
        u.post(&p(&format!("cheques/{x}/deposit")), json!({ "date": "2026-07-01", "account_id": account })).await;
    assert_eq!(deposited["status"], "deposited");
    let y = id(&u.post(&p("cheques"), received("000402", "10000")).await);
    let supplier = id(&u.post(&p("suppliers"), json!({ "name": "Delta Supplies" })).await);
    let bill = json!({ "date": "2026-06-01", "supplier_name": "Delta Supplies", "document_number": "D-7",
                       "description": "Paper", "category": "office", "currency": "AED", "net_amount": "1000",
                       "vat_amount": "50", "treatment": "standard", "due_date": "2026-07-01" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    let z = json!({ "direction": "out", "number": "000403", "contact_id": supplier, "amount": "1050", "date": "2026-06-05",
                    "cheque_date": "2026-07-01", "account_id": account, "links": [{ "id": bill }] });
    let z = id(&u.post(&p("cheques"), z).await);
    let lines = statement(&[
        ("2026-07-02", "INWARD CLEARING ALPHA", "", "26,250.00"),
        ("2026-07-02", "INWARD CLEARING BRAVO", "", "10,000.00"),
        ("2026-07-03", "OUTWARD CLEARING CHARLIE", "1,050.00", ""),
        ("2026-07-04", "TT RECEIVED DELTA", "", "500.00"),
    ]);
    u.post(&p(&format!("bank/accounts/{account}/import")), lines).await;
    let (alpha, bravo, charlie, delta) = (
        line(u, &base, "ALPHA").await,
        line(u, &base, "BRAVO").await,
        line(u, &base, "CHARLIE").await,
        line(u, &base, "DELTA").await,
    );
    let m = |l: &str| format!("{base}/bank/transactions/{l}/match");
    let cheque = |c: &str| json!({ "kind": "cheque", "id": c });
    let refused = [
        (&delta, json!([cheque(&y)]), "allocations_must_equal_amount"),
        (&charlie, json!([cheque(&y)]), "payment_not_matchable"),
        (&delta, json!([cheque("00000000-0000-7000-8000-000000000001")]), "invalid"),
        (&bravo, json!([cheque(&y), { "kind": "invoice", "id": invoice }]), "cheque_only"),
    ];
    for (l, links, code) in refused {
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &m(l), Some(json!({ "links": links }))).await;
        assert_eq!(err["fields"]["links"], code, "{links}: {err}");
    }
    for (l, c) in [(&alpha, &x), (&bravo, &y), (&charlie, &z)] {
        u.post(&m(l), json!({ "links": [cheque(c)] })).await;
        assert_eq!(u.get(&p(&format!("cheques/{c}"))).await["status"], "cleared");
    }
    let t = tb(u, &base, "2026-07-31").await;
    assert_eq!((t.get("1010"), t.get("1120"), t.get("2060")), (dec("35200"), dec("0"), dec("0")));
    // Each undo puts its cheque back as it was before the bank paid it.
    for (l, c, status) in [(&alpha, &x, "deposited"), (&bravo, &y, "in_hand"), (&charlie, &z, "issued")] {
        u.post(&format!("{base}/bank/transactions/{l}/reset"), json!({})).await;
        let back = u.get(&p(&format!("cheques/{c}"))).await;
        assert_eq!((back["status"].as_str(), back["cleared"].is_null()), (Some(status), true), "{back}");
    }
    let t = check_books(u, &base, "2026-07-31", "cheque clearings undone", Expect::default()).await;
    assert_eq!((t.get("1010"), t.get("1120"), t.get("2060")), (dec("0"), dec("36250"), dec("-1050")));
    assert_eq!(u.get(&p(&format!("expenses/{bill}"))).await["open_balance"], "0.00", "the cheque still pays it");
    receivables_match(u, &base, "2026-07-31").await;

    // A card account never clears a cheque.
    let card = id(&u.post(&p("bank/accounts"), json!({ "name": "Visa", "kind": "card" })).await);
    let lines = statement(&[("2026-07-05", "CARD CHARGE ECHO", "1,050.00", "")]);
    u.post(&p(&format!("bank/accounts/{card}/import")), lines).await;
    let echo = line(u, &base, "ECHO").await;
    let err =
        u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &m(&echo), Some(json!({ "links": [cheque(&z)] }))).await;
    assert_eq!(err["fields"]["links"], "payment_not_matchable");
}

/// The assistant's cheque tools over MCP: a write token records a cheque allocated to an invoice (the same checks as
/// the register) and lists the register by direction; a read token lists but never records.
#[tokio::test]
async fn the_assistant_records_and_lists_cheques() {
    let Some((mut co, _, customer, invoice)) = start("Oasis Assistant Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    u.put(&p("ai/enabled"), json!({ "enabled": true, "consent": true })).await;
    let token = |scope: &str| json!({ "name": format!("Assistant {scope}"), "scope": scope, "expires_days": 30 });
    let write = u.post(&p("tokens"), token("write")).await["token"].as_str().unwrap().to_string();
    let read = u.post(&p("tokens"), token("read")).await["token"].as_str().unwrap().to_string();
    let record = json!({ "direction": "in", "number": " 000501 ", "bank": "ADCB", "contact_id": customer, "amount": 26250,
                         "date": "2026-06-05", "cheque_date": "2026-07-01", "links": [{ "id": invoice, "amount": "26250" }] });
    let mut too_much = record.clone();
    too_much["links"][0]["amount"] = json!("200000");
    let r = mcp(&co.app, &write, "record_cheque", too_much).await;
    assert_eq!(r["result"]["isError"], true, "the register's checks apply: {r}");
    let r = mcp(&co.app, &write, "record_cheque", record.clone()).await;
    assert_eq!(r["result"]["isError"], false, "{r}");
    let u = &mut co.owner;
    assert_eq!(due(u, &base, &invoice).await, "78750.00");
    let list = u.get(&p("cheques")).await;
    assert_eq!(list["items"][0]["number"], "000501", "{list}");
    let r = mcp(&co.app, &read, "record_cheque", record).await;
    assert!(r["error"].is_object() || r["result"]["isError"] == true, "a read token records nothing: {r}");
    let r = mcp(&co.app, &read, "list_cheques", json!({ "direction": "in", "status": "in_hand" })).await;
    let text = r["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{r}"));
    let listed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
    let r = mcp(&co.app, &read, "list_cheques", json!({ "direction": "out" })).await;
    let listed: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(listed["items"], json!([]));
    let u = &mut co.owner;
    assert_eq!(u.get(&p("cheques")).await["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn cheque_book_ranges_are_reserved_once_per_bank_account() {
    let Some((mut co, account, _, _)) = start("Falcon Leaves LLC").await else { return };
    let path = co.p("bank/cheque-books");
    let bank = co.p("bank/accounts");
    let cheques = co.p("cheques");
    let u = &mut co.owner;
    let range = |first: &str, last: &str| json!({"account_id":account,"first":first,"last":last});
    let first = range("0001", "0100");
    let mut other = u.b.clone();
    let (a, b) =
        tokio::join!(u.b.call("POST", &path, Some(first.clone())), other.call("POST", &path, Some(first.clone())));
    let (made, denied) = if a.0 == StatusCode::CREATED { (a, b) } else { (b, a) };
    assert_eq!(made.0, StatusCode::CREATED);
    assert_eq!((denied.0, denied.1["error"].as_str()), (StatusCode::CONFLICT, Some("cheque_book_overlap")));
    for (first, last) in [("0", "1"), ("100", "110"), ("3", "4"), ("0", "101")] {
        u.fails(StatusCode::CONFLICT, "POST", &path, Some(range(first, last))).await;
    }
    let next = u.post(&path, range("101", "200")).await;
    let second = id(&u.post(&bank, json!({"name":"Other"})).await);
    u.post(&path, json!({"account_id":second,"first":"1","last":"100"})).await;
    // An overlap already present in an older database cannot issue a second copy.
    sqlx::query("UPDATE cheque_books SET first_no=1, next_no=1 WHERE id=$1::uuid")
        .bind(id(&next))
        .execute(&co.db)
        .await
        .unwrap();
    let issue = |book: &Value| {
        json!({"direction":"out","party":"Printer","amount":"50","date":"2026-03-01",
        "cheque_date":"2026-03-10","account_id":account,"book_id":book["id"]})
    };
    assert_eq!(u.post(&cheques, issue(&made.1)).await["number"], "0001");
    assert_eq!(
        u.fails(StatusCode::CONFLICT, "POST", &cheques, Some(issue(&next))).await["error"],
        "cheque_book_overlap"
    );
}

#[tokio::test]
async fn a_voided_leaf_in_an_older_book_cannot_be_issued() {
    let Some((mut co, account, _, _)) = start("Falcon Void LLC").await else { return };
    let path = co.p("bank/cheque-books");
    let cheques = co.p("cheques");
    let u = &mut co.owner;
    let first = u.post(&path, json!({"account_id":account,"first":"0001","last":"0100"})).await;
    let second = u.post(&path, json!({"account_id":account,"first":"101","last":"200"})).await;
    // The second book in an old database also contains leaf 2. Leaf 1 is still unused.
    sqlx::query("UPDATE cheque_books SET first_no=2, next_no=2 WHERE id=$1::uuid")
        .bind(id(&second))
        .execute(&co.db)
        .await
        .unwrap();
    let void = format!("{path}/{}/void", id(&first));
    u.post(&void, json!({"number":"0002","reason":"Jammed"})).await;
    let issue = json!({"direction":"out","party":"Printer","amount":"50","date":"2026-03-01",
        "cheque_date":"2026-03-10","account_id":account,"book_id":second["id"]});
    assert_eq!(u.fails(StatusCode::CONFLICT, "POST", &cheques, Some(issue)).await["error"], "cheque_book_overlap");
}

/// A cheque book hands out each leaf once, in order, past the leaves voided ahead; used up, it issues no more.
#[tokio::test]
async fn cheque_books_skip_voided_leaves_and_run_out() {
    let Some((mut co, account, _, _)) = start("Oasis Leaves Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let book = json!({ "account_id": account, "first": "000100", "last": "000102" });
    let book = id(&u.post(&p("bank/cheque-books"), book).await);
    let voided =
        u.post(&p(&format!("bank/cheque-books/{book}/void")), json!({ "number": "000101", "reason": "Torn" })).await;
    assert_eq!((voided["next"].as_str(), voided["left"].as_u64()), (Some("000100"), Some(2)), "{voided}");
    let issue = json!({ "direction": "out", "party": "Delta Supplies", "amount": "500", "date": "2026-06-05",
                        "cheque_date": "2026-07-01", "account_id": account, "book_id": book });
    let first = u.post(&p("cheques"), issue.clone()).await;
    // The book shows the leaf the next cheque takes, past the voided one.
    let listed = u.get(&p("bank/cheque-books")).await;
    assert_eq!((listed["items"][0]["next"].as_str(), listed["items"][0]["left"].as_u64()), (Some("000102"), Some(1)));
    let numbers = [first, u.post(&p("cheques"), issue.clone()).await];
    assert_eq!(numbers.map(|c| c["number"].as_str().unwrap().to_string()), ["000100", "000102"]);
    let err = u.fails(StatusCode::CONFLICT, "POST", &p("cheques"), Some(issue)).await;
    assert_eq!(err["error"], "book_used_up");
}

/// Owners are mailed once a week how many cheques reach their date within seven days (counts only: no company key).
#[tokio::test]
async fn cheques_due_this_week_are_reminded_once_a_week() {
    let Some((mut co, _, customer, invoice)) = start("Oasis Reminder Trading LLC").await else { return };
    let base = co.base.clone();
    let soon = (today() + time::Duration::days(3)).to_string();
    let cheque = json!({ "direction": "in", "number": "000601", "bank": "ADCB", "contact_id": customer, "amount": "1000",
                         "date": today().to_string(), "cheque_date": soon, "links": [{ "id": invoice }] });
    co.owner.post(&format!("{base}/cheques"), cheque).await;
    let (smtp, inbox) = common::fake_smtp().await;
    let mut cfg = common::test_config(std::env::var("DATABASE_URL_TEST").unwrap());
    cfg.smtp_url = Some(smtp);
    let state = fiscenvo::AppState::new(co.db.clone(), cfg);
    let mine = |inbox: &std::sync::Arc<std::sync::Mutex<Vec<String>>>| {
        inbox
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.contains(&co.owner.email))
            .map(|m| common::decode_mail(m))
            .collect::<Vec<_>>()
    };
    assert!(fiscenvo::cheques::send_reminders(&state).await.unwrap() >= 1);
    for _ in 0..100 {
        if !mine(&inbox).is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let mails = mine(&inbox);
    assert_eq!(mails.len(), 1, "{:?}", inbox.lock().unwrap());
    assert!(mails[0].contains("1 cheque(s) received") && mails[0].contains("0 cheque(s)"), "{}", mails[0]);
    fiscenvo::cheques::send_reminders(&state).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(mine(&inbox).len(), 1, "not again within the week");
}

/// A document brought over open at a cut-over is settled in the opening journal up to that day: a cheque settles it
/// only after it, received or issued.
#[tokio::test]
async fn cheques_settle_imported_documents_only_after_the_cutover() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Cutover Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let supplier = id(&u.post(&p("suppliers"), json!({ "name": "Delta Supplies" })).await);
    let bill = json!({ "date": "2026-06-01", "supplier_name": "Delta Supplies", "document_number": "D-9",
                       "description": "Paper", "category": "office", "currency": "AED", "net_amount": "1000",
                       "vat_amount": "50", "treatment": "standard", "due_date": "2026-07-01" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    for table in ["invoices", "expenses"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET imported_cutover = '2026-06-30' WHERE id = ANY($1::uuid[])"
        )))
        .bind(vec![invoice.clone(), bill.clone()])
        .execute(&co.db)
        .await
        .unwrap();
    }
    let received = |date: &str| {
        json!({ "direction": "in", "number": "000701", "bank": "ADCB", "contact_id": customer, "amount": "1000",
                "date": date, "cheque_date": "2026-07-15", "links": [{ "id": invoice }] })
    };
    let issued = |date: &str| {
        json!({ "direction": "out", "number": "000702", "contact_id": supplier, "amount": "1050", "date": date,
                "cheque_date": "2026-07-15", "account_id": account, "links": [{ "id": bill }] })
    };
    for cheque in [received("2026-06-30"), issued("2026-06-30")] {
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &p("cheques"), Some(cheque)).await;
        assert_eq!(err["fields"]["date"], "before_cutover", "{err}");
    }
    assert_eq!(due(u, &base, &invoice).await, "105000.00");
    u.post(&p("cheques"), received("2026-07-01")).await;
    u.post(&p("cheques"), issued("2026-07-01")).await;
    assert_eq!(due(u, &base, &invoice).await, "104000.00");
    assert_eq!(u.get(&p(&format!("expenses/{bill}"))).await["open_balance"], "0.00");
}

#[tokio::test]
async fn quarterly_rent_cheques_keep_the_input_tax() {
    let Some((mut co, account, _, _)) = start("Oasis Rent Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let supplier = id(&u.post(&p("suppliers"), json!({ "name": "Delta Properties" })).await);
    let bill = json!({ "date": "2026-01-01", "supplier_name": "Delta Properties", "document_number": "R-11",
                       "description": "Rent", "category": "rent", "currency": "AED", "net_amount": "12000",
                       "vat_amount": "600", "treatment": "standard", "due_date": "2026-01-01" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    let schedule = json!({ "direction": "out", "number": "000801", "contact_id": supplier, "amount": "3150",
                           "date": "2026-01-01", "cheque_date": "2026-01-01", "count": 4, "every_months": 3,
                           "account_id": account, "links": [{ "id": bill }] });
    let made = u.post(&p("cheques/schedule"), schedule).await;
    assert_eq!(made.as_array().unwrap().len(), 4);
    for c in made.as_array().unwrap() {
        u.post(&p(&format!("cheques/{}/clear", id(c))), json!({ "date": c["cheque_date"] })).await;
    }
    let expense = u.get(&p(&format!("expenses/{bill}"))).await;
    assert_eq!(expense["input_vat_changes"], json!([]), "{expense}");
    let t = tb(u, &base, "2026-09-30").await;
    assert_eq!((t.get("1300"), t.get("1310")), (dec("600"), dec("0")));
}

/// A payment recorded before payments kept the cheque's date takes it from the register, but not where the bill's six months
/// ended on days the company had closed when it moved to this version.
#[tokio::test]
async fn an_older_schedule_takes_its_dates_from_the_register() {
    let Some((mut co, account, _, _)) = start("Oasis Older Rent LLC").await else { return };
    let (db, recovery, base) = (co.db.clone(), co.recovery_key.clone(), co.base.clone());
    let u = &mut co.owner;
    let (bill, cheque) = rent_bill(u, &base, &account, "3000", "150", "2026-01-01", "2026-10-01").await;
    u.post(&format!("{base}/cheques"), cheque).await;
    common::edit_sealed(&db, &base, &recovery, "expenses", bill.rsplit('/').next().unwrap(), |d| {
        assert!(d["payments"][0].as_object_mut().unwrap().remove("cheque_date").is_some());
    })
    .await;
    assert_eq!(input_changes(&u.get(&bill).await), [("2027-04-02", dec("-150"))], "the register says 1 October");
    let q3 = u.get(&format!("{base}/filings/vat/2026-07-01")).await;
    assert_eq!(support::vat_box(&q3, "9").2, dec("0"), "{}", q3["vat"]);
    sqlx::query("UPDATE companies SET ledger_rules2_from = '2026-10-01' WHERE id = $1::uuid")
        .bind(base.rsplit('/').next().unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(input_changes(&u.get(&bill).await), [("2026-07-02", dec("-150"))]);
}

async fn rent_bill(
    u: &mut User,
    base: &str,
    account: &str,
    net: &str,
    vat: &str,
    handed: &str,
    dated: &str,
) -> (String, Value) {
    u.put(
        &format!("{base}/tax-settings"),
        json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
    )
    .await;
    let bill = json!({ "date": "2026-01-01", "supplier_name": "Delta Properties", "document_number": "R-1",
                       "description": "Rent", "category": "rent", "currency": "AED", "net_amount": net,
                       "vat_amount": vat, "treatment": "standard", "due_date": "2026-01-01" });
    let bill = id(&u.post(&format!("{base}/expenses"), bill).await);
    let cheque = json!({ "direction": "out", "number": "000801", "party": "Delta Properties",
                         "date": handed, "cheque_date": dated, "amount": dec(net) + dec(vat), "account_id": account,
                         "links": [{ "kind": "expense", "id": bill }] });
    (format!("{base}/expenses/{bill}"), cheque)
}

fn input_changes(bill: &Value) -> Vec<(&str, Decimal)> {
    bill["input_vat_changes"].as_array().unwrap().iter().map(|c| (c["date"].as_str().unwrap(), d(&c["box9"]))).collect()
}

#[tokio::test]
async fn correcting_an_issued_cheque_moves_its_payment_terms() {
    let Some((mut co, account, _, _)) = start("Oasis Rent Terms LLC").await else { return };
    let (u, base) = (&mut co.owner, &co.base);
    let (bill, cheque) = rent_bill(u, base, &account, "3000", "150", "2026-01-01", "2026-01-01").await;
    let cheque = id(&u.post(&format!("{base}/cheques"), cheque).await);
    let path = format!("{base}/cheques/{cheque}");
    assert_eq!(input_changes(&u.get(&bill).await), [("2026-07-02", dec("-150"))]);
    u.put(&path, json!({ "cheque_date": "2026-10-01" })).await;
    assert_eq!(u.get(&bill).await["payments"][0]["cheque_date"], "2026-10-01");
    file_vat(u, base, "2026-07-01", "FTA-Q3", "2026-10-20").await;
    let err = u.fails(StatusCode::CONFLICT, "PUT", &path, Some(json!({ "cheque_date": "2026-01-01" }))).await;
    assert_eq!(err["error"], "period_locked");
    u.post(&format!("{path}/clear"), json!({ "date": "2026-10-01" })).await;
    let paid = u.get(&bill).await;
    assert_eq!(paid["payments"][0]["cheque_date"], "2026-10-01");
    assert!(input_changes(&paid).is_empty());
}

#[tokio::test]
async fn a_bounce_takes_back_input_tax_on_the_return_day() {
    let Some((mut co, account, _, _)) = start("Oasis Rent Return LLC").await else { return };
    let (u, base) = (&mut co.owner, &co.base);
    let (bill, cheque) = rent_bill(u, base, &account, "12000", "600", "2026-01-01", "2026-11-01").await;
    let cheque = id(&u.post(&format!("{base}/cheques"), cheque).await);
    file_vat(u, base, "2026-07-01", "FTA-Q3", "2026-10-20").await;
    u.post(&format!("{base}/cheques/{cheque}/bounce"), json!({ "date": "2026-11-03" })).await;
    let open = u.get(&bill).await;
    assert_eq!(d(&open["open_balance"]), dec("12600"));
    assert_eq!(input_changes(&open), [("2026-11-03", dec("-600"))]);
    assert_eq!(tb(u, base, "2026-09-30").await.get("1310"), Decimal::ZERO);
    assert_eq!(tb(u, base, "2026-11-03").await.get("1310"), dec("600"));
}

#[tokio::test]
async fn a_late_cheque_keeps_the_filed_reduction_until_the_bank_pays() {
    let Some((mut co, account, _, _)) = start("Oasis Late Rent LLC").await else { return };
    let (u, base) = (&mut co.owner, &co.base);
    let (bill, cheque) = rent_bill(u, base, &account, "3000", "150", "2026-11-01", "2026-11-01").await;
    file_vat(u, base, "2026-07-01", "FTA-Q3", "2026-10-20").await;
    let cheque = id(&u.post(&format!("{base}/cheques"), cheque).await);
    let reduction = ("2026-07-02", dec("-150"));
    assert_eq!(input_changes(&u.get(&bill).await), [reduction]);
    u.post(&format!("{base}/cheques/{cheque}/clear"), json!({ "date": "2026-11-05" })).await;
    assert_eq!(input_changes(&u.get(&bill).await), [reduction, ("2026-11-05", dec("150"))]);
    assert_eq!(tb(u, base, "2026-09-30").await.get("1310"), dec("150"));
    assert_eq!(tb(u, base, "2026-11-05").await.get("1310"), Decimal::ZERO);
}

/// Issued cheques by schedule pay one bill in instalments, never more than it owes; a cheque the bank paid only in
/// part gives the rest back to the bill and clears for what was paid.
#[tokio::test]
async fn issued_cheques_by_schedule_and_partly_paid() {
    let Some((mut co, account, _, _)) = start("Oasis Instalments Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let supplier = id(&u.post(&p("suppliers"), json!({ "name": "Delta Supplies" })).await);
    let bill = json!({ "date": "2026-06-01", "supplier_name": "Delta Supplies", "document_number": "D-11",
                       "description": "Racking", "category": "office", "currency": "AED", "net_amount": "1000",
                       "vat_amount": "50", "treatment": "standard", "due_date": "2026-07-01" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    let open = |v: Value| v["open_balance"].as_str().unwrap().to_string();
    let schedule = json!({ "direction": "out", "number": "000801", "contact_id": supplier, "amount": "525",
                           "date": "2026-06-05", "cheque_date": "2026-07-01", "count": 2, "every_months": 1,
                           "account_id": account, "links": [{ "id": bill }] });
    let patched = |k: &str, v: Value| {
        let mut s = schedule.clone();
        s[k] = v;
        s
    };
    let refused = [
        (patched("count", json!(3)), "links.0.amount", "amount_exceeds_due"),
        (patched("links", json!([{ "id": bill }, { "id": bill }])), "links", "invalid"),
        (patched("account_id", Value::Null), "cheques.0.account_id", "required"),
    ];
    for (body, field, code) in refused {
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &p("cheques/schedule"), Some(body)).await;
        assert_eq!(err["fields"][field], code, "{err}");
    }
    let made = u.post(&p("cheques/schedule"), schedule).await;
    let ids: Vec<String> = made.as_array().unwrap().iter().map(id).collect();
    assert_eq!(open(u.get(&p(&format!("expenses/{bill}"))).await), "0.00");
    let t = tb(u, &base, "2026-06-30").await;
    assert_eq!((t.get("2060"), t.get("2000")), (dec("-1050"), dec("0")));
    // The bank paid 200 of the first: 325 is owed on the bill again.
    let part =
        u.post(&p(&format!("cheques/{}/partial", ids[0])), json!({ "date": "2026-07-02", "amount": "200" })).await;
    assert_eq!(part["status"], "partly_paid");
    assert_eq!(open(u.get(&p(&format!("expenses/{bill}"))).await), "325.00");
    u.post(&p(&format!("cheques/{}/clear", ids[0])), json!({ "date": "2026-07-03" })).await;
    u.post(&p(&format!("cheques/{}/clear", ids[1])), json!({ "date": "2026-08-02" })).await;
    let t = check_books(u, &base, "2026-08-31", "issued cheques partly paid", Expect::default()).await;
    assert_eq!((t.get("2060"), t.get("2000"), t.get("1010")), (dec("0"), dec("-325"), dec("-725")));
    // The bank sends the first back after all: nothing of it was collected, all of it is owed again.
    let back = json!({ "date": "2026-09-01", "reason": "Signature differs" });
    let back = u.post(&p(&format!("cheques/{}/bounce", ids[0])), back).await;
    assert_eq!(
        (back["status"].as_str(), &back["paid"], &back["residual"]),
        (Some("bounced"), &Value::Null, &Value::Null)
    );
    assert_eq!(open(u.get(&p(&format!("expenses/{bill}"))).await), "525.00");
}

/// A cheque posts on the day it is received, before retention released on a later day is due: it is recorded without the
/// invoice and allocated on the day of the release.
#[tokio::test]
async fn a_cheque_for_retention_released_later_waits_for_its_release() {
    let Some((mut co, _, customer, _)) = start("Oasis Retention Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let (now, on) = (today().to_string(), (today() + time::Duration::days(150)).to_string());
    // 105,000 with 10,000 retained, 95,000 paid, the retention released in five months.
    let body = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-06-01", "currency": "AED",
                       "payment_means": "20", "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "upfront" },
                       "lines": [{ "description": "Works", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                   "unit_price": "100000", "tax_category": "S" }] });
    let invoice = id(&u.post(&p("invoices"), body).await);
    let path = p(&format!("invoices/{invoice}"));
    u.post(&format!("{path}/issue"), json!({})).await;
    u.post(&format!("{path}/payments"), json!({ "date": "2026-06-10", "amount": "95000", "method": "30" })).await;
    u.post(&format!("{path}/retention/release"), json!({ "amount": "10000", "date": on })).await;
    let cheque = |amount: &str, links: Value| {
        json!({ "direction": "in", "number": "000201", "bank": "ADCB",
        "contact_id": customer, "amount": amount, "date": now, "cheque_date": on, "links": links })
    };
    for (amount, code) in [("10000", "released_later"), ("10000.01", "amount_exceeds_due")] {
        let (status, err) = u.call("POST", &p("cheques"), Some(cheque(amount, json!([{ "id": invoice }])))).await;
        let got = (status, err["fields"]["links.0.amount"].as_str());
        assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{amount}: {err}");
    }
    let c = id(&u.post(&p("cheques"), cheque("10000", json!([]))).await);
    let allocate = |date: &str| json!({ "date": date, "links": [{ "id": invoice, "amount": "10000" }] });
    let action = p(&format!("cheques/{c}/allocate"));
    let (status, err) = u.call("POST", &action, Some(allocate(&now))).await;
    let got = (status, err["fields"]["links.0.amount"].as_str());
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("released_later")), "{err}");
    u.post(&action, allocate(&on)).await;
    assert_eq!(u.get(&path).await["due_later"][&on], "0.00");
}

/// One paper cheque is expected money once: typed again while it is open it is questioned, also within a schedule.
#[tokio::test]
async fn a_cheque_typed_again_is_questioned() {
    let Some((mut co, account, customer, _)) = start("Oasis Repeats Trading LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let cheque = |number: &str, bank: &str, amount: &str| {
        json!({ "direction": "in", "number": number, "bank": bank, "contact_id": customer, "amount": amount,
                "date": "2026-06-05", "cheque_date": "2026-07-01" })
    };
    let first = id(&u.post(&p("cheques"), cheque("000777", "ADCB", "500")).await);
    let err = u.fails(StatusCode::CONFLICT, "POST", &p("cheques"), Some(cheque(" 000777 ", "adcb", "500.00"))).await;
    assert_eq!(err["error"], "duplicate", "{err}");
    for (number, bank, amount) in [("000778", "ADCB", "500"), ("000777", "FAB", "500"), ("000777", "ADCB", "501")] {
        u.post(&p("cheques"), cheque(number, bank, amount)).await;
    }
    let mut months = cheque("000776", "ADCB", "500");
    (months["count"], months["every_months"]) = (json!(2), json!(1)); // 000776 and 000777
    let err = u.fails(StatusCode::CONFLICT, "POST", &p("cheques/schedule"), Some(months.clone())).await;
    assert_eq!(err["error"], "duplicate", "{err}");
    let mut confirmed = cheque("000777", "ADCB", "500");
    confirmed["allow_duplicate"] = json!(true);
    let second = id(&u.post(&p("cheques"), confirmed).await);
    assert_eq!(u.get(&p("cheques")).await["items"].as_array().unwrap().len(), 5, "none of the schedule");

    // An issued one of our account the same way.
    let issued = json!({ "direction": "out", "number": "000900", "party": "Delta Supplies", "amount": "300",
                         "date": "2026-06-05", "cheque_date": "2026-07-01", "account_id": account });
    u.post(&p("cheques"), issued.clone()).await;
    let err = u.fails(StatusCode::CONFLICT, "POST", &p("cheques"), Some(issued)).await;
    assert_eq!(err["error"], "duplicate", "{err}");

    // Given back, it is no longer open: the drawer may bring it again.
    for c in [first, second] {
        u.post(&p(&format!("cheques/{c}/return")), json!({ "date": "2026-06-10", "reason": "Wrong date" })).await;
    }
    u.post(&p("cheques"), cheque("000777", "ADCB", "500")).await;
}

/// 1,000 received on 10 December came back on 2 January: a cheque in its place settles the invoice from that day, not in
/// December beside the first. Nor may it be another paper that is still open. Received and issued alike.
#[tokio::test]
async fn a_replacement_follows_the_bounce_and_is_a_new_paper() {
    let Some((mut co, account, customer, invoice)) = start("Oasis Replacements LLC").await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let bill = json!({ "date": "2026-06-01", "supplier_name": "Delta Supplies", "description": "Parts", "category": "cost_of_sales",
                       "currency": "AED", "net_amount": "5000", "vat_amount": "0", "treatment": "out_of_scope",
                       "due_date": "2026-07-01" });
    let bill = id(&u.post(&p("expenses"), bill).await);
    for (direction, doc, held, owed) in [("in", &invoice, "1120", "1100"), ("out", &bill, "2060", "2000")] {
        let cheque = |number: &str| {
            let mut c = json!({ "direction": direction, "number": number, "bank": "ADCB", "party": "Same party", "amount": "1000",
                                "date": "2026-06-10", "cheque_date": "2026-06-20", "links": [{ "id": doc }] });
            if direction == "in" {
                c["contact_id"] = json!(customer);
            } else {
                c["account_id"] = json!(account);
            }
            c
        };
        let june = tb(u, &base, "2026-06-30").await.get(owed);
        let first = id(&u.post(&p("cheques"), cheque("000101")).await);
        let second = u.post(&p("cheques"), cheque("000102")).await;
        u.post(&p(&format!("cheques/{first}/bounce")), json!({ "date": "2026-07-02", "reason": "No funds" })).await;
        let replace = p(&format!("cheques/{first}/replace"));
        let with = |number: &str, date: &str| json!({ "number": number, "date": date, "cheque_date": "2026-08-01" });
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &replace, Some(with("000103", "2026-06-30"))).await;
        assert_eq!(err["fields"]["date"], "before_bounce", "{err}");
        let err = u.fails(StatusCode::CONFLICT, "POST", &replace, Some(with("000102", "2026-07-02"))).await;
        assert_eq!(err["error"], "duplicate", "{err}");
        assert_eq!(u.get(&p(&format!("cheques/{first}"))).await["status"], "bounced", "nothing changed");
        u.post(&replace, with("000103", "2026-07-02")).await;
        // Two cheques of 1,000 in June, two in July: the second and the replacement.
        let sign = if direction == "in" { dec("1") } else { dec("-1") };
        for day in ["2026-06-30", "2026-07-31"] {
            let t = tb(u, &base, day).await;
            assert_eq!(
                (t.get(held), t.get(owed)),
                (sign * dec("2000"), june - sign * dec("2000")),
                "{direction} {day}"
            );
        }
        assert_eq!(second["status"], if direction == "in" { "in_hand" } else { "issued" });
    }
}
