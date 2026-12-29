//! Output VAT rules (docs/TAX-FILING.md): bad-debt relief (Decree-Law Art. 64), the conditions of the domestic reverse
//! charge (Art. 48(4); Cabinet Decisions 127/2024 and 153/2025), evidence of exports and their 90 days (Executive
//! Regulation Art. 30) with the e-invoice's export details, the profit margin scheme's purchases and stock book
//! (Art. 29(5)-(6)), designated zones and tax-free tags.
//! `DATABASE_URL_TEST=postgres://… cargo test --test output_vat`.
mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

async fn setup(profile_extra: Value) -> Option<(Router, Browser, String)> {
    setup_with(profile_extra, std::convert::identity).await
}

async fn setup_with(profile_extra: Value, clock: fn(AppState) -> AppState) -> Option<(Router, Browser, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(clock(AppState::new(db, test_config(url))));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha Owner", &format!("owner-{run}@falcon.ae"), PW).await;
    let mut profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    for (k, v) in profile_extra.as_object().unwrap() {
        profile[k] = v.clone();
    }
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    Some((app, owner, base))
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

async fn customer(owner: &mut Browser, base: &str, body: Value) -> String {
    let mut c = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                        "email": "ap@oasis.ae", "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    for (k, v) in body.as_object().unwrap() {
        c[k] = v.clone();
    }
    id(&owner.ok("POST", &format!("{base}/customers"), Some(c)).await)
}

fn invoice(customer: &str, date: &str, lines: Value) -> Value {
    json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "lines": lines })
}

fn line(description: &str, item_type: &str, price: &str, category: &str) -> Value {
    let mut l = json!({ "description": description, "item_type": item_type, "quantity": "1", "unit_code": "C62",
                        "unit_price": price, "tax_category": category });
    if item_type != "S" {
        l["hs_code"] = json!("870323");
    }
    l
}

async fn issued(owner: &mut Browser, base: &str, body: Value) -> Value {
    let draft = id(&owner.ok("POST", &format!("{base}/invoices"), Some(body)).await);
    owner.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await
}

/// Confirms, approves and marks filed the VAT return of the quarter starting `start`.
async fn file_vat(owner: &mut Browser, base: &str, start: &str, filed_at: &str) {
    let path = format!("{base}/filings/vat/{start}");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        owner.ok("POST", &format!("{path}/confirm"), Some(json!({ "item": item }))).await;
    }
    owner.ok("POST", &format!("{path}/approve"), None).await;
    owner
        .ok(
            "POST",
            &format!("{path}/mark-filed"),
            Some(json!({ "reference": "FTA-1", "filed_at": filed_at, "paid_at":filed_at })),
        )
        .await;
}

/// `(amount, vat, adjustment)` of a box.
fn vat_box(ret: &Value, b: &str) -> (String, String, String) {
    let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == b).unwrap();
    let s = |k: &str| row[k].as_str().unwrap_or("").to_string();
    (s("amount"), s("vat"), s("adjustment"))
}

fn check<'a>(ret: &'a Value, code: &str) -> Option<&'a Value> {
    ret["checks"].as_array().unwrap().iter().find(|c| c["code"] == code)
}

fn refs(ret: &Value, code: &str) -> Vec<String> {
    check(ret, code)
        .map(|c| c["refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

fn field(res: &(StatusCode, Value), name: &str) -> Option<String> {
    res.1["fields"][name].as_str().map(str::to_string)
}

/// Decree-Law Art. 64(1) and VATP024 on a quarterly filer in Dubai: refused before the supply's return is filed, on
/// the sixth-month day itself and without a notice on or before it; relieved in full and in part, never twice; the
/// relief is box 1b's adjustment of the write-off's quarter and the ledger's 2100; a payment after it brings the VAT
/// back in the quarter it is received; closed books refuse it.
#[tokio::test]
async fn bad_debt_relief_follows_article_64() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let oasis = customer(&mut owner, &base, json!({})).await;
    // 10,000 + 500 supplied on 10 January; 100 + 5 on 15 January (VATP024's example); 100 + 5 on 20 January.
    let big =
        id(&issued(&mut owner, &base, invoice(&oasis, "2026-01-10", json!([line("Fit-out", "S", "10000", "S")])))
            .await);
    let small =
        id(&issued(&mut owner, &base, invoice(&oasis, "2026-01-15", json!([line("Repair", "S", "100", "S")]))).await);
    let part =
        id(&issued(&mut owner, &base, invoice(&oasis, "2026-01-20", json!([line("Repair", "S", "100", "S")]))).await);
    let off = |inv: &str| format!("{base}/invoices/{inv}/write-offs");
    let w =
        |date: &str, notified: &str| json!({ "date": date, "notified_on": notified, "reason": "Customer insolvent" });

    // The VAT was not reported in a filed return yet (Art. 64(1)(a); VATP024).
    let res = owner.call("POST", &off(&big), Some(w("2026-07-11", "2026-07-11"))).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("vat_not_reported")), "{}", res.1);
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let path = format!("{base}/filings/vat/2026-01-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        owner.ok("POST", &format!("{path}/confirm"), Some(json!({ "item": item }))).await;
    }
    owner.ok("POST", &format!("{path}/approve"), None).await;
    for state in ["submitted", "approved"] {
        sqlx::query("UPDATE filings SET status=$2 WHERE company_id=$1::uuid AND kind='vat'")
            .bind(base.rsplit('/').next().unwrap())
            .bind(state)
            .execute(&db)
            .await
            .unwrap();
        let res = owner.call("POST", &off(&big), Some(w("2026-07-11", "2026-07-11"))).await;
        assert_eq!(res.1["error"], "vat_not_reported", "{state}");
    }
    owner.ok("POST", &format!("{path}/mark-filed"), Some(json!({"reference":"FTA-1","filed_at":"2026-04-20"}))).await;
    let res = owner.call("POST", &off(&big), Some(w("2026-07-11", "2026-07-11"))).await;
    assert_eq!(res.1["error"], "vat_unpaid");
    let payment =
        json!({"entry":"payment","kind":"vat","amount":"510","on_date":"2026-07-11","period_start":"2026-01-01"});
    owner.ok("POST", &format!("{base}/tax-account/entries"), Some(payment)).await;

    // Six months after 10 January is 10 July: "more than 6 months" starts on the 11th.
    let res = owner.call("POST", &off(&big), Some(w("2026-07-10", "2026-07-10"))).await;
    assert_eq!((res.0, field(&res, "date").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_early")));
    let res = owner.call("POST", &off(&big), Some(json!({ "date": "2026-07-11" }))).await;
    assert_eq!(field(&res, "notified_on").as_deref(), Some("required"), "{}", res.1);
    let res = owner.call("POST", &off(&big), Some(w("2026-07-11", "2026-07-12"))).await;
    assert_eq!(field(&res, "notified_on").as_deref(), Some("out_of_range"), "the notice comes on or before the claim");

    // The notice (VATP024: invoice number and date, the amount written off) is kept in Files, linked to the invoice.
    let notice = owner.ok("POST", &format!("{base}/invoices/{big}/bad-debt-notice"), Some(json!({}))).await;
    assert_eq!(notice["amount"], "10500.00", "{notice}");
    let files = owner.ok("GET", &format!("{base}/files?link=invoice:{big}"), None).await;
    assert_eq!(files.as_array().unwrap().len(), 1, "{files}");
    let mut body = w("2026-07-11", "2026-07-11");
    body["notice_file_id"] = notice["file_id"].clone();
    let written = owner.ok("POST", &off(&big), Some(body)).await;
    assert_eq!(
        (written["payment_status"].as_str(), written["totals"]["due"].as_str()),
        (Some("written_off"), Some("0.00"))
    );
    let report = json!({"name":"Write-offs", "source":"invoices", "columns":["number","status"],
        "filters":{"status":["written_off"]}});
    let result = owner.ok("POST", &format!("{base}/custom-reports/preview"), Some(report)).await;
    assert_eq!(result["rows"], json!([[written["number"], "written_off"]]));
    // No double relief: nothing is left to write off, and a credit note would relieve the same VAT again.
    let res = owner.call("POST", &off(&big), Some(w("2026-07-20", "2026-07-20"))).await;
    assert_eq!(field(&res, "amount").as_deref(), Some("out_of_range"));
    let cn = id(&owner.ok("POST", &format!("{base}/invoices/{big}/credit-note"), None).await);
    let res = owner.call("POST", &format!("{base}/invoices/{cn}/issue"), None).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("written_off")), "{}", res.1);
    owner.ok("DELETE", &format!("{base}/invoices/{cn}"), None).await;

    // VATP024: 105 written off in full relieves 5.00; 52.50 of another, 2.50.
    let res = owner.call("POST", &off(&small), Some(w("2026-07-15", "2026-07-15"))).await;
    assert_eq!(field(&res, "date").as_deref(), Some("too_early"), "15 January + 6 months is 15 July");
    owner.ok("POST", &off(&small), Some(w("2026-07-16", "2026-07-16"))).await;
    let mut half = w("2026-08-01", "2026-07-30");
    half["amount"] = json!("52.50");
    let p = owner.ok("POST", &off(&part), Some(half)).await;
    assert_eq!((p["payment_status"].as_str(), p["totals"]["due"].as_str()), (Some("unpaid"), Some("52.50")));
    let q3 = owner.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&q3, "1b").2, "-507.50", "500 + 5.00 + 2.50 in Dubai's adjustment column: {}", q3["vat"]);
    assert_eq!(q3["vat"]["bad_debt_relief"]["1b"], "-507.50");
    assert_eq!(vat_box(&q3, "12").1, "-507.50");
    assert_eq!(q3["vat_accounts"]["ok"], true, "{}", q3["vat_accounts"]);
    assert!(refs(&q3, "bad_debt_candidates").contains(&part), "52.50 of it is still unpaid after six months");
    let tb = owner.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-09-30"), None).await;
    let bal = |code: &str| {
        tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| {
            r["debit"].as_str().unwrap().parse::<f64>().unwrap() - r["credit"].as_str().unwrap().parse::<f64>().unwrap()
        })
    };
    assert_eq!(bal("6950"), Some(10150.0), "bad debts: 10,000 + 100 + 50 net");
    assert_eq!(bal("1100"), Some(52.5), "only the part not written off is still receivable");
    assert_eq!(bal("2100"), Some(-2.5), "510 output tax of Q1 less 507.50 relieved: the VAT of the part still owed");

    // A payment dated before the write-off would change the relief claimed; after it, it recovers the debt.
    let pay = |date: &str, amount: &str| json!({ "date": date, "amount": amount, "method": "30" });
    let res = owner.call("POST", &format!("{base}/invoices/{big}/payments"), Some(pay("2026-07-05", "2100"))).await;
    assert_eq!(field(&res, "date").as_deref(), Some("before_write_off"), "{}", res.1);
    owner.ok("POST", &format!("{base}/invoices/{big}/payments"), Some(pay("2026-10-15", "2100"))).await;
    // The part still owed is settled first: no VAT comes back for it; beyond it, 52.50 recovers 2.50.
    owner.ok("POST", &format!("{base}/invoices/{small}/payments"), Some(pay("2026-10-20", "52.50"))).await;
    let q4 = owner.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    assert_eq!(vat_box(&q4, "1b").1, "102.50", "2,100 brings back 100.00 and 52.50 brings back 2.50: {}", q4["vat"]);
    assert_eq!(vat_box(&q4, "1b").2, "0.00");
    assert_eq!(refs(&q4, "bad_debt_recovered").len(), 2);
    assert_eq!(q4["vat_accounts"]["ok"], true, "{}", q4["vat_accounts"]);
    // The VAT summary of the quarter has box 1's VAT column.
    let report = owner.ok("GET", &format!("{base}/reports/vat?from=2026-10-01&to=2026-12-31"), None).await;
    let box1 = &report["boxes"]["box1_by_emirate"];
    assert_eq!(*box1, json!([{ "emirate": "DXB", "taxable": "0.00", "vat": "102.50" }]), "{report}");
    assert_eq!(
        (&report["boxes"]["box1_standard"]["vat"], &report["totals"]["tax_aed"]),
        (&json!("102.50"), &json!("102.50"))
    );
    let faf = owner.ok("GET", &format!("{base}/faf/check?from=2026-10-01&to=2026-12-31"), None).await;
    assert_eq!(faf["supplies"]["ok"], true, "the recovered VAT is listed: {faf}");
    assert_eq!(faf["ok"], true, "{faf}");
    // The companion file cross-references every row of the listings, the two recoveries too.
    let master = owner.ok("GET", &format!("{base}/faf/master-files?from=2026-10-01&to=2026-12-31"), None).await;
    let rows = faf["supplies"]["lines"].as_u64().unwrap() + faf["purchases"]["lines"].as_u64().unwrap();
    assert_eq!(master["summary"]["rows"].as_u64(), Some(rows), "{}", master["summary"]);
    let register =
        owner.ok("GET", &format!("{base}/reports/vat-registers/bad_debts?from=2026-01-01&to=2026-12-31"), None).await;
    assert_eq!(register["rows"].as_array().unwrap().len(), 5, "three write-offs, two recoveries: {register}");

    // A write-off taken back, then closed books refuse one.
    let wid = owner.ok("GET", &format!("{base}/invoices/{part}"), None).await["write_offs"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let back = owner.ok("DELETE", &format!("{base}/invoices/{part}/write-offs/{wid}"), None).await;
    assert_eq!(back["totals"]["due"], "105.00");
    owner.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    // A return filed before the FTA account was kept has no assessment: filed is all it can show.
    sqlx::query("DELETE FROM tax_account_entries WHERE company_id = $1::uuid AND period_start = '2026-01-01'")
        .bind(base.rsplit('/').next().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let res = owner.call("POST", &off(&part), Some(w("2026-11-20", "2026-11-20"))).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// After the last day of registration (30 September 2026) no return is left to reduce output tax in: a write-off books
/// the whole 2,100 as the bad debt, and a credit note issues with a notice and is counted when the month is closed.
#[tokio::test]
async fn write_offs_and_credit_notes_after_the_registration() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let oasis = customer(&mut owner, &base, json!({})).await;
    let sale = |net: &str| invoice(&oasis, "2026-05-01", json!([line("Fit-out", "S", net, "S")]));
    let debt = id(&issued(&mut owner, &base, sale("2000")).await);
    let returned = id(&issued(&mut owner, &base, sale("300")).await);
    file_vat(&mut owner, &base, "2026-04-01", "2026-07-20").await;
    let last = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                       "vat_final_period_end": "2026-09-30" });
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(last)).await;

    let body = json!({ "date": "2026-12-01", "notified_on": "2026-12-01" });
    let off = owner.ok("POST", &format!("{base}/invoices/{debt}/write-offs"), Some(body)).await;
    assert_eq!(
        (off["bad_debts"][0]["aed"].as_str(), off["bad_debts"][0]["vat"].as_str()),
        (Some("2100.00"), Some("0.00"))
    );
    let cn = id(&owner.ok("POST", &format!("{base}/invoices/{returned}/credit-note"), None).await);
    let mut draft = owner.ok("GET", &format!("{base}/invoices/{cn}"), None).await;
    draft["issue_date"] = json!("2026-10-05");
    owner.ok("PUT", &format!("{base}/invoices/{cn}"), Some(draft)).await;
    let note = owner.ok("POST", &format!("{base}/invoices/{cn}/issue"), None).await;
    assert_eq!((note["status"].as_str(), note["vat_outside_registration"].as_bool()), (Some("issued"), Some(true)));
    let shown = owner.ok("GET", &format!("{base}/invoices/{debt}"), None).await;
    assert!(shown["vat_outside_registration"].is_null(), "the sale itself was taxed in the registration");

    let tb = owner.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    let bal = |code: &str| {
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).unwrap();
        let n = |k: &str| row[k].as_str().unwrap().parse::<f64>().unwrap();
        n("debit") - n("credit")
    };
    assert_eq!(bal("6950"), 2100.0);
    assert_eq!(bal("2100"), -100.0, "115 charged less the note's 15, not less the bad debt's 100");
    let close = async |b: &mut Browser, end: &str| {
        let r = b.ok("GET", &format!("{base}/close/{end}"), None).await;
        let row = r["checks"].as_array().unwrap().iter().find(|c| c["key"] == "output_vat_not_registered").cloned();
        row.unwrap()["count"].as_u64()
    };
    assert_eq!(close(&mut owner, "2026-09-30").await, Some(0));
    assert_eq!(close(&mut owner, "2026-10-31").await, Some(1));
}

/// Art. 61 and 64(3): a credit note of the invoice already reduced the VAT of what it credits, so only the rest is
/// written off (the credit applied or not); a document brought over at a cut-over is written off after it.
/// Upfront retention released on a day before a payment makes that payment settle the release instead of recovering
/// the bad debt written off: refused once the recovery's return is filed, as cancelling a release is (Art. 64).
#[tokio::test]
async fn a_backdated_retention_release_keeps_a_filed_bad_debt_recovery() {
    let Some((_, mut owner, base)) = setup_with(json!({}), common::later_filings).await else { return };
    let oasis = customer(&mut owner, &base, json!({})).await;
    // 10,000 + 500 supplied on 10 January, 1,000 of it withheld as retention.
    let mut body = invoice(&oasis, "2026-01-10", json!([line("Fit-out", "S", "10000", "S")]));
    body["retention"] = json!({ "percent": "10", "vat": "upfront" });
    let inv = id(&issued(&mut owner, &base, body).await);
    file_vat(&mut owner, &base, "2026-01-01", "2026-04-20").await; // reported and paid (Art. 64(1)(a))
    // The 9,500 due written off in July; the customer pays 1,000 in October: 47.62 of VAT is due again then.
    let notice = owner.ok("POST", &format!("{base}/invoices/{inv}/bad-debt-notice"), Some(json!({}))).await;
    let off = json!({ "date": "2026-07-11", "notified_on": "2026-07-11", "reason": "Customer insolvent",
                      "amount": "9500", "notice_file_id": notice["file_id"] });
    owner.ok("POST", &format!("{base}/invoices/{inv}/write-offs"), Some(off)).await;
    let pay = json!({ "date": "2026-10-15", "amount": "1000", "method": "30" });
    owner.ok("POST", &format!("{base}/invoices/{inv}/payments"), Some(pay)).await;
    let q4 = owner.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    assert_eq!(vat_box(&q4, "1b").1, "47.62", "{}", q4["vat"]);
    file_vat(&mut owner, &base, "2026-10-01", "2027-01-20").await;
    // Released on 10 August, in an open quarter: the October payment would settle it, the filed recovery gone.
    let release = json!({ "date": "2026-08-10" });
    let res = owner.call("POST", &format!("{base}/invoices/{inv}/retention/release"), Some(release)).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{}", res.1);
}

#[tokio::test]
async fn bad_debt_relief_leaves_out_credit_notes_and_the_cutover() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let oasis = customer(&mut owner, &base, json!({})).await;
    let sale =
        id(&issued(&mut owner, &base, invoice(&oasis, "2026-01-10", json!([line("Fit-out", "S", "10000", "S")])))
            .await);
    let opening =
        id(&issued(&mut owner, &base, invoice(&oasis, "2026-01-12", json!([line("Repair", "S", "1000", "S")]))).await);
    file_vat(&mut owner, &base, "2026-01-01", "2026-04-20").await;
    // 2,000 + 100 VAT credited: the credit note settles the invoice first; with that taken back the credit is still
    // the customer's and its VAT already reduced, so 8,400 is left to write off, relieving 400.
    let mut cn = owner.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await;
    cn["lines"][0]["unit_price"] = json!("2000");
    let cn_id = id(&cn);
    owner.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn)).await;
    owner.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    let settled = owner.ok("GET", &format!("{base}/invoices/{sale}"), None).await;
    assert_eq!(settled["totals"]["due"], "8400.00", "{settled}");
    let applied = settled["payments"][0]["id"].as_str().unwrap().to_string();
    owner.ok("DELETE", &format!("{base}/invoices/{sale}/payments/{applied}"), None).await;
    let off = |inv: &str| format!("{base}/invoices/{inv}/write-offs");
    let w = |date: &str| json!({ "date": date, "notified_on": date });
    let mut all = w("2026-07-11");
    all["amount"] = json!("10500");
    let res = owner.call("POST", &off(&sale), Some(all)).await;
    assert_eq!(field(&res, "amount").as_deref(), Some("credited"), "{}", res.1);
    let notice = owner.ok("POST", &format!("{base}/invoices/{sale}/bad-debt-notice"), Some(json!({}))).await;
    assert_eq!(notice["amount"], "8400.00", "{notice}");
    let written = owner.ok("POST", &off(&sale), Some(w("2026-07-11"))).await;
    assert_eq!(
        (written["write_offs"][0]["amount"].as_str(), written["totals"]["due"].as_str()),
        (Some("8400.00"), Some("2100.00"))
    );
    assert_eq!(written["bad_debts"][0]["vat"], "400.00");
    // The credit applied settles the rest: nothing more to write off, nothing recovered.
    let apply = json!({ "invoice_id": sale });
    owner.ok("POST", &format!("{base}/invoices/{cn_id}/apply-credit"), Some(apply)).await;
    let after = owner.ok("GET", &format!("{base}/invoices/{sale}"), None).await;
    assert_eq!(
        (after["payment_status"].as_str(), after["totals"]["due"].as_str()),
        (Some("written_off"), Some("0.00"))
    );
    assert_eq!(after["bad_debts"].as_array().unwrap().len(), 1, "{after}");
    let q3 = owner.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&q3, "1b").2, "-400.00", "{}", q3["vat"]);

    // Brought over at a cut-over on 31 July: written off after it only, as its payments are.
    sqlx::query("UPDATE invoices SET imported_cutover = '2026-07-31' WHERE id::text = $1")
        .bind(&opening)
        .execute(&db)
        .await
        .unwrap();
    let res = owner.call("POST", &off(&opening), Some(w("2026-07-31"))).await;
    assert_eq!(field(&res, "date").as_deref(), Some("before_cutover"), "{}", res.1);
    let mut settled = w("2026-08-01");
    settled["previous_return_settled"] = json!(true);
    owner.ok("POST", &off(&opening), Some(settled)).await;
}

/// Decree-Law Art. 48(4), Cabinet Decisions 127/2024 and 153/2025 Art. 2(3), FTA VATP047: the buyer's declarations and
/// its verified registration on or before the date of supply, metal scrap declared supply by supply; such supplies are
/// in no box of the return and are RC in the FAF; a company that chose warnings issues them and is warned.
#[tokio::test]
async fn domestic_reverse_charge_needs_declarations() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut owner, &base, json!({ "name": "Gulf Metals", "legal_name": "Gulf Metals LLC" })).await;
    let rc = |goods: &str| {
        json!({ "description": "Copper scrap", "item_type": "G", "hs_code": "740400", "quantity": "1", "unit_code": "KGM",
                "unit_price": "10000", "tax_category": "AE", "rc_goods_type": goods, "gtin": "04012345123456" })
    };
    // Metal scrap supplied on 1 February with the declaration received the next day, the TRN never verified.
    let mut body = invoice(&buyer, "2026-02-01", json!([rc("DL8.48.8.3")]));
    body["rc_declared_on"] = json!("2026-02-02");
    let scrap = id(&owner.ok("POST", &format!("{base}/invoices"), Some(body.clone())).await);
    let res = owner.call("POST", &format!("{base}/invoices/{scrap}/issue"), None).await;
    assert_eq!(res.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", res.1);
    assert_eq!(field(&res, "lines.0.tax_category").as_deref(), Some("rc_conditions_unmet"));
    assert_eq!(field(&res, "customer.trn_verified_on").as_deref(), Some("required"));
    let path = format!("{base}/customers/{buyer}");
    let mut c = owner.ok("GET", &path, None).await;
    c["trn_verified_on"] = json!("2026-01-31");
    // Declarations kept on the buyer cover other goods; metal scrap is declared for each supply.
    c["rc_declarations"] = json!([{ "goods_types": ["DL8.48.8.3"], "received_on": "2026-01-10" }]);
    let res = owner.call("PUT", &path, Some(c.clone())).await;
    assert_eq!(field(&res, "rc_declarations.0.goods_types").as_deref(), Some("per_supply"), "{}", res.1);
    c["rc_declarations"] = json!([{ "goods_types": ["DL8.48.8.1"], "received_on": "2026-01-10" },
                                  { "goods_types": ["DL8.48.8.2"], "received_on": "2026-01-20", "valid_until": "2026-12-31" }]);
    c.as_object_mut().unwrap().remove("updated_at");
    owner.ok("PUT", &path, Some(c)).await;
    // Received before the date of supply.
    body["rc_declared_on"] = json!("2026-01-31");
    owner.ok("PUT", &format!("{base}/invoices/{scrap}"), Some(body)).await;
    owner.ok("POST", &format!("{base}/invoices/{scrap}/issue"), None).await;
    // Cabinet Decision 153/2025 applies to supplies from 14 January 2026, whatever evidence there is of an earlier one.
    let trader = customer(
        &mut owner,
        &base,
        json!({ "name": "Scrap Traders", "legal_name": "Scrap Traders LLC", "trn": "100888777600003",
                "trn_verified_on": "2026-01-12" }),
    )
    .await;
    for (date, refused) in [("2026-01-13", true), ("2026-01-14", false)] {
        let mut early = invoice(&trader, date, json!([rc("DL8.48.8.3")]));
        early["rc_declared_on"] = json!("2026-01-12");
        let draft = id(&owner.ok("POST", &format!("{base}/invoices"), Some(early)).await);
        let res = owner.call("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
        assert_eq!(
            field(&res, "lines.0.tax_category").as_deref(),
            refused.then_some("rc_not_in_force"),
            "{date}: {}",
            res.1
        );
        assert_eq!(res.0 == StatusCode::OK, !refused);
    }
    // Electronics: covered after 20 January, not on the 15th; a gold declaration does not cover them.
    let phones = |date: &str| invoice(&buyer, date, json!([rc("DL8.48.8.2")]));
    let early = id(&owner.ok("POST", &format!("{base}/invoices"), Some(phones("2026-01-15"))).await);
    let res = owner.call("POST", &format!("{base}/invoices/{early}/issue"), None).await;
    assert_eq!(field(&res, "lines.0.tax_category").as_deref(), Some("rc_conditions_unmet"), "{}", res.1);
    assert_eq!(field(&res, "customer.trn_verified_on").as_deref(), Some("required"), "verified on the 31st");
    issued(&mut owner, &base, phones("2026-02-20")).await;

    // No box moves: 30,000 of reverse-charge sales reported in none, RC with no VAT in the FAF.
    let q1 = owner.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    for b in ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "3", "4", "5", "8"] {
        let (amount, vat, _) = vat_box(&q1, b);
        assert_eq!(
            (amount.as_str(), vat.as_str()),
            ("0.00", if b == "4" || b == "5" { "" } else { "0.00" }),
            "box {b}"
        );
    }
    assert_eq!((vat_box(&q1, "12").1, vat_box(&q1, "14").1), ("0.00".into(), "0.00".into()));
    assert_eq!(q1["vat"]["reverse_charge_sales"], "30000.00");
    assert_eq!(refs(&q1, "domestic_reverse_charge_sales"), vec!["30000.00"]);
    assert!(check(&q1, "domestic_reverse_charge_conditions").is_none(), "all issued with their conditions");
    let faf = owner.ok("GET", &format!("{base}/faf?from=2026-01-01&to=2026-03-31"), None).await;
    let rows: Vec<&str> = faf["content"].as_str().unwrap().lines().filter(|l| l.contains(",RC,")).collect();
    assert_eq!(rows.len(), 3, "{}", faf["content"]);
    assert!(rows.iter().all(|r| r.contains(",10000.00,0.00,RC,")), "{rows:?}");
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);

    // A company that chose to be warned issues without them; the return flags the supply (5% due in box 1).
    let mut settings = owner.ok("GET", &format!("{base}/tax-settings"), None).await;
    settings["rc_declarations"] = json!("warn");
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    let other = customer(
        &mut owner,
        &base,
        json!({ "name": "New Buyer", "legal_name": "New Buyer LLC", "trn": "100888777500003" }),
    )
    .await;
    let warned = id(&issued(&mut owner, &base, invoice(&other, "2026-03-01", json!([rc("DL8.48.8.2")]))).await);
    let q1 = owner.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(refs(&q1, "domestic_reverse_charge_conditions"), vec![warned]);
    // Kept with the records (Decree-Law Art. 78(1)(j)): the customers export lists them.
    let (_, csv) = owner.call("GET", &format!("{base}/export/customers.csv"), None).await;
    assert!(csv.as_str().unwrap().contains("DL8.48.8.1 2026-01-10; DL8.48.8.2 2026-01-20..2026-12-31"), "{csv}");
    assert_eq!(check(&q1, "domestic_reverse_charge_conditions").unwrap()["severity"], "error");
    let path = format!("{base}/customers/{other}");
    for (from, until, flagged) in
        [("2026-03-02", "2026-03-31", true), ("2026-02-01", "2026-02-28", true), ("2026-02-01", "2026-03-01", false)]
    {
        let mut c = owner.ok("GET", &path, None).await;
        c["trn_verified_on"] = json!("2026-02-28");
        c["rc_declarations"] = json!([{"goods_types":["DL8.48.8.2"], "received_on":from, "valid_until":until}]);
        owner.ok("PUT", &path, Some(c)).await;
        let f = owner.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
        assert_eq!(check(&f, "domestic_reverse_charge_conditions").is_some(), flagged);
    }
}

/// Executive Regulation Art. 30 as amended by Cabinet Decision 100/2024: a goods export leaves within 90 days of its
/// supply with a pair of evidence, else it is taxed (30(9)); an FTA extension moves the deadline (30(7)); evidence is
/// recorded after issue, also in a filed period, and changes no figure; the e-invoice carries BTAE-21, BTAE-22 and
/// IBT-159.
#[tokio::test]
async fn exports_need_evidence_within_90_days() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let saudi = customer(
        &mut owner,
        &base,
        json!({ "name": "Riyadh Foods", "legal_name": "Riyadh Foods Co.", "trn": null, "legal_id": "1010123456",
                "address": { "street": "King Fahd Road", "city": "Riyadh", "region": "Riyadh Province", "country": "SA" } }),
    )
    .await;
    let export = |date: &str| {
        let mut b = invoice(&saudi, date, json!([line("Dates, 500 kg", "G", "6250", "Z")]));
        b["transaction_flags"] = json!("00000001");
        b
    };
    // Supplied on 1 July: by 29 September; on 2 July: by 30 September.
    let first = id(&issued(&mut owner, &base, export("2026-07-01")).await);
    let second = id(&issued(&mut owner, &base, export("2026-07-02")).await);
    let q3 = owner.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(refs(&q3, "export_evidence_missing"), vec![first.clone()], "the 90th day is not lapsed on the 90th day");
    // The bell reminds from day 60 (the earliest deadline first; past day 80 urgent).
    let overview = owner.ok("GET", &format!("{base}/filings"), None).await;
    let notice = overview["notices"].as_array().unwrap().iter().find(|n| n["code"] == "export_evidence_due").cloned();
    let notice = notice.unwrap_or_else(|| panic!("{overview}"));
    assert_eq!(
        (notice["n"].as_u64(), notice["date"].as_str(), notice["tone"].as_str()),
        (Some(2), Some("2026-09-29"), Some("danger"))
    );
    let q4 = format!("{base}/filings/vat/2026-10-01");
    let mut flagged = refs(&owner.ok("GET", &q4, None).await, "export_evidence_missing");
    flagged.sort();
    let mut both = vec![first.clone(), second.clone()];
    both.sort();
    assert_eq!(flagged, both);

    // Evidence: one accepted pair and the day the goods left; an incomplete one leaves the export flagged.
    let ev = format!("{base}/invoices/{first}/export-evidence");
    let res = owner.call("PUT", &ev, Some(json!({ "kind": "sideways", "exported_on": "2026-06-30" }))).await;
    assert_eq!(
        (field(&res, "kind").as_deref(), field(&res, "exported_on").as_deref()),
        (Some("invalid"), Some("out_of_range"))
    );
    // The evidence files are the company's own.
    let stray = json!({ "kind": "direct", "exported_on": "2026-08-01", "files": [uuid::Uuid::now_v7()] });
    assert_eq!(field(&owner.call("PUT", &ev, Some(stray)).await, "files").as_deref(), Some("invalid"));
    let half = json!({ "kind": "direct", "exported_on": "2026-08-01", "customs_declaration": "101-24681357-26" });
    owner.ok("PUT", &ev, Some(half)).await;
    assert!(refs(&owner.ok("GET", &q4, None).await, "export_evidence_missing").contains(&first));
    let full = json!({ "kind": "direct", "exported_on": "2026-08-01", "customs_declaration": "101-24681357-26",
                       "transport_document": "AWB 176-12345675" });
    owner.ok("PUT", &ev, Some(full.clone())).await;
    assert_eq!(refs(&owner.ok("GET", &q4, None).await, "export_evidence_missing"), vec![second.clone()]);
    // An extension the FTA allowed moves the deadline past today's evaluation.
    let until = (fiscenvo::invoices::today() + time::Duration::days(60)).to_string(); // the register reads it at today
    let extended = json!({ "kind": "indirect", "extension_until": until });
    owner.ok("PUT", &format!("{base}/invoices/{second}/export-evidence"), Some(extended)).await;
    assert!(check(&owner.ok("GET", &q4, None).await, "export_evidence_missing").is_none());
    // Every document, but the goods left after their 90 days (by 1 October): taxed all the same (30(1)(a), (9)).
    let late = id(&issued(&mut owner, &base, export("2026-07-03")).await);
    let left_late = json!({ "kind": "direct", "exported_on": "2026-10-02", "customs_declaration": "101-5",
                            "transport_document": "AWB 176-5" });
    owner.ok("PUT", &format!("{base}/invoices/{late}/export-evidence"), Some(left_late)).await;
    assert_eq!(refs(&owner.ok("GET", &q4, None).await, "export_evidence_missing"), vec![late.clone()]);

    // Filed: evidence is still recorded, and the return keeps its figures.
    file_vat(&mut owner, &base, "2026-07-01", "2026-10-20").await;
    let mut noted = full;
    noted["note"] = json!("Bill of lading received late");
    let after = owner.ok("PUT", &ev, Some(noted)).await;
    assert_eq!(after["export_evidence"]["note"], "Bill of lading received late");
    let q3 = owner.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!((q3["status"].as_str(), q3["changed_since_approval"].as_bool()), (Some("filed"), Some(false)));
    let register =
        owner.ok("GET", &format!("{base}/reports/vat-registers/exports?from=2026-07-01&to=2026-12-31"), None).await;
    let status: Vec<&str> = register["rows"].as_array().unwrap().iter().map(|r| r[10].as_str().unwrap()).collect();
    assert_eq!(status, vec!["evidenced", "open", "overdue"], "{register}");

    // The e-invoice's export details (MoF guidelines §12.2(11)); delivery terms always carry their code.
    let mut b = export("2026-11-02");
    b["customs_declaration"] = json!("101-99887766-26");
    b["incoterms"] = json!("XYZ");
    let res = owner.call("POST", &format!("{base}/invoices"), Some(b.clone())).await;
    assert_eq!(field(&res, "incoterms").as_deref(), Some("invalid"));
    b["incoterms"] = json!("cif");
    b["lines"][0]["origin_country"] = json!("om");
    let third = id(&issued(&mut owner, &base, b).await);
    let (_, xml) = owner.call("GET", &format!("{base}/invoices/{third}/xml"), None).await;
    let xml = xml.as_str().unwrap();
    assert!(xml.contains("<cac:StatementDocumentReference><cbc:ID>101-99887766-26</cbc:ID>"), "{xml}");
    assert!(xml.contains("<cac:DeliveryTerms><cbc:ID schemeID=\"Incoterms\">CIF</cbc:ID></cac:DeliveryTerms>"));
    assert!(xml.contains("<cac:OriginCountry><cbc:IdentificationCode>OM</cbc:IdentificationCode></cac:OriginCountry>"));
}

/// Executive Regulation Art. 29(5)-(6), as amended by Cabinet Decision 149/2026: a sale's purchase price is its
/// purchase and the costs of buying it whose input tax was not recovered; one purchase backs one sale; the stock book
/// lists each good bought and sold or on hand; goods bought from a person who is not registered get the buyer's own
/// purchase invoice.
#[tokio::test]
async fn margin_scheme_links_purchases_and_keeps_a_stock_book() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut owner, &base, json!({})).await;
    let spend = |description: &str, net: &str, vat: &str, treatment: &str, trn: Option<&str>| {
        json!({ "date": "2026-03-01", "supplier_name": "Private seller", "supplier_trn": trn, "supplier_country": "AE",
                "description": description, "category": "cost_of_sales", "currency": "AED", "net_amount": net,
                "vat_amount": vat, "treatment": treatment, "recoverable_percent": "100" })
    };
    let mut buy = async |b: Value| id(&owner.ok("POST", &format!("{base}/expenses"), Some(b)).await);
    let patrol = buy(spend("Used Nissan Patrol 2019", "40000", "0", "margin_goods", None)).await;
    let fee = buy(spend("Agent's fee (not registered)", "1000", "0", "standard", None)).await;
    let transport = buy(spend("Transport", "500", "25", "standard", Some("100222333400003"))).await;
    let corolla = buy(spend("Used Toyota Corolla", "10000", "0", "margin_goods", None)).await;
    let lexus = buy(spend("Used Lexus", "30000", "0", "margin_goods", None)).await;
    let sale = |price: &str, sources: Value| {
        let mut l = line("Used car", "G", price, "N");
        l["margin_sources"] = sources;
        let mut b = invoice(&buyer, "2026-03-20", json!([l]));
        b["transaction_flags"] = json!("00100000");
        b["margin_confirmed"] = json!(true);
        b
    };
    let draft =
        id(&owner.ok("POST", &format!("{base}/invoices"), Some(sale("52500", json!([patrol, transport])))).await);
    let res = owner.call("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
    assert_eq!(field(&res, "lines.0.margin_sources").as_deref(), Some("input_tax_recovered"), "{}", res.1);
    owner.ok("PUT", &format!("{base}/invoices/{draft}"), Some(sale("52500", json!([patrol, fee])))).await;
    let sold = owner.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
    let price: f64 = sold["lines"][0]["purchase_price"].as_str().unwrap().parse().unwrap();
    assert_eq!(price, 41000.0, "the purchase and the agent's fee, whose input tax was not recovered");
    assert_eq!(sold["totals"]["margin_vat"], "547.62", "(52,500 - 41,000) x 5/105");
    let again = id(&owner.ok("POST", &format!("{base}/invoices"), Some(sale("60000", json!([patrol])))).await);
    let res = owner.call("POST", &format!("{base}/invoices/{again}/issue"), None).await;
    assert_eq!(field(&res, "lines.0.margin_sources").as_deref(), Some("already_sold"), "{}", res.1);
    let corolla_sale = issued(&mut owner, &base, sale("20000", json!([corolla]))).await;
    assert_eq!(corolla_sale["totals"]["margin_vat"], "476.19");

    let book =
        owner.ok("GET", &format!("{base}/reports/vat-registers/margin?from=2026-01-01&to=2026-12-31"), None).await;
    let rows = book["rows"].as_array().unwrap();
    let row = |goods: &str| rows.iter().find(|r| r[2] == goods).unwrap_or_else(|| panic!("{goods}: {book}")).clone();
    assert_eq!(
        (row("Used Nissan Patrol 2019")[3].as_str(), row("Used Nissan Patrol 2019")[8].as_str()),
        (Some("41000.00"), Some("sold"))
    );
    assert_eq!(row("Used Nissan Patrol 2019")[7], "547.62");
    assert_eq!(row("Used Toyota Corolla")[7], "476.19");
    assert_eq!(row("Used Lexus")[8], "on_hand");
    let (status, pdf) = owner.call("GET", &format!("{base}/expenses/{lexus}/margin-purchase-invoice"), None).await;
    assert!(status.is_success() && pdf.as_str().is_some_and(|p| p.starts_with("%PDF")), "{status}");
    let res = owner.call("GET", &format!("{base}/expenses/{transport}/margin-purchase-invoice"), None).await;
    assert_eq!(res.1["error"], "not_margin_goods");
}

/// A margin sale's purchase links are checked (a purchase that does not exist, only costs without the goods); a sale
/// with its purchase price typed is in the stock book as typed; a registered seller issues its own invoice. Inside the
/// e-commerce window an online margin sale goes to the delivery emirate's online row at the selling price less the VAT
/// on the margin (ER Art. 72; VATGPM1 6.2). Only our own issued sales are written off, with a notice kept in Files.
#[tokio::test]
async fn margin_sales_check_their_purchases_and_split_online() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut owner, &base, json!({})).await;
    let spend = |description: &str, net: &str, treatment: &str, trn: Option<&str>| {
        json!({ "date": "2026-03-01", "supplier_name": "Private seller", "supplier_trn": trn, "supplier_country": "AE",
                "description": description, "category": "cost_of_sales", "currency": "AED", "net_amount": net,
                "vat_amount": "0", "treatment": treatment, "recoverable_percent": "100" })
    };
    let mut buy = async |b: Value| id(&owner.ok("POST", &format!("{base}/expenses"), Some(b)).await);
    let fee = buy(spend("Agent's fee (not registered)", "1000", "standard", None)).await;
    let dealer = buy(spend("Used Range Rover from a dealer", "90000", "margin_goods", Some("100222333400003"))).await;
    let sale = |price: &str, sources: Value, typed: Option<&str>, flags: &str| {
        let mut l = line("Used car", "G", price, "N");
        l["margin_sources"] = sources;
        if let Some(p) = typed {
            l["purchase_price"] = json!(p);
        }
        let mut b = invoice(&buyer, "2026-03-20", json!([l]));
        (b["transaction_flags"], b["margin_confirmed"]) = (json!(flags), json!(true));
        b
    };
    let issue = async |owner: &mut Browser, body: Value| {
        let draft = id(&owner.ok("POST", &format!("{base}/invoices"), Some(body)).await);
        owner.call("POST", &format!("{base}/invoices/{draft}/issue"), None).await
    };
    let res = issue(&mut owner, sale("95000", json!([dealer, uuid::Uuid::now_v7()]), None, "00100000")).await;
    assert_eq!(field(&res, "lines.0.margin_sources").as_deref(), Some("invalid"), "{}", res.1);
    let res = issue(&mut owner, sale("50000", json!([fee]), None, "00100000")).await;
    assert_eq!(field(&res, "lines.0.margin_sources").as_deref(), Some("no_purchase"), "{}", res.1);
    let res = owner.call("GET", &format!("{base}/expenses/{dealer}/margin-purchase-invoice"), None).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("registered_seller")));

    // Online, delivered to Sharjah, in a year after taxable supplies passed AED 100m: 1,000 of margin, 47.62 of VAT.
    let recovery =
        json!({ "ecommerce": [{ "exceeded_on": "2025-12-10", "taxable": "100000000.01", "qualifying": true }] });
    owner.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(recovery)).await;
    let mut online = sale("21000", json!([]), Some("20000"), "00100010");
    online["delivery"] =
        json!({ "address": { "street": "Al Wahda St", "city": "Sharjah", "country": "AE", "emirate": "SHJ" } });
    let res = issue(&mut owner, online).await;
    assert!(res.0.is_success(), "{}", res.1);
    assert_eq!(res.1["totals"]["margin_vat"], "47.62", "{}", res.1["totals"]);
    let q1 = owner.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    let rows = q1["vat"]["emirate_split"].as_array().unwrap_or_else(|| panic!("{}", q1["vat"]));
    let row = rows.iter().find(|x| x["box"] == "1c_online").unwrap();
    assert_eq!((row["amount"].as_str(), row["vat"].as_str()), (Some("20952.38"), Some("47.62")), "{row}");
    assert_eq!(vat_box(&q1, "1c"), ("20952.38".into(), "47.62".into(), "0.00".into()));
    // The stock book shows the typed purchase price of a sale without links.
    let book =
        owner.ok("GET", &format!("{base}/reports/vat-registers/margin?from=2026-01-01&to=2026-12-31"), None).await;
    let typed = book["rows"].as_array().unwrap().iter().find(|r| r[8] == "typed").unwrap().clone();
    assert_eq!((typed[3].as_str(), typed[7].as_str()), (Some("20000.00"), Some("47.62")), "{book}");
    assert_eq!(owner.call("GET", &format!("{base}/reports/vat-registers/nope"), None).await.0, StatusCode::NOT_FOUND);

    // Write-offs: a draft is not ours to write off; a notice file must be the company's.
    let draft = id(&owner
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(invoice(&buyer, "2026-01-10", json!([line("Repair", "S", "100", "S")]))),
        )
        .await);
    let w = json!({ "date": "2026-07-11", "notified_on": "2026-07-11", "reason": "Customer insolvent" });
    let res = owner.call("POST", &format!("{base}/invoices/{draft}/write-offs"), Some(w.clone())).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("not_writable")));
    let sold =
        id(&issued(&mut owner, &base, invoice(&buyer, "2026-01-10", json!([line("Repair", "S", "100", "S")]))).await);
    let mut stray = w.clone();
    stray["notice_file_id"] = json!(uuid::Uuid::now_v7());
    let res = owner.call("POST", &format!("{base}/invoices/{sold}/write-offs"), Some(stray)).await;
    assert_eq!(field(&res, "notice_file_id").as_deref(), Some("invalid"), "{}", res.1);
    let notice = format!("{base}/invoices/{sold}/bad-debt-notice");
    let many: Vec<String> = (0..11).map(|i| format!("ap{i}@oasis.ae")).collect();
    let res = owner.call("POST", &notice, Some(json!({ "to": many }))).await;
    assert_eq!(field(&res, "to").as_deref(), Some("too_long"));
    // Emailing it needs the company's mail server.
    let res = owner.call("POST", &notice, Some(json!({ "email": true }))).await;
    assert_eq!(res.0, StatusCode::CONFLICT, "{}", res.1);
}

/// Decree-Law Art. 51 and the MoF e-invoicing guidelines §10.4 scenario 1: a supply to or from a party in a designated
/// zone is a free-zone e-invoice; goods between two zones at 5% are flagged in the return, out-of-scope ones stay out of
/// box 1.
#[tokio::test]
async fn designated_zones_flag_the_einvoice_and_the_return() {
    let Some((_, mut owner, base)) = setup(json!({ "designated_zone": "Jebel Ali Free Zone" })).await else { return };
    let zone = customer(
        &mut owner,
        &base,
        json!({ "designated_zone": "Dubai Airport Free Zone", "legal_id_type": "TL", "legal_id": "4455", "legal_id_authority": "DAFZA" }),
    )
    .await;
    let goods = |category: &str| invoice(&zone, "2026-02-10", json!([line("Spare parts", "G", "1000", category)]));
    let taxed = issued(&mut owner, &base, goods("S")).await;
    assert_eq!(taxed["transaction_flags"], "10000000", "{taxed}");
    let (_, xml) = owner.call("GET", &format!("{base}/invoices/{}/xml", id(&taxed)), None).await;
    assert!(
        xml.as_str()
            .unwrap()
            .contains("<cac:BuyerCustomerParty><cac:Party><cac:PartyIdentification><cbc:ID>100765432100003</cbc:ID>")
    );
    issued(&mut owner, &base, goods("O")).await;
    let q1 = owner.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(vat_box(&q1, "1b").0, "1000.00", "the out-of-scope sale is in no box");
    assert_eq!(refs(&q1, "dz_goods_standard_rated"), vec![id(&taxed)]);
}

/// Cabinet Decision 41/2018: only a retailer in the scheme tags sales tax free, for goods worth at least AED 250
/// excluding VAT, goods outside the scheme left out; the register lists the tags for the operator's statement.
#[tokio::test]
async fn tax_free_tags_need_the_scheme_and_its_minimum() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let tourist = customer(
        &mut owner,
        &base,
        json!({ "kind": "individual", "name": "Ms Tourist", "legal_name": null, "trn": null }),
    )
    .await;
    let tagged = |price: &str| {
        let mut b = invoice(&tourist, "2026-04-05", json!([line("Handbag", "G", price, "S")]));
        b["tax_free_tag"] = json!("TFS-0001");
        b
    };
    let draft = id(&owner.ok("POST", &format!("{base}/invoices"), Some(tagged("300"))).await);
    let res = owner.call("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
    assert_eq!(field(&res, "tax_free_tag").as_deref(), Some("not_in_scheme"));
    let mut settings = owner.ok("GET", &format!("{base}/tax-settings"), None).await;
    settings["tourist_refund_scheme"] = json!(true);
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    let low = id(&owner.ok("POST", &format!("{base}/invoices"), Some(tagged("249.99"))).await);
    let res = owner.call("POST", &format!("{base}/invoices/{low}/issue"), None).await;
    assert_eq!(field(&res, "tax_free_tag").as_deref(), Some("below_minimum"));
    // 300 less 100 on the document is 200 excluding VAT.
    let mut less = tagged("300");
    less["adjustments"] = json!([{ "charge": false, "amount": "100", "reason": "Discount", "tax_category": "S" }]);
    let less = id(&owner.ok("POST", &format!("{base}/invoices"), Some(less)).await);
    let res = owner.call("POST", &format!("{base}/invoices/{less}/issue"), None).await;
    assert_eq!(field(&res, "tax_free_tag").as_deref(), Some("below_minimum"), "{}", res.1);
    // A catalogue item outside the scheme does not count towards it.
    let car = owner
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Scooter", "item_type": "G", "unit_code": "H87",
              "price": "300", "hs_code": "871190", "tourist_refund_excluded": true })),
        )
        .await;
    let mut scooter = tagged("300");
    scooter["lines"][0]["item_id"] = car["id"].clone();
    let s = id(&owner.ok("POST", &format!("{base}/invoices"), Some(scooter)).await);
    let res = owner.call("POST", &format!("{base}/invoices/{s}/issue"), None).await;
    assert_eq!(field(&res, "tax_free_tag").as_deref(), Some("below_minimum"), "{}", res.1);
    issued(&mut owner, &base, tagged("250")).await;
    let reg =
        owner.ok("GET", &format!("{base}/reports/vat-registers/tax_free?from=2026-04-01&to=2026-04-30"), None).await;
    assert_eq!(reg["rows"], json!([["2026-04-05", reg["rows"][0][1], "TFS-0001", "250.00", "12.50"]]), "{reg}");

    // At the till the same check runs when the sale is issued (docs/POS.md).
    let pos = format!("{base}/pos");
    let bag = json!({ "name": "Wallet", "item_type": "G", "unit_code": "H87", "price": "200", "currency": "AED",
                      "tax_category": "S", "hs_code": "420231" });
    let bag = id(&owner.ok("POST", &format!("{base}/items"), Some(bag)).await);
    owner.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0" }))).await;
    let sell = |quantity: &str, paid: &str| {
        json!({ "lines": [{ "item_id": bag, "quantity": quantity }], "payments": [{ "method": "cash", "amount": paid }],
                "tax_free_tag": "TFS-0002" })
    };
    let res = owner.call("POST", &format!("{pos}/sales"), Some(sell("1", "210.00"))).await;
    assert_eq!(field(&res, "tax_free_tag").as_deref(), Some("below_minimum"), "{}", res.1);
    let sale = owner.ok("POST", &format!("{pos}/sales"), Some(sell("2", "420.00"))).await;
    assert_eq!(sale["document"]["tax_free_tag"], "TFS-0002", "{sale}");
}

#[tokio::test]
async fn a_sale_cannot_be_credited_twice() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let sale = issued(&mut b, &base, invoice(&buyer, "2026-01-10", json!([line("Car", "G", "100", "S")]))).await;
    let path = format!("{base}/invoices/{}/credit-note", id(&sale));
    let first = id(&b.ok("POST", &path, None).await);
    let next = id(&b.ok("POST", &path, None).await);
    b.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
    let (status, err) = b.call("POST", &format!("{base}/invoices/{next}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_exceeds_original")));
}

/// VAT is rounded per document, so two halves of a sale can round to a fils more or less than its VAT: the note that
/// returns the rest carries the VAT that is left, and nothing stays open on the invoice. The line keeps its 5% and the
/// difference is stated. In dollars each note's VAT in AED is its own at the invoice's rate (USD 0.50 at 3.6725 is 1.84),
/// the same on the note and on the value it corrects, so the two take a fils more than the invoice's 3.67.
#[tokio::test]
async fn a_sale_returned_in_parts_is_credited_to_the_last_fils() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    // Two units; 5% of 21.00 is 1.05, of 50.10 2.51 (2.505), of USD 20.00 1.00.
    for (currency, price, vat) in
        [("AED", "10.50", ["0.53", "0.52"]), ("AED", "25.05", ["1.25", "1.26"]), ("USD", "10.00", ["0.50", "0.50"])]
    {
        let mut two = line("Lamp", "G", price, "S");
        two["quantity"] = json!("2");
        let mut body = invoice(&buyer, "2026-01-10", json!([two]));
        body["currency"] = json!(currency);
        if currency == "USD" {
            body["exchange_rate"] = json!("3.6725");
        }
        let sale = id(&issued(&mut b, &base, body).await);
        let (own, rounding) = match price {
            "10.50" => ("0.53", [None, Some("-0.01")]),
            "25.05" => ("1.25", [None, Some("0.01")]),
            _ => ("0.50", [None, None]),
        };
        for (vat, rounding) in vat.into_iter().zip(rounding) {
            let mut note = b.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await;
            let path = format!("{base}/invoices/{}", id(&note));
            note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
            note["lines"][0]["quantity"] = json!("1");
            b.ok("PUT", &path, Some(note)).await;
            let note = b.ok("POST", &format!("{path}/issue"), None).await;
            assert_eq!(note["totals"]["tax_total"], vat, "{currency} {price}: {}", note["totals"]);
            assert_eq!(note["totals"]["breakdown"][0]["tax"], vat);
            assert_eq!(
                (note["totals"]["lines"][0]["tax"].as_str(), note["totals"]["vat_rounding"].as_str()),
                (Some(own), rounding)
            );
            let aed = if currency == "USD" { "1.84" } else { vat };
            assert_eq!(
                (note["totals"]["tax_total_aed"].as_str(), note["credit_note"]["values"][0]["vat_aed"].as_str()),
                (Some(aed), Some(aed)),
                "one VAT in AED: {note}"
            );
            let xml = b.call("GET", &format!("{path}/xml"), None).await.1;
            let xml = xml.as_str().unwrap();
            // Twice as the document's VAT: its total and its category. The line's VAT (BTAE-08) is 5% of the line in AED.
            let stated = |c: &str, v: &str| xml.matches(&format!("currencyID=\"{c}\">{v}</cbc:TaxAmount>")).count();
            let line = if currency == "USD" { "1.84" } else { own };
            match (currency, vat == own) {
                ("USD", _) => assert_eq!((stated("USD", vat), stated("AED", line)), (2, 2), "IBT-111 and the line"),
                (_, true) => assert_eq!(stated("AED", vat), 3),
                _ => assert_eq!((stated("AED", vat), stated("AED", line)), (2, 1)),
            }
        }
        let sale = b.ok("GET", &format!("{base}/invoices/{sale}"), None).await;
        assert_eq!(sale["totals"]["due"], "0.00", "{currency} {price}");
    }
    // The books have the VAT each document states: 3.67 less twice 1.84 leaves 0.01 in 2100, and nothing in 1100
    // (77.12 less twice 38.56).
    let day = fiscenvo::invoices::today();
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={day}"), None).await;
    let net = |code: &str| {
        let n = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
        row.map_or(rust_decimal::Decimal::ZERO, |r| n(&r["debit"]) - n(&r["credit"]))
    };
    assert_eq!((net("2100"), net("1100")), (rust_decimal::Decimal::new(1, 2), rust_decimal::Decimal::ZERO), "{tb}");
}

/// 5% off work of 100,000 with 10% retention invoiced when released: 5,000 of the work, so 85,000 is taxed now, and the
/// credit note of the invoice takes back the same.
#[tokio::test]
async fn a_discount_is_of_the_work_not_of_what_retention_leaves() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut body = invoice(&buyer, "2026-01-10", json!([line("Fit-out", "S", "100000", "S")]));
    body["retention"] = json!({ "percent": "10", "vat": "on_release" });
    body["adjustments"] =
        json!([{ "charge": false, "percent": "5", "reason": "Agreed discount", "tax_category": "S" }]);
    let sale = issued(&mut b, &base, body).await;
    let t = &sale["totals"];
    assert_eq!(
        [&t["allowance_total"], &t["tax_exclusive"], &t["tax_total"], &t["tax_inclusive"]],
        ["5000.00", "85000.00", "4250.00", "89250.00"]
    );
    let note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&sale)), None).await;
    assert_eq!(note["totals"]["tax_inclusive"], "89250.00", "{}", note["totals"]);
    b.ok("DELETE", &format!("{base}/invoices/{}", id(&note)), None).await;
    // A recurring invoice on the same terms lists what each run bills.
    let mut template = invoice(&buyer, "2026-01-10", json!([line("Fit-out", "S", "100000", "S")]));
    template["retention"] = json!({ "percent": "10", "vat": "on_release" });
    template["adjustments"] = sale["adjustments"].clone();
    let schedule = json!({ "template": template, "frequency": "yearly", "start_date": "2090-01-10" });
    b.ok("POST", &format!("{base}/recurring"), Some(schedule)).await;
    assert_eq!(b.ok("GET", &format!("{base}/recurring"), None).await[0]["total"], "89250.00");

    // An invoice issued when the discount was of what the retention left: 5% of 90,000 is 4,500, so 85,500 + 4,275. Its
    // credit note takes back the same from the first draft on.
    let mut backup = b.ok("POST", &format!("{base}/export"), Some(json!({ "password": PW }))).await;
    let row = backup["invoices"].as_array_mut().unwrap().iter_mut().find(|r| r["id"] == sale["id"]).unwrap();
    assert!(row["doc"]["adjustments"][0].as_object_mut().unwrap().remove("before_retention").is_some());
    let (other, report) = restore_documents(&mut b, backup).await;
    assert_eq!(report["created"]["invoices"], 1, "{}", report["errors"]);
    let old = b.ok("GET", &format!("{other}/invoices"), None).await[0].clone();
    assert_eq!(old["total"], "89775.00", "{old}");
    let note = b.ok("POST", &format!("{other}/invoices/{}/credit-note", id(&old)), None).await;
    let path = format!("{other}/invoices/{}", id(&note));
    assert_eq!(note["totals"]["tax_inclusive"], "89775.00", "the first draft: {}", note["totals"]);
    let saved = b.ok("PUT", &path, Some(note)).await;
    assert_eq!(saved["totals"]["tax_inclusive"], "89775.00", "saved: {}", saved["totals"]);
    let done = b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(done["totals"]["tax_inclusive"], "89775.00", "issued: {}", done["totals"]);
}

/// A draft saved when a percentage was of what the retention left is checked again with the figures issuing gives it: 95%
/// off 100,000 with 10,000 left off would tax −5,000.
#[tokio::test]
async fn a_repriced_draft_is_refused_like_a_new_one() {
    let Some((_, mut b, first)) = setup(json!({})).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut profile = b.ok("GET", &first, None).await["profile"].clone();
    profile["legal_name"] = json!("Falcon Works LLC");
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", id(&made["company"]));
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut body = invoice(&buyer, "2026-01-10", json!([line("Fit-out", "S", "100000", "S")]));
    body["retention"] = json!({ "percent": "10", "vat": "on_release" });
    body["adjustments"] = json!([{ "charge": false, "percent": "90", "reason": "Waived", "tax_category": "S" }]);
    let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body.clone())).await);
    common::edit_sealed(&db, &base, made["recovery_key"].as_str().unwrap(), "invoices", &draft, |doc| {
        let a = doc["adjustments"][0].as_object_mut().unwrap();
        assert!(a.remove("before_retention").is_some());
        a.insert("percent".into(), json!("95"));
    })
    .await;
    let path = format!("{base}/invoices/{draft}");
    // As it was saved: 95% of the 90,000 left is 85,500, and 4,500 is taxed.
    assert_eq!(b.ok("GET", &path, None).await["totals"]["tax_exclusive"], "4500.00");
    body["adjustments"][0]["percent"] = json!("95");
    let entered = b.call("POST", &format!("{base}/invoices"), Some(body)).await;
    let issued = b.call("POST", &format!("{path}/issue"), None).await;
    for res in [&entered, &issued] {
        assert_eq!(field(res, "adjustments.0.amount").as_deref(), Some("out_of_range"), "{}", res.1);
    }
    assert_eq!(b.ok("GET", &path, None).await["status"], "draft");
}

/// The VAT a credit note was issued with is no draft's: whatever a backup says, a draft is charged 5% of its net. The
/// issued notes of a sale credited in parts keep theirs.
#[tokio::test]
async fn a_restored_draft_takes_no_vat_from_its_file() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut two = line("Lamp", "G", "10.50", "S");
    two["quantity"] = json!("2");
    let sale = id(&issued(&mut b, &base, invoice(&buyer, "2026-01-10", json!([two]))).await);
    for _ in 0..2 {
        let mut note = b.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await;
        let path = format!("{base}/invoices/{}", id(&note));
        note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
        note["lines"][0]["quantity"] = json!("1");
        b.ok("PUT", &path, Some(note)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    }
    let work = || json!([line("Work", "S", "1000", "S")]);
    let sold = id(&issued(&mut b, &base, invoice(&buyer, "2026-01-11", work())).await);
    b.ok("POST", &format!("{base}/invoices"), Some(invoice(&buyer, "2026-01-12", work()))).await;
    b.ok("POST", &format!("{base}/invoices/{sold}/credit-note"), None).await;
    let mut external = invoice(&buyer, "2026-01-13", work());
    external["kind"] = json!("credit_note");
    external["credit_note"] = json!({ "original_number": "EXT-103", "original_issue_date": "2025-12-10",
                                      "reason_code": "DL8.61.1.C", "previous_aed": "5000" });
    b.ok("POST", &format!("{base}/invoices"), Some(external)).await;

    let mut backup = b.ok("POST", &format!("{base}/export"), Some(json!({ "password": PW }))).await;
    for row in backup["invoices"].as_array_mut().unwrap().iter_mut().filter(|r| r["status"] == "draft") {
        row["doc"]["credited_vat"] = json!("0.00");
        row["doc"]["raised_by_buyer"] = json!({ "number": "X", "inbound_id": uuid::Uuid::nil() });
    }
    let (other, report) = restore_documents(&mut b, backup).await;
    assert_eq!(report["created"]["invoices"], 7, "{}", report["errors"]);
    let docs = b.ok("GET", &format!("{other}/invoices"), None).await;
    let docs = docs.as_array().unwrap();
    let drafts: Vec<&Value> = docs.iter().filter(|d| d["status"] == "draft").collect();
    assert_eq!(drafts.len(), 3);
    for draft in drafts {
        let path = format!("{other}/invoices/{}", id(draft));
        let doc = b.ok("GET", &path, None).await;
        assert_eq!(doc["totals"]["tax_total"], "50.00", "{doc}");
        b.ok("PUT", &path, Some(doc)).await;
        let done = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!((done["totals"]["tax_total"].as_str(), done.get("credited_vat")), (Some("50.00"), None), "{done}");
    }
    let mut kept: Vec<&str> = docs
        .iter()
        .filter(|d| d["kind"] == "credit_note" && d["status"] == "issued")
        .map(|d| d["total"].as_str().unwrap())
        .collect();
    kept.sort();
    assert_eq!(kept, ["11.02", "11.03"]);
}

#[tokio::test]
async fn cheap_return_cannot_put_more_units_back_than_were_sold() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let sale = issued(&mut b, &base, invoice(&buyer, "2026-01-10", json!([line("Car", "G", "100", "S")]))).await;
    for valid in [true, false] {
        let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&sale)), None).await;
        let path = format!("{base}/invoices/{}", id(&note));
        note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
        note["lines"][0]["unit_price"] = json!("30");
        b.ok("PUT", &path, Some(note)).await;
        let (status, err) = b.call("POST", &format!("{path}/issue"), None).await;
        if valid {
            assert_eq!(status, StatusCode::OK);
        } else {
            assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_exceeds_original")));
        }
    }
}

#[tokio::test]
async fn credit_waiting_for_a_write_off_rechecks_relief() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let sale = id(&issued(&mut b, &base, invoice(&buyer, "2026-01-10", json!([line("Work", "S", "1000", "S")]))).await);
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let note = id(&b.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await);
    // Queue the write-off first, then the credit, behind the same original row.
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut held = db.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM invoices WHERE id=$1::uuid FOR UPDATE")
        .bind(&sale)
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let queued = async |count: i64| {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                let waiting: i64 = sqlx::query_scalar("WITH waiting AS (SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid))) SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND (pid IN (SELECT pid FROM waiting) OR pg_blocking_pids(pid) && ARRAY(SELECT pid FROM waiting))")
                    .bind(blocker).fetch_one(&db).await.unwrap();
                if waiting >= count { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap()
    };
    let mut other = b.clone();
    let write = async {
        b.ok(
            "POST",
            &format!("{base}/invoices/{sale}/write-offs"),
            Some(json!({"date":"2026-07-11","notified_on":"2026-07-11"})),
        )
        .await
    };
    let credit = async {
        queued(1).await;
        other.call("POST", &format!("{base}/invoices/{note}/issue"), None).await
    };
    let release = async {
        queued(2).await;
        held.commit().await.unwrap()
    };
    let (_, (status, err), _) = tokio::join!(write, credit, release);
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("written_off")));
}

#[tokio::test]
async fn relief_uses_the_tax_left_after_a_mixed_sale_credit() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let standard = line("Work", "S", "1000", "S");
    let sale = id(&issued(
        &mut b,
        &base,
        invoice(&buyer, "2026-01-10", json!([standard, line("Transport", "S", "1000", "Z")])),
    )
    .await);
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let mut note = b.ok("POST", &format!("{base}/invoices/{sale}/credit-note"), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["issue_date"] = json!("2026-05-01");
    note["lines"] = json!([standard]);
    b.ok("PUT", &path, Some(note)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let notice = b.ok("POST", &format!("{base}/invoices/{sale}/bad-debt-notice"), Some(json!({"amount":"1000"}))).await;
    assert_eq!(notice["vat_aed"], "0.00");
    let off = b
        .ok(
            "POST",
            &format!("{base}/invoices/{sale}/write-offs"),
            Some(json!({"date":"2026-07-11","notified_on":"2026-07-11"})),
        )
        .await;
    assert_eq!(off["bad_debts"][0]["vat"], "0.00");
}

#[tokio::test]
async fn unapplied_multi_invoice_credit_keeps_the_secondary_supply_credited() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let body = invoice(&buyer, "2026-01-10", json!([line("Work", "S", "100", "S")]));
    let a = id(&issued(&mut b, &base, body.clone()).await);
    let second = id(&issued(&mut b, &base, body).await);
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let mut note = b.ok("POST", &format!("{base}/invoices/{a}/credit-note"), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["issue_date"] = json!("2026-05-01");
    note["credit_note"]["references"] = json!([{"invoice_id":second}]);
    note["lines"][0]["unit_price"] = json!("200");
    b.ok("PUT", &path, Some(note)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let sale = format!("{base}/invoices/{second}");
    let payment = id(&b.ok("GET", &sale, None).await["payments"][0]);
    b.ok("DELETE", &format!("{sale}/payments/{payment}"), None).await;
    let off = b
        .call("POST", &format!("{sale}/write-offs"), Some(json!({"date":"2026-07-11","notified_on":"2026-07-11"})))
        .await;
    assert_eq!(field(&off, "amount").as_deref(), Some("credited"));
}

#[tokio::test]
async fn credit_cannot_mix_reporting_emirates() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut body = invoice(&buyer, "2026-01-10", json!([line("Work", "S", "1000", "S")]));
    body["emirate"] = json!("DXB");
    let a = id(&issued(&mut b, &base, body.clone()).await);
    body["emirate"] = json!("AUH");
    let second = id(&issued(&mut b, &base, body).await);
    let mut note = b.ok("POST", &format!("{base}/invoices/{a}/credit-note"), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["issue_date"] = json!("2026-04-02");
    note["credit_note"]["references"] = json!([{"invoice_id":second}]);
    note["lines"][0]["unit_price"] = json!("2000");
    b.ok("PUT", &path, Some(note)).await;
    let res = b.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(field(&res, "credit_note.references.0.invoice_id").as_deref(), Some("credit_location"));
}

#[tokio::test]
async fn linked_notes_follow_the_original_branch() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut sale = invoice(&buyer, "2026-02-01", json!([line("Work", "S", "1000", "S")]));
    sale["emirate"] = json!("AUH");
    let original = issued(&mut b, &base, sale).await;
    for (field_name, kind, day) in
        [("credit_note", "credit_note", "2026-04-02"), ("debit_note", "invoice", "2026-07-02")]
    {
        let mut note = invoice(&buyer, day, json!([line("Work", "S", "1000", "S")]));
        note["kind"] = json!(kind);
        note[field_name] = json!({"original_invoice_id":id(&original),"original_number":original["number"],
            "original_issue_date":"2026-02-01","reason_code":"DL8.61.1.C"});
        let mut wrong = note.clone();
        wrong["emirate"] = json!("DXB");
        let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(wrong)).await);
        let res = b.call("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
        assert_eq!(field(&res, &format!("{field_name}.original_invoice_id")).as_deref(), Some("credit_location"));
        assert_eq!(issued(&mut b, &base, note).await["emirate"], "AUH");
    }
    for (day, net, vat) in [("2026-04-01", "-1000.00", "-50.00"), ("2026-07-01", "1000.00", "50.00")] {
        let ret = b.ok("GET", &format!("{base}/filings/vat/{day}"), None).await;
        let row = vat_box(&ret, "1a");
        assert_eq!((row.0.as_str(), row.1.as_str()), (net, vat));
        assert_eq!(vat_box(&ret, "1b").1, "0.00");
    }
}

/// An invoice stored without an emirate is reported in the company's: one credit covers it together with an invoice
/// naming that emirate. One brought over from another app says nothing about where it was reported: the note does.
#[tokio::test]
async fn credits_of_invoices_stored_without_an_emirate() {
    let Some((_, mut b, _)) = setup(json!({})).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let profile = json!({ "legal_name": "Falcon Services LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let company = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", id(&company["company"]));
    let recovery = company["recovery_key"].as_str().unwrap();
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let buyer = customer(&mut b, &base, json!({})).await;
    let body = invoice(&buyer, "2026-01-10", json!([line("Work", "S", "1000", "S")]));
    let mut sales = Vec::new();
    for bare in [true, false, true] {
        let sale = id(&issued(&mut b, &base, body.clone()).await);
        if bare {
            common::edit_sealed(&db, &base, recovery, "invoices", &sale, |d| d["emirate"] = Value::Null).await;
        }
        sales.push(sale);
    }
    // 1,000 + 1,000 credited by one note, both sales in box 1b.
    let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", sales[1]), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["issue_date"] = json!("2026-04-02");
    note["credit_note"]["references"] = json!([{ "invoice_id": sales[0] }]);
    note["lines"][0]["unit_price"] = json!("2000");
    b.ok("PUT", &path, Some(note)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;

    sqlx::query("UPDATE invoices SET imported_cutover = '2026-03-31' WHERE id::text = $1")
        .bind(&sales[2])
        .execute(&db)
        .await
        .unwrap();
    let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", sales[2]), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["issue_date"] = json!("2026-04-03");
    note["emirate"] = json!("SHJ");
    b.ok("PUT", &path, Some(note)).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let ret = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let boxes = ["1b", "1c"].map(|x| vat_box(&ret, x)).map(|r| (r.0, r.1));
    assert_eq!(boxes, [("-2000.00", "-100.00"), ("-1000.00", "-50.00")].map(|(a, v)| (a.into(), v.into())), "{ret}");
}

#[tokio::test]
async fn credit_cannot_mix_principals() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let principal =
        customer(&mut b, &base, json!({"name":"Principal","legal_name":"Principal LLC","trn":"100555666700003"})).await;
    let mut body = invoice(&buyer, "2026-01-10", json!([line("Work", "S", "100", "S")]));
    let a = id(&issued(&mut b, &base, body.clone()).await);
    body["principal_id"] = json!(principal);
    let second = id(&issued(&mut b, &base, body).await);
    let mut note = b.ok("POST", &format!("{base}/invoices/{a}/credit-note"), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["credit_note"]["references"] = json!([{"invoice_id":second}]);
    note["lines"][0]["unit_price"] = json!("200");
    b.ok("PUT", &path, Some(note)).await;
    let err = b.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(field(&err, "credit_note.references.0.invoice_id").as_deref(), Some("invalid"));
}

#[tokio::test]
async fn reverse_charge_evidence_must_predate_supply_and_match_the_registration() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(
        &mut b,
        &base,
        json!({"trn_verified_on":"2026-02-01",
        "rc_declarations":[{"goods_types":["DL8.48.8.1"],"received_on":"2026-02-01"}]}),
    )
    .await;
    let mut goods = line("Scrap", "G", "10000", "AE");
    goods["rc_goods_type"] = json!("DL8.48.8.3");
    goods["hs_code"] = json!("740400");
    goods["gtin"] = json!("04012345123456");
    let mut sale = invoice(&buyer, "2026-02-02", json!([goods]));
    sale["supply_date"] = json!("2026-02-01");
    sale["rc_declared_on"] = json!("2026-02-01");
    let note = id(&b.ok("POST", &format!("{base}/invoices"), Some(sale)).await);
    let res = b.call("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    assert_eq!(field(&res, "lines.0.tax_category").as_deref(), Some("rc_conditions_unmet"));
    assert_eq!(field(&res, "customer.trn_verified_on").as_deref(), Some("required"));
    let path = format!("{base}/customers/{buyer}");
    let mut c = b.ok("GET", &path, None).await;
    c["trn"] = json!("100888666700003");
    let new = b.ok("PUT", &path, Some(c)).await;
    assert_eq!(new["tin"], "1008886667");
    assert!(new["trn_verified_on"].is_null());
    assert!(new["rc_declarations"].as_array().is_none_or(Vec::is_empty));
}

async fn ecommerce(b: &mut Browser, base: &str) {
    b.ok(
        "PUT",
        &format!("{base}/tax-settings/recovery"),
        Some(json!({
        "ecommerce":[{"exceeded_on":"2025-12-10","taxable":"100000000.01","qualifying":true}]})),
    )
    .await;
}

fn split(vat: &Value, id: &str) -> (Value, Value) {
    let row = vat["emirate_split"].as_array().unwrap().iter().find(|r| r["box"] == id).unwrap();
    (row["amount"].clone(), row["vat"].clone())
}

#[tokio::test]
async fn marketplace_sales_and_refunds_are_grouped_by_destination() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    ecommerce(&mut b, &base).await;
    let rows = json!([
        {"date":"2026-03-01","order":"A","kind":"sale","amount":"105","emirate":"SHJ"},
        {"date":"2026-03-01","order":"B","kind":"sale","amount":"210","emirate":"AUH"},
        {"date":"2026-03-02","order":"C","kind":"sale","amount":"-52.50","emirate":"SHJ"}
    ]);
    let result = b
        .ok(
            "POST",
            &format!("{base}/marketplaces/import"),
            Some(json!({"marketplace":"noon","reference":"S1","rows":rows,"payouts":[]})),
        )
        .await;
    assert_eq!(result["settlement"]["documents"].as_array().unwrap().len(), 3);
    let vat = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(split(&vat["vat"], "1c_online"), (json!("50.00"), json!("2.50")));
    assert_eq!(split(&vat["vat"], "1a_online"), (json!("200.00"), json!("10.00")));
    assert_eq!(vat_box(&vat, "1b").0, "0.00");
}

#[tokio::test]
async fn vat_summary_uses_the_returns_delivery_emirate() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    ecommerce(&mut b, &base).await;
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut body = invoice(&buyer, "2026-01-10", json!([line("Delivery", "S", "100", "S")]));
    body["transaction_flags"] = json!("00000010");
    body["delivery"] = json!({"address":{"country":"AE","emirate":"SHJ","city":"Sharjah","street":"Al Wahda"}});
    issued(&mut b, &base, body).await;
    let vat = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    let summary = b.ok("GET", &format!("{base}/reports/vat?from=2026-01-01&to=2026-03-31"), None).await;
    let (amount, vat) = split(&vat["vat"], "1c_online");
    assert_eq!(summary["boxes"]["box1_by_emirate"], json!([{"emirate":"SHJ","taxable":amount,"vat":vat}]));
}

#[tokio::test]
async fn ecommerce_corrections_reconcile_the_split_in_returns_and_disclosures() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    ecommerce(&mut b, &base).await;
    let q = format!("{base}/filings/vat/2026-01-01");
    let row =
        json!({"period":"2025-10-01","box":"1c","amount":"100000","vat":"5000","note":"Online sales","online":true});
    let ret = b.ok("PUT", &q, Some(json!({"adjustments":{},"corrections":[row]}))).await;
    assert_eq!(split(&ret["vat"], "1c_online"), (json!("100000.00"), json!("5000.00")));
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let rows = json!([{"box":"1c","amount":"400000","vat":"20000","note":"Online","online":true},
        {"box":"1c","amount":"100","vat":"5","note":"In store"}]);
    let vd = b
        .ok(
            "POST",
            &format!("{q}/disclosures"),
            Some(json!({"rows":rows,"reason":"Missed sales","aware_on":"2026-05-01"})),
        )
        .await;
    assert_eq!(split(&vd["before"], "1c_online"), (json!("100000.00"), json!("5000.00")));
    assert_eq!(split(&vd["after"], "1c_online"), (json!("500000.00"), json!("25000.00")));
    assert_eq!(split(&vd["after"], "1c_other"), (json!("100.00"), json!("5.00")));
    // Once submitted, a later return does not take the sale in store again; one online at the same price is another.
    let vd = format!("{base}/disclosures/{}", id(&vd));
    b.ok("POST", &format!("{vd}/approve"), None).await;
    let submit = json!({"reference":"VD-1","submitted_on":"2026-05-10"});
    b.ok("POST", &format!("{vd}/submit"), Some(submit)).await;
    let q2 = format!("{base}/filings/vat/2026-04-01");
    let sale = |online: bool| {
        let row = json!({"period":"2026-01-01","box":"1c","amount":"100","vat":"5","note":"Sale","online":online});
        json!({"adjustments":{},"corrections":[row]})
    };
    let res = b.call("PUT", &q2, Some(sale(false))).await;
    assert_eq!(field(&res, "corrections.0.box").as_deref(), Some("already_disclosed"), "{}", res.1);
    b.ok("PUT", &q2, Some(sale(true))).await;
}

#[tokio::test]
async fn supplier_turnover_survives_recreating_its_profile() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    b.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01",
        "ct_year_end_month":12,"defer_unverified_vat":true})),
    )
    .await;
    let profile = json!({"name":"Supply Co","trn":"100000000005003",
        "address":{"street":"SZR","city":"Dubai","emirate":"DXB","country":"AE"}});
    let path = format!("{base}/suppliers");
    let first = id(&b.ok("POST", &path, Some(profile.clone())).await);
    let buy = |date: &str, net: &str, vat: &str| {
        json!({"date":date,"supplier_name":"Supply Co","supplier_trn":"100000000005003",
        "description":"Parts","category":"cost_of_sales","currency":"AED","net_amount":net,"vat_amount":vat,
        "treatment":"standard","payment_method":"card"})
    };
    let expenses = format!("{base}/expenses");
    let old = b.ok("POST", &expenses, Some(buy("2026-08-01", "120000", "6000"))).await;
    assert_eq!(old["supplier_id"], first);
    b.ok("DELETE", &format!("{path}/{first}"), None).await;
    let second = id(&b.ok("POST", &path, Some(profile)).await);
    let new = b.ok("POST", &expenses, Some(buy("2026-10-01", "5000", "250"))).await;
    assert_eq!(new["supplier_id"], second);
    let check = b.ok("GET", &format!("{expenses}/{}/verification", id(&new)), None).await;
    assert_eq!(check["previous"], "120000.00");
    assert_eq!(check["need"], "standard");
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    // Box 9 shows the purchase gross of the hold, then removes it in adjustments.
    let (_, claimed, adjustment) = vat_box(&f, "9");
    assert_eq!((claimed.as_str(), adjustment.as_str()), ("250.00", "-250.00"));
    assert_eq!(f["deferred_input_tax"], "250.00");
    assert_eq!(check["supplier"]["state"]["previous_12m"], "120000.00");
}

fn margin_purchase(name: &str, price: &str) -> Value {
    json!({"date":"2026-03-01","supplier_name":"Private seller","supplier_country":"AE",
        "description":name,"category":"cost_of_sales","currency":"AED","net_amount":price,
        "vat_amount":"0","treatment":"margin_goods","recoverable_percent":"100"})
}

fn margin_sale(buyer: &str, price: &str, sources: Value) -> Value {
    let mut l = line("Used goods", "G", price, "N");
    l["margin_sources"] = sources;
    let mut sale = invoice(buyer, "2026-03-20", json!([l]));
    sale["transaction_flags"] = json!("00100000");
    sale["margin_confirmed"] = json!(true);
    sale
}

#[tokio::test]
async fn margin_cost_of_a_lot_is_shared_by_the_units_sold() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let lot = id(&b.ok("POST", &format!("{base}/expenses"), Some(margin_purchase("Two items", "21000"))).await);
    let mut sale = margin_sale(&buyer, "15750", json!([lot]));
    let first = sale["lines"][0].clone();
    sale["lines"].as_array_mut().unwrap().push(first);
    let sold = issued(&mut b, &base, sale).await;
    assert_eq!(sold["totals"]["margin_vat"], "500.00");
    for l in sold["totals"]["lines"].as_array().unwrap() {
        assert_eq!(l["margin_vat"], "250.00");
    }
}

#[tokio::test]
async fn margin_price_credits_reverse_only_the_remaining_positive_margin() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let car = id(&b.ok("POST", &format!("{base}/expenses"), Some(margin_purchase("Used car", "42000"))).await);
    let sold = issued(&mut b, &base, margin_sale(&buyer, "52500", json!([car]))).await;
    assert_eq!(sold["totals"]["margin_vat"], "500.00");
    for (discount, vat) in [("2100", "100.00"), ("10500", "400.00"), ("2100", "0.00")] {
        let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&sold)), None).await;
        let path = format!("{base}/invoices/{}", id(&note));
        note["issue_date"] = json!("2026-03-21");
        note["credit_note"]["reason_code"] = json!("DL8.61.1.C");
        note["lines"][0]["unit_price"] = json!(discount);
        b.ok("PUT", &path, Some(note)).await;
        let issued = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!(issued["totals"]["margin_vat"], vat);
    }
    let ret = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(vat_box(&ret, "1b").1, "0.00");
    assert_eq!(ret["vat_accounts"]["ok"], true);
}

#[tokio::test]
async fn margin_cost_excludes_a_fee_recovered_by_the_sale_date() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut goods = margin_purchase("Used car", "2100000");
    goods["date"] = json!("2027-01-05");
    let car = id(&b.ok("POST", &format!("{base}/expenses"), Some(goods)).await);
    let fee = json!({"date":"2027-01-05","supplier_name":"Broker","supplier_country":"AE","supplier_trn":"100222333400003",
        "description":"Purchase fee","category":"cost_of_sales","currency":"AED","net_amount":"120000",
        "vat_amount":"6000","treatment":"standard","recoverable_percent":"100","document_number":"B-100",
        "due_date":"2027-01-20","intended_payment_method":"cash"});
    let fee = id(&b.ok("POST", &format!("{base}/expenses"), Some(fee)).await);
    b.ok(
        "POST",
        &format!("{base}/expenses/{fee}/payments"),
        Some(json!({
        "date":"2027-01-20","method":"bank_transfer","amount":"126000"})),
    )
    .await;
    let mut sale = margin_sale(&buyer, "2310000", json!([car, fee]));
    sale["issue_date"] = json!("2027-01-20");
    let path = format!("{base}/invoices");
    let draft = id(&b.ok("POST", &path, Some(sale.clone())).await);
    let res = b.call("POST", &format!("{path}/{draft}/issue"), None).await;
    assert_eq!(field(&res, "lines.0.margin_sources").as_deref(), Some("input_tax_recovered"));
    sale["lines"][0]["margin_sources"] = json!([car]);
    b.ok("PUT", &format!("{path}/{draft}"), Some(sale)).await;
    let sold = b.ok("POST", &format!("{path}/{draft}/issue"), None).await;
    assert_eq!(sold["totals"]["margin_vat"], "10000.00");
}

#[tokio::test]
async fn a_purchase_used_for_a_margin_sale_cannot_be_rewritten() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let car = id(&b.ok("POST", &format!("{base}/expenses"), Some(margin_purchase("Used car", "42000"))).await);
    issued(&mut b, &base, margin_sale(&buyer, "52500", json!([car]))).await;
    let path = format!("{base}/expenses/{car}");
    for (verb, url, body) in [
        ("PUT", path.clone(), Some(margin_purchase("Used car", "31500"))),
        ("DELETE", path.clone(), None),
        ("POST", format!("{path}/reverse"), Some(json!({}))),
    ] {
        let (status, err) = b.call(verb, &url, body).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("margin_source_used")));
    }
}

#[tokio::test]
async fn combined_margin_sale_is_apportioned_once_in_the_stock_book() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut sources = Vec::new();
    for name in ["Left piece", "Right piece"] {
        sources.push(id(&b.ok("POST", &format!("{base}/expenses"), Some(margin_purchase(name, "10500"))).await));
    }
    issued(&mut b, &base, margin_sale(&buyer, "31500", json!(sources))).await;
    let book = b.ok("GET", &format!("{base}/reports/vat-registers/margin?from=2026-01-01&to=2026-12-31"), None).await;
    let rows = book["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for r in rows {
        assert_eq!((&r[3], &r[6], &r[7]), (&json!("10500.00"), &json!("15750.00"), &json!("250.00")));
    }
}

#[tokio::test]
async fn faf_foreign_line_vat_adds_to_the_category_total() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut sale = invoice(&buyer, "2026-03-10", json!([line("A", "S", "10.10", "S"), line("B", "S", "10.10", "S")]));
    sale["currency"] = json!("USD");
    sale["exchange_rate"] = json!("3.6725");
    let sold = issued(&mut b, &base, sale).await;
    assert_eq!(sold["totals"]["tax_total"], "1.01");
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-01-01&to=2026-03-31"), None).await;
    let tax: Vec<_> = faf["content"]
        .as_str()
        .unwrap()
        .lines()
        .filter(|l| l.contains(",USD,"))
        .filter_map(|l| l.split(',').nth(12))
        .collect();
    assert_eq!(tax, ["0.51", "0.50"]);
}

#[tokio::test]
async fn an_open_period_cannot_be_filed_and_past_periods_need_a_real_filing_day() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let today = fiscenvo::filings::today();
    let start = format!("{}-01-01", today.year() + 1);
    let current = format!("{base}/filings/vat/{start}");
    let past = format!("{base}/filings/vat/2026-01-01");
    for path in [&past, &current] {
        for item in fiscenvo::filings::VAT_CHECKLIST {
            b.ok("POST", &format!("{path}/confirm"), Some(json!({"item":item}))).await;
        }
        b.ok("POST", &format!("{path}/approve"), None).await;
    }
    let body = |day: &str| Some(json!({"reference":"Receipt","filed_at":day}));
    let (status, err) = b.call("POST", &format!("{current}/mark-filed"), body(&today.to_string())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_not_ended")));
    for day in ["2026-03-31".to_string(), today.next_day().unwrap().to_string()] {
        let res = b.call("POST", &format!("{past}/mark-filed"), body(&day)).await;
        assert_eq!(field(&res, "filed_at").as_deref(), Some("out_of_range"));
    }
    let filed = b.ok("POST", &format!("{past}/mark-filed"), body("2026-04-01")).await;
    assert_eq!(filed["status"], "filed");
}

#[tokio::test]
async fn margin_book_follows_partial_returns_and_resale_through_the_cutoff() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut purchase = margin_purchase("Two instruments", "21000");
    purchase["date"] = json!("2026-01-03");
    let lot = id(&b.ok("POST", &format!("{base}/expenses"), Some(purchase)).await);
    let mut sale = margin_sale(&buyer, "15750", json!([lot]));
    sale["lines"][0]["quantity"] = json!("2");
    sale["issue_date"] = json!("2026-02-01");
    let sold = issued(&mut b, &base, sale.clone()).await;
    let book = async |b: &mut Browser, day: &str| {
        let path = format!("{base}/reports/vat-registers/margin?from=2026-01-01&to={day}");
        b.ok("GET", &path, None).await["rows"].as_array().unwrap().clone()
    };
    for day in ["2026-03-01", "2026-04-01"] {
        let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&sold)), None).await;
        let path = format!("{base}/invoices/{}", id(&note));
        note["issue_date"] = json!(day);
        note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
        note["lines"][0]["quantity"] = json!("1");
        b.ok("PUT", &path, Some(note)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
    }
    assert_eq!(book(&mut b, "2026-01-31").await[0][8], "on_hand");
    let feb = book(&mut b, "2026-02-28").await;
    assert_eq!(feb[0][7], "500.00");
    let march = book(&mut b, "2026-03-31").await;
    assert_eq!(march.len(), 2);
    let held = march.iter().find(|r| r[8] == "on_hand").unwrap();
    let out = march.iter().find(|r| r[8] == "sold").unwrap();
    assert_eq!(held[3], "10500.00");
    assert_eq!(held[9], "1");
    assert_eq!(out[9], "1");
    assert_eq!(out[6], "15750.00");
    assert_eq!(out[7], "250.00");
    let back = book(&mut b, "2026-04-01").await;
    assert_eq!(back.len(), 1);
    assert_eq!(back[0][8], "on_hand");
    assert_eq!(back[0][9], "2");
    sale["issue_date"] = json!("2026-04-10");
    issued(&mut b, &base, sale).await;
    let resold = book(&mut b, "2026-04-10").await;
    assert_eq!(resold.len(), 1);
    assert_eq!(resold[0][4], "2026-04-10");
}

#[tokio::test]
async fn summary_notes_keep_the_reference_period_without_reopening_its_revenue() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut body = invoice(&buyer, "2026-04-05", json!([line("Services", "S", "1000", "S")]));
    body["transaction_flags"] = json!("00010000");
    body["period_start"] = json!("2026-03-01");
    body["period_end"] = json!("2026-03-31");
    body["supply_date"] = json!("2026-03-31");
    let sold = issued(&mut b, &base, body).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let march = format!("{base}/ledger/reports/trial-balance?as_of=2026-03-31");
    let before = b.ok("GET", &march, None).await;
    for (kind, price) in [("credit-note", "100"), ("debit-note", "20")] {
        let mut note = b.ok("POST", &format!("{base}/invoices/{}/{kind}", id(&sold)), None).await;
        let path = format!("{base}/invoices/{}", id(&note));
        note["issue_date"] = json!("2026-05-01");
        note["lines"][0]["unit_price"] = json!(price);
        b.ok("PUT", &path, Some(note)).await;
        let issued = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!(issued["period_start"], "2026-03-01");
        assert_eq!(issued["period_end"], "2026-03-31");
    }
    assert_eq!(b.ok("GET", &march, None).await["rows"], before["rows"]);
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&q2, "1b").1, "-4.00");
    assert_eq!(q2["vat_accounts"]["ok"], true);
}

#[tokio::test]
async fn each_credit_prints_the_adjusted_value_of_the_supply() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let sale = issued(&mut b, &base, invoice(&buyer, "2026-01-10", json!([line("Work", "S", "1000", "S")]))).await;
    let mut notes = Vec::new();
    for price in ["200", "100"] {
        let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&sale)), None).await;
        let path = format!("{base}/invoices/{}", id(&note));
        note["lines"][0]["unit_price"] = json!(price);
        note["credit_note"]["reason_code"] = json!("DL8.61.1.C");
        note["credit_note"]["values"] = json!([{"before_aed":"123","corrected_aed":"1","vat_aed":"7"}]);
        let draft = b.ok("PUT", &path, Some(note)).await;
        assert!(draft["credit_note"]["values"].is_null());
        b.ok("POST", &format!("{path}/issue"), None).await;
        notes.push(path);
    }
    for (path, before, corrected, vat) in
        [(&notes[1], "800.00", "700.00", "5.00"), (&notes[0], "1000.00", "800.00", "10.00")]
    {
        let printed = b.ok("GET", path, None).await;
        assert_eq!(
            printed["credit_note"]["values"],
            json!([{"before_aed":before,"corrected_aed":corrected,"vat_aed":vat}])
        );
        assert_eq!(b.call("GET", &format!("{path}/pdf"), None).await.0, StatusCode::OK);
    }
}

#[tokio::test]
async fn an_export_warning_clears_only_when_the_goods_are_fully_taxed() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(
        &mut b,
        &base,
        json!({"trn":null, "legal_id":"1010123456",
        "address":{"street":"King Fahd Road","city":"Riyadh","region":"Riyadh","country":"SA"}}),
    )
    .await;
    let mut body = invoice(&buyer, "2026-01-01", json!([line("Cars", "G", "100000", "Z")]));
    body["transaction_flags"] = json!("00000001");
    body["lines"][0]["quantity"] = json!("2");
    let sale = id(&issued(&mut b, &base, body).await);
    let vat = format!("{base}/filings/vat/2026-04-01");
    for (name, kind, amount, cleared) in [
        ("Delivery", "S", "100", false),
        ("Other goods", "G", "200000", false),
        ("Cars", "G", "100000", false),
        ("Cars", "G", "100000", true),
    ] {
        let mut note = b.ok("POST", &format!("{base}/invoices/{sale}/debit-note"), None).await;
        let path = format!("{base}/invoices/{}", id(&note));
        note["issue_date"] = json!("2026-04-02");
        note["lines"] = json!([line(name, kind, amount, "S")]);
        b.ok("PUT", &path, Some(note)).await;
        b.ok("POST", &format!("{path}/issue"), None).await;
        let f = b.ok("GET", &vat, None).await;
        assert_eq!(check(&f, "export_evidence_missing").is_none(), cleared, "{name}");
    }
}

/// A local note supplied through the API can name its invoice by number. Its
/// issued copy and any later credit must use the same sale and VAT balance.
#[tokio::test]
async fn a_local_credit_cannot_bypass_limits_by_omitting_the_id() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let sale = issued(&mut b, &base, invoice(&buyer, "2026-01-10", json!([line("Car", "G", "100", "S")]))).await;
    let path = format!("{base}/invoices/{}/credit-note", id(&sale));
    let first = id(&b.ok("POST", &path, None).await);
    let mut next = b.ok("POST", &path, None).await;
    let next_path = format!("{base}/invoices/{}", id(&next));
    next["credit_note"]["original_invoice_id"] = Value::Null;
    next["credit_note"]["previous_aed"] = json!("100");
    b.ok("PUT", &next_path, Some(next)).await;
    b.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
    let (status, err) = b.call("POST", &format!("{next_path}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("credit_exceeds_original")));
}

#[tokio::test]
async fn a_linked_credit_uses_the_same_invoice_for_identification_and_values() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let sale = issued(&mut b, &base, invoice(&buyer, "2026-01-10", json!([line("Work", "S", "1000", "S")]))).await;
    let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&sale)), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["credit_note"]["original_number"] = json!("OTHER-9");
    note["credit_note"]["original_issue_date"] = json!("2026-01-01");
    note["credit_note"]["previous_aed"] = json!("2300");
    b.ok("PUT", &path, Some(note)).await;
    let cn = b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(cn["credit_note"]["original_number"], sale["number"]);
    assert_eq!(cn["credit_note"]["original_issue_date"], sale["issue_date"]);
    assert_eq!(cn["credit_note"]["values"][0]["before_aed"], "1000.00");
}

#[tokio::test]
async fn a_tax_credit_for_an_external_invoice_needs_its_previous_value() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut note = invoice(&buyer, "2026-01-10", json!([line("Work", "S", "100", "S")]));
    note["kind"] = json!("credit_note");
    note["credit_note"] =
        json!({"original_number":"EXT-103","original_issue_date":"2025-12-10","reason_code":"DL8.61.1.C"});
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(note)).await;
    let path = format!("{base}/invoices/{}", id(&draft));
    let err = b.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(
        (err.0, field(&err, "credit_note.previous_aed").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let mut note = draft;
    note["credit_note"]["previous_aed"] = json!("99.99");
    b.ok("PUT", &path, Some(note)).await;
    let err = b.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(
        (err.0, field(&err, "credit_note.previous_aed").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let mut note = b.ok("GET", &path, None).await;
    note["credit_note"]["previous_aed"] = json!("800");
    b.ok("PUT", &path, Some(note)).await;
    let cn = b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(cn["credit_note"]["values"], json!([{"before_aed":"800.00","corrected_aed":"700.00","vat_aed":"5.00"}]));
}

async fn restore_documents(b: &mut Browser, backup: Value) -> (String, Value) {
    let mut profile = backup["company"]["profile"].clone();
    profile["legal_name"] = json!("Restored Cars LLC");
    profile["trn"] = json!("100333333300003");
    let destination = b.ok("POST", "/api/companies", Some(json!({"profile":profile}))).await;
    let other = format!("/api/companies/{}", id(&destination["company"]));
    let report = b.ok("POST", &format!("{other}/import/backup"), Some(json!({"backup":backup}))).await;
    (other, report)
}

/// The document merge assigns new IDs. A price correction must still carry the
/// original VAT, printed adjustment and links to both the sales and purchases.
#[tokio::test]
async fn importing_issued_documents_keeps_margin_credit_and_source_links() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let car = id(&b.ok("POST", &format!("{base}/expenses"), Some(margin_purchase("Used car", "42000"))).await);
    let sold = issued(&mut b, &base, margin_sale(&buyer, "52500", json!([car]))).await;
    let mut second = margin_sale(&buyer, "1000", json!([]));
    second["lines"][0]["purchase_price"] = json!("1000");
    let second = issued(&mut b, &base, second).await;
    let mut note = b.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&sold)), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["issue_date"] = json!("2026-03-21");
    note["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    note["credit_note"]["references"] = json!([{"invoice_id":id(&second)}]);
    note["lines"][0]["unit_price"] = json!("2100");
    b.ok("PUT", &path, Some(note)).await;
    let credit = b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(credit["totals"]["margin_vat"], "100.00");

    let backup = b.ok("POST", &format!("{base}/export"), Some(json!({ "password": PW }))).await;
    let (other, report) = restore_documents(&mut b, backup.clone()).await;
    assert_eq!(report["created"]["invoices"], 3, "{}", report["errors"]);
    let docs = b.ok("GET", &format!("{other}/invoices"), None).await;
    let restored = |s: &Value| id(docs.as_array().unwrap().iter().find(|r| r["number"] == s["number"]).unwrap());
    let sale_id = restored(&sold);
    let cn = b.ok("GET", &format!("{other}/invoices/{}", restored(&credit)), None).await;
    assert_eq!(cn["totals"]["margin_vat"], "100.00");
    assert_eq!(cn["credit_note"]["values"], credit["credit_note"]["values"]);
    assert_eq!(cn["credit_note"]["original_invoice_id"], sale_id);
    assert_eq!(cn["credit_note"]["references"][0]["invoice_id"], restored(&second));
    assert_eq!(cn["lines"][0]["margin_credit"][0]["sale"], sale_id);
    let costs = b.ok("GET", &format!("{other}/expenses"), None).await;
    let sale = b.ok("GET", &format!("{other}/invoices/{sale_id}"), None).await;
    assert_eq!(sale["lines"][0]["margin_sources"][0], costs[0]["id"]);
    let ret = b.ok("GET", &format!("{other}/filings/vat/2026-01-01"), None).await;
    assert_eq!(vat_box(&ret, "1b").1, "400.00");
    assert_eq!(ret["vat_accounts"]["ok"], true);

    // The portable file is editable. Do not accept an allocation to an unrelated sale.
    let mut altered = backup;
    let row = altered["invoices"].as_array_mut().unwrap().iter_mut().find(|r| r["kind"] == "credit_note").unwrap();
    row["doc"]["lines"][0]["margin_credit"][0]["sale"] = json!(uuid::Uuid::nil());
    let preview =
        b.ok("POST", &format!("{other}/import/backup"), Some(json!({"backup":altered, "dry_run":true}))).await;
    assert_eq!(preview["errors"][0]["fields"]["lines.0.margin_credit"], "invalid");
}

/// A partial merge keeps the original postings of issued documents from
/// before separate VAT dates. New drafts still have to supply those dates.
#[tokio::test]
async fn importing_older_issued_documents_keeps_their_existing_tax_points() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let mut body = invoice(&buyer, "2026-04-05", json!([line("Services", "S", "1000", "S")]));
    body["transaction_flags"] = json!("00010000");
    body["period_start"] = json!("2026-03-01");
    body["period_end"] = json!("2026-03-31");
    body["supply_date"] = json!("2026-03-31");
    issued(&mut b, &base, body).await;
    let bill = json!({"date":"2026-03-31","supplier_name":"Shenzhen Parts","supplier_country":"CN",
        "category":"cost_of_sales","description":"Tools","customs":"reverse_charge","permit_no":"IMP-1",
        "currency":"AED", "net_amount":"10000","vat_amount":"500","treatment":"import_goods","vat_date":"2026-04-01"});
    b.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let mut backup = b.ok("POST", &format!("{base}/export"), Some(json!({ "password": PW }))).await;
    assert!(backup["invoices"][0]["doc"].as_object_mut().unwrap().remove("supply_date").is_some());
    assert!(backup["expenses"][0].as_object_mut().unwrap().remove("supply_date").is_some());
    let (other, report) = restore_documents(&mut b, backup).await;
    let vat = |r: &Value, n: &str| vat_box(r, n).1.parse::<rust_decimal::Decimal>().unwrap();
    let q1 = b.ok("GET", &format!("{other}/filings/vat/2026-01-01"), None).await;
    let q2 = b.ok("GET", &format!("{other}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat(&q1, "6"), rust_decimal::Decimal::from(0));
    assert_eq!(vat(&q2, "6"), rust_decimal::Decimal::from(500));
    assert_eq!(report["created"]["invoices"], 1, "{}", report["errors"]);
    assert_eq!(vat(&q1, "1b"), rust_decimal::Decimal::from(0));
    assert_eq!(vat(&q2, "1b"), rust_decimal::Decimal::from(50));
}

/// A document-level percentage beyond the limit is refused field by field, never computed first (it overflowed into a
/// server error).
#[tokio::test]
async fn an_adjustment_percentage_beyond_the_limit_is_refused() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let buyer = customer(
        &mut owner,
        &base,
        json!({ "kind": "business", "name": "Oasis LLC", "trn": "100765432100003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } }),
    )
    .await;
    let mut body = invoice(&buyer, "2026-12-01", json!([line("Work", "S", "100", "S")]));
    body["adjustments"] = json!([
        { "percent": "-79228162514264337593543950335", "reason": "Discount", "tax_category": "S" },
        { "amount": "10", "charge": true, "on_behalf": true, "reason_code": "ABK", "tax_category": "O" }
    ]);
    let (status, err) = owner.call("POST", &format!("{base}/invoices"), Some(body)).await;
    assert_eq!(
        (status, err["fields"]["adjustments.0.percent"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "{err}"
    );
}

/// Open documents brought in from a spreadsheet carry the VAT in their totals (docs/MIGRATION.md): of six invoices of
/// 1,050, one comes back (a credit note of 1,000 + 50), one is written off (50 relieved, a cost of 1,000), one is paid
/// (nothing changes), one held 20 of VAT only, and two were said to hold none: the first gets its 50 afterwards, the
/// second no more once a credit note used it. Nothing of them is in a return but what happens here.
#[tokio::test]
async fn opening_invoices_keep_the_vat_in_their_totals() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    // The rows find it by its TRN.
    customer(&mut b, &base, json!({ "legal_id": "1234567", "legal_id_type": "TL", "legal_id_authority": "Dubai DET" }))
        .await;
    let cut = "2026-06-30";
    let journal = json!({ "date": cut, "memo": "Opening balances",
        "lines": [{ "account": "1100", "debit": "6300" }, { "account": "3000", "credit": "6300" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let row = |n: u32, vat: Option<&str>| {
        json!({ "number": format!("OLD-{n}"), "date": "2026-02-10", "due_date": "2026-03-10", "contact": "Oasis Retail LLC",
                "trn": "100765432100003", "total": "1050", "open": "1050", "vat": vat })
    };
    let rows =
        json!([row(1, None), row(2, None), row(3, Some("20")), row(4, None), row(5, Some("0")), row(6, Some("0"))]);
    let import = |vat: Value| json!({ "cutover": cut, "kind": "invoices", "vat": vat, "rows": rows });
    let path = format!("{base}/opening-items/import");
    let res = b.call("POST", &path, Some(import(Value::Null))).await;
    assert_eq!(
        (res.0, field(&res, "vat").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{}",
        res.1
    );
    let done = b.ok("POST", &path, Some(import(json!("included")))).await;
    assert_eq!((done["new"].as_u64(), done["checks"]["matches"].as_bool()), (Some(6), Some(true)), "{done}");
    let list = b.ok("GET", &format!("{base}/invoices"), None).await;
    let inv = |n: u32| {
        let number = format!("OLD-{n}");
        id(list.as_array().unwrap().iter().find(|i| i["number"] == number.as_str()).unwrap())
    };
    let first = b.ok("GET", &format!("{base}/invoices/{}", inv(1)), None).await;
    assert_eq!(
        (
            first["totals"]["tax_exclusive"].as_str(),
            first["totals"]["tax_total"].as_str(),
            first["totals"]["due"].as_str()
        ),
        (Some("1000.00"), Some("50.00"), Some("1050.00"))
    );
    let mixed = b.ok("GET", &format!("{base}/invoices/{}", inv(3)), None).await;
    let prices: Vec<_> = mixed["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["unit_price"].clone(), l["tax_category"].clone()))
        .collect();
    assert_eq!(prices, [(json!("400.00"), json!("S")), (json!("630.00"), json!("O"))], "20 is 5% of 400: {mixed}");
    let q3 = async |b: &mut Browser| b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&q3(&mut b).await, "1b"), ("0.00".into(), "0.00".into(), "0.00".into()), "in no return");

    let credit = async |b: &mut Browser, of: &str| {
        let mut cn = b.ok("POST", &format!("{base}/invoices/{of}/credit-note"), None).await;
        cn["issue_date"] = json!("2026-07-10");
        let path = format!("{base}/invoices/{}", id(&cn));
        b.ok("PUT", &path, Some(cn)).await;
        b.ok("POST", &format!("{path}/issue"), None).await
    };
    let note = credit(&mut b, &inv(1)).await;
    assert_eq!(
        (note["totals"]["tax_exclusive"].as_str(), note["totals"]["tax_total"].as_str()),
        (Some("1000.00"), Some("50.00"))
    );
    // Its VAT was in a return of the old app, which nothing here knows: the user confirms that it was paid.
    let mut off = json!({ "date": "2026-09-15", "notified_on": "2026-09-01" });
    let path = format!("{base}/invoices/{}/write-offs", inv(2));
    let res = b.call("POST", &path, Some(off.clone())).await;
    assert_eq!(field(&res, "previous_return_settled").as_deref(), Some("required"), "{}", res.1);
    off["previous_return_settled"] = json!(true);
    let off = b.ok("POST", &path, Some(off)).await;
    assert_eq!(
        (off["bad_debts"][0]["aed"].as_str(), off["bad_debts"][0]["vat"].as_str()),
        (Some("1050.00"), Some("50.00"))
    );
    let pay = json!({ "date": "2026-07-05", "amount": "1050", "method": "30" });
    b.ok("POST", &format!("{base}/invoices/{}/payments", inv(4)), Some(pay)).await;

    // Said to hold none: entered once, more than 5% refused, and no more once a credit note used it.
    let vat = |n: u32| format!("{base}/invoices/{}/opening-vat", inv(n));
    let res = b.call("POST", &vat(5), Some(json!({ "vat": "60" }))).await;
    assert_eq!(field(&res, "vat").as_deref(), Some("out_of_range"), "{}", res.1);
    let given = b.ok("POST", &vat(5), Some(json!({ "vat": "50" }))).await;
    assert_eq!(
        (given["totals"]["tax_total"].as_str(), given["totals"]["due"].as_str()),
        (Some("50.00"), Some("1050.00"))
    );
    let res = b.call("POST", &vat(5), Some(json!({ "vat": "40" }))).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("opening_vat")));
    credit(&mut b, &inv(6)).await;
    let res = b.call("POST", &vat(6), Some(json!({ "vat": "50" }))).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("opening_vat")));

    let ret = q3(&mut b).await;
    assert_eq!(vat_box(&ret, "1b"), ("-1000.00".into(), "-50.00".into(), "-50.00".into()), "{}", ret["vat"]);
    assert_eq!(ret["vat_accounts"]["ok"], true, "{}", ret["vat_accounts"]);
    // 6,300 less the two notes, the bad debt and the payment of 1,050 each.
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-09-30"), None).await;
    let bal = |code: &str| {
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).unwrap();
        let n = |k: &str| row[k].as_str().unwrap().parse::<f64>().unwrap();
        n("debit") - n("credit")
    };
    assert_eq!((bal("1100"), bal("2100"), bal("4000"), bal("6950")), (2100.0, 100.0, 2050.0, 1000.0));
}

/// An open bill brought over gives its input tax back once unpaid for six months (Executive Regulation Art. 54(2)):
/// 2,100 with 100 of VAT, 1,050 of it still open and due on 31 January, is 50 on 1 August, recovered when paid in
/// October. One whose six months ended by the cut-over stays the old app's; one said to hold none gets its 50 later.
#[tokio::test]
async fn opening_bills_give_their_input_tax_back_when_unpaid() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let cut = "2026-06-30";
    let journal = json!({ "date": cut, "memo": "Opening balances",
        "lines": [{ "account": "3000", "debit": "3150" }, { "account": "2000", "credit": "3150" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let row = |number: &str, date: &str, due: &str, total: &str, vat: Option<&str>| {
        json!({ "number": number, "date": date, "due_date": due, "contact": "Gulf Supplies", "trn": "100999888700003",
                "total": total, "open": "1050", "vat": vat })
    };
    let rows = json!([
        row("B-1", "2026-01-10", "2026-01-31", "2100", None),
        row("B-2", "2025-11-20", "2025-12-20", "1050", None),
        row("B-3", "2026-01-12", "2026-02-10", "1050", Some("0"))
    ]);
    let body = json!({ "cutover": cut, "kind": "bills", "vat": "included", "rows": rows });
    b.ok("POST", &format!("{base}/opening-items/import"), Some(body)).await;
    let list = b.ok("GET", &format!("{base}/expenses"), None).await;
    let bill = |n: &str| list.as_array().unwrap().iter().find(|e| e["document_number"] == n).unwrap().clone();
    let one = bill("B-1");
    assert_eq!(
        (one["net_amount"].as_str(), one["vat_amount"].as_str(), one["open_balance"].as_str()),
        (Some("1000.00"), Some("50.00"), Some("1050.00")),
        "half of the total is open, half of its VAT: {one}"
    );
    let nine = async |b: &mut Browser, start: &str| {
        let ret = b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await;
        assert_eq!(ret["vat_accounts"]["ok"], true, "{}", ret["vat_accounts"]);
        vat_box(&ret, "9")
    };
    let row = |adjustment: &str| ("0.00".to_string(), "0.00".to_string(), adjustment.to_string());
    assert_eq!(nine(&mut b, "2026-07-01").await, row("-50.00"));
    // The supplier of B-2 writes it off: the old app has taken its input tax back already.
    let two = format!("{base}/expenses/{}", id(&bill("B-2")));
    let notice = json!({ "date": "2026-07-15", "amount": "1050" });
    b.ok("POST", &format!("{two}/bad-debt-notice"), Some(notice)).await;
    assert_eq!(nine(&mut b, "2026-07-01").await, row("-50.00"));
    let path = format!("{base}/expenses/{}/opening-vat", id(&bill("B-3")));
    let given = b.ok("POST", &path, Some(json!({ "vat": "50" }))).await;
    assert_eq!(
        (given["net_amount"].as_str(), given["open_balance"].as_str()),
        (Some("1000.00"), Some("1050.00")),
        "{given}"
    );
    let res = b.call("POST", &path, Some(json!({ "vat": "50" }))).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("opening_vat")));
    assert_eq!(nine(&mut b, "2026-07-01").await, row("-100.00"), "B-3 since 11 August");
    let pay = json!({ "date": "2026-10-05", "amount": "1050", "method": "bank_transfer" });
    b.ok("POST", &format!("{base}/expenses/{}/payments", id(&one)), Some(pay)).await;
    assert_eq!(nine(&mut b, "2026-10-01").await, row("50.00"));
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    let of = |code: &str, side: &str| {
        tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).unwrap()[side].clone()
    };
    assert_eq!(
        (of("1310", "debit"), of("1300", "credit"), of("2000", "credit")),
        (json!("50.00"), json!("50.00"), json!("2100.00"))
    );
    // Paid in two halves, B-2 gives what the old app took back again, once.
    for (date, box9) in [("2026-10-06", "75.00"), ("2026-10-07", "100.00")] {
        let pay = json!({ "date": date, "amount": "525", "method": "bank_transfer" });
        b.ok("POST", &format!("{two}/payments"), Some(pay)).await;
        assert_eq!(nine(&mut b, "2026-10-01").await, row(box9));
    }
    assert_eq!(nine(&mut b, "2026-07-01").await, row("-100.00"));
    // Books closed when the company was upgraded to this rule keep what they had: the supplier's notice took the 50 of B-2
    // back in July, and its two payments recovered it.
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sqlx::query("UPDATE companies SET ledger_rules2_from = '2027-01-01' WHERE id = $1::text::uuid")
        .bind(base.rsplit('/').next().unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(nine(&mut b, "2026-07-01").await, row("-150.00"));
    assert_eq!(nine(&mut b, "2026-10-01").await, row("100.00"));
}

/// Moved on 15 February: an open invoice of 10 January is in the first quarter's return, filed here with the old app's 50
/// for the days before. Its bad debt waits for that return and for its settlement, as any other (Decree-Law Art.
/// 64(1)(a)); one of November was in the old app's own return, which the user confirms once.
#[tokio::test]
async fn an_opening_invoices_relief_waits_for_the_return_of_the_move() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    customer(&mut b, &base, json!({})).await;
    let journal = json!({ "date": "2026-02-15", "memo": "Opening balances",
        "lines": [{ "account": "1100", "debit": "2100" }, { "account": "3000", "credit": "2100" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let row = |number: &str, date: &str| {
        json!({ "number": number, "date": date, "contact": "Oasis Retail LLC", "trn": "100765432100003", "total": "1050",
                "open": "1050" })
    };
    let rows = json!([row("OLD-1", "2026-01-10"), row("OLD-2", "2025-11-10")]);
    let import = json!({ "cutover": "2026-02-15", "kind": "invoices", "vat": "included", "rows": rows });
    b.ok("POST", &format!("{base}/opening-items/import"), Some(import)).await;
    let list = b.ok("GET", &format!("{base}/invoices"), None).await;
    let off = |number: &str| {
        let inv = list.as_array().unwrap().iter().find(|i| i["number"] == number).unwrap();
        format!("{base}/invoices/{}/write-offs", id(inv))
    };
    let body = |settled: bool, amount: Option<&str>| json!({ "date": "2026-08-01", "notified_on": "2026-08-01", "previous_return_settled": settled, "amount": amount });
    // Confirming does not replace the return that is filed here.
    let res = b.call("POST", &off("OLD-1"), Some(body(true, None))).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("vat_not_reported")), "{}", res.1);
    let q1 = format!("{base}/filings/vat/2026-01-01");
    let cid = base.rsplit('/').next().unwrap();
    let figures = json!({ "previous_app": { cid: { "1b": { "amount": "1000", "vat": "50" } } } });
    b.ok("PUT", &q1, Some(figures)).await;
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q1}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{q1}/approve"), None).await;
    let filed = json!({ "reference": "FTA-1", "filed_at": "2026-04-20" });
    b.ok("POST", &format!("{q1}/mark-filed"), Some(filed)).await;
    let res = b.call("POST", &off("OLD-1"), Some(body(true, None))).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("vat_unpaid")), "{}", res.1);
    let payment = json!({ "entry": "payment", "kind": "vat", "amount": "50", "on_date": "2026-07-20", "period_start": "2026-01-01" });
    b.ok("POST", &format!("{base}/tax-account/entries"), Some(payment)).await;
    let done = b.ok("POST", &off("OLD-1"), Some(body(false, None))).await;
    assert_eq!(done["bad_debts"][0]["vat"], "50.00", "{done}");

    let res = b.call("POST", &off("OLD-2"), Some(body(false, Some("525")))).await;
    assert_eq!(field(&res, "previous_return_settled").as_deref(), Some("required"), "{}", res.1);
    b.ok("POST", &off("OLD-2"), Some(body(true, Some("525")))).await;
    let done = b.ok("POST", &off("OLD-2"), Some(body(false, Some("525")))).await;
    assert_eq!(done["bad_debts"][1]["vat"], "25.00", "asked once: {done}");
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&q3, "1b").2, "-100.00");
}

/// 1,050 written off on 30 September and received on 2 October. A bank line of 29 September cannot take that receipt: the
/// debt would be paid before it was written off, and the relief would stay. A line after the write-off takes it, and
/// undone it goes back. A line also brings back a debt no payment was typed for.
#[tokio::test]
async fn a_bank_line_never_takes_a_recovery_before_its_write_off() {
    let Some((_, mut owner, base)) = setup(json!({})).await else { return };
    let oasis = customer(&mut owner, &base, json!({})).await;
    let sale = || invoice(&oasis, "2026-01-10", json!([line("Fit-out", "S", "1000", "S")]));
    let debt = id(&issued(&mut owner, &base, sale()).await);
    let other = id(&issued(&mut owner, &base, sale()).await);
    file_vat(&mut owner, &base, "2026-01-01", "2026-04-20").await;
    for inv in [&debt, &other] {
        let off = json!({ "date": "2026-09-30", "notified_on": "2026-09-30", "reason": "Customer insolvent" });
        owner.ok("POST", &format!("{base}/invoices/{inv}/write-offs"), Some(off)).await;
    }
    let pay = json!({ "date": "2026-10-02", "amount": "1050", "method": "30", "reference": "TT-9001" });
    owner.ok("POST", &format!("{base}/invoices/{debt}/payments"), Some(pay)).await;
    let acc = id(&owner.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Current" }))).await);
    let import = |csv: &str| json!({ "content": format!("Date,Description,Amount\n{csv}") });
    let path = format!("{base}/bank/accounts/{acc}/import");
    let early = owner.ok("POST", &path, Some(import("2026-09-29,TT-9001 OASIS,1050.00\n"))).await;
    assert_eq!(early["automation"]["invoices"], 0, "not by itself either: {early}");
    let shown = owner.ok("GET", &format!("{base}/invoices/{debt}"), None).await;
    let link = json!({ "links": [{ "kind": "payment", "id": debt, "payment_id": shown["payments"][0]["id"] }] });
    let lines = owner.ok("GET", &format!("{base}/bank/transactions?status=unmatched"), None).await;
    let first = format!("{base}/bank/transactions/{}", lines["items"][0]["id"].as_str().unwrap());
    let res = owner.call("POST", &format!("{first}/match"), Some(link.clone())).await;
    assert_eq!((res.0, field(&res, "date").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("before_write_off")));
    owner.ok("POST", &format!("{first}/ignore"), Some(json!({ "ignored": true }))).await;

    owner.ok("POST", &path, Some(import("2026-10-05,ARRIVED,1050.00\n2026-10-06,LATE PAYER,1050.00\n"))).await;
    let lines = owner.ok("GET", &format!("{base}/bank/transactions?status=unmatched"), None).await;
    let at = |text: &str| {
        let l = lines["items"].as_array().unwrap().iter().find(|l| l["description"] == text).unwrap();
        format!("{base}/bank/transactions/{}", l["id"].as_str().unwrap())
    };
    owner.ok("POST", &format!("{}/match", at("ARRIVED")), Some(link)).await;
    let day = async |b: &mut Browser| {
        let i = b.ok("GET", &format!("{base}/invoices/{debt}"), None).await;
        i["payments"][0]["date"].as_str().unwrap().to_string()
    };
    assert_eq!(day(&mut owner).await, "2026-10-05");
    owner.ok("POST", &format!("{}/reset", at("ARRIVED")), None).await;
    assert_eq!(day(&mut owner).await, "2026-10-02");
    // As a payment entered by hand, the other debt's money brings back what was written off.
    let bring = json!({ "links": [{ "kind": "invoice", "id": other }] });
    owner.ok("POST", &format!("{}/match", at("LATE PAYER")), Some(bring)).await;
    let tb = owner.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    let bal = |code: &str| {
        let n = |r: &Value, k: &str| r[k].as_str().unwrap().parse::<f64>().unwrap();
        let rows = tb["rows"].as_array().unwrap().iter().filter(|r| r["code"] == code);
        rows.map(|r| n(r, "debit") - n(r, "credit")).sum::<f64>()
    };
    assert_eq!((bal("1100"), bal("6950")), (0.0, 0.0), "both debts came back in full");
}

/// An export of 10,000 without evidence after its 90 days is taxed at 5% as a supply in the State (Executive Regulation
/// Art. 30(9)): charged in one step, box 4 gives the 10,000 back and box 1 takes them with 500. The customer owes 10,500,
/// or 500 where it had paid the price.
#[tokio::test]
async fn charging_an_overdue_export_adds_the_vat_only() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let mut abroad = json!({ "trn": null, "legal_id": "1010123456",
        "address": { "street": "King Fahd Road", "city": "Riyadh", "region": "Riyadh", "country": "SA" } });
    let nameless = customer(&mut b, &base, abroad.clone()).await;
    abroad["foreign_tax_id"] = json!("300123456700003");
    let buyer = customer(&mut b, &base, abroad).await;
    let export = |date: &str| {
        let mut body = invoice(&buyer, date, json!([line("Cars", "G", "10000", "Z")]));
        body["transaction_flags"] = json!("00000001");
        body
    };
    let owed = id(&issued(&mut b, &base, export("2026-06-01")).await);
    let paid = id(&issued(&mut b, &base, export("2026-06-02")).await);
    let pay = json!({ "date": "2026-06-05", "amount": "10000", "method": "30" });
    b.ok("POST", &format!("{base}/invoices/{paid}/payments"), Some(pay)).await;
    // With 1,000 for packing.
    let mut packed = export("2026-06-03");
    packed["adjustments"] = json!([{ "charge": true, "reason": "Packing", "amount": "1000", "tax_category": "Z" }]);
    let packed = id(&issued(&mut b, &base, packed).await);
    let today = fiscenvo::filings::today();
    let fresh = id(&issued(&mut b, &base, export(&today.to_string())).await);
    let res = b.call("POST", &format!("{base}/invoices/{fresh}/charge-vat"), None).await;
    assert_eq!((res.0, res.1["error"].as_str()), (StatusCode::CONFLICT, Some("nothing_to_charge")), "still in time");

    for (sale, net, vat, due) in [
        (&owed, "10000.00", "500.00", "10500.00"),
        (&paid, "10000.00", "500.00", "500.00"),
        (&packed, "11000.00", "550.00", "11550.00"),
    ] {
        let done = b.ok("POST", &format!("{base}/invoices/{sale}/charge-vat"), None).await;
        let (credit, charge) = (&done["credit_note"], &done["invoice"]);
        assert_eq!((credit["status"].as_str(), charge["status"].as_str()), (Some("issued"), Some("issued")), "{done}");
        assert_eq!((&credit["totals"]["tax_exclusive"], &credit["totals"]["due"]), (&json!(net), &json!("0.00")));
        assert_eq!(charge["debit_note"]["original_invoice_id"], json!(sale));
        assert_eq!((&charge["totals"]["tax_total"], &charge["totals"]["due"]), (&json!(vat), &json!(due)));
    }
    let quarter = today
        .replace_day(1)
        .unwrap()
        .replace_month(time::Month::try_from((today.month() as u8 - 1) / 3 * 3 + 1).unwrap());
    let now = b.ok("GET", &format!("{base}/filings/vat/{}", quarter.unwrap()), None).await;
    // The export of today is 10,000 of box 4.
    assert_eq!(vat_box(&now, "4").0, "-21000.00");
    assert_eq!((vat_box(&now, "1b").0, vat_box(&now, "1b").1), ("31000.00".into(), "1550.00".into()));
    assert!(check(&now, "export_evidence_missing").is_none());
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&q2, "4").0, "31000.00", "as it was");
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={today}"), None).await;
    let row = |code: &str| {
        let r = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).unwrap();
        let n = |k: &str| r[k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
        (n("debit") - n("credit")).normalize().to_string()
    };
    assert_eq!((row("1100"), row("4000"), row("2100")), ("32550".into(), "-41000".into(), "-1550".into()));

    // An export names its buyer without a tax number; the taxed supply cannot: asked for before anything is issued.
    let mut unnamed = invoice(&nameless, "2026-06-03", json!([line("Cars", "G", "10000", "Z")]));
    unnamed["transaction_flags"] = json!("00000001");
    let unnamed = id(&issued(&mut b, &base, unnamed).await);
    b.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    let count = async |b: &mut Browser| b.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len();
    let before = count(&mut b).await;
    let res = b.call("POST", &format!("{base}/invoices/{unnamed}/charge-vat"), None).await;
    assert_eq!(field(&res, "customer.foreign_tax_id").as_deref(), Some("required"), "{}", res.1);
    assert_eq!(count(&mut b).await, before, "no draft and no credit note is left");
}

/// Output tax is adjusted after the supply (Decree-Law Art. 61(1)): a credit note or a debit note dated the day before its
/// invoice is refused, on its save, and the day itself is taken.
#[tokio::test]
async fn a_note_is_not_dated_before_its_invoice() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let of = issued(&mut b, &base, invoice(&buyer, "2026-11-10", json!([line("Work", "S", "1000", "S")]))).await;
    for note in ["credit_note", "debit_note"] {
        let mut body = invoice(&buyer, "2026-11-09", json!([line("Work", "S", "100", "S")]));
        body["kind"] = json!(if note == "credit_note" { "credit_note" } else { "invoice" });
        body[note] = json!({ "reason_code": if note == "credit_note" { "DL8.61.1.D" } else { "DL8.61.1.B" },
                             "original_invoice_id": id(&of) });
        let early = b.call("POST", &format!("{base}/invoices"), Some(body.clone())).await;
        assert_eq!(field(&early, "issue_date").as_deref(), Some("before_original"), "{note}: {}", early.1);
        body["issue_date"] = json!("2026-11-10");
        let (status, saved) = b.call("POST", &format!("{base}/invoices"), Some(body)).await;
        assert!(status.is_success(), "{note}: {saved}");
    }
}

/// Goods of 28 June billed on 21 July, the return of April to June filed on 20 July. Issuing says that return is filed; the
/// draft can then state 28 June and count in July's return, whose check adds up what it corrects: 35 is little, 11,000 of
/// tax asks for a voluntary disclosure. An invoice of an open quarter is not late.
#[tokio::test]
async fn a_sale_of_a_filed_quarter_is_billed_with_its_date_of_supply() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    issued(&mut b, &base, invoice(&buyer, "2026-05-10", json!([line("Work", "S", "1000", "S")]))).await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let q3 = format!("{base}/filings/vat/2026-07-01");
    for (net, severity) in [("700", "info"), ("220000", "warning")] {
        let mut late = invoice(&buyer, "2026-07-21", json!([line("Goods", "S", net, "S")]));
        late["supply_date"] = json!("2026-06-28");
        let draft = b.ok("POST", &format!("{base}/invoices"), Some(late)).await;
        let path = format!("{base}/invoices/{}", id(&draft));
        let (status, err) = b.call("POST", &format!("{path}/issue"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("supply_filed")), "{err}");
        let moved = b.ok("POST", &format!("{path}/late-supply"), None).await;
        assert_eq!((&moved["supply_dropped"], &moved["supply_date"]), (&json!("2026-06-28"), &Value::Null), "{moved}");
        let sold = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!((&sold["status"], &sold["supply_dropped"]), (&json!("issued"), &json!("2026-06-28")));
        assert_eq!(sold["issued_late_days"], 9);
        let pay = |date| json!({"date":date,"amount":"100","method":"30"});
        let payments = format!("{path}/payments");
        let early = b.call("POST", &payments, Some(pay("2026-06-27"))).await;
        assert_eq!(field(&early, "date").as_deref(), Some("advance_required"));
        b.ok("POST", &payments, Some(pay("2026-07-10"))).await;
        let ret = b.ok("GET", &q3, None).await;
        let c = check(&ret, "late_supplies").unwrap();
        assert_eq!((&c["severity"], refs(&ret, "late_supplies").contains(&id(&sold))), (&json!(severity), true), "{c}");
    }
    let ret = b.ok("GET", &q3, None).await;
    assert_eq!(vat_box(&ret, "1b").1, "11035.00", "35 and 11,000 are declared here");
    let filed = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(filed["changed_since_approval"], json!(false));
    let mut open = invoice(&buyer, "2026-08-10", json!([line("Goods", "S", "10", "S")]));
    open["supply_date"] = json!("2026-07-28");
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(open)).await;
    let none = b.call("POST", &format!("{base}/invoices/{}/late-supply", id(&draft)), None).await;
    assert_eq!(field(&none, "supply_date").as_deref(), Some("invalid"));
}

async fn mark_late(b: &mut Browser, base: &str, mut sale: Value, supply: &str) -> String {
    sale["supply_date"] = json!(supply);
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(sale)).await;
    let path = format!("{base}/invoices/{}", id(&draft));
    b.ok("POST", &format!("{path}/late-supply"), None).await;
    path
}

#[tokio::test]
async fn late_sales_and_rows_correct_one_return_in_either_order() {
    for row_first in [true, false] {
        let Some((_, mut b, base)) = setup(json!({})).await else { return };
        let buyer = customer(&mut b, &base, json!({})).await;
        file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
        let q2 = format!("{base}/filings/vat/2026-04-01");
        let q3 = format!("{base}/filings/vat/2026-07-01");
        let row = json!({"adjustments":{},"corrections":[{"period":"2026-01-01","box":"1b",
            "amount":"120000","vat":"6000","note":"Omitted sale"}]});
        let sale = |date| invoice(&buyer, date, json!([line("Work", "S", "100000", "S")]));
        if row_first {
            b.ok("PUT", &q2, Some(row.clone())).await;
        } else {
            let path = mark_late(&mut b, &base, sale("2026-04-21"), "2026-03-10").await;
            b.ok("POST", &format!("{path}/issue"), None).await;
        }
        file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
        if !row_first {
            let r = b.ok("PUT", &q3, Some(row)).await;
            assert_eq!(refs(&r, "correction_needs_voluntary_disclosure"), ["2026-01-01"]);
            b.ok("PUT", &q3, Some(json!({"adjustments":{},"corrections":[]}))).await;
        }
        let path = mark_late(&mut b, &base, sale("2026-07-21"), "2026-03-28").await;
        b.ok("POST", &format!("{path}/issue"), None).await;
        let r = b.ok("GET", &q3, None).await;
        let severity = if row_first { "warning" } else { "info" }; // 11,000 or exactly 10,000
        assert_eq!(check(&r, "late_supplies").unwrap()["severity"], severity);
        assert!(check(&r, "correction_needs_voluntary_disclosure").is_none());
        assert_eq!(vat_box(&r, "1b").1, "5000.00");
        if !row_first {
            let extra = invoice(&buyer, "2026-07-22", json!([line("Work", "S", "1", "S")]));
            let path = mark_late(&mut b, &base, extra, "2026-01-20").await;
            b.ok("POST", &format!("{path}/issue"), None).await;
            let r = b.ok("GET", &q3, None).await;
            assert_eq!(check(&r, "late_supplies").unwrap()["severity"], "warning");
        }
    }
}

#[tokio::test]
async fn a_disclosure_starts_from_the_late_sale_in_a_filed_return() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let sale = invoice(&buyer, "2026-04-21", json!([line("Work", "S", "100000", "S")]));
    let path = mark_late(&mut b, &base, sale, "2026-03-10").await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;

    let row = json!({"box":"1b","amount":"120000","vat":"6000","note":"Another sale"});
    let body = json!({"rows":[row],"reason":"Omitted sale","aware_on":"2026-08-03"});
    let vd = b.ok("POST", &format!("{base}/filings/vat/2026-01-01/disclosures"), Some(body)).await;
    assert_eq!(vd["before"]["corrected_in_returns"], "5000.00");
    let held = &vd["before"]["corrections_in_returns"][0];
    assert_eq!(
        (&held["return_end"], &held["box"], &held["amount"]),
        (&json!("2026-06-30"), &json!("1b"), &json!("100000.00"))
    );
    let path = format!("{base}/disclosures/{}", id(&vd));
    b.ok("POST", &format!("{path}/approve"), None).await;
    let submit = json!({"reference":"VD-1","submitted_on":"2026-08-20"});
    b.ok("POST", &format!("{path}/submit"), Some(submit)).await;
    for d in [&vd, &b.ok("GET", &path, None).await] {
        assert_eq!((&d["route"], &d["difference"]), (&json!("required"), &json!("6000.00")));
        for (side, amount, tax) in [("before", "100000.00", "5000.00"), ("after", "220000.00", "11000.00")] {
            let r = d[side]["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "1b").unwrap();
            assert_eq!((&r["amount"], &r["vat"], &d[side]["payable"]), (&json!(amount), &json!(tax), &json!(tax)));
        }
    }
    let account = b.ok("GET", &format!("{base}/tax-account"), None).await;
    let owed = account["obligations"].as_array().unwrap().iter().find(|o| o["disclosure_id"] == vd["id"]).unwrap();
    assert_eq!(owed["assessed"], "6000.00");
    // A further error starts from the restated figures.
    let third = json!({"period":"2026-01-01","box":"1b","amount":"140000","vat":"7000","note":"Third sale"});
    let r = b
        .ok("PUT", &format!("{base}/filings/vat/2026-07-01"), Some(json!({"adjustments":{},"corrections":[third]})))
        .await;
    assert!(check(&r, "correction_needs_voluntary_disclosure").is_none(), "{r}");
}

/// Two sales of March, 220,000 + 11,000 together, billed in April: the first quarter's return is disclosed for them and
/// another mistake of 10,000 + 500 in one row. The second's holds the invoices and takes them off again by a row with a
/// minus: nothing is declared twice, a slip of 100 fits in it, and another disclosure starts from the disclosed 11,500. A
/// further sale at the same price counts. The same of sales online to another emirate.
#[tokio::test]
async fn late_sales_a_disclosure_restated_are_taken_off_by_a_row() {
    for online in [false, true] {
        let Some((_, mut b, base)) = setup(json!({})).await else { return };
        if online {
            ecommerce(&mut b, &base).await;
        }
        let of_box = |amount: &str, vat: &str| {
            let mut row = json!({"box":"1b","amount":amount,"vat":vat,"note":"Omitted sale"});
            if online {
                row["box"] = json!("1c");
                row["online"] = json!(true);
            }
            row
        };
        let of_return = |amount: &str, vat: &str| {
            let mut row = of_box(amount, vat);
            row["period"] = json!("2026-01-01");
            row
        };
        let buyer = customer(&mut b, &base, json!({})).await;
        file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
        let bill = async |b: &mut Browser, net: &str, on: &str| {
            let mut sale = invoice(&buyer, on, json!([line("Work", "S", net, "S")]));
            if online {
                sale["transaction_flags"] = json!("00000010");
                sale["delivery"] =
                    json!({"address":{"country":"AE","emirate":"SHJ","city":"Sharjah","street":"Al Wahda"}});
            }
            let path = mark_late(b, &base, sale, "2026-03-10").await;
            b.ok("POST", &format!("{path}/issue"), None).await;
        };
        bill(&mut b, "100000", "2026-04-21").await;
        bill(&mut b, "120000", "2026-04-21").await;
        let disclosures = format!("{base}/filings/vat/2026-01-01/disclosures");
        let body = |row: Value| json!({"rows":[row],"reason":"Omitted sale","aware_on":"2026-04-21"});
        let vd = b.ok("POST", &disclosures, Some(body(of_box("230000", "11500")))).await;
        let vd = format!("{base}/disclosures/{}", id(&vd));
        b.ok("POST", &format!("{vd}/approve"), None).await;
        // Taken off before the disclosure is submitted: the return says that it is missing, and does not stop it.
        let q2 = format!("{base}/filings/vat/2026-04-01");
        let off = json!({"adjustments":{},"corrections":[of_return("-220000", "-11000"), of_return("2000", "100")]});
        let r = b.ok("PUT", &q2, Some(off)).await;
        assert_eq!(check(&r, "late_supplies").unwrap()["severity"], "warning", "{r}");
        let submit = json!({"reference":"VD-1","submitted_on":"2026-04-28"});
        let (status, refused) = b.call("POST", &format!("{vd}/submit"), Some(submit.clone())).await;
        assert_eq!((status, &refused["error"]), (StatusCode::CONFLICT, &json!("already_corrected")), "the slip");
        let off = |rows: Value| json!({"adjustments":{},"corrections":rows});
        b.ok("PUT", &q2, Some(off(json!([of_return("-220000", "-11000")])))).await;
        b.ok("POST", &format!("{vd}/submit"), Some(submit)).await;
        // Disclosed and not taken off: declared twice.
        for (rows, severity) in [
            (json!([]), "warning"),
            (json!([of_return("2000", "100")]), "warning"),
            (json!([of_return("-220000", "-11000"), of_return("2000", "100")]), "info"),
        ] {
            let r = b.ok("PUT", &q2, Some(off(rows))).await;
            assert_eq!(check(&r, "late_supplies").unwrap()["severity"], severity, "{r}");
        }
        let r = b.ok("GET", &q2, None).await;
        let figures = ("2000.00".into(), "100.00".into(), "0.00".into());
        assert_eq!(vat_box(&r, if online { "1c" } else { "1b" }), figures);
        file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
        let next = b.ok("POST", &disclosures, Some(body(of_box("1000", "50")))).await;
        for (side, tax) in [("before", "11600.00"), ("after", "11650.00")] {
            assert_eq!(next[side]["payable"], tax, "{next}");
        }
        assert_eq!(next["before"]["corrected_in_returns"], "100.00");
        // Billed in July, at the price of one disclosed: that is another sale, 6,000 of tax the next return corrects.
        bill(&mut b, "120000", "2026-07-21").await;
        file_vat(&mut b, &base, "2026-07-01", "2026-10-20").await;
        let next = b.ok("GET", &format!("{base}/disclosures/{}", id(&next)), None).await;
        assert_eq!(next["before"]["payable"], "17600.00", "{next}");
    }
}

/// The second quarter is approved empty and filed as approved; a sale of the first, billed in between, is in neither: its
/// disclosure starts from nothing.
#[tokio::test]
async fn a_late_sale_billed_after_the_approval_is_not_in_the_filed_return() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let q2 = format!("{base}/filings/vat/2026-04-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q2}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{q2}/approve"), None).await;
    let sale = invoice(&buyer, "2026-04-30", json!([line("Work", "S", "220000", "S")]));
    let path = mark_late(&mut b, &base, sale, "2026-03-10").await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let filed = json!({"reference":"FTA-2","filed_at":"2026-07-20","paid_at":"2026-07-20","accept_changes":true});
    b.ok("POST", &format!("{q2}/mark-filed"), Some(filed)).await;
    let row = json!({"box":"1b","amount":"220000","vat":"11000","note":"Omitted sale"});
    let body = json!({"rows":[row],"reason":"Omitted sale","aware_on":"2026-07-21"});
    let vd = b.ok("POST", &format!("{base}/filings/vat/2026-01-01/disclosures"), Some(body)).await;
    assert_eq!((&vd["before"]["payable"], &vd["after"]["payable"]), (&json!("0.00"), &json!("11000.00")), "{vd}");
}

#[tokio::test]
async fn late_exempt_rent_warns_of_a_disclosure_without_a_tax_difference() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let mut rent = line("Residential rent", "S", "50000", "E");
    rent["exemption_code"] = json!("DL8.46.2");
    let path = mark_late(&mut b, &base, invoice(&buyer, "2026-04-21", json!([rent])), "2026-03-28").await;
    let sale = b.ok("POST", &format!("{path}/issue"), None).await;
    let r = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&r, "5").0, "50000.00");
    assert_eq!(refs(&r, "late_supplies"), [id(&sale)]);
    assert_eq!(check(&r, "late_supplies").unwrap()["severity"], "warning");
    assert!(check(&r, "correction_no_tax_difference").is_none());
}

#[tokio::test]
async fn every_copy_states_the_day_of_the_late_supply() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let work = invoice(&buyer, "2026-07-21", json!([line("Work", "S", "700", "S")]));
    let mut path = mark_late(&mut b, &base, work, "2026-06-28").await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    for _ in 0..2 {
        let pair = b.ok("POST", &format!("{path}/reissue"), Some(json!({}))).await;
        assert_eq!(pair["draft"]["supply_dropped"], "2026-06-28");
        path = format!("{base}/invoices/{}", id(&pair["draft"]));
        let copy = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!(copy["supply_dropped"], "2026-06-28");
        assert!(copy["supply_date"].is_null());
        let (_, xml) = b.call("GET", &format!("{path}/xml"), None).await;
        assert!(xml.as_str().unwrap().contains("<cbc:TaxPointDate>2026-06-28</cbc:TaxPointDate>"), "{xml}");
    }
    let r = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(refs(&r, "late_supplies").len(), 1);
    assert_eq!(vat_box(&r, "1b").1, "35.00");
}

#[tokio::test]
async fn a_late_margin_sale_counts_the_vat_in_box_one() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let car = id(&b.ok("POST", &format!("{base}/expenses"), Some(margin_purchase("Used car", "100000"))).await);
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let mut sale = margin_sale(&buyer, "331000", json!([car]));
    sale["issue_date"] = json!("2026-04-21");
    let path = mark_late(&mut b, &base, sale, "2026-03-28").await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let r = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&r, "1b").1, "11000.00");
    assert_eq!(check(&r, "late_supplies").unwrap()["severity"], "warning");
}

#[tokio::test]
async fn reverse_charge_evidence_for_a_late_invoice_predates_delivery() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({"trn_verified_on":"2026-07-10"})).await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let mut scrap = line("Copper scrap", "G", "100000", "AE");
    scrap["rc_goods_type"] = json!("DL8.48.8.3");
    scrap["hs_code"] = json!("740400");
    scrap["gtin"] = json!("04012345123456");
    let mut sale = invoice(&buyer, "2026-07-21", json!([scrap]));
    sale["rc_declared_on"] = json!("2026-07-10");
    let path = mark_late(&mut b, &base, sale.clone(), "2026-06-28").await;
    let res = b.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(res.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", res.1);
    assert_eq!(field(&res, "lines.0.tax_category").as_deref(), Some("rc_conditions_unmet"));
    assert_eq!(field(&res, "customer.trn_verified_on").as_deref(), Some("required"));

    let customer = format!("{base}/customers/{buyer}");
    let mut c = b.ok("GET", &customer, None).await;
    c["trn_verified_on"] = json!("2026-06-27");
    b.ok("PUT", &customer, Some(c)).await;
    sale["rc_declared_on"] = json!("2026-06-27");
    let valid = mark_late(&mut b, &base, sale, "2026-06-28").await;
    b.ok("POST", &format!("{valid}/issue"), None).await;
    let settings = format!("{base}/tax-settings");
    let mut policy = b.ok("GET", &settings, None).await;
    policy["rc_declarations"] = json!("warn");
    b.ok("PUT", &settings, Some(policy)).await;
    let warned = b.ok("POST", &format!("{path}/issue"), None).await;
    let r = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(refs(&r, "domestic_reverse_charge_conditions"), [id(&warned)]);
}

#[tokio::test]
async fn a_credit_note_cannot_predate_a_second_invoice() {
    let Some((_, mut b, base)) = setup(json!({})).await else { return };
    let buyer = customer(&mut b, &base, json!({})).await;
    let sale = |date| invoice(&buyer, date, json!([line("Work", "S", "100", "S")]));
    let first = id(&issued(&mut b, &base, sale("2026-03-10")).await);
    let second = id(&issued(&mut b, &base, sale("2026-04-02")).await);
    let mut note = b.ok("POST", &format!("{base}/invoices/{first}/credit-note"), None).await;
    let path = format!("{base}/invoices/{}", id(&note));
    note["issue_date"] = json!("2026-03-31");
    note["credit_note"]["references"] = json!([{"invoice_id":second,"issue_date":"2026-03-10"}]);
    note["lines"][0]["unit_price"] = json!("200");
    let mut saved = b.ok("PUT", &path, Some(note)).await;
    let res = b.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(res.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", res.1);
    assert_eq!(field(&res, "issue_date").as_deref(), Some("before_original"));
    saved["issue_date"] = json!("2026-04-02");
    b.ok("PUT", &path, Some(saved)).await;
    let credit = b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(credit["credit_note"]["references"][0]["issue_date"], "2026-04-02");
}
