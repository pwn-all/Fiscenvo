//! FTA Tax Accounting Software checklist (docs/fta/checklist.md): closing the books (2.22) across every
//! module, fixed assets and payroll in a closed period, duplicate purchases (2.17) entered by hand, imported
//! and restored, stale edits (2.20), the sealed VAT return files (RD 3.1, section 5), and the RD crosswalk's D6
//! (the period of credit notes) and D2 (box 1 by emirate).
//! `DATABASE_URL_TEST=postgres://… cargo test --test fta_gaps`.
mod common;

use axum::Router;
use axum::http::StatusCode;
use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

async fn setup(vat_registered: bool) -> Option<(Router, Browser, String, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha Owner", &format!("owner-{run}@falcon.ae"), PW).await;
    let mut profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": vat_registered, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    if vat_registered {
        profile["trn"] = json!("100123456700003");
    }
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    Some((app, owner, base, run))
}

fn expense(date: &str, supplier: &str, trn: Option<&str>, number: Option<&str>) -> Value {
    json!({ "date": date, "supplier_name": supplier, "supplier_trn": trn, "supplier_country": "AE", "document_number": number,
            "description": "Office supplies", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5",
            "treatment": "standard", "recoverable_percent": "100" })
}

fn code((status, body): (StatusCode, Value)) -> (StatusCode, Option<String>) {
    (status, body["error"].as_str().map(str::to_string))
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn closing_rechecks_purchases_that_commit_while_it_waits() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let e = b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(expense("2026-03-20", "Oasis", Some("100111222333003"), Some("INV-1"))),
        )
        .await;
    let close = format!("{base}/close/2026-03-31");
    assert_eq!(b.ok("GET", &close, None).await["ready"], true);
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    // An edit holds the company's normal writer lock and puts the bill back up for approval.
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM companies WHERE id=$1::uuid FOR KEY SHARE")
        .bind(&base["/api/companies/".len()..])
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE expenses SET approval='pending' WHERE id=$1::uuid")
        .bind(id(&e))
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut tab = b.clone();
    let path = format!("{close}/close");
    let signing = tokio::spawn(async move { tab.call("POST", &path, Some(json!({}))).await });
    common::wait_behind(&db, holder, 1).await;
    tx.commit().await.unwrap();
    assert_eq!(code(signing.await.unwrap()), (StatusCode::CONFLICT, Some("close_checks_failed".into())));
    let after = b.ok("GET", &close, None).await;
    assert_eq!(after["closed"], false);
    assert!(after["signed"].is_null());
}

async fn outstanding_returns(b: &mut Browser, base: &str, end: &str) -> u64 {
    let report = b.ok("GET", &format!("{base}/close/{end}"), None).await;
    let check = report["checks"].as_array().unwrap().iter().find(|c| c["key"] == "returns_not_filed").unwrap();
    assert_eq!(check["blocking"], false);
    check["count"].as_u64().unwrap()
}

#[tokio::test]
async fn closing_counts_unstarted_excise_months_only_once() {
    let Some((_, mut b, base, _)) = setup(false).await else { return };
    b.ok(
        "PUT",
        &format!("{base}/excise/settings"),
        Some(json!({
            "registered":true, "trn":"100234567800003", "registered_from":"2026-01-19", "activities":["importer"]
        })),
    )
    .await;
    assert_eq!(outstanding_returns(&mut b, &base, "2026-01-30").await, 0);
    assert_eq!(outstanding_returns(&mut b, &base, "2026-01-31").await, 1);
    let jan = format!("{base}/filings/excise/2026-01-01");
    for item in fiscenvo::excise::CHECKLIST {
        b.ok("POST", &format!("{jan}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{jan}/approve"), None).await;
    assert_eq!(outstanding_returns(&mut b, &base, "2026-02-28").await, 2);
    b.ok("POST", &format!("{jan}/mark-filed"), Some(json!({ "reference": "EX-1", "filed_at": "2026-02-12" }))).await;
    assert_eq!(outstanding_returns(&mut b, &base, "2026-01-31").await, 0);
    assert_eq!(outstanding_returns(&mut b, &base, "2026-03-31").await, 2);
}

#[tokio::test]
async fn closing_counts_vat_between_registration_and_the_final_day() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({
            "vat_period_months":3, "vat_first_period_start":"2026-05-17", "vat_first_period_end":"2026-06-30",
            "vat_final_period_end":"2026-07-21", "ct_year_end_month":12
        })),
    )
    .await;
    for (end, expected) in [
        ("2026-03-31", 0),
        ("2026-06-29", 0),
        ("2026-06-30", 1),
        ("2026-07-20", 1),
        ("2026-07-21", 2),
        ("2026-12-31", 2),
    ] {
        assert_eq!(outstanding_returns(&mut b, &base, end).await, expected, "{end}");
    }
    file_vat(&mut b, &base, "2026-05-17", "2026-07-11").await;
    assert_eq!(outstanding_returns(&mut b, &base, "2026-12-31").await, 1);
}

#[tokio::test]
async fn closing_the_books_locks_every_module() {
    let Some((app, mut owner, base, run)) = setup(true).await else { return };
    let (l, bank) = (format!("{base}/ledger"), format!("{base}/bank"));
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let invoice = |date: &str| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1",
                "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })
    };
    // Before closing: records on both sides of the close date, all in the open first VAT quarter.
    let issued = id(&owner.ok("POST", &format!("{base}/invoices"), Some(invoice("2026-03-05"))).await);
    owner.ok("POST", &format!("{base}/invoices/{issued}/issue"), None).await;
    let draft = id(&owner.ok("POST", &format!("{base}/invoices"), Some(invoice("2026-02-10"))).await);
    let feb = id(&owner
        .ok("POST", &format!("{base}/expenses"), Some(expense("2026-02-12", "Office Mart", None, None)))
        .await);
    let march =
        owner.ok("POST", &format!("{base}/expenses"), Some(expense("2026-03-10", "Office Mart", None, None))).await;
    let account = owner
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })))
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               15/02/2026;PARKING;F1;100.00;;900.00\n";
    owner
        .ok(
            "POST",
            &format!("{bank}/accounts/{}/import", id(&account)),
            Some(json!({ "content": csv, "filename": "s" })),
        )
        .await;
    let lines = owner.ok("GET", &format!("{bank}/transactions"), None).await;
    let line = id(lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "F1").unwrap());
    let paper = owner
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper", "item_type": "G", "unit_code": "H87", "price": "10", "hs_code": "480256", "track_stock": true })),
        )
        .await;
    let van =
        json!({ "name": "Van", "acquired": "2026-01-15", "cost": "60000", "residual": "0", "useful_life_months": 60 });
    let van_id = id(&owner.ok("POST", &format!("{l}/fixed-assets"), Some(van.clone())).await);
    owner
        .ok(
            "PUT",
            &format!("{base}/payroll/settings"),
            Some(json!({ "employer_id": "1234567", "routing_code": "803320101" })),
        )
        .await;
    owner
        .ok(
            "POST",
            &format!("{base}/employees"),
            Some(json!({ "name": "Omar Saleh", "person_id": "12345678", "nationality": "EG", "joining_date": "2025-01-01",
                         "routing_code": "803320101", "iban": "AE070331234567890123456", "basic": "6000", "housing": "0",
                         "transport": "0", "other_allowances": "0" })),
        )
        .await;

    // Close the books up to 28 February: inside the first VAT quarter, whose return is not filed.
    let settings = format!("{l}/settings");
    let (status, err) = owner.call("PUT", &settings, Some(json!({ "books_closed_until": "2099-12-31" }))).await;
    assert_eq!(
        (status, err["fields"]["books_closed_until"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let closed = owner.ok("PUT", &settings, Some(json!({ "books_closed_until": "2026-02-28" }))).await;
    assert_eq!(
        (closed["books_closed_until"].as_str(), closed["basis"].as_str()),
        (Some("2026-02-28"), Some("accrual"))
    );

    let want = (StatusCode::CONFLICT, Some("period_locked".to_string()));
    let refused = async |b: &mut Browser, method: &str, path: String, body: Option<Value>| {
        assert_eq!(code(b.call(method, &path, body).await), want, "{method} {path}");
    };
    // Purchases: new, moved into the closed month, deleted.
    refused(&mut owner, "POST", format!("{base}/expenses"), Some(expense("2026-02-20", "Office Mart", None, None)))
        .await;
    let mut moved = march.clone();
    moved["date"] = json!("2026-02-20");
    refused(&mut owner, "PUT", format!("{base}/expenses/{}", id(&march)), Some(moved)).await;
    refused(&mut owner, "DELETE", format!("{base}/expenses/{feb}"), None).await;
    // Imports.
    let rows = json!({ "rows": [expense("2026-02-20", "Paper Co", None, Some("P-1"))] });
    let report = owner.ok("POST", &format!("{base}/import/expenses"), Some(rows)).await;
    assert_eq!(report["errors"][0]["fields"]["date"], "period_locked", "{report}");
    // Sales and payments.
    refused(&mut owner, "POST", format!("{base}/invoices/{draft}/issue"), None).await;
    let pay = json!({ "date": "2026-02-20", "amount": "100", "method": "30" });
    refused(&mut owner, "POST", format!("{base}/invoices/{issued}/payments"), Some(pay)).await;
    // Journals, bank reconciliation, stock.
    let journal = json!({ "date": "2026-02-27", "memo": "Accrual", "lines": [{ "account": "6900", "debit": "100" }, { "account": "2500", "credit": "100" }] });
    refused(&mut owner, "POST", format!("{l}/journals"), Some(journal)).await;
    refused(&mut owner, "POST", format!("{bank}/transactions/{line}/categorise"), Some(json!({ "account": "6600" })))
        .await;
    let receipt = json!({ "kind": "receipt", "date": "2026-02-15", "quantity": "5", "unit_cost": "2" });
    refused(&mut owner, "POST", format!("{base}/items/{}/movements", id(&paper)), Some(receipt)).await;
    // Fixed assets: an acquisition, and a cost change that would rewrite January's depreciation.
    let mut bought = van.clone();
    bought["acquired"] = json!("2026-02-01");
    refused(&mut owner, "POST", format!("{l}/fixed-assets"), Some(bought)).await;
    let mut dearer = van.clone();
    dearer["cost"] = json!("66000");
    refused(&mut owner, "PUT", format!("{l}/fixed-assets/{van_id}"), Some(dearer)).await;
    // Payroll: a run for the closed month, and a payment dated in it.
    refused(&mut owner, "POST", format!("{base}/payroll/runs"), Some(json!({ "month": "2026-02" }))).await;
    let pay_run = id(&owner.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-03" }))).await);
    owner.approve_payroll(&format!("{base}/payroll/runs/{pay_run}")).await;
    let paid = format!("{base}/payroll/runs/{pay_run}/paid");
    refused(&mut owner, "POST", paid.clone(), Some(json!({ "date": "2026-02-27" }))).await;

    // After the close date, in the same open VAT quarter, work goes on.
    owner.ok("POST", &format!("{base}/expenses"), Some(expense("2026-03-01", "Office Mart", None, None))).await;
    owner.ok("POST", &paid, Some(json!({ "date": "2026-03-31" }))).await;
    let mut sold = van.clone();
    sold["disposed"] = json!("2026-03-15");
    // A write-off: a sale with a price is an invoice line (RD D1).
    sold["proceeds"] = json!("0");
    owner.ok("PUT", &format!("{l}/fixed-assets/{van_id}"), Some(sold)).await;
    let (status, file) = owner.call("GET", &format!("{base}/filings/vat/2026-01-01/export?format=xlsx"), None).await;
    let text = file.as_str().unwrap_or_default();
    assert_eq!(status, StatusCode::OK);
    for want in ["VAT Return (VAT 201)", "TRN 100123456700003", "Fiscenvo ", "Standard rated supplies in Dubai"] {
        assert!(text.contains(want), "{want} in the XLSX");
    }

    // Reopening: only the owner, only with a reason, kept in the history and the audit log.
    let invite = owner
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("admin-{run}@falcon.ae"), "role": "admin" })),
        )
        .await;
    let mut admin = Browser::new(&app);
    admin.register("Sara Admin", &format!("admin-{run}@falcon.ae"), PW).await;
    admin.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    admin.ok("PUT", &settings, Some(json!({ "books_closed_until": "2026-03-01" }))).await; // closing further is an admin's
    let back = json!({ "books_closed_until": "2026-02-28", "reason": "Supplier invoice found late" });
    assert_eq!(admin.call("PUT", &settings, Some(back.clone())).await.0, StatusCode::FORBIDDEN);
    let (status, err) = owner.call("PUT", &settings, Some(json!({ "books_closed_until": "2026-02-28" }))).await;
    assert_eq!((status, err["fields"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    assert_eq!(owner.ok("PUT", &settings, Some(back)).await["books_closed_until"], "2026-02-28");
    let all = json!({ "books_closed_until": null, "reason": "Year-end audit adjustments" });
    assert_eq!(owner.ok("PUT", &settings, Some(all)).await["books_closed_until"], Value::Null);
    owner.ok("DELETE", &format!("{base}/expenses/{feb}"), None).await;
    let history = owner.ok("GET", &format!("{base}/history/ledger_settings/{}", &base[15..]), None).await;
    let reasons: Vec<&str> = history
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["changes"].as_array().unwrap())
        .filter(|c| c["field"] == "reason")
        .filter_map(|c| c["new"].as_str())
        .collect();
    assert_eq!(reasons, ["Year-end audit adjustments", "Supplier invoice found late"], "{history}");
    let audit = owner.ok("GET", &format!("{base}/audit"), None).await;
    let reopened = audit.as_array().unwrap().iter().filter(|a| a["action"] == "ledger.books_reopened").count();
    assert_eq!(reopened, 2);

    // A company that is not registered for VAT closes its books the same way.
    let Some((_, mut small, sbase, _)) = setup(false).await else { return };
    small.ok("PUT", &format!("{sbase}/ledger/settings"), Some(json!({ "books_closed_until": "2026-06-30" }))).await;
    let mut cash = expense("2026-06-15", "Office Mart", None, None);
    cash["treatment"] = json!("out_of_scope");
    cash["vat_amount"] = json!("0");
    assert_eq!(code(small.call("POST", &format!("{sbase}/expenses"), Some(cash.clone())).await), want);
    cash["date"] = json!("2026-07-01");
    small.ok("POST", &format!("{sbase}/expenses"), Some(cash)).await;
}

#[tokio::test]
async fn closing_the_books_and_writes_do_not_interleave() {
    let Some((_, mut owner, base, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let cid = base["/api/companies/".len()..].to_string();
    let settings = format!("{base}/ledger/settings");
    // The basis and the close date are saved together or not at all.
    let both = json!({ "basis": "cash", "books_closed_until": "2099-12-31" });
    assert_eq!(owner.call("PUT", &settings, Some(both)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(owner.ok("GET", &settings, None).await["basis"], "accrual");

    // The books are closed (as `close_books` does) while a purchase, a deletion and a restore from the trash
    // are between their period-lock checks and their writes.
    let url = format!("{base}/expenses");
    let kept = id(&owner.ok("POST", &url, Some(expense("2026-02-20", "Office Mart", None, None))).await);
    let binned = id(&owner.ok("POST", &url, Some(expense("2026-02-21", "Office Mart", None, None))).await);
    owner.ok("DELETE", &format!("{url}/{binned}"), None).await;
    let mut close = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR UPDATE")
        .bind(&cid)
        .execute(&mut *close)
        .await
        .unwrap();
    sqlx::query("UPDATE companies SET books_closed_until = '2026-02-28' WHERE id = $1::uuid")
        .bind(&cid)
        .execute(&mut *close)
        .await
        .unwrap();
    let writes = [
        ("POST", url.clone(), Some(expense("2026-02-20", "Office Mart", None, None))),
        ("DELETE", format!("{url}/{kept}"), None),
        ("POST", format!("{base}/trash/expense/{binned}/restore"), None),
    ]
    .map(|(method, path, body)| {
        let mut tab = owner.clone();
        tokio::spawn(async move { tab.call(method, &path, body).await })
    });
    common::wait_blocked(&db, 3, "FOR KEY SHARE").await;
    close.commit().await.unwrap();
    for write in writes {
        assert_eq!(code(write.await.unwrap()), (StatusCode::CONFLICT, Some("conflict".to_string())));
    }
    let list = owner.ok("GET", &url, None).await;
    let ids: Vec<String> = list.as_array().unwrap().iter().map(id).collect();
    assert_eq!(ids, [kept], "nothing was booked into, voided in or restored to the closed month");

    // Two admins close the books at once: one does, the other is told to reload (not a deadlock).
    let mut held = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR UPDATE").bind(&cid).execute(&mut *held).await.unwrap();
    let closes = [owner.clone(), owner.clone()].map(|mut tab| {
        let settings = settings.clone();
        tokio::spawn(async move {
            tab.call("PUT", &settings, Some(json!({ "books_closed_until": "2026-03-31" }))).await.0.as_u16()
        })
    });
    common::wait_blocked(&db, 2, "books_closed_until FROM companies").await;
    held.commit().await.unwrap();
    let mut got = Vec::new();
    for close in closes {
        got.push(close.await.unwrap());
    }
    got.sort();
    assert_eq!(got, [200, 409]);
}

#[tokio::test]
async fn claim_duplicates_need_confirmation_for_each_receipt() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let purchases = format!("{base}/expenses");
    let claims = format!("{base}/claims");
    let trn = "100111222333003";
    b.ok("POST", &purchases, Some(expense("2026-03-01", "DEWA", Some(trn), Some("D-1")))).await;
    let claim = b.ok("POST", &claims, Some(json!({}))).await;
    let path = format!("{claims}/{}", id(&claim));
    for n in ["D-2", "d-2", " d-1 "] {
        let receipt = json!({ "date": "2026-03-01", "supplier_name": "Dubai Electricity", "supplier_trn": trn,
            "document_number": n, "amount": "105", "vat_amount": "5", "vat_document": "full", "category": "office" });
        b.ok("POST", &format!("{path}/receipts"), Some(receipt)).await;
    }
    let c = b.ok("POST", &format!("{path}/submit"), None).await;
    let approve = format!("{path}/approve");
    let seen = &c["updated_at"];
    let (status, err) = b.call("POST", &approve, Some(json!({ "updated_at": seen }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")));
    let ids = &err["duplicates"];
    assert_eq!(ids.as_array().unwrap().len(), 2);
    assert!(ids.as_array().unwrap().contains(&c["receipts"][2]["id"]));
    assert_eq!(b.ok("GET", &purchases, None).await.as_array().unwrap().len(), 1);
    let partial = json!({ "updated_at": seen, "allow_duplicates": [ids[0]] });
    assert_eq!(b.call("POST", &approve, Some(partial)).await.0, StatusCode::CONFLICT);
    let done = b.ok("POST", &approve, Some(json!({ "updated_at": seen, "allow_duplicates": ids }))).await;
    assert_eq!(done["status"], "approved");
    assert_eq!(b.ok("GET", &purchases, None).await.as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn bank_purchases_need_duplicate_confirmation() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let accounts = format!("{base}/bank/accounts");
    let account = b.ok("POST", &accounts, Some(json!({ "name": "Main" }))).await;
    let entries = format!("{accounts}/{}/entries", id(&account));
    let purchases = format!("{base}/expenses");
    let mut bill = expense("2026-03-01", "DEWA", Some("100111222333003"), Some("D-1"));
    b.ok("POST", &purchases, Some(bill.clone())).await;
    let line = json!({ "date": "2026-03-01", "amount": "-105", "description": "Power" });
    let t = b.ok("POST", &entries, Some(line.clone())).await;
    let to_expense = format!("{base}/bank/transactions/{}/expense", id(&t));
    let dup = (StatusCode::CONFLICT, Some("duplicate".to_owned()));
    assert_eq!(code(b.call("POST", &to_expense, Some(bill.clone())).await), dup);
    let mut entry = line;
    entry["expense"] = bill.clone();
    assert_eq!(code(b.call("POST", &entries, Some(entry.clone())).await), dup);
    assert_eq!(b.ok("GET", &purchases, None).await.as_array().unwrap().len(), 1);
    bill["allow_duplicate"] = json!(true);
    b.ok("POST", &to_expense, Some(bill.clone())).await;
    entry["expense"] = bill;
    b.ok("POST", &entries, Some(entry)).await;
    assert_eq!(b.ok("GET", &purchases, None).await.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn restoring_a_purchase_checks_its_document_again() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let url = format!("{base}/expenses");
    let doc = expense("2026-03-01", "DEWA", Some("100111222333003"), Some("D-1"));
    let first = id(&b.ok("POST", &url, Some(doc.clone())).await);
    b.ok("DELETE", &format!("{url}/{first}"), None).await;
    b.ok("POST", &url, Some(doc)).await;
    let restore = format!("{base}/trash/expense/{first}/restore");
    assert_eq!(code(b.call("POST", &restore, None).await), (StatusCode::CONFLICT, Some("duplicate".into())));
    assert_eq!(b.ok("GET", &url, None).await.as_array().unwrap().len(), 1);
    b.ok("POST", &restore, Some(json!({ "allow_duplicate": true }))).await;
    assert_eq!(b.ok("GET", &url, None).await.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn duplicate_purchases_need_a_confirmation() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let url = format!("{base}/expenses");
    let trn = Some("100111222333003");
    b.ok("POST", &url, Some(expense("2026-03-01", "DEWA", trn, Some("INV-77")))).await;
    let dup = (StatusCode::CONFLICT, Some("duplicate".to_string()));
    // Same supplier TRN and number, whatever the case, spaces, name or date (a later year too).
    assert_eq!(
        code(b.call("POST", &url, Some(expense("2025-06-01", "Dubai Electricity", trn, Some(" inv-77 ")))).await),
        dup
    );
    // Without a TRN on one side, the supplier's name decides.
    assert_eq!(code(b.call("POST", &url, Some(expense("2026-03-02", "dewa", None, Some("INV-77")))).await), dup);
    // Another supplier, or no number at all, is no duplicate.
    b.ok("POST", &url, Some(expense("2026-03-01", "Etisalat", Some("100222333444003"), Some("INV-77")))).await;
    b.ok("POST", &url, Some(expense("2026-03-01", "DEWA", trn, None))).await;
    b.ok("POST", &url, Some(expense("2026-03-01", "DEWA", trn, None))).await;
    // Two saves of one document at the same moment: one is recorded, the other is a duplicate.
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("expense_documents:{}", &base["/api/companies/".len()..]))
        .execute(&mut *hold)
        .await
        .unwrap();
    let saves = [b.clone(), b.clone()].map(|mut tab| {
        let url = url.clone();
        tokio::spawn(
            async move { tab.call("POST", &url, Some(expense("2026-03-01", "DEWA", trn, Some("INV-90")))).await.0 },
        )
    });
    common::wait_blocked(&db, 2, "pg_advisory_xact_lock").await;
    hold.commit().await.unwrap();
    let mut got = Vec::new();
    for save in saves {
        got.push(save.await.unwrap().as_u16());
    }
    got.sort();
    assert_eq!(got, [201, 409]);
    // With two connections in all: one save at a time has its turn, and the other holds nothing while it waits.
    let url_db = std::env::var("DATABASE_URL_TEST").unwrap();
    let pool = fiscenvo::db::connect_with(&url_db, 2).await.unwrap();
    let mut narrow = b.clone();
    narrow.app = app(AppState::new(pool, test_config(url_db)));
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("expense_documents:{}", &base["/api/companies/".len()..]))
        .execute(&mut *hold)
        .await
        .unwrap();
    let saves = ["INV-91", "INV-92"].map(|number| {
        let (mut tab, url) = (narrow.clone(), url.clone());
        tokio::spawn(
            async move { tab.call("POST", &url, Some(expense("2026-03-01", "DEWA", trn, Some(number)))).await.0 },
        )
    });
    common::wait_blocked(&db, 1, "pg_advisory_xact_lock").await;
    hold.commit().await.unwrap();
    for save in saves {
        assert_eq!(save.await.unwrap(), StatusCode::CREATED);
    }
    // A confirmed duplicate (the supplier restarted its numbering) is recorded.
    let mut again = expense("2025-06-01", "DEWA", trn, Some("INV-77"));
    again["allow_duplicate"] = json!(true);
    let confirmed = b.ok("POST", &url, Some(again)).await;
    assert!(confirmed.get("allow_duplicate").is_none(), "not stored");
    // Editing other fields of it needs no new confirmation; renumbering another purchase onto it does.
    let mut edit = confirmed.clone();
    edit["description"] = json!("Electricity, June 2025");
    b.ok("PUT", &format!("{url}/{}", id(&confirmed)), Some(edit)).await;
    let other = b.ok("POST", &url, Some(expense("2026-03-05", "DEWA", trn, Some("INV-78")))).await;
    let mut renumbered = other.clone();
    renumbered["document_number"] = json!("INV-77");
    assert_eq!(code(b.call("PUT", &format!("{url}/{}", id(&other)), Some(renumbered)).await), dup);
    // A purchase in the trash no longer counts.
    b.ok("DELETE", &format!("{url}/{}", id(&other)), None).await;
    b.ok("POST", &url, Some(expense("2026-03-05", "DEWA", trn, Some("INV-78")))).await;
}

#[tokio::test]
async fn stale_edits_are_refused() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let check = async |b: &mut Browser, path: String, first: Value, field: &str, conflict: &str| {
        let mut mine = first.clone();
        mine[field] = json!("Changed by me");
        let saved = b.ok("PUT", &path, Some(mine.clone())).await;
        // A second edit started from the same version would undo the first.
        let mut theirs = first.clone();
        theirs[field] = json!("Changed by someone else");
        assert_eq!(
            code(b.call("PUT", &path, Some(theirs.clone())).await),
            (StatusCode::CONFLICT, Some(conflict.into()))
        );
        // From the saved version it goes through; without a version the last write wins (API scripts).
        theirs["updated_at"] = saved["updated_at"].clone();
        b.ok("PUT", &path, Some(theirs.clone())).await;
        theirs.as_object_mut().unwrap().remove("updated_at");
        b.ok("PUT", &path, Some(theirs.clone())).await;
        theirs["updated_at"] = json!("yesterday");
        let (status, err) = b.call("PUT", &path, Some(theirs)).await;
        assert_eq!((status, err["fields"]["updated_at"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    };
    let e = b.ok("POST", &format!("{base}/expenses"), Some(expense("2026-03-01", "DEWA", None, None))).await;
    check(&mut b, format!("{base}/expenses/{}", id(&e)), e, "description", "expense_changed").await;
    let c = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    check(&mut b, format!("{base}/customers/{}", id(&c)), c, "name", "customer_changed").await;
    let i = b
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Freight", "item_type": "S", "unit_code": "C62", "price": "900" })),
        )
        .await;
    check(&mut b, format!("{base}/items/{}", id(&i)), i, "name", "item_changed").await;
}

/// Closed books hold every date a document posts on, not only its own: an invoice's service period, a credit
/// note (its revenue is of its own date, not of the invoice's period), a purchase's payment and service period.
#[tokio::test]
async fn every_posting_date_respects_closed_books() {
    let Some((_, mut owner, base, _)) = setup(true).await else { return };
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let invoice = |date: &str, period: (&str, &str)| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "period_start": period.0, "period_end": period.1,
                "lines": [{ "description": "Support", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "9000",
                            "tax_category": "S" }] })
    };
    let quarter = id(&owner
        .ok("POST", &format!("{base}/invoices"), Some(invoice("2026-01-10", ("2026-01-01", "2026-03-31"))))
        .await);
    owner.ok("POST", &format!("{base}/invoices/{quarter}/issue"), None).await;
    let mut paid_feb = expense("2026-03-10", "Office Mart", None, None);
    paid_feb["paid_at"] = json!("2026-02-20");
    let paid_feb = id(&owner.ok("POST", &format!("{base}/expenses"), Some(paid_feb)).await);
    let march =
        owner.ok("POST", &format!("{base}/expenses"), Some(expense("2026-03-11", "Office Mart", None, None))).await;
    let mut binned = expense("2026-03-14", "Office Mart", None, None);
    binned["paid_at"] = json!("2026-02-21");
    let binned = id(&owner.ok("POST", &format!("{base}/expenses"), Some(binned)).await);
    owner.ok("DELETE", &format!("{base}/expenses/{binned}"), None).await;
    owner.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-02-28" }))).await;
    let tb = format!("{base}/ledger/reports/trial-balance?as_of=2026-02-28");
    let closed = owner.ok("GET", &tb, None).await;

    let want = (StatusCode::CONFLICT, Some("period_locked".to_string()));
    // Sales: a March invoice whose service period reaches into February.
    let reaching = id(&owner
        .ok("POST", &format!("{base}/invoices"), Some(invoice("2026-03-05", ("2026-02-01", "2026-03-31"))))
        .await);
    assert_eq!(code(owner.call("POST", &format!("{base}/invoices/{reaching}/issue"), None).await), want);
    // A credit note for the January–March invoice: its own date, nothing back into January or February.
    let note = owner.ok("POST", &format!("{base}/invoices/{quarter}/credit-note"), None).await;
    assert_eq!((&note["period_start"], &note["period_end"]), (&Value::Null, &Value::Null), "{note}");
    owner.ok("POST", &format!("{base}/invoices/{}/issue", id(&note)), None).await;
    assert_eq!(owner.ok("GET", &tb, None).await, closed, "the closed months are as they were closed");
    // Purchases: paid in the closed month, its cost spread into it, an edit or a deletion that would change it.
    let mut paid = expense("2026-03-12", "Office Mart", None, None);
    paid["paid_at"] = json!("2026-02-20");
    assert_eq!(code(owner.call("POST", &format!("{base}/expenses"), Some(paid.clone())).await), want);
    let mut spread = expense("2026-03-12", "Landlord", None, None);
    (spread["service_start"], spread["service_end"]) = (json!("2026-02-01"), json!("2026-03-31"));
    assert_eq!(code(owner.call("POST", &format!("{base}/expenses"), Some(spread)).await), want);
    let mut backdated = march.clone();
    backdated["paid_at"] = json!("2026-02-25");
    assert_eq!(code(owner.call("PUT", &format!("{base}/expenses/{}", id(&march)), Some(backdated)).await), want);
    assert_eq!(code(owner.call("DELETE", &format!("{base}/expenses/{paid_feb}"), None).await), want);
    // A March purchase paid in February comes back from the trash no more than it is deleted.
    assert_eq!(code(owner.call("POST", &format!("{base}/trash/expense/{binned}/restore"), None).await), want);
    paid["paid_at"] = json!("2026-03-13");
    owner.ok("POST", &format!("{base}/expenses"), Some(paid)).await;
}

/// The VAT summary selects what the VAT return does (tax point, no documents of a cut-over); credit is applied
/// after a cut-over only; a draft moved to the trash while it is being issued stays a draft.
#[tokio::test]
async fn vat_summary_cutover_credit_and_trashed_drafts() {
    let Some((_, mut owner, base, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let cid: uuid::Uuid = base.trim_start_matches("/api/companies/").parse().unwrap();
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let invoice = |date: &str| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1",
                "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })
    };
    let issue = async |b: &mut Browser, body: Value| {
        let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
        b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await
    };
    // Supplied 30 March, invoiced 2 April: in the first quarter, in the return and the summary alike.
    let mut late = invoice("2026-04-02");
    late["supply_date"] = json!("2026-03-30");
    issue(&mut owner, late).await;
    // An invoice brought over at a cut-over was reported by the previous app.
    let opening = issue(&mut owner, invoice("2026-05-01")).await;
    sqlx::query("UPDATE invoices SET imported_cutover = '2026-06-30' WHERE id = $1::uuid")
        .bind(id(&opening))
        .execute(&db)
        .await
        .unwrap();
    let summary = |from: &str, to: &str| format!("{base}/reports/vat?from={from}&to={to}");
    let q1 = owner.ok("GET", &summary("2026-01-01", "2026-03-31"), None).await;
    assert_eq!(q1["totals"]["tax_aed"], "50.00", "{q1}");
    let q2 = owner.ok("GET", &summary("2026-04-01", "2026-06-30"), None).await;
    assert_eq!(q2["totals"]["tax_aed"], "0.00", "{q2}");
    let ret = owner.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    let box1 = ret["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "1b").unwrap().clone();
    assert_eq!(box1["vat"], q1["totals"]["tax_aed"], "{box1}");
    // A period at the end of the calendar is no period at all, not a crash.
    assert_eq!(owner.call("GET", &format!("{base}/filings/vat/9999-12-01"), None).await.0, StatusCode::NOT_FOUND);

    // Credit for the imported invoice: never dated on or before its cut-over.
    let paid = issue(&mut owner, invoice("2026-07-01")).await;
    let pay = json!({ "date": "2026-07-02", "amount": "1050", "method": "30" });
    owner.ok("POST", &format!("{base}/invoices/{}/payments", id(&paid)), Some(pay)).await;
    let mut draft = owner.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&paid)), None).await;
    let note = id(&draft);
    draft["issue_date"] = json!("2026-07-03");
    owner.ok("PUT", &format!("{base}/invoices/{note}"), Some(draft)).await;
    owner.ok("POST", &format!("{base}/invoices/{note}/issue"), None).await;
    let apply = |date: &str| json!({ "invoice_id": opening["id"], "amount": "100", "date": date });
    let (status, err) =
        owner.call("POST", &format!("{base}/invoices/{note}/apply-credit"), Some(apply("2026-06-29"))).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("before_cutover")));
    let applied = owner.ok("POST", &format!("{base}/invoices/{note}/apply-credit"), Some(apply("2026-07-03"))).await;
    // Once the cut-over moves past it (an older version let it through), neither side removes it.
    sqlx::query("UPDATE invoices SET imported_cutover = '2026-07-05' WHERE id = $1::uuid")
        .bind(id(&opening))
        .execute(&db)
        .await
        .unwrap();
    let entry = applied["payments"][0]["id"].as_str().unwrap();
    let removed = owner.call("DELETE", &format!("{base}/invoices/{note}/payments/{entry}"), None).await;
    assert_eq!(code(removed), (StatusCode::CONFLICT, Some("opening_settlement".to_string())));

    // A draft trashed while it is being issued (held at its number): not issued out of sight.
    let draft = id(&owner.ok("POST", &format!("{base}/invoices"), Some(invoice("2026-07-10"))).await);
    let mut counter = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR NO KEY UPDATE")
        .bind(cid)
        .execute(&mut *counter)
        .await
        .unwrap();
    let (mut tab, path) = (owner.clone(), format!("{base}/invoices/{draft}/issue"));
    let issuing = tokio::spawn(async move { tab.call("POST", &path, None).await });
    let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                   AND wait_event_type = 'Lock' AND query LIKE '%invoice_seq%')";
    let until_waiting = async {
        while !sqlx::query_scalar::<_, bool>(waiting).fetch_one(&db).await.unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), until_waiting)
        .await
        .expect("the issue waits on its number");
    assert_eq!(owner.call("DELETE", &format!("{base}/invoices/{draft}"), None).await.0, StatusCode::NO_CONTENT);
    counter.commit().await.unwrap();
    assert_eq!(code(issuing.await.unwrap()), (StatusCode::CONFLICT, Some("invoice_changed".to_string())));
    let status: String = sqlx::query_scalar("SELECT status FROM invoices WHERE id = $1::uuid")
        .bind(&draft)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(status, "draft");
}

/// Purchases imported from a file follow manual entry (2.17): the same supplier document on any date, already
/// recorded or on an earlier row, is listed and imported only when confirmed. A restore keeps every purchase.
#[tokio::test]
async fn imported_and_restored_duplicate_purchases() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let (dewa, etisalat) = (Some("100111222333003"), Some("100222333444003"));
    b.ok("POST", &format!("{base}/expenses"), Some(expense("2026-03-01", "DEWA", dewa, Some("INV-77")))).await;
    let rows = json!([
        expense("2025-06-01", "Dubai Electricity", dewa, Some(" inv-77 ")), // recorded: same TRN, other year
        expense("2026-03-05", "dewa", None, Some("INV-77")),                // recorded: no TRN, the name decides
        expense("2026-03-02", "Etisalat", etisalat, Some("E-5")),           // new
        expense("2026-04-02", "Etisalat", etisalat, Some("e-5")),           // as row 2, another month
        expense("2026-04-03", "Etisalat", etisalat, Some("E\u{200b}-5")),   // as row 2, an invisible character
        expense("2026-03-01", "DEWA", dewa, None),                          // no number: never checked so
    ]);
    let import = format!("{base}/import/expenses");
    let dry = b.ok("POST", &import, Some(json!({ "rows": rows, "dry_run": true }))).await;
    assert_eq!((dry["created"]["expenses"].as_u64(), dry["skipped"].as_u64()), (Some(2), Some(4)), "{dry}");
    assert_eq!(
        dry["duplicates"],
        json!([{ "row": 0, "date": "2026-03-01" }, { "row": 1, "date": "2026-03-01" }, { "row": 3, "of_row": 2 },
               { "row": 4, "of_row": 2 }])
    );
    // The user confirms row 3 only (the supplier restarted its numbering).
    let done = b.ok("POST", &import, Some(json!({ "rows": rows, "allow_duplicates": [3] }))).await;
    assert_eq!((done["created"]["expenses"].as_u64(), done["skipped"].as_u64()), (Some(3), Some(3)), "{done}");
    let numbers = |list: &Value| {
        let mut n: Vec<String> =
            list.as_array().unwrap().iter().map(|e| e["document_number"].as_str().unwrap_or("-").to_string()).collect();
        n.sort();
        n
    };
    assert_eq!(numbers(&b.ok("GET", &format!("{base}/expenses"), None).await), ["-", "E-5", "INV-77", "e-5"]);
    // The same file again adds nothing.
    let again = b.ok("POST", &import, Some(json!({ "rows": rows }))).await;
    assert_eq!((again["created"]["expenses"].as_u64(), again["skipped"].as_u64()), (Some(0), Some(6)), "{again}");

    // Confirmed duplicates by hand: INV-77 again on another date and on the same date.
    for date in ["2025-06-01", "2026-03-01"] {
        let mut e = expense(date, "DEWA", dewa, Some("INV-77"));
        e["allow_duplicate"] = json!(true);
        b.ok("POST", &format!("{base}/expenses"), Some(e)).await;
    }
    // The JSON backup of earlier versions brings every purchase back, and only once.
    let backup = b.ok("POST", &format!("{base}/export"), Some(json!({ "password": PW }))).await;
    let profile = json!({ "legal_name": "Falcon Restored LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2",
        "legal_id_authority": "DET", "vat_registered": false,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" } });
    let other = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"].clone();
    let other = format!("/api/companies/{}", other.as_str().unwrap());
    let restore = format!("{other}/import/backup");
    let r = b.ok("POST", &restore, Some(json!({ "backup": backup }))).await;
    assert_eq!((r["created"]["expenses"].as_u64(), r["skipped"].as_u64()), (Some(6), Some(0)), "{r}");
    let restored = b.ok("GET", &format!("{other}/expenses"), None).await;
    assert_eq!(numbers(&restored), ["-", "E-5", "INV-77", "INV-77", "INV-77", "e-5"]);
    let r = b.ok("POST", &restore, Some(json!({ "backup": backup }))).await;
    assert_eq!((r["created"]["expenses"].as_u64(), r["skipped"].as_u64()), (Some(0), Some(6)), "{r}");
}

/// Two receipts without a number, alike but for the currency, are two purchases: USD 100 at 3.6725 and AED 100 come to
/// 467.25. One alike in everything is asked about and comes in when the user says that both are right.
#[tokio::test]
async fn receipts_without_a_number_are_told_apart_by_currency() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let mut usd = expense("2026-03-01", "Taxi", None, None);
    (usd["net_amount"], usd["vat_amount"], usd["treatment"]) = (json!("100"), json!("0"), json!("zero"));
    let aed = usd.clone();
    (usd["currency"], usd["exchange_rate"]) = (json!("USD"), json!("3.6725"));
    b.ok("POST", &format!("{base}/expenses"), Some(usd)).await;
    let import = format!("{base}/import/expenses");
    let done = b.ok("POST", &import, Some(json!({ "rows": [aed] }))).await;
    assert_eq!((done["created"]["expenses"].as_u64(), done["skipped"].as_u64()), (Some(1), Some(0)), "{done}");
    let total = async |b: &mut Browser| -> rust_decimal::Decimal {
        let list = b.ok("GET", &format!("{base}/expenses"), None).await;
        list.as_array()
            .unwrap()
            .iter()
            .map(|e| e["totals"]["total_aed"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap())
            .sum()
    };
    assert_eq!(total(&mut b).await, "467.25".parse().unwrap());
    let again = b.ok("POST", &import, Some(json!({ "rows": [aed, aed], "dry_run": true }))).await;
    assert_eq!(again["duplicates"], json!([{ "row": 0, "date": "2026-03-01" }, { "row": 1, "date": "2026-03-01" }]));
    let both = b.ok("POST", &import, Some(json!({ "rows": [aed], "allow_duplicates": [0] }))).await;
    assert_eq!(both["created"]["expenses"], 1, "{both}");
    assert_eq!(total(&mut b).await, "567.25".parse().unwrap());
}

async fn download(b: &Browser, path: &str) -> Vec<u8> {
    let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("GET", path, "", true)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "{path}");
    axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()
}

#[tokio::test]
async fn refund_support_ranks_recovered_tax() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    for (number, net, vat, usage) in [
        ("NO-VAT", "160000", "8000", "exempt"),
        ("DIRECT", "40000", "2000", "taxable"),
        ("MIXED", "100000", "5000", "residual"),
    ] {
        let mut d = expense("2026-02-10", "Office Mart", Some("100111222333003"), Some(number));
        d["attribution"] = json!(usage);
        d["net_amount"] = json!(net);
        d["vat_amount"] = json!(vat);
        b.ok("POST", &format!("{base}/expenses"), Some(d)).await;
    }
    let path = format!("{base}/filings/vat/2026-01-01/refund-documents?format=csv");
    let csv = String::from_utf8(download(&b, &path).await).unwrap();
    assert!(!csv.contains("NO-VAT"));
    assert!(csv.find("DIRECT").unwrap() < csv.find("MIXED").unwrap());
    assert!(csv.lines().any(|l| l.contains("MIXED") && l.contains("1000.00")), "{csv}");
    let top = String::from_utf8(download(&b, &format!("{path}&limit=1")).await).unwrap();
    assert!(top.contains("DIRECT") && top.contains("2000.00") && !top.contains("MIXED"));
}

/// Every VAT return file is sealed (RD section 5): the check tells an exported file from an edited one, the XML
/// is the VAT 201 return, and the vendor's FTA registration number is in every file once it is set.
#[tokio::test]
async fn vat_return_files_are_sealed() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense("2026-02-01", "DEWA", Some("100111222333003"), Some("D-1"))),
    )
    .await;
    let export = |format: &str| format!("{base}/filings/vat/2026-01-01/export?format={format}");
    let check = async |b: &mut Browser, bytes: &[u8]| {
        let file =
            format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes));
        b.ok("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": file }))).await
    };
    for format in ["json", "csv", "xlsx", "xml"] {
        let file = download(&b, &export(format)).await;
        assert_eq!(check(&mut b, &file).await, json!({ "format": format, "status": "unchanged" }));
        // The TRN changed (the same length; in the xlsx its zip checksum breaks too).
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("100123456700003"), "{format}: the taxpayer's TRN");
        let at = file.windows(15).position(|w| w == b"100123456700003").unwrap();
        let mut edited = file.clone();
        edited[at + 14] = b'4';
        assert_eq!(check(&mut b, &edited).await["status"], "changed", "{format}");
    }
    // A JSON file edited and saved again, keeping its seal.
    let mut doc: Value = serde_json::from_slice(&download(&b, &export("json")).await).unwrap();
    assert!(doc["signature"].as_str().unwrap().starts_with("hmac-sha256:"));
    doc["figures"]["payable"] = json!("-1.00");
    assert_eq!(check(&mut b, &serde_json::to_vec_pretty(&doc).unwrap()).await["status"], "changed");
    assert_eq!(check(&mut b, b"box,label\n").await["status"], "unsigned");
    // A workbook with a second sheet added, its first sheet untouched (every part is sealed).
    let book = download(&b, &export("xlsx")).await;
    let mut w = zip::ZipWriter::new_append(std::io::Cursor::new(book)).unwrap();
    w.start_file("xl/worksheets/sheet2.xml", zip::write::SimpleFileOptions::default()).unwrap();
    std::io::Write::write_all(&mut w, b"<worksheet/>").unwrap();
    assert_eq!(check(&mut b, &w.finish().unwrap().into_inner()).await["status"], "changed");
    let (status, err) = b.call("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": "nope" }))).await;
    assert_eq!((status, err["fields"]["file"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    // The XML: well-formed, the VAT 201 boxes in order, the taxpayer and the software.
    let xml = String::from_utf8(download(&b, &export("xml")).await).unwrap();
    let d = roxmltree::Document::parse(&xml).expect("well-formed");
    let root = d.root_element();
    assert_eq!((root.tag_name().name(), root.attribute("form")), ("VATReturn", Some("VAT201")));
    let ids: Vec<&str> =
        root.descendants().filter(|n| n.has_tag_name("Box")).filter_map(|n| n.attribute("id")).collect();
    let want = [
        "1a", "1b", "1c", "1d", "1e", "1f", "1g", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14",
    ];
    assert_eq!(ids, want);
    let text_of = |path: &[&str]| {
        let mut n = root;
        for p in path {
            n = n.children().find(|c| c.has_tag_name(*p)).unwrap_or_else(|| panic!("{p}"));
        }
        n.text().unwrap_or_default().to_string()
    };
    assert_eq!(text_of(&["Taxpayer", "TRN"]), "100123456700003");
    assert_eq!(text_of(&["Software", "Name"]), "Fiscenvo");
    assert_eq!(text_of(&["Software", "Version"]), env!("CARGO_PKG_VERSION"));
    assert_eq!(text_of(&["Period", "Start"]), "2026-01-01");
    let nine = root.descendants().find(|n| n.attribute("id") == Some("9")).unwrap();
    let vat9 = nine.children().find(|c| c.has_tag_name("VAT")).and_then(|c| c.text());
    assert_eq!(vat9, Some("5.00"), "box 9 holds the purchase's VAT");
    assert!(!xml.contains("VendorFTARegistration"), "no registration number before certification");
    assert!(!xml.contains("VendorName"), "no vendor name unless the operator sets one");

    // With the vendor's name and FTA registration number set, every file carries them, still sealed.
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    let mut cfg = test_config(url.clone());
    cfg.fta_registration = Some("FTA-TAS-000123".into());
    cfg.fta_vendor_name = Some("Gulf Software Vendor LLC".into());
    b.app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), cfg));
    for (format, want) in [
        ("json", ["\"vendor_fta_registration\": \"FTA-TAS-000123\"", "\"vendor_name\": \"Gulf Software Vendor LLC\""]),
        ("csv", ["\"vendor_fta_registration\",\"FTA-TAS-000123\"", "\"vendor_name\",\"Gulf Software Vendor LLC\""]),
        ("xlsx", ["Vendor FTA registration FTA-TAS-000123", "Vendor Gulf Software Vendor LLC"]),
        (
            "xml",
            [
                "<VendorFTARegistration>FTA-TAS-000123</VendorFTARegistration>",
                "<VendorName>Gulf Software Vendor LLC</VendorName>",
            ],
        ),
    ] {
        let file = download(&b, &export(format)).await;
        for want in want {
            assert!(String::from_utf8_lossy(&file).contains(want), "{format}: {want}");
        }
        assert_eq!(check(&mut b, &file).await["status"], "unchanged", "{format}");
    }
}

/// The Excise return and the Corporate Tax files carry the same seal as the VAT return, and the same check reads
/// them: as exported they are unchanged, one byte edited they are changed.
#[tokio::test]
async fn excise_and_corporate_tax_files_are_sealed() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let excise = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                         "activities": ["importer"], "export_evidence": true });
    b.ok("PUT", &format!("{base}/excise/settings"), Some(excise)).await;
    let ex = format!("{base}/filings/excise/2026-01-01");
    let ct = format!("{base}/filings/ct/2026-01-01");
    let files = [
        ("json", format!("{ex}/export")),
        ("csv", format!("{ex}/export?format=csv")),
        ("xlsx", format!("{ex}/export?format=xlsx")),
        ("pdf", format!("{ex}/export?format=pdf")),
        ("json", format!("{ct}/export")),
        ("csv", format!("{ct}/export?format=csv")),
        // The return as EmaraTax shows it (B117).
        ("xlsx", format!("{ct}/export?format=xlsx")),
        ("pdf", format!("{ct}/export?format=pdf")),
        ("csv", format!("{ct}/transfer-pricing?format=csv")),
        ("xlsx", format!("{ct}/transfer-pricing?format=xlsx")),
        ("pdf", format!("{ct}/transfer-pricing?format=pdf")),
    ];
    let check = async |b: &mut Browser, bytes: &[u8]| {
        let file =
            format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes));
        b.ok("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": file }))).await
    };
    for (format, path) in &files {
        let file = download(&b, path).await;
        assert_eq!(check(&mut b, &file).await, json!({ "format": format, "status": "unchanged" }), "{path}");
        // The JSON's form edited; elsewhere one letter's case flipped (inside the zip for the xlsx, whose checksum
        // then breaks too).
        let edited = if *format == "json" {
            let mut doc: Value = serde_json::from_slice(&file).unwrap();
            doc["form"] = json!("edited");
            serde_json::to_vec_pretty(&doc).unwrap()
        } else {
            let from =
                if *format == "xlsx" { file.windows(3).position(|w| w == b"<t>").unwrap() } else { file.len() / 4 };
            let mut edited = file.clone();
            edited[from + file[from..].iter().position(u8::is_ascii_alphabetic).unwrap()] ^= 0x20;
            edited
        };
        assert_eq!(check(&mut b, &edited).await["status"], "changed", "{path}");
    }
    // Something appended after a PDF's seal (an incremental update) is a change too.
    let mut pdf = download(&b, &files[3].1).await;
    pdf.extend_from_slice(b"1 0 obj << >> endobj\n%%EOF\n");
    assert_eq!(check(&mut b, &pdf).await["status"], "changed");
}

/// A bill and its credit can have the same number in different series. VAT on the
/// credit reduces input tax in the period of receipt (Decree-Law 8/2017 Art. 63(2)).
#[tokio::test]
async fn purchase_import_keeps_document_kinds_and_checks_headers() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let mut bill = expense("2026-03-01", "Atlas", Some("100111222333003"), Some("12"));
    let mut credit = bill.clone();
    credit["credit_note"] = json!(true);
    credit["description"] = json!("Office supplies returned");
    credit["original_document"] = json!("12");
    let path = format!("{base}/import/expenses");
    let rows = json!({"rows":[bill,credit]});
    let result = b.ok("POST", &path, Some(rows.clone())).await;
    assert_eq!(result["created"]["expenses"], 2, "{result}");
    let docs = b.ok("GET", &format!("{base}/expenses"), None).await;
    let docs = docs.as_array().unwrap();
    assert_eq!(docs.len(), 2);
    assert_eq!(docs.iter().filter(|d| d["credit_note"] == true).count(), 1);
    assert!(docs.iter().all(|d| d["net_amount"].as_str().unwrap().parse::<rust_decimal::Decimal>() == Ok(100.into())));
    let csv = String::from_utf8(download(&b, &format!("{base}/export/expenses.csv")).await).unwrap();
    assert!(csv.lines().next().unwrap().contains("document_type"));
    assert!(csv.contains("credit_note") && csv.contains("bill"));
    let repeat = b.ok("POST", &path, Some(rows)).await;
    assert_eq!(repeat["skipped"], 2, "{repeat}");
    let entry = format!("{base}/expenses");
    for row in [&mut bill, &mut credit] {
        row["document_number"] = json!("13");
        b.ok("POST", &entry, Some(row.clone())).await;
    }
    // Neither the first header nor a copied line can slip through a mixed group.
    bill["document_number"] = json!("14");
    let mut other = bill.clone();
    other["description"] = json!("Second line");
    other["currency"] = json!("USD");
    other["exchange_rate"] = json!("3.6725");
    let mixed = json!({"rows":[bill,bill,other]});
    let bad = b.ok("POST", &path, Some(mixed)).await;
    assert_eq!(bad["created"]["expenses"], 0, "{bad}");
    assert!(!bad["errors"].as_array().unwrap().is_empty());
}

/// A file import and a purchase typed in at the same moment take the same lock (2.17): whichever takes it first
/// records the bill, and the other sees it, so the document is recorded once.
#[tokio::test]
async fn an_import_and_a_purchase_typed_in_at_once() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let trn = Some("100111222333003");
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("expense_documents:{}", &base["/api/companies/".len()..]))
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut typist, mut importer) = (b.clone(), b.clone());
    let (one, many) = (format!("{base}/expenses"), format!("{base}/import/expenses"));
    let typed = tokio::spawn(async move {
        typist.call("POST", &one, Some(expense("2026-03-01", "DEWA", trn, Some("INV-500")))).await
    });
    let rows = json!({ "rows": [expense("2026-03-02", "DEWA", trn, Some("INV-500"))] });
    let imported = tokio::spawn(async move { importer.call("POST", &many, Some(rows)).await });
    // Both wait for the lock (an import that did not take it would not wait here).
    common::wait_blocked(&db, 2, "pg_advisory_xact_lock").await;
    hold.commit().await.unwrap();
    let ((typed, _), (status, report)) = (typed.await.unwrap(), imported.await.unwrap());
    assert_eq!(status, StatusCode::OK, "{report}");
    if report["created"]["expenses"] == 1 {
        assert_eq!(typed, StatusCode::CONFLICT, "typed in after the import: a duplicate");
    } else {
        assert_eq!((typed, &report["duplicates"][0]["row"]), (StatusCode::CREATED, &json!(0)), "{report}");
    }
    let list = b.ok("GET", &format!("{base}/expenses"), None).await;
    let recorded = list.as_array().unwrap().iter().filter(|e| e["document_number"] == "INV-500").count();
    assert_eq!(recorded, 1);
}

/// The VAT 201 box `b` of a return: (amount, VAT).
fn vat_box(ret: &Value, b: &str) -> (String, String) {
    let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == b).unwrap();
    (row["amount"].as_str().unwrap().to_string(), row["vat"].as_str().unwrap().to_string())
}

/// Confirms, approves and marks filed the VAT return of the quarter starting `start`.
async fn file_vat(owner: &mut Browser, base: &str, start: &str, filed_at: &str) {
    let path = format!("{base}/filings/vat/{start}");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        owner.ok("POST", &format!("{path}/confirm"), Some(json!({ "item": item }))).await;
    }
    owner.ok("POST", &format!("{path}/approve"), None).await;
    owner.ok("POST", &format!("{path}/mark-filed"), Some(json!({ "reference": "FTA-1", "filed_at": filed_at }))).await;
}

/// RD crosswalk D6: a tax credit note reduces output tax in the period of the adjustment it records, its own date,
/// never the supply's (Decree-Law Art. 63; FTA guide VATG001 12.4); a supplier credit note reduces input tax in
/// the period it is received (Art. 63(2)). A filed period keeps its figures and takes nothing new.
#[tokio::test]
async fn credit_notes_count_in_the_period_they_are_issued() {
    let Some((_, mut owner, base, _)) = setup(true).await else { return };
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let sale = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-03-10", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let inv = id(&owner.ok("POST", &format!("{base}/invoices"), Some(sale)).await);
    owner.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let bought = expense("2026-03-05", "Stationers", Some("100222333400003"), Some("S-1"));
    owner.ok("POST", &format!("{base}/expenses"), Some(bought)).await;
    file_vat(&mut owner, &base, "2026-01-01", "2026-04-10").await;
    let q1 = format!("{base}/filings/vat/2026-01-01");
    let filed = owner.ok("GET", &q1, None).await;
    assert_eq!(
        (vat_box(&filed, "1b"), vat_box(&filed, "9")),
        (("1000.00".into(), "50.00".into()), ("100.00".into(), "5.00".into()))
    );

    // The credit note, dated in the second quarter with the original date of supply typed in: the date is dropped.
    let mut cn = owner.ok("POST", &format!("{base}/invoices/{inv}/credit-note"), None).await;
    let cn_id = id(&cn);
    (cn["issue_date"], cn["supply_date"]) = (json!("2026-04-15"), json!("2026-03-10"));
    let saved = owner.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn)).await;
    assert!(saved["supply_date"].is_null(), "{saved}");
    owner.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    // A supplier credit note for the first quarter's purchase, received in the second; one dated in the filed
    // quarter is refused.
    let mut credit = expense("2026-04-20", "Stationers", Some("100222333400003"), Some("SCN-1"));
    (credit["credit_note"], credit["original_document"]) = (json!(true), json!("S-1"));
    owner.ok("POST", &format!("{base}/expenses"), Some(credit.clone())).await;
    credit["date"] = json!("2026-03-31");
    credit["document_number"] = json!("SCN-2");
    assert_eq!(
        code(owner.call("POST", &format!("{base}/expenses"), Some(credit)).await),
        (StatusCode::CONFLICT, Some("period_locked".into()))
    );

    // A supplier's e-credit note dated in the filed quarter but received now keeps its date and counts on the day it
    // is received (Decree-Law Art. 63(2)).
    let cn_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<CreditNote xmlns="urn:oasis:names:specification:ubl:schema:xsd:CreditNote-2" xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
<cbc:ID>SCN-9</cbc:ID><cbc:IssueDate>2026-03-20</cbc:IssueDate><cbc:CreditNoteTypeCode>381</cbc:CreditNoteTypeCode><cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode>
<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>S-1</cbc:ID></cac:InvoiceDocumentReference></cac:BillingReference>
<cac:AccountingSupplierParty><cac:Party><cac:PartyTaxScheme><cbc:CompanyID>100222333400003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme><cac:PartyLegalEntity><cbc:RegistrationName>Stationers LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingSupplierParty>
<cac:TaxTotal><cbc:TaxAmount currencyID="AED">2.00</cbc:TaxAmount><cac:TaxSubtotal><cbc:TaxableAmount currencyID="AED">40.00</cbc:TaxableAmount><cbc:TaxAmount currencyID="AED">2.00</cbc:TaxAmount><cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:TaxCategory></cac:TaxSubtotal></cac:TaxTotal>
<cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID="AED">40.00</cbc:LineExtensionAmount><cbc:TaxExclusiveAmount currencyID="AED">40.00</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount currencyID="AED">42.00</cbc:TaxInclusiveAmount><cbc:PayableAmount currencyID="AED">42.00</cbc:PayableAmount></cac:LegalMonetaryTotal>
<cac:CreditNoteLine><cbc:ID>1</cbc:ID><cbc:CreditedQuantity unitCode="C62">1</cbc:CreditedQuantity><cbc:LineExtensionAmount currencyID="AED">40.00</cbc:LineExtensionAmount><cac:Item><cbc:Name>Paper returned</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item><cac:Price><cbc:PriceAmount currencyID="AED">40</cbc:PriceAmount></cac:Price></cac:CreditNoteLine>
</CreditNote>"#;
    let inbound = owner.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": cn_xml }))).await;
    let converted = owner.ok("POST", &format!("{base}/inbound/{}/convert", id(&inbound)), Some(json!({}))).await;
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date().to_string();
    let late = &converted["expense"];
    assert_eq!((late["credit_note"].as_bool(), late["date"].as_str()), (Some(true), Some("2026-03-20")), "{late}");
    assert_eq!(
        (late["received_on"].as_str(), late["tax_point"].as_str()),
        (Some(today.as_str()), Some(today.as_str()))
    );

    // The second quarter takes both credit notes; the filed first quarter is as it was filed.
    let q2 = owner.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&q2, "1b"), ("-1000.00".into(), "-50.00".into()), "{q2}");
    assert_eq!(vat_box(&q2, "9"), ("-100.00".into(), "-5.00".into()));
    let filed_again = owner.ok("GET", &q1, None).await;
    assert_eq!(filed_again["vat"], filed["vat"]);
    // The VAT summary and the FTA Audit File follow the same period.
    let summary = owner.ok("GET", &format!("{base}/reports/vat?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(summary["totals"]["tax_aed"], "-50.00", "{summary}");
    let faf = owner.ok("GET", &format!("{base}/faf?from=2026-04-01&to=2026-06-30"), None).await;
    let content = faf["content"].as_str().unwrap();
    assert!(content.lines().any(|l| l.contains(",15-04-2026,") && l.contains(",-1000.00,-50.00,SR")), "{content}");
    let check = owner.ok("GET", &format!("{base}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(
        (check["supplies"]["ok"].as_bool(), check["purchases"]["ok"].as_bool()),
        (Some(true), Some(true)),
        "{check}"
    );
}

/// RD crosswalk D2: standard-rated supplies go in the box of the emirate of the establishment that makes them
/// (Executive Regulation Art. 72(2)): a stock location's emirate, a chosen one, else the company's; frozen on issue.
#[tokio::test]
async fn standard_rated_supplies_go_in_the_emirate_of_the_establishment() {
    let Some((_, mut owner, base, _)) = setup(true).await else { return };
    let customer = owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let (status, err) = owner
        .call("POST", &format!("{base}/stock/locations"), Some(json!({ "name": "Nowhere", "emirate": "XYZ" })))
        .await;
    assert_eq!((status, err["fields"]["emirate"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let shop = owner
        .ok("POST", &format!("{base}/stock/locations"), Some(json!({ "name": "Abu Dhabi shop", "emirate": "auh" })))
        .await;
    assert_eq!(shop["emirate"], "AUH");
    let sale = |price: &str, extra: Value| {
        let mut body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-05-10", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
            "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        body
    };
    let issue = async |b: &mut Browser, body: Value| {
        let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
        b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await
    };
    // The company's emirate (Dubai), the shop's (Abu Dhabi), and one chosen (Sharjah).
    let head_office = issue(&mut owner, sale("1000", json!({}))).await;
    let from_shop = issue(&mut owner, sale("2000", json!({ "location_id": shop["id"] }))).await;
    let chosen = issue(&mut owner, sale("400", json!({ "location_id": shop["id"], "emirate": "SHJ" }))).await;
    let emirates: Vec<&str> =
        [&head_office, &from_shop, &chosen].iter().map(|i| i["emirate"].as_str().unwrap()).collect();
    assert_eq!(emirates, ["DXB", "AUH", "SHJ"]);
    let (status, err) =
        owner.call("POST", &format!("{base}/invoices"), Some(sale("1", json!({ "emirate": "XX" })))).await;
    assert_eq!((status, err["fields"]["emirate"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    // A credit note corrects the supply of the same establishment.
    let cn = owner.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&from_shop)), None).await;
    assert_eq!(cn["emirate"], "AUH");
    let mut cn = cn;
    (cn["lines"][0]["unit_price"], cn["issue_date"]) = (json!("500"), json!("2026-05-20"));
    owner.ok("PUT", &format!("{base}/invoices/{}", id(&cn)), Some(cn.clone())).await;
    owner.ok("POST", &format!("{base}/invoices/{}/issue", id(&cn)), None).await;
    // The shop moves to Ajman: what it already sold stays in Abu Dhabi.
    let mut moved = shop.clone();
    moved["emirate"] = json!("AJM");
    owner.ok("PUT", &format!("{base}/stock/locations/{}", id(&shop)), Some(moved)).await;

    let ret = owner.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let boxes: Vec<(String, String)> = ["1a", "1b", "1c", "1d"].iter().map(|b| vat_box(&ret, b)).collect();
    assert_eq!(
        boxes,
        [("1500.00", "75.00"), ("1000.00", "50.00"), ("400.00", "20.00"), ("0.00", "0.00")]
            .map(|(a, v)| (a.to_string(), v.to_string())),
        "{ret}"
    );
    assert_eq!(vat_box(&ret, "8").1, "145.00");
    let summary = owner.ok("GET", &format!("{base}/reports/vat?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(
        summary["boxes"]["box1_by_emirate"],
        json!([{ "emirate": "AUH", "taxable": "1500.00", "vat": "75.00" }, { "emirate": "DXB", "taxable": "1000.00", "vat": "50.00" },
               { "emirate": "SHJ", "taxable": "400.00", "vat": "20.00" }])
    );
    let check = owner.ok("GET", &format!("{base}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(check["supplies"]["ok"], true, "{check}");
}

/// RD crosswalk D4: income booked straight from a bank line reaches the return by its VAT treatment (out of scope in no
/// box by default, as deposit interest is under VATP010; box 5 exempt, box 4 zero-rated) and the FAF supply listing; VAT accounts take no manual journal.
#[tokio::test]
async fn income_from_bank_lines_reaches_the_return() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let bank = format!("{base}/bank");
    let account = b
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })))
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               10/02/2026;DEPOSIT INTEREST;I1;;1000.00;1000.00\n11/02/2026;DIVIDEND;D1;;500.00;1500.00\n\
               12/02/2026;EXPORT COMMISSION;Z1;;300.00;1800.00\n13/02/2026;INTEREST REVERSAL;I2;100.00;;1700.00\n\
               14/02/2026;INTEREST ON A LOAN GIVEN;L1;;200.00;1900.00\n";
    let import = format!("{bank}/accounts/{}/import", id(&account));
    b.ok("POST", &import, Some(json!({ "content": csv, "filename": "s" }))).await;
    let lines = b.ok("GET", &format!("{bank}/transactions"), None).await;
    let line = |r: &str| id(lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == r).unwrap());
    let categorise = |r: &str| format!("{bank}/transactions/{}/categorise", line(r));
    // A VAT treatment is for income only, and 1300 takes no bank line (input VAT comes from purchases).
    for (body, field, want) in [
        (json!({ "account": "6600", "vat": "exempt" }), "vat", "invalid"),
        (json!({ "account": "4100", "vat": "standard" }), "vat", "invalid"),
        (json!({ "account": "1300" }), "account", "vat_account"),
    ] {
        let (status, err) = b.call("POST", &categorise("I1"), Some(body)).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(want)), "{err}");
    }
    for (r, vat) in
        [("I1", None), ("D1", Some("out_of_scope")), ("Z1", Some("zero")), ("I2", None), ("L1", Some("exempt"))]
    {
        b.ok("POST", &categorise(r), Some(json!({ "account": "4100", "vat": vat }))).await;
    }
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    let amount = |b: &str| {
        q1["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == b).unwrap()["amount"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        (amount("5"), amount("4")),
        ("200.00".to_string(), "300.00".to_string()),
        "deposit interest is in no box"
    );
    assert!(has_check(&q1, "bank_income_treatment_unchosen").is_none(), "each says what it is");
    let check = q1["checks"].as_array().unwrap().iter().find(|c| c["code"] == "bank_income").unwrap();
    assert_eq!(check["count"], 2, "deposit interest and the dividend are out of scope: {check}");
    // The FAF lists them and still reconciles with the return.
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-01-01&to=2026-03-31"), None).await;
    assert_eq!(faf["summary"]["supplies"]["ok"], true, "{}", faf["summary"]);
    let content = faf["content"].as_str().unwrap();
    for row in [
        ",10-02-2026,I1,1,DEPOSIT INTEREST,1000.00,0.00,OS,",
        ",12-02-2026,Z1,1,EXPORT COMMISSION,300.00,0.00,ZR,",
        ",13-02-2026,I2,1,INTEREST REVERSAL,-100.00,0.00,OS,",
        ",14-02-2026,L1,1,INTEREST ON A LOAN GIVEN,200.00,0.00,EX,",
        ",11-02-2026,D1,1,DIVIDEND,500.00,0.00,OS,",
    ] {
        assert!(content.contains(row), "{row}");
    }
    // A manual journal cannot book VAT the return would not show.
    let journal = json!({ "date": "2026-02-20", "memo": "VAT", "lines": [{ "account": "2100", "debit": "50" }, { "account": "3000", "credit": "50" }] });
    let (status, err) = b.call("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    assert_eq!(
        (status, err["fields"]["lines.0.account"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("vat_account"))
    );
}

/// Corrections of earlier returns (RD codes OA and IA) go in the Amount and VAT columns of their boxes and the FAF
/// listings; above AED 10,000 of payable tax for one period the return says a voluntary disclosure is needed.
/// The FAF is sealed in a file of its own.
#[tokio::test]
async fn corrections_of_earlier_returns_and_the_faf_seal() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let q2 = format!("{base}/filings/vat/2026-04-01");
    let correction = |period: &str, b: &str, amount: &str, vat: &str| json!({ "period": period, "box": b, "amount": amount, "vat": vat, "note": "Invoice left out of the return" });
    let (status, err) = b
        .call(
            "PUT",
            &q2,
            Some(json!({ "adjustments": {}, "corrections": [
                correction("2026-04-01", "1b", "100", "5"), correction("2026-01-01", "7", "100", "5"),
                correction("2026-01-01", "5", "100", "5"), { "period": "2026-01-01", "box": "9", "amount": "1", "vat": "0", "note": "" }
            ] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (
            &err["fields"]["corrections.0.period"],
            &err["fields"]["corrections.1.box"],
            &err["fields"]["corrections.2.vat"]
        ),
        (&json!("out_of_range"), &json!("invalid"), &json!("out_of_range")),
        "{err}"
    );
    assert!(err["fields"]["corrections.3.note"].is_string(), "{err}");
    // The adjustment column of box 1 stays for bad debt relief: negative only (FTA VAT returns guide, box 1).
    let (status, err) = b.call("PUT", &q2, Some(json!({ "adjustments": { "1b": "5" } }))).await;
    assert_eq!(
        (status, err["fields"]["adjustments.1b"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );

    let fixes = json!([correction("2026-01-01", "1b", "1000", "50"), correction("2026-01-01", "9", "200", "10")]);
    let f = b.ok("PUT", &q2, Some(json!({ "adjustments": {}, "corrections": fixes }))).await;
    let cell = |f: &Value, b: &str, col: &str| {
        f["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == b).unwrap()[col].as_str().unwrap().to_string()
    };
    assert_eq!(
        (cell(&f, "1b", "amount"), cell(&f, "1b", "vat"), cell(&f, "9", "vat")),
        ("1000.00".into(), "50.00".into(), "10.00".into())
    );
    assert_eq!(f["corrections"], fixes);
    let warned = |f: &Value| {
        f["checks"].as_array().unwrap().iter().any(|c| c["code"] == "correction_needs_voluntary_disclosure")
    };
    assert!(!warned(&f), "AED 40 of payable tax");
    // AED 10,000.01 more for Q1: 10,040.01 in all, above the limit (Executive Regulation Art. 10).
    let big = json!([
        correction("2026-01-01", "1b", "1000", "50"),
        correction("2026-01-01", "9", "200", "10"),
        correction("2026-01-01", "1b", "200000.20", "10000.01")
    ]);
    let f = b.ok("PUT", &q2, Some(json!({ "adjustments": {}, "corrections": big }))).await;
    let c =
        f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "correction_needs_voluntary_disclosure").unwrap();
    assert_eq!((&c["severity"], &c["refs"]), (&json!("error"), &json!(["2026-01-01"])));
    b.ok("PUT", &q2, Some(json!({ "adjustments": {}, "corrections": fixes }))).await;

    // The FAF of the quarter lists them as OA and IA and still reconciles.
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
    assert_eq!(faf["summary"]["purchases"]["lines"], 1, "the IA row counts as in PurcDataEnd");
    let content = faf["content"].as_str().unwrap().to_string();
    assert!(
        content.contains(",30-06-2026,Correction 2026-01-01,1,") && content.contains(",1000.00,50.00,OA,"),
        "{content}"
    );
    assert!(content.contains(",200.00,10.00,IA,"), "{content}");
    // Its seal is a file of its own: the FAF stays in the FTA format.
    let seal = faf["seal"].as_str().unwrap().to_string();
    assert!(seal.starts_with("hmac-sha256:") && !content.contains("hmac-sha256:"));
    let data = |s: &str| format!("data:text/csv;base64,{}", base64::engine::general_purpose::STANDARD.encode(s));
    let check = format!("{base}/filings/check-file");
    let checked = b.ok("POST", &check, Some(json!({ "file": data(&content), "seal": seal }))).await;
    assert_eq!(checked, json!({ "format": "faf", "status": "unchanged" }));
    let edited = content.replacen(",1000.00,50.00,OA,", ",1000.00,40.00,OA,", 1);
    assert_eq!(b.ok("POST", &check, Some(json!({ "file": data(&edited), "seal": seal }))).await["status"], "changed");
    // Saved again with other line ends or a byte order mark: still read as the FAF its seal names, and changed.
    for resaved in [content.replace("\r\n", "\n"), format!("\u{feff}{content}")] {
        let got = b.ok("POST", &check, Some(json!({ "file": data(&resaved), "seal": seal }))).await;
        assert_eq!(got, json!({ "format": "faf", "status": "changed" }));
    }
    // An audit file of megabytes can be checked too.
    let big = format!("{content}{}", "x".repeat(1_500_000));
    assert_eq!(b.ok("POST", &check, Some(json!({ "file": data(&big), "seal": seal }))).await["status"], "changed");
    assert_eq!(
        b.ok("POST", &check, Some(json!({ "file": data(&content) }))).await,
        json!({ "format": "faf", "status": "unsigned" })
    );
}

/// Field error `field` of a refused request.
fn refused((status, body): (StatusCode, Value), field: &str) -> (StatusCode, Option<String>) {
    (status, body["fields"][field].as_str().map(str::to_string))
}

/// Confirms the checklist of the VAT return of the period starting `start` and approves it.
async fn approve_vat(owner: &mut Browser, base: &str, start: &str) {
    let path = format!("{base}/filings/vat/{start}");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        owner.ok("POST", &format!("{path}/confirm"), Some(json!({ "item": item }))).await;
    }
    owner.ok("POST", &format!("{path}/approve"), None).await;
}

/// Issues a standard-rated invoice of `price` (5% VAT) dated `date`, with an optional date of supply, to the company's
/// first customer (made on first use).
async fn sell(b: &mut Browser, base: &str, date: &str, supply: Option<&str>, price: &str) -> Value {
    let listed = b.ok("GET", &format!("{base}/customers"), None).await;
    let first = listed.as_array().or_else(|| listed["items"].as_array()).and_then(|l| l.first()).map(id);
    let customer = match first {
        Some(c) => c,
        None => id(&b
            .ok(
                "POST",
                &format!("{base}/customers"),
                Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                             "address": { "street": "Khalifa St", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
            )
            .await),
    };
    let body = json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "supply_date": supply,
        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work",
        "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] });
    let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
    b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await
}

fn has_check(ret: &Value, code: &str) -> Option<Value> {
    ret["checks"].as_array().unwrap().iter().find(|c| c["code"] == code).cloned()
}

/// B023: statutory deadlines skip the official holidays of the Federal Government (VAT Executive Regulation Art. 1,
/// "Business Day"; FTA VAT Returns User Guide 2.1): the server's list, with an owner's or admin's corrections for
/// their own company only. A filed return keeps the due date it was filed with.
#[tokio::test]
async fn official_holidays_move_open_deadlines() {
    let Some((_, mut owner, base, run)) = setup(true).await else { return };
    let holidays = format!("{base}/tax-settings/holidays");
    let list = owner.ok("GET", &format!("{holidays}?year=2027"), None).await;
    let day = |list: &Value, d: &str| list["holidays"].as_array().unwrap().iter().find(|h| h["day"] == d).cloned();
    let new_year = day(&list, "2027-01-01").unwrap();
    assert_eq!(
        (&new_year["holiday"], &new_year["confirmed"], &new_year["own"]),
        (&json!(true), &json!(true), &json!(false))
    );
    let eid = day(&list, "2027-03-09").unwrap();
    assert_eq!((&eid["confirmed"], &eid["source"]), (&json!(false), &json!("expected")), "a moon-sighting date: {eid}");

    // Q4 2026 is due 28 days after it ends: Thursday 28 January 2027.
    let q4 = format!("{base}/filings/vat/2026-10-01");
    let due =
        async |b: &mut Browser, path: &str| b.ok("GET", path, None).await["due_date"].as_str().unwrap().to_string();
    assert_eq!(due(&mut owner, &q4).await, "2027-01-28");
    owner.ok("PUT", &format!("{holidays}/2027-01-28"), Some(json!({ "name": "Holiday announced late" }))).await;
    assert_eq!(due(&mut owner, &q4).await, "2027-01-29", "the Friday after it");
    owner.ok("PUT", &format!("{holidays}/2027-01-29"), Some(json!({ "name": "Second day" }))).await;
    assert_eq!(due(&mut owner, &q4).await, "2027-02-01", "Friday a holiday too, then the weekend: Monday");
    // The overview lists it while it is due (a company made today lists no period due before then), and the notices of
    // dates still to come: no revenue, so e-invoicing from 1 July 2027 with an ASP by 31 March 2027.
    let overview = owner.ok("GET", &format!("{base}/filings"), None).await;
    let today = fiscenvo::filings::today().to_string();
    if today.as_str() <= "2027-02-01" {
        let listed = overview["vat"].as_array().unwrap().iter().find(|p| p["period_start"] == "2026-10-01").unwrap();
        assert_eq!(listed["due_date"], "2027-02-01");
    }
    let notices = overview["notices"].as_array().unwrap();
    for (code, date) in [("einvoicing_golive", "2027-07-01"), ("einvoicing_asp_deadline", "2027-03-31")] {
        let shown = notices.contains(&json!({ "code": code, "date": date }));
        assert_eq!(shown, today.as_str() <= date, "{code}: {notices:?}");
    }
    // Another company on the server keeps the official list.
    let other = owner
        .ok(
            "POST",
            "/api/companies",
            Some(json!({ "profile": { "legal_name": format!("Second {run} LLC"), "legal_form": "llc", "legal_id_type": "TL",
                "legal_id": "2", "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
                "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } } })),
        )
        .await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    owner.ok("PUT", &format!("/api/companies/{other}/tax-settings"), Some(calendar)).await;
    assert_eq!(due(&mut owner, &format!("/api/companies/{other}/filings/vat/2026-10-01")).await, "2027-01-28");
    // Taking a correction back restores the official list.
    owner.ok("DELETE", &format!("{holidays}/2027-01-29"), None).await;
    assert_eq!(due(&mut owner, &q4).await, "2027-01-29");
    assert_eq!(owner.call("DELETE", &format!("{holidays}/2027-01-29"), None).await.0, StatusCode::NOT_FOUND);
    // An expected date that turned out wrong is switched off for this company, and listed so.
    let list = owner.ok("PUT", &format!("{holidays}/2027-03-09"), Some(json!({ "holiday": false }))).await;
    let eid = day(&list, "2027-03-09").unwrap();
    assert_eq!((&eid["holiday"], &eid["own"], &eid["name"]), (&json!(false), &json!(true), &json!("")));
    for (path, body, field, code) in [
        (format!("{holidays}/2027-13-01"), json!({ "name": "x" }), "day", "invalid_date"),
        (format!("{holidays}/2027-02-02"), json!({ "name": " " }), "name", "required"),
        (format!("{holidays}/2027-02-02"), json!({ "name": "x".repeat(101) }), "name", "too_long"),
    ] {
        let got = refused(owner.call("PUT", &path, Some(body)).await, field);
        assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some(code.to_string())), "{path}");
    }
    let (status, _) = owner.call("GET", &format!("{holidays}?year=1999"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Approval preserves CT period dates and figures. A holiday announced
    // before filing still moves the deadline, as it does on the calendar.
    let ct = format!("{base}/filings/ct/2025-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        owner.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
    }
    owner.ok("POST", &format!("{ct}/approve"), None).await;
    assert_eq!(due(&mut owner, &ct).await, "2026-09-30");
    owner.ok("PUT", &format!("{holidays}/2026-09-30"), Some(json!({ "name": "Before filing" }))).await;
    if fiscenvo::filings::today().year() == 2026 {
        let calendar = owner.ok("GET", &format!("{base}/filings"), None).await;
        let row = calendar["ct"].as_array().unwrap().iter().find(|p| p["period_start"] == "2025-01-01").unwrap();
        assert_eq!(row["due_date"], "2026-10-01");
    }
    assert_eq!(due(&mut owner, &ct).await, "2026-10-01");
    owner
        .ok("POST", &format!("{ct}/mark-filed"), Some(json!({ "reference": "CT-2025","filed_at":"2026-03-01" })))
        .await;
    owner.ok("PUT", &format!("{holidays}/2026-10-01"), Some(json!({ "name": "After filing" }))).await;
    assert_eq!(due(&mut owner, &ct).await, "2026-10-01");

    // A filed return keeps its due date; an open one moves.
    file_vat(&mut owner, &base, "2026-01-01", "2026-04-20").await;
    owner.ok("PUT", &format!("{holidays}/2026-04-28"), Some(json!({ "name": "After filing" }))).await;
    assert_eq!(due(&mut owner, &format!("{base}/filings/vat/2026-01-01")).await, "2026-04-28");
    owner.ok("PUT", &format!("{holidays}/2026-07-28"), Some(json!({ "name": "Open period" }))).await;
    assert_eq!(due(&mut owner, &format!("{base}/filings/vat/2026-04-01")).await, "2026-07-29");
}

/// B024: marking a VAT return filed and a write into its period are serialised on the company row (FTA checklist
/// 2.22): a write that checked the period lock before the filing is refused once the filing commits, and a filing
/// whose books changed after approval is refused, so either the purchase is out of the books or the return stays
/// unfiled.
#[tokio::test]
async fn filing_a_return_and_writes_into_its_period_never_interleave() {
    let Some((_, mut owner, base, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let cid = base["/api/companies/".len()..].to_string();
    let monthly = json!({ "vat_period_months": 1, "vat_first_period_start": "2021-01-01", "ct_year_end_month": 12 });
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(monthly)).await;
    let url = format!("{base}/expenses");
    let trn = Some("100765432100003");

    // A purchase between its lock check and its write when a filing commits: refused, nothing booked.
    let mut held = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR UPDATE").bind(&cid).execute(&mut *held).await.unwrap();
    let write = {
        let mut tab = owner.clone();
        let (url, body) = (url.clone(), expense("2021-01-10", "Office Mart", trn, Some("R-0")));
        tokio::spawn(async move { tab.call("POST", &url, Some(body)).await })
    };
    common::wait_blocked(&db, 1, "books_closed_until FROM companies WHERE id = $1 FOR KEY SHARE").await;
    sqlx::query("UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = $1::uuid")
        .bind(&cid)
        .execute(&mut *held)
        .await
        .unwrap();
    held.commit().await.unwrap();
    assert_eq!(code(write.await.unwrap()), (StatusCode::CONFLICT, Some("period_locked".to_string())));
    assert!(owner.ok("GET", &url, None).await.as_array().unwrap().is_empty());

    // Fifty months, each filed while a purchase dated in it is recorded: exactly one of them goes through.
    let (mut filed, mut booked) = (0, 0);
    for i in 0..50 {
        let start = format!("{}-{:02}-01", 2021 + i / 12, i % 12 + 1);
        approve_vat(&mut owner, &base, &start).await;
        let path = format!("{base}/filings/vat/{start}");
        let file = {
            let mut tab = owner.clone();
            let body = json!({ "reference": format!("FTA-{i}"), "filed_at": "2026-12-01" });
            let path = format!("{path}/mark-filed");
            tokio::spawn(async move { code(tab.call("POST", &path, Some(body)).await) })
        };
        let buy = {
            let mut tab = owner.clone();
            let body = expense(&format!("{}-10", &start[..7]), "Office Mart", trn, Some(&format!("R-{}", i + 1)));
            let url = url.clone();
            tokio::spawn(async move { code(tab.call("POST", &url, Some(body)).await) })
        };
        let (file, buy) = (file.await.unwrap(), buy.await.unwrap());
        let status = owner.ok("GET", &path, None).await["status"].as_str().unwrap().to_string();
        match (file, buy) {
            ((StatusCode::OK, _), (StatusCode::CONFLICT, Some(c))) if c == "period_locked" => {
                assert_eq!(status, "filed");
                filed += 1;
            }
            ((StatusCode::CONFLICT, Some(c)), (StatusCode::CREATED, _)) if c == "changed_since_approval" => {
                assert_eq!(status, "approved", "the return stays unfiled");
                booked += 1;
                // Filed once the approver confirms that the approved figures went to the FTA.
                let body = json!({ "reference": format!("FTA-{i}"), "filed_at": "2026-12-01", "accept_changes": true });
                owner.ok("POST", &format!("{path}/mark-filed"), Some(body)).await;
            }
            other => panic!("month {start}: {other:?}"),
        }
    }
    let purchases = owner.ok("GET", &url, None).await.as_array().unwrap().len();
    assert_eq!(purchases, booked, "no purchase entered a filed month ({filed} filed first)");
    let audit = owner.ok("GET", &format!("{base}/audit?action=filing.filed&limit=500"), None).await;
    let accepted = audit.as_array().unwrap().iter().filter(|a| a["details"]["accepted_changes"] == true).count();
    assert_eq!((audit.as_array().unwrap().len(), accepted), (50, booked));
}

/// B025: box 2 (tourist refunds) for a retailer in the scheme, box 6 as customs prefilled it with the imports
/// recorded kept beside it, and box 7 as a signed net amount and VAT with the customs declaration (FTA VAT Returns
/// User Guide, boxes 2, 6 and 7). They reach boxes 8, 12 and 14, the snapshot and every return file.
#[tokio::test]
async fn boxes_2_6_and_7_as_emaratax_shows_them() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let q2 = format!("{base}/filings/vat/2026-04-01");
    sell(&mut b, &base, "2026-05-10", None, "10000").await;
    let refunds = json!({ "prefilled": { "2": { "amount": "-2000", "vat": "-100" } } });
    let got = refused(b.call("PUT", &q2, Some(refunds.clone())).await, "prefilled.2");
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid".into())), "not in the scheme");
    let scheme = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                         "tourist_refund_scheme": true });
    assert_eq!(b.ok("PUT", &format!("{base}/tax-settings"), Some(scheme)).await["tourist_refund_scheme"], true);
    let positive = json!({ "prefilled": { "2": { "amount": "2000", "vat": "0" } } });
    let got = refused(b.call("PUT", &q2, Some(positive)).await, "prefilled.2.amount");
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range".into())));
    let before = b.ok("GET", &q2, None).await;
    assert_eq!(before["vat"]["payable"], "500.00");
    let f = b.ok("PUT", &q2, Some(refunds)).await;
    assert_eq!(vat_box(&f, "2"), ("-2000.00".into(), "-100.00".into()));
    assert_eq!(vat_box(&f, "8"), ("8000.00".into(), "400.00".into()));
    assert_eq!((&f["vat"]["payable"], &f["prefilled"]["2"]["vat"]), (&json!("400.00"), &json!("-100")));

    // Box 7: an import customs did not report, AED 10,000 and 500 VAT, with its declaration; then VAT only.
    let missing = json!({ "amount": "10000", "vat": "500", "reference": "101-24681357-26", "note": "Import missing from customs data" });
    let f = b.ok("PUT", &q2, Some(json!({ "box7": missing }))).await;
    assert_eq!(vat_box(&f, "7"), ("10000.00".into(), "500.00".into()));
    assert_eq!(vat_box(&f, "8"), ("18000.00".into(), "900.00".into()));
    assert_eq!(f["vat"]["payable"], "900.00");
    let got =
        refused(b.call("PUT", &q2, Some(json!({ "box7": { "amount": "10", "vat": "0.50" } }))).await, "box7.note");
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("required".into())), "a figure needs its reason");
    let f =
        b.ok("PUT", &q2, Some(json!({ "box7": { "amount": "0", "vat": "-25.00", "note": "Customs rounding" } }))).await;
    assert_eq!(vat_box(&f, "7"), ("0.00".into(), "-25.00".into()));
    assert_eq!(f["vat"]["payable"], "375.00");

    // Box 6 as customs prefilled it, 20,000 / 1,000, against an import recorded at 21,000 / 1,050: box 7 is proposed at
    // the difference, and the check lists the imports until box 7 takes it.
    let import = json!({ "date": "2026-05-12", "supplier_name": "Shenzhen Parts Ltd", "supplier_country": "CN",
        "document_number": "SZP-1", "description": "Spare parts", "category": "cost_of_sales", "currency": "AED",
        "net_amount": "21000", "vat_amount": "1050", "treatment": "import_goods", "recoverable_percent": "100",
        "permit_no": "101-26-0012345" });
    let import_id = id(&b.ok("POST", &format!("{base}/expenses"), Some(import)).await);
    let customs = json!({ "prefilled": { "2": { "amount": "-2000", "vat": "-100" }, "6": { "amount": "20000", "vat": "1000" } } });
    let f = b.ok("PUT", &q2, Some(customs)).await;
    assert_eq!(vat_box(&f, "6"), ("20000.00".into(), "1000.00".into()));
    assert_eq!(f["vat"]["recorded_6"], json!({ "amount": "21000.00", "vat": "1050.00" }));
    assert_eq!(f["vat"]["box7_proposed"], json!({ "amount": "1000.00", "vat": "50.00" }));
    let c = has_check(&f, "box6_differs_from_customs").unwrap();
    assert_eq!((&c["severity"], &c["refs"]), (&json!("warning"), &json!([import_id])));
    let accept =
        json!({ "amount": "1000", "vat": "50", "reference": "101-26-0012345", "note": "Customs data incomplete" });
    let f = b.ok("PUT", &q2, Some(json!({ "box7": accept }))).await;
    assert_eq!(
        has_check(&f, "box6_differs_from_customs").unwrap()["severity"],
        "info",
        "box 7 makes up the difference"
    );
    assert_eq!(
        vat_box(&f, "8"),
        ("29000.00".into(), "1450.00".into()),
        "10,000 sold - 2,000 refunded + 21,000 imported"
    );
    // The books hold the import as recorded: what customs and box 7 add is entered in the return only.
    let accounts = &f["vat_accounts"];
    assert_eq!(
        accounts["output"]["entered"], "-100.00",
        "box 2 -100, box 6 -50 against the books, box 7 +50: {accounts}"
    );
    assert_eq!(accounts["ok"], true, "{accounts}");

    // The approved snapshot and every file carry them.
    approve_vat(&mut b, &base, "2026-04-01").await;
    let json_file = String::from_utf8(download(&b, &format!("{q2}/export?format=json")).await).unwrap();
    let doc: Value = serde_json::from_str(&json_file).unwrap();
    let boxes = doc["figures"]["boxes"].as_array().unwrap();
    let row = |id: &str| boxes.iter().find(|x| x["box"] == id).unwrap().clone();
    assert_eq!((&row("2")["vat"], &row("7")["amount"]), (&json!("-100.00"), &json!("1000.00")));
    assert_eq!(doc["figures"]["import_adjustment"]["reference"], "101-26-0012345");
    let csv = String::from_utf8(download(&b, &format!("{q2}/export?format=csv")).await).unwrap();
    assert!(
        csv.contains("\"2\",\"Tax refunds provided to tourists") && csv.contains("\"-2000.00\",\"-100.00\""),
        "{csv}"
    );
    assert!(csv.contains("\"box7_reference\",\"101-26-0012345\"") && csv.contains("\"box6_recorded_vat\",\"1050.00\""));
    let xml = String::from_utf8(download(&b, &format!("{q2}/export?format=xml")).await).unwrap();
    assert!(xml.contains("<ImportAdjustment><Reference>101-26-0012345</Reference>") && xml.contains("<RecordedBox6>"));
    assert!(!b.ok("GET", &q2, None).await["changed_since_approval"].as_bool().unwrap());
    // The FAF lists the import as recorded; box 7 has no row of its own.
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-04-01&to=2026-06-30"), None).await;
    let summary = &faf["summary"];
    assert_eq!(summary["reverse_charge"], json!({ "listed": "1050.00", "return": "1050.00", "ok": true }));
    assert!(summary["warnings"].as_array().unwrap().contains(&json!("box7_not_in_faf")), "{summary}");

    // A return stored before box 7 had an amount keeps its VAT-only figure.
    let q3 = format!("{base}/filings/vat/2026-07-01");
    let f = b.ok("PUT", &q3, Some(json!({ "adjustments": { "7": "25" } }))).await;
    assert_eq!((vat_box(&f, "7"), &f["vat"]["payable"]), (("0.00".into(), "25.00".into()), &json!("25.00")));
    assert!(f["vat"].get("import_adjustment").is_none() && f["vat"].get("recorded_6").is_none());

    // Customs has reported none of the quarter's imports yet: box 6 is 0 as EmaraTax shows it (kept, not taken for
    // "not entered"), and box 7 is proposed at every import recorded.
    let late = json!({ "date": "2026-08-12", "supplier_name": "Shenzhen Parts Ltd", "supplier_country": "CN",
        "document_number": "SZP-2", "description": "Spare parts", "category": "cost_of_sales", "currency": "AED",
        "net_amount": "4000", "vat_amount": "200", "treatment": "import_goods", "recoverable_percent": "100",
        "permit_no": "101-26-0099999" });
    b.ok("POST", &format!("{base}/expenses"), Some(late)).await;
    let f = b.ok("PUT", &q3, Some(json!({ "prefilled": { "6": { "amount": "0", "vat": "0" } } }))).await;
    assert_eq!((vat_box(&f, "6"), &f["prefilled"]["6"]["vat"]), (("0.00".into(), "0.00".into()), &json!("0")));
    assert_eq!(f["vat"]["box7_proposed"], json!({ "amount": "4000.00", "vat": "200.00" }));
    assert_eq!(has_check(&f, "box6_differs_from_customs").unwrap()["severity"], "warning");

    // No import recorded in the quarter: customs' figure still differs from it, and the check names box 6 itself.
    // Box 6 is customs-prefilled on EmaraTax and cannot carry prior-period corrections (import adjustments go in box 7).
    let q4 = format!("{base}/filings/vat/2026-10-01");
    let f = b.ok("PUT", &q4, Some(json!({ "prefilled": { "6": { "amount": "5000", "vat": "250" } } }))).await;
    assert_eq!(f["vat"]["box7_proposed"], json!({ "amount": "-5000.00", "vat": "-250.00" }));
    let c = has_check(&f, "box6_differs_from_customs").expect("customs reported an import none of the purchases is");
    assert_eq!((&c["severity"], &c["refs"]), (&json!("warning"), &json!(["6"])));
    let correction =
        json!([{ "period": "2026-07-01", "box": "6", "amount": "1000", "vat": "50", "note": "Import left out" }]);
    let got = refused(b.call("PUT", &q4, Some(json!({ "corrections": correction }))).await, "corrections.0.box");
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid".into())));
}

/// B026: corrections the law sends to a voluntary disclosure stop the approval (Executive Regulation of the Tax
/// Procedures Law Art. 10(1); FTA Decision 8/2024), a lower tax is information only, and the return a correction belongs
/// in follows from the day the error was found.
#[tokio::test]
async fn corrections_the_law_routes_to_a_voluntary_disclosure() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let q2 = format!("{base}/filings/vat/2026-04-01");
    let row = |b: &str, amount: &str, vat: &str| json!({ "period": "2026-01-01", "box": b, "amount": amount, "vat": vat, "note": "Error found" });
    let checks = async |b: &mut Browser, rows: Value| -> Value {
        let f = b.ok("PUT", &q2, Some(json!({ "adjustments": {}, "corrections": rows }))).await;
        let codes: Vec<String> = f["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["code"].as_str().unwrap().starts_with("correction_"))
            .map(|c| format!("{}:{}", c["code"].as_str().unwrap(), c["severity"].as_str().unwrap()))
            .collect();
        json!(codes)
    };
    for (rows, want) in [
        // Exactly AED 10,000 more payable tax: corrected in this return.
        (json!([row("1b", "200000", "10000.00")]), json!([])),
        // One fils more: a voluntary disclosure.
        (json!([row("1b", "200000.20", "10000.01")]), json!(["correction_needs_voluntary_disclosure:error"])),
        // AED 50,000 moved from Dubai to Abu Dhabi, no tax difference (Decision 8/2024 Art. 1(1)).
        (
            json!([row("1b", "-50000", "-2500"), row("1a", "50000", "2500")]),
            json!(["correction_no_tax_difference:error"]),
        ),
        // Zero-rated supplies understated (Art. 1(2)).
        (json!([row("4", "50000", "0")]), json!(["correction_no_tax_difference:error"])),
        // A standard-rated sale reported as zero-rated: 500 of tax, an ordinary correction.
        (json!([row("4", "-10000", "0"), row("1b", "10000", "500")]), json!([])),
        (json!([row("1b", "2000", "100")]), json!([])),
        // Input tax left out: the payable tax was too high, a voluntary disclosure is optional.
        (json!([row("9", "2000", "100")]), json!(["correction_in_taxpayers_favour:info"])),
        // Lower by AED 10,000 exactly: still this return; by one fils more, a disclosure (FTA VAT Returns User Guide,
        // boxes 1 and 9: AED 10,000 or less either way).
        (json!([row("9", "200000", "10000.00")]), json!(["correction_in_taxpayers_favour:info"])),
        (json!([row("9", "200000.20", "10000.01")]), json!(["correction_needs_voluntary_disclosure:error"])),
        (json!([row("1b", "-200000.20", "-10000.01")]), json!(["correction_needs_voluntary_disclosure:error"])),
        // One period's rows add up: 6,000 + 6,000 is above the limit.
        (
            json!([row("1b", "120000", "6000"), row("1a", "120000", "6000")]),
            json!(["correction_needs_voluntary_disclosure:error"]),
        ),
    ] {
        assert_eq!(checks(&mut b, rows.clone()).await, want, "{rows}");
    }
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q2}/confirm"), Some(json!({ "item": item }))).await;
    }
    // A return is named by its first day: two days of the same quarter would split its corrections in two under the
    // AED 10,000 limit (6,000 + 6,000), and a disclosure of it would not see them.
    let on =
        |day: &str| json!({ "period": day, "box": "1b", "amount": "120000", "vat": "6000", "note": "Error found" });
    for day in ["2026-01-02", "2026-02-01", "2026-03-31"] {
        let got = refused(
            b.call("PUT", &q2, Some(json!({ "corrections": [on("2026-01-01"), on(day)] }))).await,
            "corrections.1.period",
        );
        assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range".into())), "{day}");
    }
    let f = b.ok("PUT", &q2, Some(json!({ "corrections": [on("2026-01-01"), on("2025-10-01")] }))).await;
    assert!(has_check(&f, "correction_needs_voluntary_disclosure").is_none(), "two returns, 6,000 each");
    for rows in [
        json!([row("1b", "200000.20", "10000.01")]),
        json!([row("5", "1000", "0")]),
        json!([row("9", "200000.20", "10000.01")]),
    ] {
        b.ok("PUT", &q2, Some(json!({ "adjustments": {}, "corrections": rows }))).await;
        let (status, err) = code(b.call("POST", &format!("{q2}/approve"), None).await);
        assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("voluntary_disclosure_required")));
    }
    b.ok("PUT", &q2, Some(json!({ "adjustments": {}, "corrections": [row("9", "2000", "100")] }))).await;
    assert_eq!(b.ok("POST", &format!("{q2}/approve"), None).await["status"], "approved", "information only");
    b.ok("POST", &format!("{q2}/reopen"), None).await;

    // Found on 10 April 2026, when the Q1 return was not due yet (28 April): an error of Q4 2025 belongs in Q1, not Q2.
    let found = |on: &str| json!([{ "period": "2025-10-01", "box": "1b", "amount": "100", "vat": "5", "note": "x", "found_on": on }]);
    assert_eq!(checks(&mut b, found("2026-04-10")).await, json!(["correction_later_than_required:warning"]));
    assert_eq!(checks(&mut b, found("2026-05-10")).await, json!([]), "found in Q2, after Q1 was due");
    let q1 = format!("{base}/filings/vat/2026-01-01");
    let f = b.ok("PUT", &q1, Some(json!({ "adjustments": {}, "corrections": found("2026-04-10") }))).await;
    assert!(has_check(&f, "correction_later_than_required").is_none());
    let got = refused(
        b.call("PUT", &q2, Some(json!({ "corrections": found("2099-01-01") }))).await,
        "corrections.0.found_on",
    );
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range".into())));
    let got =
        refused(b.call("PUT", &q2, Some(json!({ "corrections": found("someday") }))).await, "corrections.0.found_on");
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_date".into())));
}

/// B027: the return against the books (RD 3.2.2-3.2.3): income a manual journal credits is flagged, and the VAT
/// accounts reconcile with boxes 12 and 13, the difference split into what the return enters by hand and timing.
#[tokio::test]
async fn the_return_reconciles_with_the_vat_accounts() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let q2 = format!("{base}/filings/vat/2026-04-01");
    sell(&mut b, &base, "2026-05-10", None, "1000").await;
    b.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense("2026-05-11", "Office Mart", Some("100765432100003"), Some("R-1"))),
    )
    .await;
    let f = b.ok("GET", &q2, None).await;
    let accounts = &f["vat_accounts"];
    assert_eq!(accounts["output"]["books"], "50.00", "{accounts}");
    assert_eq!(accounts["input"]["books"], "5.00");
    assert_eq!((&accounts["ok"], &accounts["basis"]), (&json!(true), &json!("accrual")));
    assert_eq!(accounts["output"]["unexplained"], "0.00");
    // Delivered in Q1, invoiced in Q2: in the Q1 return and, booked on its date of supply (B179), in the Q1 books.
    sell(&mut b, &base, "2026-04-02", Some("2026-03-30"), "2000").await;
    let f = b.ok("GET", &q2, None).await;
    assert_eq!((&f["vat_accounts"]["output"]["timing"], &f["vat_accounts"]["ok"]), (&json!("0.00"), &json!(true)));
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(
        (&q1["vat_accounts"]["output"]["books"], &q1["vat_accounts"]["output"]["timing"]),
        (&json!("100.00"), &json!("0.00"))
    );
    assert_eq!(q1["vat_accounts"]["ok"], true);
    // A correction of an earlier return and a bad debt adjustment book nothing.
    let corrections =
        json!([{ "period": "2026-01-01", "box": "1b", "amount": "400", "vat": "20", "note": "Left out" }]);
    let f = b.ok("PUT", &q2, Some(json!({ "adjustments": { "1b": "-10" }, "corrections": corrections }))).await;
    assert_eq!((&f["vat_accounts"]["output"]["entered"], &f["vat_accounts"]["ok"]), (&json!("10.00"), &json!(true)));

    // Income booked by a journal reaches no box: flagged, not refused (opening balances and accruals do it too).
    let journal = json!({ "date": "2026-05-20", "memo": "Consulting fee", "lines": [{ "account": "1000", "debit": "1000" }, { "account": "4000", "credit": "1000" }] });
    let jid = b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await["id"].as_str().unwrap().to_string();
    let c = has_check(&b.ok("GET", &q2, None).await, "income_outside_documents").unwrap();
    assert_eq!((&c["severity"], &c["refs"]), (&json!("warning"), &json!([jid])));
    assert!(has_check(&q1, "income_outside_documents").is_none(), "another period");

    // On the cash basis the books hold VAT when paid: the rest is timing.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "basis": "cash" }))).await;
    let f = b.ok("GET", &q2, None).await;
    let output = &f["vat_accounts"]["output"];
    assert_eq!(
        (&output["books"], &f["vat_accounts"]["basis"], &f["vat_accounts"]["ok"]),
        (&json!("0.00"), &json!("cash"), &json!(true)),
        "{f}"
    );
    assert_eq!(output["timing"], "50.00", "the May sale is not paid yet: {output}");
    assert_eq!(f["vat_accounts"]["input"]["timing"], "0.00", "a purchase without payment details is paid on its date");

    // The FAF of the quarter reconciles the reverse charge and the VAT accounts too.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "basis": "accrual" }))).await;
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-04-01&to=2026-06-30"), None).await;
    let s = &faf["summary"];
    assert_eq!(
        (&s["vat_accounts"]["ok"], &s["reverse_charge"]["ok"], &s["ok"]),
        (&json!(true), &json!(true), &json!(true)),
        "{s}"
    );
    assert!(!s["warnings"].as_array().unwrap().contains(&json!("box7_not_in_faf")));
}

/// The refs and severity of check `code`, if raised.
fn refs_of(ret: &Value, code: &str) -> Option<(String, Vec<String>)> {
    let c = has_check(ret, code)?;
    Some((
        c["severity"].as_str()?.to_string(),
        c["refs"].as_array()?.iter().filter_map(|r| r.as_str().map(str::to_string)).collect(),
    ))
}

/// B042: input tax needs its evidence (Decree-Law Art. 55(1)): a tax invoice on file; in e-invoice form once both the
/// supplier and the company are on the e-invoicing system (Art. 55(1)(c), 65(5); MD 244/2025 as amended by MD
/// 66/2026); for the reverse charge and imports, the supplier's invoice and the customs declaration that replaced the
/// self-invoice from 1 January 2026 (Art. 48(1) as replaced by Decree-Law 16/2025). Warnings, never a refusal.
#[tokio::test]
async fn evidence_of_input_tax() {
    let Some((_, mut b, base, run)) = setup(true).await else { return };
    // AED 50 million of revenue in the Accounting Period that decides the phase (2025, ended before 30 October 2026):
    // the company is on the system from 1 January 2027.
    sell(&mut b, &base, "2025-06-01", None, "50000000").await;
    let typed = async |b: &mut Browser, date: &str, trn: &str, n: &str| {
        id(&b
            .ok("POST", &format!("{base}/expenses"), Some(expense(date, "Gulf Paper Trading", Some(trn), Some(n))))
            .await)
    };
    let quarter = async |b: &mut Browser, start: &str| b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await;
    // Typed in from a supplier whose phase is unknown, before 1 July 2027: information.
    let unknown = typed(&mut b, "2027-06-30", "100222333400003", "T-1").await;
    assert_eq!(
        refs_of(&quarter(&mut b, "2027-04-01").await, "expense_without_einvoice"),
        Some(("info".into(), vec![unknown.clone()]))
    );
    // A supplier one of whose e-invoices was converted here is on the system from that day: warning. The converted
    // purchase itself (linked, its XML on file) is never listed.
    let xml = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/supplier-invoice.xml"))
        .unwrap()
        .replace("2026-12-10", "2027-04-01")
        .replace("2027-01-09", "2027-05-01")
        .replace("GP-2026-0412", &format!("EI-{run}"))
        .replace("100123456700003", "100765432100003");
    let inbound = b.ok("POST", &format!("{base}/inbound"), Some(json!({ "xml": xml }))).await;
    let converted = b.ok("POST", &format!("{base}/inbound/{}/convert", id(&inbound)), Some(json!({}))).await;
    let converted = id(&converted["expense"]);
    // Converted as received today: from then (`filings::tests::typed_purchases_warn_from_the_suppliers_day_on_the_system`
    // has the days around it).
    let day = fiscenvo::filings::today().max(time::macros::date!(2027 - 05 - 01));
    let known = typed(&mut b, &day.to_string(), "100765432100003", "T-2").await;
    let month = time::Month::try_from((u8::from(day.month()) - 1) / 3 * 3 + 1).unwrap();
    let start = time::Date::from_calendar_date(day.year(), month, 1).unwrap().to_string();
    let q2 = quarter(&mut b, &start).await;
    let (severity, refs) = refs_of(&q2, "expense_without_einvoice").unwrap();
    assert_eq!(severity, "warning");
    assert!(refs.contains(&known) && !refs.contains(&converted), "{refs:?}");
    // No file attached: the tax invoice is not on file. The converted one has its XML.
    let (_, missing) = refs_of(&q2, "expense_without_tax_invoice").unwrap();
    assert!(missing.contains(&known) && !missing.contains(&converted), "{missing:?}");
    let pdf = json!({ "file": format!("data:application/pdf;base64,{}", "JVBERi0xLjQK") });
    b.ok("PUT", &format!("{base}/expenses/{known}/attachment"), Some(pdf.clone())).await;
    let missing = refs_of(&quarter(&mut b, &start).await, "expense_without_tax_invoice").map(|r| r.1);
    assert!(!missing.as_ref().is_some_and(|m| m.contains(&known)), "{missing:?}");
    // From 1 July 2027 everyone is on it: a warning; a supplier whose profile says it starts later (an excluded
    // person) is not listed before that day.
    let july = typed(&mut b, "2027-07-01", "100222333400003", "T-3").await;
    let later = json!({ "name": "Air Cargo LLC", "trn": "100222333444003", "einvoicing_since": "2027-09-01" });
    b.ok("POST", &format!("{base}/suppliers"), Some(later)).await;
    let excluded = typed(&mut b, "2027-08-01", "100222333444003", "T-4").await;
    let (severity, refs) = refs_of(&quarter(&mut b, "2027-07-01").await, "expense_without_einvoice").unwrap();
    assert_eq!((severity.as_str(), refs.contains(&july), refs.contains(&excluded)), ("warning", true, false));
    let bad = json!({ "name": "Air Cargo Two LLC", "einvoicing_since": "2027-13-01" });
    assert_eq!(
        refused(b.call("POST", &format!("{base}/suppliers"), Some(bad)).await, "einvoicing_since").1,
        Some("invalid_date".into())
    );

    // Reverse charge from 1 January 2026 without the supplier's invoice; an import without its customs declaration.
    let rc = |date: &str, n: &str| {
        let mut e = expense(date, "Cloud Services Inc", None, Some(n));
        (e["supplier_country"], e["treatment"]) = (json!("US"), json!("reverse_charge"));
        e
    };
    let rc_2026 = id(&b.ok("POST", &format!("{base}/expenses"), Some(rc("2026-03-01", "RC-1"))).await);
    b.ok("POST", &format!("{base}/expenses"), Some(rc("2025-12-31", "RC-0"))).await;
    let import = |n: &str, permit: Option<&str>| {
        let mut e = expense("2026-03-05", "Shenzhen Parts Ltd", None, Some(n));
        (e["supplier_country"], e["treatment"], e["customs"], e["permit_no"]) =
            (json!("CN"), json!("import_goods"), json!("reverse_charge"), json!(permit));
        e
    };
    let documented = id(&b.ok("POST", &format!("{base}/expenses"), Some(import("IM-1", Some("10120231234567")))).await);
    let no_permit = id(&b.ok("POST", &format!("{base}/expenses"), Some(import("IM-2", None))).await);
    for e in [&documented, &no_permit] {
        b.ok("PUT", &format!("{base}/expenses/{e}/attachment"), Some(pdf.clone())).await;
    }
    let (severity, refs) =
        refs_of(&quarter(&mut b, "2026-01-01").await, "expense_reverse_charge_undocumented").unwrap();
    assert_eq!(severity, "warning");
    assert!(refs.contains(&rc_2026) && refs.contains(&no_permit) && !refs.contains(&documented), "{refs:?}");
    assert!(has_check(&quarter(&mut b, "2025-10-01").await, "expense_reverse_charge_undocumented").is_none());
    b.ok("PUT", &format!("{base}/expenses/{rc_2026}/attachment"), Some(pdf)).await;
    let (_, refs) = refs_of(&quarter(&mut b, "2026-01-01").await, "expense_reverse_charge_undocumented").unwrap();
    assert_eq!(refs, vec![no_permit]);
}

// ---------------------------------------------------------------------------------------------------------------
// Round 10, track q: the FTA account, voluntary disclosures, corrections of Corporate Tax and Excise, registration
// thresholds, deferred input VAT, the tax archive, the period-close checklist.
// ---------------------------------------------------------------------------------------------------------------

/// Debit minus credit of `code` in the accrual trial balance at `as_of`.
async fn balance(b: &mut Browser, base: &str, as_of: &str, code: &str) -> String {
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}&basis=accrual"), None).await;
    let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
    let n = |v: &Value| v.as_str().unwrap_or("0").parse::<rust_decimal::Decimal>().unwrap();
    row.map_or("0.00".into(), |r| format!("{:.2}", n(&r["debit"]) - n(&r["credit"])))
}

/// A member of the company in `role`.
async fn member(app: &Router, owner: &mut Browser, base: &str, role: &str, run: &str) -> Browser {
    let email = format!("{role}-{run}@falcon.ae");
    let inv = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut m = Browser::new(app);
    m.register(role, &email, PW).await;
    m.ok("POST", "/api/invitations/accept", Some(json!({ "token": inv["token"] }))).await;
    m
}

/// B094: what each filed return owes the FTA, payments in parts (one through a bank line), the credit of a return in
/// the company's favour with its five-year clock, the FTA's offsets, a refund requested, decided and paid, and the
/// reminder of a filed but unpaid return.
#[tokio::test]
async fn the_fta_account_follows_payments_credits_and_refunds() {
    let Some((app, mut b, base, run)) = setup(true).await else { return };
    let acc = format!("{base}/tax-account");
    let entries = format!("{acc}/entries");
    // Q1 2026: 8,000 of input tax and no sales, a credit to 31 March 2031.
    let mut steel = expense("2026-02-10", "Steel Works", Some("100234567800003"), Some("SW-1"));
    (steel["net_amount"], steel["vat_amount"]) = (json!("160000"), json!("8000"));
    b.ok("POST", &format!("{base}/expenses"), Some(steel)).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let a = b.ok("GET", &acc, None).await;
    let lot = &a["lots"][0];
    assert_eq!(
        (lot["amount"].as_str(), lot["expires_on"].as_str(), lot["state"].as_str(), a["available"]["vat"].as_str()),
        (Some("8000.00"), Some("2031-03-31"), Some("available"), Some("8000.00")),
        "{a}"
    );
    // Q2: 3,000 payable, offset by the FTA from the credit; 5,000 left on the same clock.
    sell(&mut b, &base, "2026-05-10", None, "60000").await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let a = b.ok("GET", &acc, None).await;
    let q2 = a["obligations"].as_array().unwrap().iter().find(|o| o["period_start"] == "2026-04-01").unwrap().clone();
    assert_eq!(
        (q2["offset"].as_str(), q2["outstanding"].as_str(), q2["state"].as_str()),
        (Some("3000.00"), Some("0.00"), Some("paid"))
    );
    assert_eq!(
        (a["lots"][0]["remaining"].as_str(), a["lots"][0]["expires_on"].as_str()),
        (Some("5000.00"), Some("2031-03-31"))
    );

    // A refund of 2,000: requested, paid, then its decision recorded; more than the credit is refused.
    let entry = |e: &str, amount: &str, on: &str| json!({ "entry": e, "kind": "vat", "amount": amount, "on_date": on });
    let mut too_much = entry("refund_requested", "5000.01", "2026-08-01");
    too_much["reference"] = json!("VAT311-1");
    assert_eq!(
        refused(b.call("POST", &entries, Some(too_much)).await, "amount"),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("above_available_credit".into()))
    );
    let a = b.ok("POST", &entries, Some(entry("refund_requested", "2000", "2026-08-01"))).await;
    let refund = a["refunds"][0]["id"].clone();
    let answer = |e: &str, amount: &str, on: &str| {
        let mut x = entry(e, amount, on);
        x["refund_id"] = refund.clone();
        x
    };
    assert_eq!(
        refused(b.call("POST", &entries, Some(answer("refund_decided", "2000.01", "2026-09-01"))).await, "amount")
            .1
            .as_deref(),
        Some("above_requested")
    );
    // Paid before its decision was recorded: a decision for less than was paid would make a credit of money paid out.
    b.ok("POST", &entries, Some(answer("refund_paid", "2000", "2026-08-20"))).await;
    assert_eq!(
        refused(b.call("POST", &entries, Some(answer("refund_decided", "1999.99", "2026-09-01"))).await, "amount")
            .1
            .as_deref(),
        Some("below_paid")
    );
    let a = b.ok("POST", &entries, Some(answer("refund_decided", "2000", "2026-09-01"))).await;
    assert_eq!(
        (a["refunds"][0]["status"].as_str(), a["lots"][0]["remaining"].as_str()),
        (Some("paid"), Some("3000.00"))
    );

    // Q3: 10,000 payable, 3,000 of credit left: 7,000 outstanding after the due date (28 October).
    sell(&mut b, &base, "2026-08-15", None, "200000").await;
    file_vat(&mut b, &base, "2026-07-01", "2026-10-20").await;
    let q3 = |a: &Value| {
        a["obligations"].as_array().unwrap().iter().find(|o| o["period_start"] == "2026-07-01").unwrap().clone()
    };
    let o = q3(&b.ok("GET", &acc, None).await);
    assert_eq!(
        (o["offset"].as_str(), o["outstanding"].as_str(), o["state"].as_str()),
        (Some("3000.00"), Some("7000.00"), Some("overdue"))
    );
    assert!(o["penalty_estimate"].as_str().is_some(), "14% a year from 29 October 2026: {o}");
    // Filed but unpaid: still overdue on the tax calendar (its last five periods, so until Q4 2027 starts), with a notice.
    let overview = b.ok("GET", &format!("{base}/filings"), None).await;
    if fiscenvo::filings::today().to_string().as_str() < "2027-10-01" {
        let periods = overview["vat"].as_array().unwrap();
        let row = periods.iter().find(|p| p["period_start"] == "2026-07-01").unwrap().clone();
        assert_eq!(
            (row["status"].as_str(), row["state"].as_str(), row["outstanding"].as_str()),
            (Some("filed"), Some("overdue"), Some("7000.00"))
        );
    }
    assert!(overview["notices"].as_array().unwrap().iter().any(|n| n["code"] == "tax_unpaid"), "{overview}");

    // One reminder by email, once.
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    let (smtp, inbox) = reminder_server();
    let mut cfg = test_config(url.clone());
    cfg.smtp_url = Some(smtp);
    let mailing = AppState::new(fiscenvo::db::connect(&url).await.unwrap(), cfg);
    fiscenvo::tax_account::send_reminders(&mailing).await.unwrap();
    let to = format!("owner-{run}@falcon.ae");
    let mail = common::without_ids(&mail_to(&inbox, &to).await).replace(&run, "");
    let unpaid = "The VAT return for the period ending 2026-09-30 was due on 2026-10-28 and is not paid in full";
    assert!(mail.contains(unpaid) && !mail.contains("7000"), "without the company key, so without the amount: {mail}");
    let before = inbox.lock().unwrap().iter().filter(|m| m.contains(&to)).count();
    fiscenvo::tax_account::send_reminders(&mailing).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(inbox.lock().unwrap().iter().filter(|m| m.contains(&to)).count(), before, "sent once");

    // Paid in two parts: 4,000 recorded, 3,000 by a bank line categorised to 2100 with the return it pays.
    let mut part = entry("payment", "4000", "2026-10-25");
    part["period_start"] = json!("2026-07-01");
    b.ok("POST", &entries, Some(part)).await;
    let account = b
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })),
        )
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               02/11/2026;FTA VAT PAYMENT;VAT3;3000.00;;7000.00\n";
    b.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", id(&account)),
        Some(json!({ "content": csv, "filename": "s" })),
    )
    .await;
    let lines = b.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let line = id(lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "VAT3").unwrap());
    let categorise = format!("{base}/bank/transactions/{line}/categorise");
    let unfiled = json!({ "account": "2100", "tax_period": "2026-10-01" });
    assert_eq!(refused(b.call("POST", &categorise, Some(unfiled)).await, "tax_period").1.as_deref(), Some("not_filed"));
    b.ok("POST", &categorise, Some(json!({ "account": "2100", "tax_period": "2026-07-01" }))).await;
    let o = q3(&b.ok("GET", &acc, None).await);
    assert_eq!(
        (o["paid"].as_str(), o["outstanding"].as_str(), o["state"].as_str(), o["settled_on"].as_str()),
        (Some("7000.00"), Some("0.00"), Some("paid"), Some("2026-11-02"))
    );
    let overview = b.ok("GET", &format!("{base}/filings"), None).await;
    if fiscenvo::filings::today().to_string().as_str() < "2027-10-01" {
        let periods = overview["vat"].as_array().unwrap();
        let row = periods.iter().find(|p| p["period_start"] == "2026-07-01").unwrap().clone();
        assert_eq!(row["state"], "done", "paid: reminders stop");
    }
    // The line's payment goes with its categorisation.
    b.ok("POST", &format!("{base}/bank/transactions/{line}/reset"), None).await;
    assert_eq!(q3(&b.ok("GET", &acc, None).await)["outstanding"], "3000.00");

    // Owners and admins record; filing's assessment stays; every entry is audited without amounts.
    let mut accountant = member(&app, &mut b, &base, "accountant", &run).await;
    assert_eq!(
        accountant.call("POST", &entries, Some(entry("offset", "1", "2026-11-01"))).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(accountant.ok("GET", &acc, None).await["obligations"].is_array());
    let a = b.ok("GET", &acc, None).await;
    let assessed = a["entries"].as_array().unwrap().iter().find(|e| e["entry"] == "assessed").unwrap();
    let (status, err) = code(b.call("DELETE", &format!("{entries}/{}", id(assessed)), None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("assessed")));
    let audit = b.ok("GET", &format!("{base}/audit?action=tax_account."), None).await;
    let added: Vec<&Value> =
        audit.as_array().unwrap().iter().filter(|x| x["action"] == "tax_account.entry_added").collect();
    assert!(added.len() >= 4 && added.iter().all(|x| x["details"].get("amount").is_none()), "{audit}");
    // A payment for a return not filed here is refused.
    let mut stray = entry("payment", "10", "2026-11-01");
    stray["period_start"] = json!("2026-10-01");
    assert_eq!(refused(b.call("POST", &entries, Some(stray)).await, "period_start").1.as_deref(), Some("not_filed"));
}

/// What a company owes the FTA is sealed with its key; the daily reminders, which have no key, still go out. Entries of
/// before that are read as they are, remind as well, and are sealed by the next visit, once.
#[tokio::test]
async fn the_fta_account_is_sealed_and_entries_made_before_with_it() {
    let Some((_, mut b, base, run)) = setup(true).await else { return };
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let cid: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let acc = format!("{base}/tax-account");
    let entries = format!("{acc}/entries");
    sell(&mut b, &base, "2026-01-10", None, "20000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await; // 1,000 to pay by 28 April 2026
    let today = fiscenvo::filings::today();
    let opening = json!({ "entry": "opening", "kind": "ct", "on_date": today.to_string(), "amount": "71234567.89",
                          "reference": format!("REF-{run}"), "origin_end": (today - time::Duration::days(1810)).to_string() });
    b.ok("POST", &entries, Some(opening)).await;
    let before = b.ok("GET", &acc, None).await;
    let sealed = async || -> (i64, i64) {
        sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE data IS NOT NULL AND amount IS NULL AND reference IS NULL) \
             FROM tax_account_entries WHERE company_id = $1",
        )
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap()
    };
    assert_eq!(sealed().await, (2, 2));
    // What the reminders read: still owed, and the credit's last day (the end of 2026 at the earliest).
    let marks = async || -> Vec<(String, Option<time::Date>, Option<time::Date>)> {
        sqlx::query_as(
            "SELECT entry, settled_on, credit_until FROM tax_account_entries WHERE company_id = $1 ORDER BY entry",
        )
        .bind(cid)
        .fetch_all(&db)
        .await
        .unwrap()
    };
    let lot = &before["lots"][0];
    let until = fiscenvo::validate::parse_date(lot["refund_by"].as_str().unwrap());
    let marked = vec![("assessed".to_string(), None, None), ("opening".to_string(), None, until)];
    assert_eq!(marks().await, marked);

    // As an older version left them.
    for e in before["entries"].as_array().unwrap() {
        sqlx::query(
            "UPDATE tax_account_entries SET data = NULL, amount = $2::numeric, reference = $3, settled_on = NULL, \
             credit_until = NULL WHERE id = $1::uuid",
        )
        .bind(e["id"].as_str().unwrap())
        .bind(e["amount"].as_str().unwrap())
        .bind(e["reference"].as_str())
        .execute(&db)
        .await
        .unwrap();
    }
    assert_eq!(b.ok("GET", &acc, None).await, before, "read as they are");
    let (smtp, inbox) = reminder_server();
    let mut cfg = test_config(url.clone());
    cfg.smtp_url = Some(smtp);
    let mailing = AppState::new(db.clone(), cfg);
    fiscenvo::tax_account::send_reminders(&mailing).await.unwrap();
    let to = format!("To: owner-{run}@falcon.ae");
    let days = (until.unwrap() - today).whole_days();
    let mut mails: Vec<String> = Vec::new();
    for _ in 0..200 {
        mails = inbox.lock().unwrap().iter().filter(|m| m.contains(&to)).map(|m| common::decode_mail(m)).collect();
        if mails.len() > usize::from(days <= 90) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(mails.iter().any(|m| m.contains("is not paid in full")), "{mails:?}");
    assert_eq!(mails.iter().any(|m| m.contains("can be claimed for refund until")), days <= 90, "{mails:?}");
    assert!(mails.iter().all(|m| !m.contains("71234567") && !m.contains("1000.00")), "{mails:?}");
    assert_eq!((sealed().await, marks().await), ((2, 0), marked.clone()), "no key, nothing sealed");

    b.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!((sealed().await, marks().await), ((2, 2), marked));
    assert_eq!(b.ok("GET", &acc, None).await, before);
    b.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(b.ok("GET", &acc, None).await, before, "readable under the new key");
    // Paid: the return is marked settled on that day, and owed again when the payment is taken back.
    let payment = json!({ "entry": "payment", "kind": "vat", "amount": "1000", "on_date": "2026-05-04", "period_start": "2026-01-01" });
    let paid = b.ok("POST", &entries, Some(payment)).await;
    let settled = marks().await.into_iter().find(|m| m.0 == "assessed").unwrap().1;
    assert_eq!(settled, Some(time::macros::date!(2026 - 05 - 04)));
    let payment = paid["entries"].as_array().unwrap().iter().find(|e| e["entry"] == "payment").unwrap().clone();
    b.ok("DELETE", &format!("{entries}/{}", id(&payment)), None).await;
    assert_eq!(marks().await.into_iter().find(|m| m.0 == "assessed").unwrap().1, None);
}

/// The refund side of the FTA account: box 15 asks for the return's credit when it is filed; a refund is decided once
/// and paid within what was approved, by a bank line on 2100 of exactly that amount coming in; neither the request nor
/// the line's entry is removed while something hangs on it. A penalty for a filed return, a credit from before the app
/// (which needs the end of its period, and lapses five years after it with a notice and one reminder), and the refund
/// application's largest purchases (VAT311).
#[tokio::test]
async fn fta_refunds_by_bank_line_and_their_guards() {
    let Some((_, mut b, base, run)) = setup(true).await else { return };
    let acc = format!("{base}/tax-account");
    let entries = format!("{acc}/entries");
    let mut steel = expense("2026-02-10", "Steel Works", Some("100234567800003"), Some("SW-1"));
    (steel["net_amount"], steel["vat_amount"]) = (json!("160000"), json!("8000"));
    b.ok("POST", &format!("{base}/expenses"), Some(steel)).await;
    b.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense("2026-03-01", "Office Mart", Some("100111222333003"), Some("OM-1"))),
    )
    .await;
    b.ok("PUT", &format!("{base}/filings/vat/2026-01-01"), Some(json!({ "refund_requested": true }))).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let a = b.ok("GET", &acc, None).await;
    let refund = a["refunds"][0].clone();
    assert_eq!(
        (refund["amount"].as_str(), refund["submitted_on"].as_str(), a["available"]["vat"].as_str()),
        (Some("8005.00"), Some("2026-04-20"), Some("0.00")),
        "filing with box 15 requests the whole credit: {a}"
    );

    // The VAT311 support: the period's purchases by input tax, largest first; only a period's first day.
    let docs = download(&b, &format!("{base}/filings/vat/2026-01-01/refund-documents?format=csv")).await;
    let text = String::from_utf8(docs).unwrap();
    let (steel_at, mart_at) = (text.find("Steel Works").unwrap(), text.find("Office Mart").unwrap());
    assert!(steel_at < mart_at && text.contains("8000.00") && text.contains("100234567800003"), "{text}");
    for bad in ["2026-01-02/refund-documents", "x/refund-documents"] {
        assert_eq!(b.call("GET", &format!("{base}/filings/vat/{bad}"), None).await.0, StatusCode::NOT_FOUND, "{bad}");
    }
    let (status, _) = b.call("GET", &format!("{base}/filings/vat/2026-01-01/refund-documents?format=doc"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let entry = |e: &str, amount: &str, on: &str| json!({ "entry": e, "kind": "vat", "amount": amount, "on_date": on });
    let answer = |e: &str, amount: &str, on: &str, r: &Value| {
        let mut x = entry(e, amount, on);
        x["refund_id"] = r.clone();
        x
    };
    // Not a refund of this tax.
    let stray = answer("refund_decided", "1", "2026-05-01", &json!(uuid::Uuid::now_v7()));
    assert_eq!(refused(b.call("POST", &entries, Some(stray)).await, "refund_id").1.as_deref(), Some("invalid"));
    let mut excise = answer("refund_decided", "1", "2026-05-01", &refund["id"]);
    excise["kind"] = json!("excise");
    assert_eq!(refused(b.call("POST", &entries, Some(excise)).await, "refund_id").1.as_deref(), Some("invalid"));
    // Decided at 6,000: the 2,005 refused is credit again; a refund is decided once and paid within it.
    let a = b.ok("POST", &entries, Some(answer("refund_decided", "6000", "2026-05-10", &refund["id"]))).await;
    assert_eq!(a["available"]["vat"], "2005.00", "{a}");
    let (status, err) =
        code(b.call("POST", &entries, Some(answer("refund_decided", "6000", "2026-05-11", &refund["id"]))).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("already_decided")));
    let over = answer("refund_paid", "6000.01", "2026-05-20", &refund["id"]);
    assert_eq!(refused(b.call("POST", &entries, Some(over)).await, "amount").1.as_deref(), Some("above_approved"));

    // The money comes in on the bank: the line on 2100 must be the refund's amount, money in.
    let account = b
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })),
        )
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               20/05/2026;FTA VAT REFUND;VATR;;6000.00;6000.00\n21/05/2026;BANK CHARGE;CHG1;10.00;;5990.00\n";
    b.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", id(&account)),
        Some(json!({ "content": csv, "filename": "s" })),
    )
    .await;
    let lines = b.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let line = |r: &str| id(lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == r).unwrap());
    let (refund_line, charge) = (line("VATR"), line("CHG1"));
    b.ok("POST", &format!("{base}/bank/transactions/{refund_line}/categorise"), Some(json!({ "account": "2100" })))
        .await;
    let by_line = |amount: &str, l: &str| {
        let mut x = answer("refund_paid", amount, "2026-05-20", &refund["id"]);
        x["bank_tx_id"] = json!(l);
        x
    };
    // A line not on 2100, or one of another amount.
    assert_eq!(
        refused(b.call("POST", &entries, Some(by_line("10", &charge))).await, "bank_tx_id").1.as_deref(),
        Some("invalid")
    );
    assert_eq!(
        refused(b.call("POST", &entries, Some(by_line("5000", &refund_line))).await, "bank_tx_id").1.as_deref(),
        Some("amount_mismatch")
    );
    // Only payments and refunds paid come from a bank line.
    let mut penalty = entry("penalty", "6000", "2026-05-20");
    (penalty["period_start"], penalty["bank_tx_id"]) = (json!("2026-01-01"), json!(refund_line));
    assert_eq!(refused(b.call("POST", &entries, Some(penalty)).await, "bank_tx_id").1.as_deref(), Some("invalid"));
    let a = b.ok("POST", &entries, Some(by_line("6000", &refund_line))).await;
    assert_eq!(
        (a["refunds"][0]["status"].as_str(), a["refunds"][0]["paid"].as_str()),
        (Some("paid"), Some("6000.00")),
        "{a}"
    );
    let by_id = |a: &Value, e: &str| id(a["entries"].as_array().unwrap().iter().find(|x| x["entry"] == e).unwrap());
    let (status, err) = code(b.call("DELETE", &format!("{entries}/{}", by_id(&a, "refund_paid")), None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("bank_linked")));
    let (status, err) = code(b.call("DELETE", &format!("{entries}/{}", by_id(&a, "refund_requested")), None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("refund_answered")));
    // Resetting the line takes its refund payment with it.
    b.ok("POST", &format!("{base}/bank/transactions/{refund_line}/reset"), None).await;
    let a = b.ok("GET", &acc, None).await;
    assert_eq!(
        (a["refunds"][0]["paid"].as_str(), a["refunds"][0]["status"].as_str()),
        (Some("0"), Some("decided")),
        "{a}"
    );

    // A penalty the FTA charged on the filed return; a period's first day must be a date.
    let mut bad = entry("penalty", "1000", "2026-05-02");
    bad["period_start"] = json!("2026-13-01");
    assert_eq!(refused(b.call("POST", &entries, Some(bad)).await, "period_start").1.as_deref(), Some("invalid_date"));
    let mut fine = entry("penalty", "1000", "2026-05-02");
    fine["period_start"] = json!("2026-01-01");
    let a = b.ok("POST", &entries, Some(fine)).await;
    let q1 = a["obligations"].as_array().unwrap().iter().find(|o| o["period_start"] == "2026-01-01").unwrap().clone();
    assert_eq!(q1["penalties"], "1000.00", "{q1}");

    // A credit from before the app: the end of the period it arose in is required; five years later it lapses.
    let today = fiscenvo::filings::today();
    assert_eq!(
        refused(b.call("POST", &entries, Some(entry("opening", "750", &today.to_string()))).await, "origin_end")
            .1
            .as_deref(),
        Some("required")
    );
    let soon = today + time::Duration::days(20);
    let origin = soon
        .replace_year(soon.year() - 5)
        .unwrap_or_else(|_| soon.previous_day().unwrap().replace_year(soon.year() - 5).unwrap());
    let mut opening = entry("opening", "750", &today.to_string());
    opening["origin_end"] = json!(origin.to_string());
    let a = b.ok("POST", &entries, Some(opening)).await;
    let lot =
        a["lots"].as_array().unwrap().iter().find(|l| l["origin_end"] == json!(origin.to_string())).unwrap().clone();
    assert_eq!((lot["state"].as_str(), lot["remaining"].as_str()), (Some("expiring"), Some("750.00")), "{lot}");
    let notices = b.ok("GET", &format!("{base}/filings"), None).await["notices"].clone();
    let lapse = notices.as_array().unwrap().iter().find(|n| n["code"] == "tax_credit_lapses").unwrap().clone();
    assert_eq!(
        (lapse["tone"].as_str(), lapse["period_end"].as_str()),
        (Some("danger"), Some(origin.to_string().as_str()))
    );
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    let (smtp, inbox) = reminder_server();
    let mut cfg = test_config(url.clone());
    cfg.smtp_url = Some(smtp);
    let mailing = AppState::new(fiscenvo::db::connect(&url).await.unwrap(), cfg);
    fiscenvo::tax_account::send_reminders(&mailing).await.unwrap();
    let to = format!("owner-{run}@falcon.ae");
    let mail = common::without_ids(&mail_to(&inbox, &to).await).replace(&run, "");
    let refund_by = lot["refund_by"].as_str().unwrap();
    assert!(mail.contains(&format!("can be claimed for refund until {refund_by}")) && !mail.contains("750"), "{mail}");
    // Without a mail server nothing is sent (or logged as sent).
    let silent = AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url.clone()));
    assert_eq!(fiscenvo::tax_account::send_reminders(&silent).await.unwrap(), 0);
}

/// The tax calendar cannot move under a saved or filed return (a return's period would change after it was prepared,
/// or the last day of the registration fall inside a filed period); the calendar's and a return's inputs are checked;
/// an error of an earlier Corporate Tax period not filed here is taxed at the full rate; an excise stockpile claim is
/// not also an adjustment; only a filed VAT or Excise return is archived again.
#[tokio::test]
async fn the_calendar_and_return_inputs_keep_saved_periods() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let settings = format!("{base}/tax-settings");
    let cal = |extra: Value| {
        let mut c = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
        for (k, v) in extra.as_object().unwrap() {
            c[k] = v.clone();
        }
        c
    };
    for (extra, field, code_) in [
        (json!({ "rc_declarations": "maybe" }), "rc_declarations", "invalid"),
        (json!({ "vat_first_period_end": "2025-12-31" }), "vat_first_period_end", "out_of_range"),
        (json!({ "vat_final_period_end": "2025-06-30" }), "vat_final_period_end", "out_of_range"),
    ] {
        assert_eq!(
            refused(b.call("PUT", &settings, Some(cal(extra))).await, field).1.as_deref(),
            Some(code_),
            "{field}"
        );
    }
    // A saved return of the first quarter: monthly periods would cut it in three.
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    b.ok("PUT", &format!("{base}/filings/vat/2026-01-01"), Some(json!({ "notes": "Prepared" }))).await;
    let monthly = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let locked = refused(b.call("PUT", &settings, Some(monthly)).await, "vat_first_period_start");
    assert_eq!(locked, (StatusCode::UNPROCESSABLE_ENTITY, Some("period_locked".into())));
    // Filed: the registration may not end inside it, but later it may.
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let ended = refused(
        b.call("PUT", &settings, Some(cal(json!({ "vat_final_period_end": "2026-03-31" })))).await,
        "vat_first_period_start",
    );
    assert_eq!(ended.1.as_deref(), Some("period_locked"));
    let later = b.ok("PUT", &settings, Some(cal(json!({ "vat_final_period_end": "2026-09-30" })))).await;
    assert_eq!(later["vat_final_period_end"], "2026-09-30", "{later}");
    b.ok("PUT", &settings, Some(cal(json!({ "vat_final_period_end": null })))).await;

    // Archived again only once filed, and never a Corporate Tax return.
    for path in ["vat/2026-04-01", "ct/2026-01-01"] {
        let (status, err) = code(b.call("POST", &format!("{base}/filings/{path}/archive"), None).await);
        assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("not_filed")), "{path}");
    }
    let listing = b.ok("POST", &format!("{base}/filings/vat/2026-01-01/archive"), None).await;
    assert!(listing.to_string().contains("2026-03-31"), "{listing}");

    // A Corporate Tax return's inputs.
    let ct = format!("{base}/filings/ct/2026-01-01");
    let many = |x: Value, n: usize| Value::Array(vec![x; n]);
    let source = json!({ "country": "OM", "income": "100", "tax_paid": "15" });
    let project = json!({ "project_id": uuid::Uuid::now_v7(), "staff_costs": "1" });
    let error = json!({ "period": "2025-01-01", "increase": "1", "description": "Left out" });
    for (body, field, code_) in [
        (json!({ "box7": { "amount": "1", "vat": "0", "note": "x" } }), "box7", "invalid"),
        (json!({ "ct": { "turnover": "-1" } }), "ct.turnover", "out_of_range"),
        (json!({ "ct": { "foreign_tax": many(source, 51) } }), "ct.foreign_tax", "too_many"),
        (json!({ "ct": { "rd": { "staff": "1", "projects": many(project, 51) } } }), "ct.rd.projects", "too_many"),
        (json!({ "ct_errors": many(error.clone(), 21) }), "ct_errors", "too_long"),
        (
            json!({ "ct_errors": [{ "period": "2025-13-01", "increase": "1", "description": "x" }] }),
            "ct_errors.0.period",
            "invalid_date",
        ),
    ] {
        assert_eq!(refused(b.call("PUT", &ct, Some(body)).await, field).1.as_deref(), Some(code_), "{field}");
    }
    // 2025 was not filed here: its error is taxed at the full 9%, the safe side.
    let r = b.ok("PUT", &ct, Some(json!({ "ct_errors": [error] }))).await;
    let p = &r["ct"]["prior_period_errors"]["periods"][0];
    assert_eq!((p["tax_impact"].as_str(), p["filed_here"].as_bool()), (Some("0.09"), Some(false)), "{p}");

    // Excise: goods in a stockpile claim are not deducted again as an adjustment of box 5.
    let excise = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                         "activities": ["importer"], "export_evidence": true });
    b.ok("PUT", &format!("{base}/excise/settings"), Some(excise)).await;
    let twice = json!({ "adjustments": { "5": "100" },
        "stockpile": [{ "item_id": uuid::Uuid::now_v7(), "date": "2026-01-01", "previous_duty": "100" }] });
    let res = b.call("PUT", &format!("{base}/filings/excise/2026-01-01"), Some(twice)).await;
    assert_eq!(refused(res, "adjustments.5").1.as_deref(), Some("duplicate"));
}

/// The FTA gives a quarterly filer monthly periods from 1 April, its first quarter filed (Executive Regulation Art.
/// 62(2)): the filed quarter stays, April is due on 1 June (28 May is Eid Al Adha), and a change that would move a filed period is refused.
#[tokio::test]
async fn the_fta_changes_the_vat_periods_after_a_return_is_filed() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let settings = format!("{base}/tax-settings");
    let cal = |changes: Value| json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "vat_changes": changes });
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    // Begun for the old quarter: April takes it over.
    b.ok("PUT", &format!("{base}/filings/vat/2026-04-01"), Some(json!({ "notes": "Prepared" }))).await;
    for (change, field, want) in [
        (json!([{ "start": "2026-03-01", "months": 1 }]), "vat_changes.0.start", "period_locked"),
        (json!([{ "start": "2026-04-01", "months": 2 }]), "vat_changes.0.months", "invalid"),
        (json!([{ "start": "2026-04-15", "months": 3 }]), "vat_changes.0.end", "required"),
        (json!([{ "start": "", "months": 3 }]), "vat_changes.0.start", "required"),
    ] {
        assert_eq!(
            refused(b.call("PUT", &settings, Some(cal(change))).await, field).1.as_deref(),
            Some(want),
            "{field}"
        );
    }
    let monthly = json!([{ "start": "2026-04-01", "months": 1 }]);
    let saved = b.ok("PUT", &settings, Some(cal(monthly.clone()))).await;
    assert_eq!(saved["vat_changes"], monthly, "{saved}");
    let period = async |b: &mut Browser, start: &str| {
        let r = b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await;
        [&r["period_end"], &r["due_date"], &r["status"], &r["notes"]]
            .map(|v| v.as_str().unwrap_or_default().to_string())
    };
    assert_eq!(period(&mut b, "2026-01-01").await, ["2026-03-31", "2026-04-28", "filed", ""]);
    let april = period(&mut b, "2026-04-01").await;
    assert_eq!((april[0].as_str(), april[1].as_str(), april[3].as_str()), ("2026-04-30", "2026-06-01", "Prepared"));
    assert_eq!(period(&mut b, "2026-05-01").await[0], "2026-05-31");
    assert_eq!(b.call("GET", &format!("{base}/filings/vat/2026-05-02"), None).await.0, StatusCode::NOT_FOUND);
    // Settings saved without the changes keep them; April filed, its change stays, and a later one is added.
    let plain = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    assert_eq!(b.ok("PUT", &settings, Some(plain)).await["vat_changes"], monthly);
    file_vat(&mut b, &base, "2026-04-01", "2026-05-20").await;
    let gone = refused(b.call("PUT", &settings, Some(cal(json!([])))).await, "vat_changes.0.start");
    assert_eq!(gone.1.as_deref(), Some("period_locked"));
    let later = json!([monthly[0], { "start": "2026-05-01", "months": 3, "end": "2026-06-30" }]);
    b.ok("PUT", &settings, Some(cal(later))).await;
    assert_eq!(period(&mut b, "2026-05-01").await[0], "2026-06-30");
    assert_eq!(period(&mut b, "2026-07-01").await[0], "2026-09-30");
}

/// The FTA's change of periods and the last day of registration saved together, a return of the quarter begun: April
/// takes it over, and December ends on the last day.
#[tokio::test]
async fn a_change_of_periods_and_the_last_day_are_saved_together() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok("PUT", &format!("{base}/filings/vat/2026-04-01"), Some(json!({ "notes": "Prepared" }))).await;
    let both = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                       "vat_changes": [{ "start": "2026-05-01", "months": 1 }], "vat_final_period_end": "2026-12-15" });
    let saved = b.ok("PUT", &format!("{base}/tax-settings"), Some(both.clone())).await;
    assert_eq!((&saved["vat_changes"], &saved["vat_final_period_end"]), (&both["vat_changes"], &json!("2026-12-15")));
    let april = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!((april["period_end"].as_str(), april["notes"].as_str()), (Some("2026-04-30"), Some("Prepared")));
    let last = b.ok("GET", &format!("{base}/filings/vat/2026-12-01"), None).await;
    assert_eq!(last["period_end"], "2026-12-15");
}

/// A VAT group's return filed for 16 to 30 November closes those days of a member's books only: the list says so of
/// each purchase, as the purchase itself and saving it do.
#[tokio::test]
async fn the_purchase_list_locks_the_closed_days_only() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let path = format!("{base}/expenses");
    let mut bought = Vec::new();
    for date in ["2026-11-05", "2026-11-20"] {
        let e = expense(date, "Stationers", Some("100222333400003"), Some(date));
        bought.push(id(&b.ok("POST", &path, Some(e)).await));
    }
    sqlx::query("INSERT INTO vat_group_periods (company_id, period_start, period_end) VALUES ($1::uuid, '2026-11-16', '2026-11-30')")
        .bind(base.trim_start_matches("/api/companies/"))
        .execute(&db)
        .await
        .unwrap();
    let list = b.ok("GET", &path, None).await;
    for (e, closed) in bought.iter().zip([false, true]) {
        let row = list.as_array().unwrap().iter().find(|x| x["id"] == e.as_str()).unwrap();
        let one = b.ok("GET", &format!("{path}/{e}"), None).await;
        assert_eq!((&row["locked"], &one["locked"]), (&json!(closed), &json!(closed)), "{}", row["date"]);
        let mut edit =
            expense(row["date"].as_str().unwrap(), "Stationers", Some("100222333400003"), row["date"].as_str());
        edit["description"] = json!("Paper");
        let saved = b.call("PUT", &format!("{path}/{e}"), Some(edit)).await.0;
        assert_eq!(saved, if closed { StatusCode::CONFLICT } else { StatusCode::OK });
    }
}

/// Only a Registrant charges tax (Decree-Law Art. 65(1)): registered from 15 January to 10 November 2026, with the
/// profile's switch still on, invoices for supplies outside those days take no tax, whenever they are issued.
#[tokio::test]
async fn sales_outside_the_vat_registration_charge_no_vat() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let cal = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-15", "vat_first_period_end": "2026-03-31",
                      "vat_final_period_end": "2026-11-10", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(cal)).await;
    let buyer = json!({ "kind": "individual", "name": "Sara", "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = id(&b.ok("POST", &format!("{base}/customers"), Some(buyer)).await);
    let mut issue = async |date: &str, supply: Option<&str>, price: &str, category: &str| {
        let line = json!({ "description": "Repair", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price,
                           "tax_category": category });
        let body = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": date, "supply_date": supply, "currency": "AED",
                           "payment_means": "10", "transaction_flags": "00000000", "lines": [line] });
        let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
        b.call("POST", &format!("{base}/invoices/{draft}/issue"), None).await
    };
    for (date, price) in [("2026-01-10", "1000"), ("2026-11-11", "10000")] {
        let res = issue(date, None, price, "S").await;
        let want = (StatusCode::UNPROCESSABLE_ENTITY, Some("requires_vat_registration".to_string()));
        assert_eq!(refused(res, "lines.0.tax_category"), want, "{date}");
    }
    let last_day = issue("2026-12-05", Some("2026-11-10"), "20000", "S").await;
    assert_eq!(last_day.0, StatusCode::OK, "{}", last_day.1);
    let after = issue("2026-11-11", None, "10000", "O").await;
    assert_eq!(after.0, StatusCode::OK, "{}", after.1);
    let r = b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    assert_eq!(r["period_end"], "2026-11-10");
    assert_eq!(vat_box(&r, "1b"), ("20000.00".into(), "1000.00".into()));
}

/// Retention left off a tax invoice of 100,000 (10%, its VAT on release) and released after the last day of the VAT
/// registration, 30 September 2026: no tax invoice is possible any more (Decree-Law Art. 65(1)), so it is billed out of
/// scope, in parts, up to the 10,000 held. The return that ends the registration names it.
#[tokio::test]
async fn retention_released_after_the_registration_is_billed_without_vat() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let buyer = json!({ "kind": "individual", "name": "Sara", "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = id(&b.ok("POST", &format!("{base}/customers"), Some(buyer)).await);
    let body = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-05-01", "currency": "AED", "payment_means": "10",
        "transaction_flags": "00000000", "retention": { "percent": "10", "vat": "on_release" },
        "lines": [{ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100000", "tax_category": "S" }] });
    let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
    let inv = format!("{base}/invoices/{draft}");
    b.ok("POST", &format!("{inv}/issue"), None).await;
    let release = async |b: &mut Browser, amount: &str| {
        let made = b.ok("POST", &format!("{inv}/retention/release"), Some(json!({ "amount": amount }))).await;
        let path = format!("{base}/invoices/{}", made["invoice_id"].as_str().unwrap());
        (b.ok("GET", &path, None).await, path)
    };
    // While registered it is taxed, and out of scope is refused.
    let (mut taxed, path) = release(&mut b, "10000").await;
    assert_eq!(
        (taxed["lines"][0]["tax_category"].as_str(), taxed["totals"]["tax_total"].as_str()),
        (Some("S"), Some("500.00"))
    );
    taxed["lines"][0]["tax_category"] = json!("O");
    b.ok("PUT", &path, Some(taxed)).await;
    let res = b.call("POST", &format!("{path}/issue"), None).await;
    assert_eq!(refused(res, "lines.0.retention_of").1.as_deref(), Some("out_of_range"));
    b.call("DELETE", &path, None).await;

    let cal = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                      "vat_final_period_end": "2026-09-30" });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(cal)).await;
    let last = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(has_check(&last, "retention_vat_undeclared").expect("still held")["refs"], json!([draft]));
    let before = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(has_check(&before, "retention_vat_undeclared"), None, "only the return that ends the registration");

    for amount in ["4000", "6000"] {
        let (mut out, path) = release(&mut b, amount).await;
        assert_eq!(
            (out["lines"][0]["tax_category"].as_str(), out["retention_outside_registration"].as_bool()),
            (Some("O"), Some(true)),
            "{out}"
        );
        // More than is held, or taxed, is refused.
        out["lines"][0]["unit_price"] = json!("10000.01");
        let saved = b.ok("PUT", &path, Some(out)).await;
        let res = b.call("POST", &format!("{path}/issue"), None).await;
        assert_eq!(refused(res, "lines.0.retention_of").1.as_deref(), Some("out_of_range"));
        let mut right = saved;
        right["lines"][0]["unit_price"] = json!(amount);
        b.ok("PUT", &path, Some(right)).await;
        let issued = b.ok("POST", &format!("{path}/issue"), None).await;
        assert_eq!((issued["status"].as_str(), issued["totals"]["tax_total"].as_str()), (Some("issued"), Some("0.00")));
    }
    let end = fiscenvo::invoices::today().to_string();
    assert_eq!(balance(&mut b, &base, &end, "1105").await, "0.00");
}

/// Equipment of 200,000 and 500 chairs at 100 still owned on the last day of the registration, 30 September 2026: a deemed
/// supply (Decree-Law Art. 11(4)). The return that ends the registration says so with both values, until one is dated on
/// that day.
#[tokio::test]
async fn goods_owned_when_the_registration_ends_are_named_in_its_last_return() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let equipment = json!({ "name": "Press", "acquired": "2026-02-10", "cost": "200000", "residual": "0", "useful_life_months": 60 });
    b.ok("POST", &format!("{base}/ledger/fixed-assets"), Some(equipment)).await;
    let chair = json!({ "name": "Chair", "item_type": "G", "unit_code": "H87", "price": "300", "hs_code": "940130", "track_stock": true });
    let chair = id(&b.ok("POST", &format!("{base}/items"), Some(chair)).await);
    let receipt = json!({ "kind": "receipt", "date": "2026-03-01", "quantity": "500", "unit_cost": "100" });
    b.ok("POST", &format!("{base}/items/{chair}/movements"), Some(receipt)).await;
    let last = format!("{base}/filings/vat/2026-07-01");
    let code = "goods_owned_at_deregistration";
    assert_eq!(has_check(&b.ok("GET", &last, None).await, code), None, "the registration goes on");
    let cal = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                      "vat_final_period_end": "2026-09-30" });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(cal)).await;
    let ret = b.ok("GET", &last, None).await;
    let check = has_check(&ret, code).expect("both are still owned");
    assert_eq!((check["severity"].as_str(), check["count"].as_u64()), (Some("warning"), Some(1)));
    assert_eq!(
        (check["detail"][0]["stock"].as_str(), check["detail"][0]["assets"].as_str()),
        (Some("50000.00"), Some("200000")),
        "at cost: {check}"
    );
    // Written down by 30,000, then to nothing: they are still owned, and cost what they cost (Art. 37).
    for (date, value) in [("2026-05-01", "-30000"), ("2026-06-01", "-20000")] {
        let down = json!({ "kind": "value", "date": date, "quantity": "0", "value": value, "reason": "NRV" });
        b.ok("POST", &format!("{base}/items/{chair}/movements"), Some(down)).await;
        let ret = b.ok("GET", &last, None).await;
        let check = has_check(&ret, code).expect("still owned");
        assert_eq!(check["detail"][0]["stock"], "50000.00", "written down by {value}: {check}");
    }
    let before = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(has_check(&before, code), None, "only the return that ends the registration");

    let own = json!({ "kind": "business", "name": "Falcon Trading (own use)", "legal_name": "Falcon Trading LLC", "trn": "100123456700003",
                      "legal_id": "1", "legal_id_type": "TL", "legal_id_authority": "DET", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let own = id(&b.ok("POST", &format!("{base}/customers"), Some(own)).await);
    let body = json!({ "kind": "invoice", "customer_id": own, "issue_date": "2026-09-30", "currency": "AED", "payment_means": "1",
        "transaction_flags": "01000000", "lines": [{ "description": "Goods held at deregistration, at cost", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "250000", "tax_category": "S" }] });
    let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
    b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
    let ret = b.ok("GET", &last, None).await;
    assert_eq!(has_check(&ret, code), None);
    assert_eq!(vat_box(&ret, "1b"), ("250000.00".into(), "12500.00".into()));
}

/// An employee's receipt of 28 March, 1,000 + 50 of VAT, handed in after the first quarter's return is filed: booked
/// with its own date and `received_on` the day of the claim, its VAT recovered in the return of that day (Decree-Law
/// Art. 55(1)).
#[tokio::test]
async fn a_receipt_handed_in_after_its_return_is_booked_when_received() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let claim = id(&b.ok("POST", &format!("{base}/claims"), Some(json!({}))).await);
    let path = format!("{base}/claims/{claim}");
    let receipt = json!({ "date": "2026-03-28", "supplier_name": "Office Mart", "supplier_trn": "100111222333003",
        "document_number": "R-28", "amount": "1050", "vat_amount": "50", "vat_document": "full", "category": "office" });
    b.ok("POST", &format!("{path}/receipts"), Some(receipt)).await;
    let c = b.ok("POST", &format!("{path}/submit"), None).await;
    let done = b.ok("POST", &format!("{path}/approve"), Some(json!({ "updated_at": c["updated_at"] }))).await;
    assert_eq!(done["status"], "approved", "{done}");
    let today = fiscenvo::invoices::today();
    let list = b.ok("GET", &format!("{base}/expenses"), None).await;
    let e = &list[0];
    assert_eq!(
        (e["date"].as_str(), e["received_on"].as_str()),
        (Some("2026-03-28"), Some(today.to_string().as_str())),
        "{e}"
    );
    let first = time::Month::try_from((today.month() as u8 - 1) / 3 * 3 + 1).unwrap();
    let quarter = time::Date::from_calendar_date(today.year(), first, 1).unwrap();
    let ret = b.ok("GET", &format!("{base}/filings/vat/{quarter}"), None).await;
    assert_eq!(vat_box(&ret, "9"), ("1000.00".into(), "50.00".into()));
    let faf = b.ok("GET", &format!("{base}/faf?from={quarter}&to={today}"), None).await;
    assert!(faf["content"].as_str().unwrap().contains("28-03-2026"), "the date on the receipt: {}", faf["summary"]);
}

/// A receipt of 28 March for 1,000 + 50 counts from the day its claim is submitted, whatever is closed. Handed in on 2
/// April its VAT is the second quarter's, while the first is still open; handed in that day and approved once the first
/// quarter is filed, it is claimed on the day of approval (Decree-Law Art. 55). Its recovery follows the registration on
/// the day it counts: ended on 31 March, the 1,050 are cost.
#[tokio::test]
async fn a_claim_counts_from_the_day_it_was_submitted() {
    let Some((_, mut b, _, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let books = async |b: &mut Browser, last: Option<&str>| {
        let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
            "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
        let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
        let base = format!("/api/companies/{}", id(&made["company"]));
        let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "vat_final_period_end": last,
                               "ct_year_end_month": 12 });
        b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
        (base, made["recovery_key"].as_str().unwrap().to_string())
    };
    let claimed = async |b: &mut Browser, (base, recovery): &(String, String), on: &str| {
        let claim = id(&b.ok("POST", &format!("{base}/claims"), Some(json!({}))).await);
        let path = format!("{base}/claims/{claim}");
        let receipt = json!({ "date": "2026-03-28", "supplier_name": "Office Mart", "supplier_trn": "100111222333003",
            "document_number": "R-28", "amount": "1050", "vat_amount": "50", "vat_document": "full", "category": "office" });
        b.ok("POST", &format!("{path}/receipts"), Some(receipt)).await;
        let c = b.ok("POST", &format!("{path}/submit"), None).await;
        common::handed_in(&db, base, recovery, &claim, on).await;
        b.ok("POST", &format!("{path}/approve"), Some(json!({ "updated_at": c["updated_at"] }))).await;
        b.ok("GET", &format!("{base}/expenses"), None).await[0].clone()
    };
    let nine = async |b: &mut Browser, base: &str, start: &str| {
        vat_box(&b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await, "9")
    };
    let row = |amount: &str, vat: &str| (amount.to_string(), vat.to_string());

    let open = books(&mut b, None).await;
    let e = claimed(&mut b, &open, "2026-04-02").await;
    assert_eq!((e["received_on"].as_str(), e["vat_date"].as_str()), (Some("2026-04-02"), None), "{e}");
    assert_eq!(nine(&mut b, &open.0, "2026-01-01").await, row("0.00", "0.00"));
    assert_eq!(nine(&mut b, &open.0, "2026-04-01").await, row("1000.00", "50.00"));

    let filed = books(&mut b, None).await;
    file_vat(&mut b, &filed.0, "2026-01-01", "2026-04-20").await;
    let e = claimed(&mut b, &filed, "2026-03-28").await;
    let today = fiscenvo::invoices::today();
    assert_eq!((e["received_on"].as_str(), e["vat_date"].as_str()), (None, Some(today.to_string().as_str())), "{e}");
    let first = time::Month::try_from((today.month() as u8 - 1) / 3 * 3 + 1).unwrap();
    let quarter = time::Date::from_calendar_date(today.year(), first, 1).unwrap().to_string();
    assert_eq!(nine(&mut b, &filed.0, &quarter).await, row("1000.00", "50.00"));

    let ended = books(&mut b, Some("2026-03-31")).await;
    let e = claimed(&mut b, &ended, "2026-04-02").await;
    let n = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    assert_eq!((n(&e["totals"]["total_aed"]), n(&e["totals"]["recoverable_vat_aed"])), (1050.into(), 0.into()), "{e}");
    assert_eq!(balance(&mut b, &ended.0, "2026-04-30", "1300").await, "0.00");
    assert_eq!(balance(&mut b, &ended.0, "2026-04-30", "2210").await, "-1050.00");
}

/// The books of March are closed and its return is not filed: a foreign invoice of March received in May belongs to that
/// return, and the refusal says to open the books, not to correct a return that does not exist.
#[tokio::test]
async fn closed_books_are_not_a_filed_return() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let ledger = format!("{base}/ledger/settings");
    b.ok("PUT", &ledger, Some(json!({ "books_closed_until": "2026-03-31" }))).await;
    let bill = json!({ "date": "2026-03-31", "received_on": "2026-05-10", "supplier_name": "Cloud Ltd", "supplier_country": "IE",
        "description": "Hosting, March", "category": "software", "currency": "AED", "net_amount": "3000", "vat_amount": "150",
        "treatment": "reverse_charge", "recoverable_percent": "100", "document_number": "S-1" });
    let path = format!("{base}/expenses");
    let (status, err) = code(b.call("POST", &path, Some(bill.clone())).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("reverse_charge_books_closed")));
    b.ok("PUT", &ledger, Some(json!({ "books_closed_until": null, "reason": "An invoice of March" }))).await;
    b.ok("POST", &path, Some(bill.clone())).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(vat_box(&q1, "3"), ("3000.00".into(), "150.00".into()), "{}", q1["vat"]);
    // Filed as well as closed: the return is what has to be corrected.
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    b.ok("PUT", &ledger, Some(json!({ "books_closed_until": "2026-03-31" }))).await;
    let mut second = bill;
    second["document_number"] = json!("S-2");
    let (_, err) = code(b.call("POST", &path, Some(second)).await);
    assert_eq!(err.as_deref(), Some("reverse_charge_filed"));
}

/// A foreign invoice of 31 March for 3,000, received on 10 May: its output VAT is due in the first quarter, whose return
/// is filed. The refusal says so for services and goods; the two steps it names give box 3 its 150 and box 9 the 150
/// recovered, nothing to pay. A UAE supplier's bill of the same dates is saved.
#[tokio::test]
async fn a_late_foreign_invoice_names_the_two_steps() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let bill = |number: &str, extra: Value| {
        let mut e = json!({ "date": "2026-03-31", "received_on": "2026-05-10", "supplier_name": "Cloud Ltd", "supplier_country": "IE",
            "description": "Hosting, March", "category": "software", "currency": "AED", "net_amount": "3000", "vat_amount": "150",
            "treatment": "reverse_charge", "recoverable_percent": "100", "document_number": number });
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let path = format!("{base}/expenses");
    let goods = json!({ "treatment": "import_goods", "customs": "reverse_charge", "permit_no": "B1", "supplier_country": "CN" });
    for (number, extra) in [("S-1", json!({})), ("G-1", goods)] {
        let (status, err) = code(b.call("POST", &path, Some(bill(number, extra))).await);
        assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("reverse_charge_filed")), "{number}");
    }
    let closed = json!({ "received_on": null });
    let (_, err) = code(b.call("POST", &path, Some(bill("S-0", closed))).await);
    assert_eq!(err.as_deref(), Some("period_locked"), "not received later: the ordinary refusal");
    let local = json!({ "treatment": "standard", "supplier_country": "AE", "supplier_trn": "100111222333003" });
    b.ok("POST", &path, Some(bill("U-1", local))).await;
    let mut out = bill("S-1", json!({ "treatment": "out_of_scope", "vat_amount": "0" }));
    out["supplier_name"] = json!("Cloud Ltd");
    b.ok("POST", &path, Some(out)).await;
    let q2 = format!("{base}/filings/vat/2026-04-01");
    let steps = json!({ "adjustments": { "9": "150" }, "corrections": [
        { "period": "2026-01-01", "box": "3", "amount": "3000", "vat": "150", "note": "Hosting, March" }] });
    let ret = b.ok("PUT", &q2, Some(steps)).await;
    assert_eq!(vat_box(&ret, "3"), ("3000.00".into(), "150.00".into()), "once: {}", ret["vat"]);
    // 150 due, 150 entered and the 150 of the UAE bill recovered.
    assert_eq!(ret["vat"]["payable"], "-150.00", "{}", ret["vat"]);
}

/// B095: a voluntary disclosure of a filed VAT return, from its approved figures: the difference, the 20 Business
/// Days, the penalty, approval and submission, its entries and its tax in the FTA account; the same box cannot be
/// corrected again in a later return; the audit file lists it; a second disclosure starts from the first.
#[tokio::test]
async fn voluntary_disclosures_from_the_filed_return() {
    let Some((app, mut b, base, run)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "1000000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let list = format!("{base}/filings/vat/2026-01-01/disclosures");
    let rows = json!([{ "box": "1b", "amount": "240000", "vat": "12000", "note": "Invoices left out" }]);
    let body = json!({ "rows": rows, "reason": "Two invoices were left out of box 1b", "aware_on": "2026-08-03", "book_to": "7900" });
    // A return that is not filed has nothing to disclose.
    let (status, err) =
        code(b.call("POST", &format!("{base}/filings/vat/2026-04-01/disclosures"), Some(body.clone())).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("not_filed")));
    let bad = json!({ "rows": [{ "box": "14", "amount": "1", "vat": "1" }], "reason": "x", "aware_on": "2026-08-03" });
    assert_eq!(refused(b.call("POST", &list, Some(bad)).await, "rows.0.box").1.as_deref(), Some("invalid"));
    let vd = b.ok("POST", &list, Some(body)).await;
    let vid = id(&vd);
    let box_vat =
        |f: &Value, k: &str| f["boxes"].as_array().unwrap().iter().find(|r| r["box"] == k).unwrap()["vat"].clone();
    assert_eq!((box_vat(&vd["before"], "1b"), box_vat(&vd["after"], "1b")), (json!("50000.00"), json!("62000.00")));
    assert_eq!(
        (vd["difference"].as_str(), vd["route"].as_str(), vd["status"].as_str()),
        (Some("12000.00"), Some("required"), Some("draft"))
    );
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let cid: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let h = fiscenvo::filings::holidays(&db, cid).await.unwrap();
    let aware = time::Date::from_calendar_date(2026, time::Month::August, 3).unwrap();
    assert_eq!(
        vd["deadline"].as_str(),
        Some(fiscenvo::filings::business_days_after(&h, aware, 20).to_string().as_str())
    );

    // Accountants prepare, owners and admins approve and submit.
    let mut accountant = member(&app, &mut b, &base, "accountant", &run).await;
    assert_eq!(
        accountant.call("POST", &format!("{base}/disclosures/{vid}/approve"), None).await.0,
        StatusCode::FORBIDDEN
    );
    let submit = json!({ "reference": "VD-0001", "submitted_on": "2026-08-20" });
    let (status, err) = code(b.call("POST", &format!("{base}/disclosures/{vid}/submit"), Some(submit.clone())).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("conflict")), "approve first");
    b.ok("POST", &format!("{base}/disclosures/{vid}/approve"), None).await;
    let later = format!("{base}/filings/vat/2026-07-01");
    let draft = json!({"adjustments": {}, "corrections": [
        {"period":"2026-01-01", "box":"1b", "amount":"240000", "vat":"12000", "note":"Invoices left out"}
    ]});
    b.ok("PUT", &later, Some(draft)).await;
    let (status, err) = code(b.call("POST", &format!("{base}/disclosures/{vid}/submit"), Some(submit.clone())).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("already_corrected")));
    b.ok("PUT", &later, Some(json!({"adjustments": {}, "corrections": []}))).await;
    let vd = b.ok("POST", &format!("{base}/disclosures/{vid}/submit"), Some(submit)).await;
    // Due 28 April 2026, disclosed 20 August: four months or part at 1%, 480.
    assert_eq!(
        (vd["status"].as_str(), vd["penalty"]["months"].as_u64(), vd["penalty"]["amount"].as_str()),
        (Some("submitted"), Some(4), Some("480.00"))
    );
    let submitted = time::Date::from_calendar_date(2026, time::Month::August, 20).unwrap();
    let pay_by = fiscenvo::filings::business_days_after(&h, submitted, 20).to_string();
    assert_eq!(vd["payment_due"].as_str(), Some(pay_by.as_str()));
    let (status, _) = code(
        b.call(
            "PUT",
            &format!("{base}/disclosures/{vid}"),
            Some(json!({ "rows": rows, "reason": "x", "aware_on": "2026-08-03" })),
        )
        .await,
    );
    assert_eq!(status, StatusCode::CONFLICT, "submitted is final");
    // The FTA account: 12,000 due 20 Business Days after the submission.
    let a = b.ok("GET", &format!("{base}/tax-account"), None).await;
    let o = a["obligations"].as_array().unwrap().iter().find(|o| o["disclosure_id"] == json!(vid)).unwrap();
    assert_eq!((o["assessed"].as_str(), o["due"].as_str()), (Some("12000.00"), Some(pay_by.as_str())));
    // The books: the tax against the account named, the penalty on 7370 (added back for Corporate Tax).
    assert_eq!(balance(&mut b, &base, "2026-08-31", "7370").await, "480.00");
    assert_eq!(balance(&mut b, &base, "2026-08-31", "7900").await, "12000.00");
    let ct = b.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    assert_eq!(ct["ct"]["add_backs"]["fines"], "480.00", "{}", ct["ct"]["add_backs"]);
    // Q3 may not make the same correction again; another error of the same box it may.
    let q3 = format!("{base}/filings/vat/2026-07-01");
    let again = json!([{ "period": "2026-01-01", "box": "1b", "amount": "240000", "vat": "12000", "note": "x" }]);
    let got = refused(
        b.call("PUT", &q3, Some(json!({ "adjustments": {}, "corrections": again }))).await,
        "corrections.0.box",
    );
    assert_eq!(got.1.as_deref(), Some("already_disclosed"));
    let other = json!([{ "period": "2026-01-01", "box": "1b", "amount": "100", "vat": "5", "note": "x" }]);
    b.ok("PUT", &q3, Some(json!({ "adjustments": {}, "corrections": other }))).await;
    // The audit file of the submission's dates lists the disclosure's row on its day.
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-08-01&to=2026-08-31"), None).await;
    assert!(faf["content"].as_str().unwrap().contains("Voluntary disclosure VD-0001"), "{}", faf["summary"]);
    // The export is sealed.
    let file = download(&b, &format!("{base}/disclosures/{vid}/export?format=csv")).await;
    let encoded = format!("data:text/csv;base64,{}", base64::engine::general_purpose::STANDARD.encode(&file));
    let checked = b.ok("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": encoded }))).await;
    assert_eq!(checked["status"], "unchanged");
    // A second disclosure of Q1 starts from the first one's figures.
    let next = json!({ "rows": [{ "box": "1b", "amount": "2000", "vat": "100" }], "reason": "One more", "aware_on": "2026-09-01" });
    let vd2 = b.ok("POST", &list, Some(next)).await;
    assert_eq!((box_vat(&vd2["before"], "1b"), vd2["route"].as_str()), (json!("62000.00"), Some("next_return")));
    let notices = b.ok("GET", &format!("{base}/filings"), None).await["notices"].clone();
    assert!(notices.as_array().unwrap().iter().any(|n| n["code"] == "disclosure_due"), "{notices}");
    // Each disclosure of a return starts from the one submitted before it: none is dated before the last one.
    let early = json!({ "rows": [{ "box": "1b", "amount": "1000", "vat": "50" }], "reason": "Found first", "aware_on": "2026-08-05" });
    let vd3 = id(&b.ok("POST", &list, Some(early)).await);
    b.ok("POST", &format!("{base}/disclosures/{vd3}/approve"), None).await;
    let backdated = json!({ "reference": "VD-0003", "submitted_on": "2026-08-19" });
    let (status, err) = code(b.call("POST", &format!("{base}/disclosures/{vd3}/submit"), Some(backdated)).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("disclosure_order")));
    // Another company of the same owner reaches none of them (cross-company ids).
    let profile = json!({ "legal_name": "Other Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "9",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let other = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let theirs = format!("/api/companies/{other}");
    let entry = id(&b.ok("GET", &format!("{base}/tax-account"), None).await["entries"][0]);
    for (method, path, body) in [
        ("GET", format!("{theirs}/disclosures/{vid}"), None),
        (
            "PUT",
            format!("{theirs}/disclosures/{vid}"),
            Some(json!({ "rows": rows, "reason": "x", "aware_on": "2026-08-03" })),
        ),
        ("DELETE", format!("{theirs}/disclosures/{vid}"), None),
        ("POST", format!("{theirs}/disclosures/{vid}/approve"), None),
        (
            "POST",
            format!("{theirs}/disclosures/{vid}/submit"),
            Some(json!({ "reference": "x", "submitted_on": "2026-08-20" })),
        ),
        ("GET", format!("{theirs}/disclosures/{vid}/export?format=csv"), None),
        ("POST", format!("{theirs}/disclosures/{vid}/assessment"), Some(json!({ "assessment_on": "2026-08-25" }))),
        ("DELETE", format!("{theirs}/tax-account/entries/{entry}"), None),
    ] {
        assert_eq!(b.call(method, &path, body).await.0, StatusCode::NOT_FOUND, "{method} {path}");
    }
    assert_eq!(b.ok("GET", &format!("{theirs}/disclosures"), None).await, json!([]));
}

#[tokio::test]
async fn disclosure_respects_assessed_payable_from_10_november() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "100000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let body = json!({"rows":[{"box":"1b","amount":"-2000","vat":"-100"}],
                      "reason":"Credit note omitted","aware_on":"2026-11-09"});
    let vd = b.ok("POST", &format!("{base}/filings/vat/2026-01-01/disclosures"), Some(body)).await;
    let path = format!("{base}/disclosures/{}", id(&vd));
    b.ok("POST", &format!("{path}/approve"), None).await;
    for (day, required) in [("09", false), ("10", true)] {
        let view = b.ok("GET", &format!("{path}?submitted_on=2026-11-{day}"), None).await;
        assert_eq!(view["assessment_required"], required);
    }
    let submit = format!("{path}/submit");
    let mut req = json!({"reference":"VD-A","submitted_on":"2026-11-10"});
    for (answer, field, error) in [
        (Value::Null, "tax_assessment", "required"),
        (json!({"issued":true}), "assessed_payable", "required"),
        (json!({"issued":true,"payable":"4900.01"}), "assessed_payable", "assessment_review"),
    ] {
        req["tax_assessment"] = answer;
        assert_eq!(refused(b.call("POST", &submit, Some(req.clone())).await, field).1.as_deref(), Some(error));
    }
    req["tax_assessment"] = json!({"issued":true,"payable":"4900.00"});
    let recorded = b.ok("POST", &submit, Some(req)).await;
    assert_eq!(recorded["after"]["payable"], "4900.00");
    assert_eq!(recorded["tax_assessment"]["payable"], "4900.00");
}

/// A disclosure in the taxpayer's favour (optional, Decision 8/2024): what it checks, the lists and the record, an
/// approved disclosure changed goes back to draft, one that changes nothing is refused, a submitted one stays; its
/// refund side posts the payable account against the account named and is an FTA credit; a later one that owes tax is
/// paid against the disclosure itself.
#[tokio::test]
async fn disclosures_in_the_taxpayers_favour_and_their_checks() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "100000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let list = format!("{base}/filings/vat/2026-01-01/disclosures");
    let body = |rows: Value| json!({ "rows": rows, "reason": "Credit notes left out", "aware_on": "2026-08-03", "book_to": "7900" });
    let favour = json!([{ "box": "1b", "amount": "-2000", "vat": "-100", "note": "Credit note CN-7" }]);
    let with = |k: &str, v: Value| {
        let mut x = body(favour.clone());
        x[k] = v;
        x
    };
    for (bad, field, code_) in [
        (with("aware_on", json!("2026-02-30")), "aware_on", "invalid_date"),
        (body(json!([])), "rows", "required"),
        (body(json!([{ "box": "4", "amount": "100", "vat": "5" }])), "rows.0.vat", "out_of_range"),
        (with("book_to", json!("1010")), "book_to", "invalid"),
        (with("book_to", json!("2100")), "book_to", "invalid"),
    ] {
        assert_eq!(refused(b.call("POST", &list, Some(bad.clone())).await, field).1.as_deref(), Some(code_), "{bad}");
    }
    // A row that moves nothing the FTA needs to know of is refused on submission, and can then go.
    let nothing = b.ok("POST", &list, Some(body(json!([{ "box": "1a", "amount": "100", "vat": "0" }])))).await;
    let nothing = format!("{base}/disclosures/{}", id(&nothing));
    b.ok("POST", &format!("{nothing}/approve"), None).await;
    let submit = |on: &str| json!({ "reference": "VD-9", "submitted_on": on });
    let (status, err) = code(b.call("POST", &format!("{nothing}/submit"), Some(submit("2026-08-10"))).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("no_difference")));
    assert_eq!(b.call("DELETE", &nothing, None).await.0, StatusCode::NO_CONTENT);

    let vd = b.ok("POST", &list, Some(body(favour.clone()))).await;
    let vid = id(&vd);
    assert_eq!((vd["difference"].as_str(), vd["route"].as_str()), (Some("-100.00"), Some("optional")), "{vd}");
    let path = format!("{base}/disclosures/{vid}");
    let all = b.ok("GET", &format!("{base}/disclosures"), None).await;
    let of_return = b.ok("GET", &list, None).await;
    assert_eq!((all.as_array().unwrap().len(), of_return[0]["id"].as_str()), (1, Some(vid.as_str())));
    assert_eq!(b.ok("GET", &format!("{base}/filings/vat/2026-04-01/disclosures"), None).await, json!([]));
    assert_eq!(b.ok("GET", &path, None).await["rows"][0]["note"], "Credit note CN-7");
    // Approved, then changed: back to draft, approved again; approving twice is refused.
    b.ok("POST", &format!("{path}/approve"), None).await;
    let (status, err) = code(b.call("POST", &format!("{path}/approve"), None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("conflict")));
    let mut changed = body(favour.clone());
    changed["notes"] = json!("Customer confirmed the credit");
    assert_eq!(b.ok("PUT", &path, Some(changed)).await["status"], "draft");
    b.ok("POST", &format!("{path}/approve"), None).await;
    assert_eq!(
        refused(b.call("POST", &format!("{path}/submit"), Some(submit("2026-08-32"))).await, "submitted_on")
            .1
            .as_deref(),
        Some("invalid_date")
    );
    let vd = b.ok("POST", &format!("{path}/submit"), Some(submit("2026-08-20"))).await;
    assert_eq!((vd["status"].as_str(), vd["penalty"]["amount"].as_str()), (Some("submitted"), Some("0.00")));
    let (status, err) = code(b.call("DELETE", &path, None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("submitted")));
    let doc: Value = serde_json::from_slice(&download(&b, &format!("{path}/export?format=json")).await).unwrap();
    assert_eq!((doc["form"].as_str(), doc["taxpayer"]["trn"].as_str()), (Some("VAT-VD"), Some("100123456700003")));
    // Its 100 comes back: 2100 debited against 7900, and a credit in the FTA account.
    assert_eq!(balance(&mut b, &base, "2026-08-31", "7900").await, "-100.00");
    let a = b.ok("GET", &format!("{base}/tax-account"), None).await;
    let o = a["obligations"].as_array().unwrap().iter().find(|o| o["disclosure_id"] == json!(vid)).unwrap().clone();
    assert_eq!(o["assessed"], "-100.00", "{a}");
    // The return itself was never paid: the FTA sets the credit off against it.
    let q1 = a["obligations"].as_array().unwrap().iter().find(|o| o["disclosure_id"].is_null()).unwrap().clone();
    assert_eq!((q1["offset"].as_str(), q1["outstanding"].as_str()), (Some("100.00"), Some("4900.00")), "{a}");

    // A later disclosure that owes 300 is paid against itself, in its return's period.
    let owe = json!([{ "box": "1b", "amount": "6000", "vat": "300", "note": "Sale left out" }]);
    let vd2 = id(&b.ok("POST", &list, Some(body(owe))).await);
    b.ok("POST", &format!("{base}/disclosures/{vd2}/approve"), None).await;
    b.ok("POST", &format!("{base}/disclosures/{vd2}/submit"), Some(submit("2026-08-25"))).await;
    let pay =
        json!({ "entry": "payment", "kind": "vat", "amount": "200", "on_date": "2026-08-26", "disclosure_id": vd2 });
    let a = b.ok("POST", &format!("{base}/tax-account/entries"), Some(pay)).await;
    let o = a["obligations"].as_array().unwrap().iter().find(|o| o["disclosure_id"] == json!(vd2)).unwrap().clone();
    assert_eq!((o["paid"].as_str(), o["period_start"].as_str()), (Some("200.00"), Some("2026-01-01")), "{o}");
    let p = a["entries"].as_array().unwrap().iter().find(|e| e["entry"] == "payment").unwrap().clone();
    assert_eq!((p["period_start"].as_str(), p["disclosure_id"].as_str()), (Some("2026-01-01"), Some(vd2.as_str())));
}

/// B096: errors of an earlier Corporate Tax period in the next return (fields 9.5.1-9.5.4) up to AED 10,000 of tax,
/// and of earlier Excise months, boxes and audit file included.
/// Deregistered, its final return filed: no later return can correct an error of AED 10,000 or less, so the disclosure
/// is required (Tax Procedures Executive Regulation Art. 10(1)(b)(2)).
#[tokio::test]
async fn without_a_return_left_a_small_error_needs_a_disclosure() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    let last = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12,
                       "vat_final_period_end": "2026-03-31" });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(last)).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let rows = json!([{ "box": "1b", "amount": "2000", "vat": "100", "note": "A sale left out" }]);
    let body = json!({ "rows": rows, "reason": "A sale left out", "aware_on": "2026-05-10" });
    let vd = b.ok("POST", &format!("{base}/filings/vat/2026-01-01/disclosures"), Some(body)).await;
    assert_eq!((vd["difference"].as_str(), vd["route"].as_str()), (Some("100.00"), Some("required")), "{vd}");
}

#[tokio::test]
async fn corrections_of_earlier_corporate_tax_and_excise_returns() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    // 2025 taxed on 1,000,000 (no Small Business Relief elected).
    sell(&mut b, &base, "2025-06-10", None, "1000000").await;
    let y25 = format!("{base}/filings/ct/2025-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{y25}/confirm"), Some(json!({ "item": item }))).await;
    }
    let approved = b.ok("POST", &format!("{y25}/approve"), None).await;
    assert_eq!(approved["ct"]["taxable_income"], "1000000.00", "{}", approved["ct"]);
    let filed = b
        .ok("POST", &format!("{y25}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-09-01" })))
        .await;
    // B102: filing offers to close the books to the period's end.
    assert_eq!(filed["offer_close_books"], "2025-12-31");
    let y26 = format!("{base}/filings/ct/2026-01-01");
    let err = |n: &str| json!({ "ct_errors": [{ "period": "2025-01-01", "increase": n, "description": "An invoice of 2025 left out" }] });
    let r = b.ok("PUT", &y26, Some(err("100000"))).await;
    let p = &r["ct"]["prior_period_errors"];
    assert_eq!(
        (p["total"].as_str(), p["periods"][0]["tax_impact"].as_str()),
        (Some("100000.00"), Some("9000.00")),
        "{r}"
    );
    assert!(has_check(&r, "ct_correction_needs_voluntary_disclosure").is_none());
    let r = b.ok("PUT", &y26, Some(err("120000"))).await;
    assert_eq!(r["ct"]["prior_period_errors"]["periods"][0]["tax_impact"], "10800.00");
    assert!(has_check(&r, "ct_correction_needs_voluntary_disclosure").is_some(), "{}", r["checks"]);
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{y26}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (status, code_) = code(b.call("POST", &format!("{y26}/approve"), None).await);
    assert_eq!((status, code_.as_deref()), (StatusCode::CONFLICT, Some("voluntary_disclosure_required")));
    // Only Corporate Tax returns take them, for an earlier Tax Period's first day.
    let vat = format!("{base}/filings/vat/2026-04-01");
    assert_eq!(refused(b.call("PUT", &vat, Some(err("1"))).await, "ct_errors").1.as_deref(), Some("invalid"));
    let wrong = json!({ "ct_errors": [{ "period": "2025-03-01", "increase": "1", "description": "x" }] });
    assert_eq!(
        refused(b.call("PUT", &y26, Some(wrong)).await, "ct_errors.0.period").1.as_deref(),
        Some("out_of_range")
    );

    let today = fiscenvo::filings::today().to_string();
    let rows = json!([{"box":"taxable_income", "amount":"120000"}]);
    let vd = b
        .ok(
            "POST",
            &format!("{y25}/disclosures"),
            Some(json!({
                "rows":rows, "reason":"Income left out", "aware_on":today
            })),
        )
        .await;
    let path = format!("{base}/disclosures/{}", id(&vd));
    b.ok("POST", &format!("{path}/approve"), None).await;
    let submit = json!({"reference":"CT-VD-1", "submitted_on":today});
    let (status, error) = code(b.call("POST", &format!("{path}/submit"), Some(submit.clone())).await);
    assert_eq!((status, error.as_deref()), (StatusCode::CONFLICT, Some("already_corrected")));
    b.ok("PUT", &y26, Some(json!({"ct_errors":[]}))).await;
    b.ok("POST", &format!("{path}/submit"), Some(submit)).await;
    assert_eq!(
        refused(b.call("PUT", &y26, Some(err("120000"))).await, "ct_errors.0.period").1.as_deref(),
        Some("already_disclosed")
    );
    // Its file lists taxable income and the tax as declared and corrected: 9% above AED 375,000, 10,800 more.
    let file = String::from_utf8(download(&b, &format!("{path}/export?format=csv")).await).unwrap();
    let row = |k: &str| {
        let at = format!("\"{k}\",");
        file.lines().find(|l| l.starts_with(&at)).unwrap_or_else(|| panic!("{k}: {file}")).to_string()
    };
    assert_eq!(row("taxable_income"), "\"taxable_income\",\"1000000.00\",\"\",\"1120000.00\",\"\"");
    assert_eq!(row("tax_due"), "\"tax_due\",\"56250.00\",\"\",\"67050.00\",\"\"");

    // Excise: a correction of January in February's return, in box 1 and the audit file; above 10,000 a disclosure.
    let excise = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                         "activities": ["importer"], "export_evidence": true });
    b.ok("PUT", &format!("{base}/excise/settings"), Some(excise)).await;
    let feb = format!("{base}/filings/excise/2026-02-01");
    let row = |tax: &str| json!({ "adjustments": {}, "corrections": [{ "period": "2026-01-01", "box": "1", "amount": "4000", "vat": tax, "note": "Import left out" }] });
    let r = b.ok("PUT", &feb, Some(row("2000"))).await;
    let box1 = r["excise"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "1").unwrap().clone();
    assert_eq!(
        (box1["tax"].as_str(), r["excise"]["payable"].as_str()),
        (Some("2000.00"), Some("2000.00")),
        "{}",
        r["excise"]
    );
    assert!(has_check(&r, "excise_correction_needs_voluntary_disclosure").is_none());
    let faf = b.ok("GET", &format!("{base}/faf/excise?from=2026-02-01&to=2026-02-28"), None).await;
    assert!(faf["content"].as_str().unwrap().contains("Correction of the excise return of 2026-01-01"));
    assert_eq!(faf["summary"]["purchases"]["ok"], true, "{}", faf["summary"]);
    assert_eq!(faf["summary"]["purchases"]["lines"], 1, "the correction row counts as in PurcDataEnd");
    let r = b.ok("PUT", &feb, Some(row("12000"))).await;
    assert!(has_check(&r, "excise_correction_needs_voluntary_disclosure").is_some());
    // Negative excise corrections follow the same AED 10,000 ceiling, and only the month's first day is accepted.
    let r = b.ok("PUT", &feb, Some(row("-10000.00"))).await;
    assert!(has_check(&r, "excise_correction_needs_voluntary_disclosure").is_none());
    let r = b.ok("PUT", &feb, Some(row("-10000.01"))).await;
    assert!(has_check(&r, "excise_correction_needs_voluntary_disclosure").is_some());
    let mid_month = json!({ "corrections": [{ "period": "2026-01-15", "box": "1", "amount": "4000", "vat": "2000", "note": "x" }] });
    assert_eq!(
        refused(b.call("PUT", &feb, Some(mid_month)).await, "corrections.0.period"),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range".into()))
    );
    let bad =
        json!({ "corrections": [{ "period": "2026-01-01", "box": "6", "amount": "1", "vat": "1", "note": "x" }] });
    assert_eq!(refused(b.call("PUT", &feb, Some(bad)).await, "corrections.0.box").1.as_deref(), Some("invalid"));

    // B095 for Excise: January filed, then disclosed; the Excise FAF lists the row on the day it was submitted.
    let jan = format!("{base}/filings/excise/2026-01-01");
    for item in fiscenvo::excise::CHECKLIST {
        b.ok("POST", &format!("{jan}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{jan}/approve"), None).await;
    b.ok("POST", &format!("{jan}/mark-filed"), Some(json!({ "reference": "EX-JAN", "filed_at": "2026-02-10" }))).await;
    let rows = json!([{ "box": "1", "amount": "4000", "vat": "2000", "note": "Import left out" }]);
    let vd = b
        .ok(
            "POST",
            &format!("{jan}/disclosures"),
            Some(json!({ "rows": rows, "reason": "An import was left out", "aware_on": today, "book_to": "7900" })),
        )
        .await;
    assert_eq!((vd["difference"].as_str(), vd["after"]["payable"].as_str()), (Some("2000.00"), Some("2000.00")));
    b.ok("POST", &format!("{base}/disclosures/{}/approve", id(&vd)), None).await;
    let submit = json!({ "reference": "EX-VD-1", "submitted_on": today });
    let path = format!("{base}/disclosures/{}/submit", id(&vd));
    let (status, error) = code(b.call("POST", &path, Some(submit.clone())).await);
    assert_eq!((status, error.as_deref()), (StatusCode::CONFLICT, Some("already_corrected")));
    b.ok("PUT", &feb, Some(json!({"corrections":[]}))).await;
    b.ok("POST", &path, Some(submit)).await;
    assert_eq!(
        refused(b.call("PUT", &feb, Some(row("2000"))).await, "corrections.0.box").1.as_deref(),
        Some("already_disclosed")
    );
    let month = format!("{}-01", &today[..7]);
    let faf = b.ok("GET", &format!("{base}/faf/excise?from={month}&to={today}"), None).await;
    assert!(faf["content"].as_str().unwrap().contains("Voluntary disclosure EX-VD-1"), "{}", faf["summary"]);
    assert_eq!(faf["summary"]["purchases"]["ok"], true, "{}", faf["summary"]);
}

/// One mail server for every test that sends the FTA account's reminders: they go to all companies of the shared
/// database, so a test may send another one's letter.
fn reminder_server() -> (String, common::Inbox) {
    static SERVER: std::sync::OnceLock<(String, common::Inbox)> = std::sync::OnceLock::new();
    let start = || {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let server = runtime.block_on(common::fake_smtp());
        std::mem::forget(runtime); // it outlives the test that came first
        server
    };
    SERVER.get_or_init(|| std::thread::spawn(start).join().unwrap()).clone()
}

/// The first email to `to` (its body, decoded), waiting for it.
async fn mail_to(inbox: &std::sync::Arc<std::sync::Mutex<Vec<String>>>, to: &str) -> String {
    for _ in 0..200 {
        if let Some(m) = inbox.lock().unwrap().iter().find(|m| m.contains(&format!("To: {to}"))) {
            return common::decode_mail(m);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no email to {to}");
}

/// The first day of the month `back` months before today's (UAE).
fn month_start(back: i32) -> time::Date {
    let t = fiscenvo::filings::today();
    let index = t.year() * 12 + t.month() as i32 - 1 - back;
    time::Date::from_calendar_date(
        index.div_euclid(12),
        time::Month::try_from((index.rem_euclid(12) + 1) as u8).unwrap(),
        1,
    )
    .unwrap()
}

/// B097: an unregistered company's taxable supplies of the last 12 months against AED 375,000 (to the fils), exempt
/// supplies left out; the Exempt Person's application deadline; one email each.
#[tokio::test]
async fn registration_thresholds_and_the_exempt_person_deadline() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = common::fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    let email = format!("owner-{run}@falcon.ae");
    b.register("Aisha Owner", &email, PW).await;
    common::verify_email(&mut b, &inbox, &email).await;
    let profile = json!({ "legal_name": "Falcon Studio LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": false,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let walk_in = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Walk-in",
                         "address": { "street": "Marina Walk", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let day = month_start(1).replace_day(15).unwrap().to_string();
    let sale = async |b: &mut Browser, price: &str, category: &str| {
        let body = json!({ "kind": "invoice", "customer_id": walk_in["id"], "issue_date": day, "currency": "AED",
            "payment_means": "10", "transaction_flags": "00000000", "lines": [{ "description": "Design work", "item_type": "S",
            "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": category,
            "exemption_code": (category == "E").then_some("DL8.46.2") }],
            "adjustments": if price=="370000.00" {json!([
                {"charge":true,"amount":"10000","reason":"Freight","tax_category":"O"},
                {"charge":false,"amount":"5000","reason":"Discount","tax_category":"O"}
            ])} else { json!([]) } });
        let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
        b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
    };
    // 375,000.00 of supplies, and 500,000 of exempt ones: not above the threshold.
    sale(&mut b, "370000.00", "O").await;
    sale(&mut b, "500000", "E").await;
    let reg = b.ok("GET", &format!("{base}/filings"), None).await["registration"].clone();
    assert_eq!((reg["supplies"].as_str(), reg["status"].as_str()), (Some("375000.00"), Some("voluntary")), "{reg}");
    // A notice without a date of its own is emailed once too.
    b.ok("POST", &format!("{base}/automation/run"), None).await;
    assert!(common::wait_mail(&inbox, "voluntarily").await.contains("187,500"));
    // One fils more: registration required from the end of that month, within 30 days.
    sale(&mut b, "0.01", "O").await;
    let overview = b.ok("GET", &format!("{base}/filings"), None).await;
    let reg = &overview["registration"];
    let end = month_start(0).previous_day().unwrap();
    let h = fiscenvo::filings::holidays(&db, cid.parse().unwrap()).await.unwrap();
    let by = fiscenvo::filings::business_day(&h, end + time::Duration::days(30));
    assert_eq!(
        (reg["status"].as_str(), reg["since"].as_str(), reg["apply_by"].as_str()),
        (Some("required"), Some(end.to_string().as_str()), Some(by.to_string().as_str()))
    );
    assert!(overview["notices"].as_array().unwrap().iter().any(|n| n["code"] == "vat_registration_required"));

    // An Exempt Person of category (f) that has not applied: 90 Business Days after its Tax Period.
    b.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "exempt": true, "exemption": { "category": "f" } }))).await;
    // The year just ended while its 90 Business Days run (January to May), else this one.
    let today = fiscenvo::filings::today();
    let dec31 = |y: i32| time::Date::from_calendar_date(y, time::Month::December, 31).unwrap();
    let last_year = fiscenvo::filings::business_days_after(&h, dec31(today.year() - 1), 90) >= today;
    let year_end = if last_year { dec31(today.year() - 1) } else { dec31(today.year()) };
    let by = fiscenvo::filings::business_days_after(&h, year_end, 90).to_string();
    let notice =
        |o: &Value| o["notices"].as_array().unwrap().iter().find(|n| n["code"] == "ct_exemption_apply_by").cloned();
    let n = notice(&b.ok("GET", &format!("{base}/filings"), None).await).expect("the deadline");
    assert_eq!(
        (n["date"].as_str(), n["period_end"].as_str()),
        (Some(by.as_str()), Some(year_end.to_string().as_str()))
    );
    let ct = b.ok("GET", &format!("{base}/filings/ct/{}-01-01", year_end.year()), None).await;
    assert_eq!(has_check(&ct, "ct_exemption_apply_by").unwrap()["refs"][0].as_str(), Some(by.as_str()));

    // One email each, once.
    b.ok("POST", &format!("{base}/automation/run"), None).await;
    let mail = common::wait_mail(&inbox, "375,000").await;
    assert!(mail.contains("apply for VAT registration"), "{mail}");
    common::wait_mail(&inbox, "Exempt Person").await;
    let count = || inbox.lock().unwrap().iter().filter(|m| m.contains(&email)).count();
    let before = count();
    b.ok("POST", &format!("{base}/automation/run"), None).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(count(), before, "sent once");
    // Applying clears the deadline.
    let applied = json!({ "exempt": true, "exemption": { "category": "f", "applied_on": fiscenvo::filings::today().to_string() } });
    b.ok("PUT", &format!("{base}/ct-profile"), Some(applied)).await;
    assert!(notice(&b.ok("GET", &format!("{base}/filings"), None).await).is_none());
}

/// Executive Regulation Art. 7(2) and Art. 14(1): sales dated in the next 30 days above AED 375,000 call for registration
/// before they are made; a registrant whose supplies stayed below AED 187,500 over 12 months the books hold in full is
/// due to deregister within 20 Business Days. Each is a notice and one email.
#[tokio::test]
async fn expected_registration_and_deregistration_are_noticed() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = common::fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    let email = format!("owner-{run}@falcon.ae");
    b.register("Aisha Owner", &email, PW).await;
    common::verify_email(&mut b, &inbox, &email).await;
    let company = async |b: &mut Browser, registered: bool| {
        let mut profile = json!({ "legal_name": "Falcon Studio LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
            "legal_id_authority": "DET", "vat_registered": registered,
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
        if registered {
            profile["trn"] = json!("100123456700003");
        }
        let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let base = format!("/api/companies/{cid}");
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
        b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
        let walk_in = json!({ "kind": "individual", "name": "Walk-in",
                              "address": { "street": "Marina Walk", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
        let customer = id(&b.ok("POST", &format!("{base}/customers"), Some(walk_in)).await);
        (base, customer)
    };
    let sale = |customer: &str, date: &str, price: &str, category: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": "AED", "payment_means": "10",
            "transaction_flags": "00000000", "lines": [{ "description": "Design work", "item_type": "S", "quantity": "1",
            "unit_code": "C62", "unit_price": price, "tax_category": category }] })
    };
    let today = fiscenvo::filings::today();
    let notice = |o: &Value, code: &str| o["notices"].as_array().unwrap().iter().find(|n| n["code"] == code).cloned();

    // Not registered, nothing sold yet, a contract of 375,000.01 invoiced in ten days: registration expected.
    let (unreg, walk_in) = company(&mut b, false).await;
    let soon = (today + time::Duration::days(10)).to_string();
    b.ok("POST", &format!("{unreg}/invoices"), Some(sale(&walk_in, &soon, "375000.01", "O"))).await;
    let o = b.ok("GET", &format!("{unreg}/filings"), None).await;
    // 30 days, and the next working day after a weekend.
    let by = fiscenvo::filings::business_day(&Default::default(), today + time::Duration::days(30)).to_string();
    assert_eq!(
        (o["registration"]["status"].as_str(), o["registration"]["upcoming"].as_str()),
        (Some("expected"), Some("375000.01")),
        "{}",
        o["registration"]
    );
    assert_eq!(notice(&o, "vat_registration_expected").unwrap()["date"].as_str(), Some(by.as_str()));
    b.ok("POST", &format!("{unreg}/automation/run"), None).await;
    let mail = common::wait_mail(&inbox, "the next 30 days passing AED 375,000").await;
    assert!(mail.contains(&by), "{mail}");

    let (small, buyer) = company(&mut b, false).await;
    b.ok("POST", &format!("{small}/invoices"), Some(sale(&buyer, &soon, "200000", "O"))).await;
    let forecast = b.ok("GET", &format!("{small}/filings"), None).await;
    assert_eq!(forecast["registration"]["status"], "voluntary");
    assert_eq!(forecast["registration"]["upcoming"], "200000.00");
    b.ok("POST", &format!("{small}/automation/run"), None).await;
    let mail = common::wait_mail(&inbox, "voluntarily").await;
    assert!(mail.contains("187,500") && mail.contains("next 30 days"), "{mail}");

    // Registered, one sale of 1,000 fourteen months ago and nothing since: deregistration due.
    let (reg, walk_in) = company(&mut b, true).await;
    let long_ago = month_start(14).replace_day(10).unwrap().to_string();
    let draft = id(&b.ok("POST", &format!("{reg}/invoices"), Some(sale(&walk_in, &long_ago, "1000", "S"))).await);
    b.ok("POST", &format!("{reg}/invoices/{draft}/issue"), None).await;
    let o = b.ok("GET", &format!("{reg}/filings"), None).await;
    assert_eq!(o["registration"]["status"], "deregistration_due", "{}", o["registration"]);
    assert!(notice(&o, "vat_deregistration_due").is_some(), "{}", o["notices"]);
    b.ok("POST", &format!("{reg}/automation/run"), None).await;
    assert!(common::wait_mail(&inbox, "apply to deregister").await.contains("187,500"));
}

/// The calendar quarter a deferral scenario buys in (the one before today's, from Decision 13/2026's 1 October 2026) and
/// the next one, whose return takes a verification made today before its due date: (first day, last day) of each.
fn deferral_quarters() -> [(String, String); 2] {
    let start = |d: time::Date| {
        let month = time::Month::try_from((u8::from(d.month()) - 1) / 3 * 3 + 1).unwrap();
        time::Date::from_calendar_date(d.year(), month, 1).unwrap()
    };
    let decision = time::Date::from_calendar_date(2026, time::Month::October, 1).unwrap();
    let bought = start(start(fiscenvo::filings::today()).previous_day().unwrap()).max(decision);
    let next = start(bought + time::Duration::days(100));
    let after = start(next + time::Duration::days(100));
    [(bought, next), (next, after)].map(|(a, b)| (a.to_string(), b.previous_day().unwrap().to_string()))
}

/// B177: with "defer input VAT until verified" on, the input tax of a purchase FTA Decision 13/2026 wants checked stays
/// out of box 9 and in 1310 until the checks are complete; a filed return keeps its figures and the next return takes
/// the release, once. Off (the default), nothing changes.
#[tokio::test]
async fn input_vat_deferred_until_verified() {
    let Some((app, mut b, base, _)) = setup(true).await else { return };
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let echo = b
        .ok(
            "POST",
            &format!("{base}/suppliers"),
            Some(json!({ "name": "Echo Trading", "trn": "100000000005003", "address": dubai, "expected_annual_aed":"120000" })),
        )
        .await;
    let buy = async |b: &mut Browser, date: &str, net: &str| {
        let vat =
            (net.parse::<rust_decimal::Decimal>().unwrap() * rust_decimal::Decimal::new(5, 2)).round_dp(2).to_string();
        let body = json!({ "date": date, "supplier_name": "Echo Trading", "supplier_trn": "100000000005003", "description": "Goods",
            "category": "cost_of_sales", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
            "document_number": format!("E-{date}-{net}") });
        id(&b.ok("POST", &format!("{base}/expenses"), Some(body)).await)
    };
    let [(q, q_end), (next, next_end)] = deferral_quarters();
    let before = buy(&mut b, "2026-09-30", "12000").await;
    let after = buy(&mut b, &format!("{}05", &q[..8]), "8000").await;
    let q4 = format!("{base}/filings/vat/{q}");
    let box9 = |r: &Value| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        (row["vat"].as_str().unwrap().to_string(), row["adjustment"].as_str().unwrap().to_string())
    };
    // Off: as before this setting existed.
    let off = b.ok("GET", &q4, None).await;
    assert_eq!(box9(&off), ("400.00".to_string(), "0.00".to_string()));
    assert!(off["vat"].get("input_vat").is_none() && off["deferred_input_tax"].is_null());
    // On: 400.00 out of box 9 and in 1310; the purchase of 30 September 2026 is never deferred.
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    // Not while its day is closed: the input tax of the 5th would leave 1300 in closed books.
    let ledger = format!("{base}/ledger/settings");
    b.ok("PUT", &ledger, Some(json!({ "books_closed_until": format!("{}05", &q[..8]) }))).await;
    let (status, err) = b.call("PUT", &format!("{base}/tax-settings"), Some(settings.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    b.ok("PUT", &ledger, Some(json!({ "books_closed_until": null, "reason": "Deferring from this quarter" }))).await;
    assert_eq!(b.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await["defer_unverified_vat"], true);
    let on = b.ok("GET", &q4, None).await;
    assert_eq!(box9(&on), ("400.00".to_string(), "-400.00".to_string()), "{}", on["vat"]);
    assert_eq!(on["deferred_input_tax"], "400.00");
    assert_eq!(refs_of(&on, "input_tax_deferred").unwrap().1, vec![after.clone()]);
    assert!(refs_of(&on, "input_tax_supplier_unverified").unwrap().1.contains(&after));
    assert_eq!(balance(&mut b, &base, &q_end, "1310").await, "400.00");
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(box9(&q3).1, "0.00", "dated 30 September 2026: {before}");
    // Its quarter filed with it deferred; the checks completed afterwards: the next return takes it, once, and the filed
    // one stays as filed.
    file_vat(&mut b, &base, &q, &next).await;
    let profile = format!("{base}/suppliers/{}", id(&echo));
    let mut lower = echo.clone();
    lower["expected_annual_aed"] = json!("80000");
    let saved = b.ok("PUT", &profile, Some(lower)).await;
    assert_eq!(balance(&mut b, &base, &q_end, "1310").await, "400.00");
    assert_eq!(box9(&b.ok("GET", &format!("{base}/filings/vat/{next}"), None).await).1, "400.00");
    let mut back = echo.clone();
    back["updated_at"] = saved["updated_at"].clone();
    b.ok("PUT", &profile, Some(back)).await;
    let check = json!({ "performed_on": fiscenvo::filings::today().to_string(), "person": "legal", "incorporation": true,
                        "identity_document": true, "premises": "visit", "premises_fit": true });
    b.ok("POST", &format!("{base}/suppliers/{}/checks", id(&echo)), Some(check)).await;
    let supply = json!({ "commercial_reason": "Our regular wholesaler", "market_price": true, "licensed_activity": true, "goods_origin": true });
    b.ok("PUT", &format!("{base}/expenses/{after}/verification"), Some(supply)).await;
    let filed = b.ok("GET", &q4, None).await;
    assert_eq!((box9(&filed).1.as_str(), filed["status"].as_str()), ("-400.00", Some("filed")));
    let q1 = format!("{base}/filings/vat/{next}");
    for _ in 0..2 {
        let r = b.ok("GET", &q1, None).await;
        assert_eq!((box9(&r).1.as_str(), r["released_input_tax"].as_str()), ("400.00", Some("400.00")), "{}", r["vat"]);
    }
    assert_eq!(balance(&mut b, &base, &next_end, "1310").await, "0.00");
    // Owners and admins switch it.
    let mut run = String::new();
    run.push_str(&fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<3>()));
    let mut accountant = member(&app, &mut b, &base, "accountant", &run).await;
    let off = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": false });
    assert_eq!(accountant.call("PUT", &format!("{base}/tax-settings"), Some(off)).await.0, StatusCode::FORBIDDEN);
}

/// Returns filed out of order: the first quarter's return is filed releasing the 1,000 of an unverified purchase of the
/// quarter before, whose own return is still open. Switching the deferral off does not recover the 1,000 there again:
/// the two returns together take it once.
#[tokio::test]
async fn input_vat_released_by_a_later_return_is_not_recovered_again() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let defer = |on: bool| json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": on });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(defer(true))).await;
    let body = json!({ "date": "2026-10-05", "supplier_name": "Echo Trading", "supplier_trn": "100000000005003",
        "description": "Goods", "category": "cost_of_sales", "currency": "AED", "net_amount": "20000", "vat_amount": "1000",
        "treatment": "standard", "document_number": "E-1" });
    b.ok("POST", &format!("{base}/expenses"), Some(body)).await;
    let q4 = format!("{base}/filings/vat/2026-10-01");
    let q1 = format!("{base}/filings/vat/2027-01-01");
    let recovered = |r: &Value| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        let n = |k: &str| row[k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
        (n("vat") + n("adjustment")).to_string()
    };
    assert_eq!(recovered(&b.ok("GET", &q4, None).await), "0.00");
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    // Q1's return releases it once Q4's has deferred it and the setting is off; Q4's then counts as still to be filed.
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q4}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{q4}/approve"), None).await;
    sqlx::query("UPDATE filings SET status = 'filed' WHERE company_id = $1::uuid AND kind = 'vat' AND period_start = '2026-10-01'")
        .bind(base.trim_start_matches("/api/companies/"))
        .execute(&db)
        .await
        .unwrap();
    b.ok("PUT", &format!("{base}/tax-settings"), Some(defer(false))).await;
    assert_eq!(recovered(&b.ok("GET", &q1, None).await), "1000.00");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q1}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{q1}/approve"), None).await;
    sqlx::query("UPDATE filings SET status = 'open' WHERE company_id = $1::uuid AND kind = 'vat' AND period_start = '2026-10-01'")
        .bind(base.trim_start_matches("/api/companies/"))
        .execute(&db)
        .await
        .unwrap();
    // Q1 approved, then filed: Q4 keeps it out, with the deferral off or on.
    for filed in [false, true] {
        if filed {
            b.ok("POST", &format!("{q1}/mark-filed"), Some(json!({ "reference": "FTA-1", "filed_at": "2027-04-15" })))
                .await;
        }
        for on in [false, true] {
            b.ok("PUT", &format!("{base}/tax-settings"), Some(defer(on))).await;
            let r = b.ok("GET", &q4, None).await;
            assert_eq!(recovered(&r), "0.00", "filed {filed}, deferral {on}: {}", r["vat"]);
            assert_eq!(recovered(&b.ok("GET", &q1, None).await), "1000.00");
        }
    }
}

/// Decree-Law Art. 63(2) with "defer input VAT until verified": what a marketplace gives back of a fee takes its input tax
/// back and is no longer deferred, whatever comes first, the return, the credit or the release. Over all returns a fee
/// of 20,000 with 1,000 of VAT given back in full recovers nothing, and one of which 8,000 with 400 comes back, 600.
#[tokio::test]
async fn a_marketplace_fee_given_back_is_no_longer_deferred() {
    let [(q, q_end), (next, next_end)] = deferral_quarters();
    let day = |start: &str, d: &str| format!("{}{d}", &start[..8]);
    let calendar = |on: bool| json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": on });
    let fees = |reference: &str, date: String, net: &str, vat: &str, invoice: Option<&str>, fee: Option<&str>| {
        json!({ "marketplace": "other", "supplier_name": "Echo Trading", "supplier_trn": "100000000005003",
                "reference": reference, "fee_invoice": invoice, "fee_expense_id": fee, "payouts": [],
                "rows": [{ "date": date, "kind": "fee", "amount": net }, { "date": date, "kind": "fee_vat", "amount": vat }] })
    };
    let document = |done: &Value| done["settlement"]["documents"][0]["id"].as_str().unwrap().to_string();
    // Box 9: the VAT column and the adjustment column.
    let box9 = |r: &Value| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        (row["vat"].as_str().unwrap().to_string(), row["adjustment"].as_str().unwrap().to_string())
    };
    let is = |vat: &str, adjustment: &str| (vat.to_string(), adjustment.to_string());
    let echo = json!({ "name": "Echo Trading", "trn": "100000000005003", "expected_annual_aed": "120000",
                       "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" } });

    // Filed while deferred, then given back in full, then released.
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let (import, settings) = (format!("{base}/marketplaces/import"), format!("{base}/tax-settings"));
    let [first, second] = [&q, &next].map(|start| format!("{base}/filings/vat/{start}"));
    b.ok("POST", &format!("{base}/suppliers"), Some(echo.clone())).await;
    b.ok("PUT", &settings, Some(calendar(true))).await;
    b.ok("POST", &import, Some(fees("F-1", day(&q, "05"), "-20000", "-1000", Some("MF-1"), None))).await;
    assert_eq!(box9(&b.ok("GET", &first, None).await), is("1000.00", "-1000.00"));
    file_vat(&mut b, &base, &q, &next).await;
    let done = b.ok("POST", &import, Some(fees("F-2", day(&next, "05"), "20000", "1000", None, None))).await;
    let credit = b.ok("GET", &format!("{base}/expenses/{}", document(&done)), None).await;
    assert_eq!(credit["recoverable_percent"], "100", "{credit}");
    let r = b.ok("GET", &second, None).await;
    assert_eq!(box9(&r), is("-1000.00", "1000.00"), "{}", r["vat"]["input_vat"]);
    assert_eq!(r["vat"]["input_vat"]["changes"][0]["reason"], "credited");
    assert_eq!(balance(&mut b, &base, &q_end, "1310").await, "1000.00");
    for code in ["1300", "1310", "1160"] {
        assert_eq!(balance(&mut b, &base, &next_end, code).await, "0.00", "{code}");
    }
    // No checks are asked for any more: the release finds the credit, not the whole 1,000 again.
    b.ok("PUT", &settings, Some(calendar(false))).await;
    let r = b.ok("GET", &second, None).await;
    assert_eq!(box9(&r), is("-1000.00", "1000.00"), "{}", r["vat"]["input_vat"]);
    assert_eq!(box9(&b.ok("GET", &first, None).await), is("1000.00", "-1000.00"), "filed as it was");
    assert_eq!(balance(&mut b, &base, &next_end, "1300").await, "0.00");

    // Given back in part before the return is filed.
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let (import, settings) = (format!("{base}/marketplaces/import"), format!("{base}/tax-settings"));
    let [first, second] = [&q, &next].map(|start| format!("{base}/filings/vat/{start}"));
    b.ok("POST", &format!("{base}/suppliers"), Some(echo.clone())).await;
    b.ok("PUT", &settings, Some(calendar(true))).await;
    let done = b.ok("POST", &import, Some(fees("F-1", day(&q, "05"), "-20000", "-1000", Some("MF-1"), None))).await;
    let fee = document(&done);
    b.ok("POST", &import, Some(fees("F-2", day(&q, "20"), "8000", "400", None, Some(&fee)))).await;
    let r = b.ok("GET", &first, None).await;
    assert_eq!(box9(&r), is("600.00", "-600.00"), "1,000 held on the 5th, 400 of it no more on the 20th");
    assert_eq!(balance(&mut b, &base, &q_end, "1310").await, "600.00");
    b.ok("PUT", &settings, Some(calendar(false))).await;
    assert_eq!(box9(&b.ok("GET", &first, None).await), is("600.00", "0.00"), "never deferred: 1,000 less 400");
    b.ok("PUT", &settings, Some(calendar(true))).await;
    file_vat(&mut b, &base, &q, &next).await;
    b.ok("PUT", &settings, Some(calendar(false))).await;
    let r = b.ok("GET", &second, None).await;
    assert_eq!(box9(&r), is("0.00", "600.00"), "{}", r["vat"]["input_vat"]);
    assert_eq!(balance(&mut b, &base, &next_end, "1310").await, "0.00");
    assert_eq!(balance(&mut b, &base, &next_end, "1300").await, "600.00");

    // The supplier's credit note of 8,000 + 400 is recorded already and two settlements pay it back, 4,000 + 200 each: it
    // takes 400 off what is held once, 600 of the 1,000 stay.
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let (import, first) = (format!("{base}/marketplaces/import"), format!("{base}/filings/vat/{q}"));
    b.ok("POST", &format!("{base}/suppliers"), Some(echo)).await;
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(true))).await;
    let done = b.ok("POST", &import, Some(fees("F-1", day(&q, "05"), "-20000", "-1000", Some("MF-1"), None))).await;
    let fee = document(&done);
    let note = json!({ "date": day(&q, "20"), "due_date": day(&q, "20"), "supplier_name": "Echo Trading",
                       "supplier_trn": "100000000005003", "document_number": "MC-1", "original_document": "MF-1",
                       "description": "Fees given back", "category": "other", "currency": "AED", "net_amount": "8000",
                       "vat_amount": "400", "treatment": "standard", "credit_note": true });
    let note = b.ok("POST", &format!("{base}/expenses"), Some(note)).await["id"].as_str().unwrap().to_string();
    for (reference, on) in [("F-2", "21"), ("F-3", "25")] {
        let part = fees(reference, day(&q, on), "4000", "200", Some("MC-1"), Some(&fee));
        assert_eq!(document(&b.ok("POST", &import, Some(part)).await), note);
        let r = b.ok("GET", &first, None).await;
        assert_eq!(box9(&r), is("600.00", "-600.00"), "{reference}: {}", r["vat"]["input_vat"]);
        assert_eq!(balance(&mut b, &base, &q_end, "1310").await, "600.00", "{reference}");
    }
}

/// A row of a purchase file says what a person can type on the form: the checks that let input tax be deducted, a write-off
/// handled or a voucher number in it count for nothing (FTA Decision 13/2026), so it is deferred like one typed in.
#[tokio::test]
async fn an_imported_purchase_brings_no_checks_of_its_own() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let [(q, _), _] = deferral_quarters();
    let echo = json!({ "name": "Echo Trading", "trn": "100000000005003", "expected_annual_aed": "120000",
                       "address": { "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    b.ok("POST", &format!("{base}/suppliers"), Some(echo)).await;
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let row = |number: &str| {
        let day = format!("{}10", &q[..8]);
        json!({ "date": day, "supplier_name": "Echo Trading", "supplier_trn": "100000000005003", "description": "Goods",
                "category": "cost_of_sales", "currency": "AED", "net_amount": "20000", "vat_amount": "1000",
                "treatment": "standard", "document_number": number, "payment_method": "bank_transfer",
                "supply_check": { "commercial_reason": "", "market_price": true, "licensed_activity": true,
                                  "goods_origin": true, "at": format!("{day}T12:00:00Z") },
                "late_recovery": { "reason": "forgone", "by": "Nobody", "on": day },
                "voucher": "PV-9", "paid_account": "1010", "document_fx": true })
    };
    let done = b.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": [row("I-1")] }))).await;
    assert_eq!(done["created"]["expenses"], 1, "{done}");
    let mut by_hand = row("I-2");
    by_hand.as_object_mut().unwrap().remove("paid_account"); // refused on the form unless it is a cash float
    b.ok("POST", &format!("{base}/expenses"), Some(by_hand)).await;
    let list = b.ok("GET", &format!("{base}/expenses"), None).await;
    let find = |n: &str| list.as_array().unwrap().iter().find(|e| e["document_number"] == n).unwrap().clone();
    let (imported, typed) = (find("I-1"), find("I-2"));
    for field in
        ["supply_check", "late_recovery", "voucher", "paid_account", "document_fx", "input_vat_changes", "totals"]
    {
        assert_eq!(imported.get(field), typed.get(field), "{field}");
    }
    assert!(imported.get("supply_check").is_none() && imported.get("late_recovery").is_none(), "{imported}");
    // 2,000 of input tax, all of it held until the supplier and the supplies are verified.
    let ret = b.ok("GET", &format!("{base}/filings/vat/{q}"), None).await;
    let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
    assert_eq!((row["vat"].as_str(), row["adjustment"].as_str()), (Some("2000.00"), Some("-2000.00")), "{row}");
}

/// A payment in a purchase file is checked and valued as one typed in (IAS 21.21-22): a bill in AED has no rate, so AED
/// 1,000 leave the bank and no exchange difference arises; USD 1,000 at 3.6725 paid at 3.70 lose 27.50.
#[tokio::test]
async fn imported_payments_follow_the_rules_of_typed_ones() {
    let Some((app, mut b, base, run)) = setup(true).await else { return };
    let import = format!("{base}/import/expenses");
    let bill = |number: &str, currency: &str, payment: Value| {
        json!({ "date": "2026-10-01", "due_date": "2026-10-31", "supplier_name": "Atlas", "supplier_country": "AE",
                "description": "Consulting", "category": "professional_fees", "currency": currency,
                "exchange_rate": if currency == "AED" { Value::Null } else { json!("3.6725") }, "net_amount": "1000",
                "vat_amount": "0", "treatment": "out_of_scope", "document_number": number, "payments": [payment] })
    };
    let paid = |rate: Value| json!({ "date": "2026-10-20", "amount": "1000", "method": "bank_transfer", "rate": rate });
    let done = b.ok("POST", &import, Some(json!({ "rows": [bill("A-1", "AED", paid(json!("2")))] }))).await;
    assert_eq!(done["created"]["expenses"], 1, "{done}");
    let list = b.ok("GET", &format!("{base}/expenses"), None).await;
    assert!(list[0]["payments"][0].get("rate").is_none(), "{}", list[0]);
    assert_eq!(list[0]["open_balance"], "0.00");
    for (code, expected) in [("2000", "0.00"), ("1010", "-1000.00"), ("7300", "0.00")] {
        assert_eq!(balance(&mut b, &base, "2026-10-31", code).await, expected, "{code}");
    }
    b.ok("POST", &import, Some(json!({ "rows": [bill("U-1", "USD", paid(json!("3.70")))] }))).await;
    for (code, expected) in [("2000", "0.00"), ("1010", "-4700.00"), ("7300", "27.50")] {
        assert_eq!(balance(&mut b, &base, "2026-10-31", code).await, expected, "{code}");
    }
    let mut odd = paid(json!("3.70"));
    odd["account"] = json!("4000");
    let rows = json!([bill("U-2", "USD", paid(json!("0"))), bill("U-3", "USD", odd)]);
    let refused = b.ok("POST", &import, Some(json!({ "rows": rows }))).await;
    assert_eq!(refused["created"]["expenses"], 0, "{refused}");
    assert_eq!(refused["errors"][0]["fields"], json!({ "payments": "invalid" }));
    assert_eq!(refused["errors"][1]["fields"], json!({ "payments.0.account": "invalid" }));
    // Nothing pays a purchase that waits for approval.
    b.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(json!({ "enabled": true }))).await;
    let mut accountant = member(&app, &mut b, &base, "accountant", &run).await;
    let rows = json!({ "rows": [bill("A-2", "AED", paid(Value::Null))] });
    let waits = accountant.ok("POST", &import, Some(rows)).await;
    assert_eq!(waits["errors"][0]["fields"], json!({ "payments": "not_posted" }), "{waits}");
    // A credit limit is an owner's or admin's to set, on the form and in a file; what a row names must exist.
    let contact = |name: &str| {
        json!({ "kind": "individual", "name": name, "credit_limit": "5000", "credit_hold": true,
                "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
    };
    let mut priced = contact("Priced");
    priced["price_list_id"] = json!("00000000-0000-4000-8000-000000000001");
    let rows = json!({ "rows": [contact("From a file"), priced] });
    let done = accountant.ok("POST", &format!("{base}/import/customers"), Some(rows)).await;
    assert_eq!(done["created"]["customers"], 1, "{done}");
    assert_eq!(done["errors"][0]["fields"], json!({ "price_list_id": "invalid" }));
    accountant.ok("POST", &format!("{base}/customers"), Some(contact("Typed"))).await;
    let customers = b.ok("GET", &format!("{base}/customers"), None).await;
    let limited = |c: &Value| c["credit_limit"].is_string() || c["credit_hold"] == true;
    assert!(!customers.as_array().unwrap().iter().any(limited), "{customers}");
}

/// B177 with the cash limit: a bill of AED 120,000 to be paid in cash recovers nothing at its tax point (Executive
/// Regulation Art. 54(3)); paid by bank transfer while its supplier is not verified, the input tax it claims that day is
/// at risk and deferred from then under "defer input VAT until verified" (FTA Decision 13/2026), and the next return
/// releases it once verified.
#[tokio::test]
async fn a_cash_blocked_bill_paid_by_bank_waits_for_verification() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let supplier = json!({ "name": "Echo Trading", "trn": "100000000005003", "address": dubai });
    let echo = id(&b.ok("POST", &format!("{base}/suppliers"), Some(supplier)).await);
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    let body = json!({ "date": "2027-01-15", "supplier_name": "Echo Trading", "supplier_trn": "100000000005003",
        "description": "Goods", "category": "cost_of_sales", "currency": "AED", "net_amount": "120000", "vat_amount": "6000",
        "treatment": "standard", "document_number": "E-C1", "due_date": "2027-02-15", "intended_payment_method": "cash" });
    let bill = id(&b.ok("POST", &format!("{base}/expenses"), Some(body)).await);
    let paid = json!({ "date": "2027-02-10", "amount": "126000", "method": "bank_transfer" });
    b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(paid)).await;
    let adjustment = |r: &Value| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        row["adjustment"].as_str().unwrap().to_string()
    };
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(
        (adjustment(&q1).as_str(), q1["deferred_input_tax"].as_str()),
        ("0.00", Some("6000.00")),
        "{}",
        q1["vat"]
    );
    assert!(refs_of(&q1, "input_tax_supplier_unverified").unwrap().1.contains(&bill));
    assert_eq!(balance(&mut b, &base, "2027-03-31", "1310").await, "6000.00");
    file_vat(&mut b, &base, "2027-01-01", "2027-04-15").await;
    let check = json!({ "performed_on": fiscenvo::filings::today().to_string(), "person": "legal", "incorporation": true,
                        "identity_document": true, "premises": "visit", "premises_fit": true });
    b.ok("POST", &format!("{base}/suppliers/{echo}/checks"), Some(check)).await;
    let supply = json!({ "commercial_reason": "Our regular wholesaler", "market_price": true, "licensed_activity": true, "goods_origin": true });
    b.ok("PUT", &format!("{base}/expenses/{bill}/verification"), Some(supply)).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2027-04-01"), None).await;
    assert_eq!(
        (adjustment(&q2).as_str(), q2["released_input_tax"].as_str()),
        ("6000.00", Some("6000.00")),
        "{}",
        q2["vat"]
    );
    assert_eq!(q2["vat_accounts"]["ok"], true, "{}", q2["vat_accounts"]);
    assert_eq!(balance(&mut b, &base, "2027-04-01", "1310").await, "0.00");
}

/// The same bill paid by bank transfer only in the next period, its own return filed meanwhile: the return of the
/// payment claims its input tax, so that return lists it as unverified (FTA Decision 13/2026), not the filed one.
#[tokio::test]
async fn a_cash_blocked_bill_is_listed_unverified_where_it_claims_its_input_tax() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let body = json!({ "date": "2027-01-15", "supplier_name": "Echo Trading", "supplier_trn": "100000000005003",
        "description": "Goods", "category": "cost_of_sales", "currency": "AED", "net_amount": "120000", "vat_amount": "6000",
        "treatment": "standard", "document_number": "E-C2", "due_date": "2027-05-15", "intended_payment_method": "cash" });
    let bill = id(&b.ok("POST", &format!("{base}/expenses"), Some(body)).await);
    let listed = |r: &Value| refs_of(r, "input_tax_supplier_unverified").is_some_and(|x| x.1.contains(&bill));
    let q1 = format!("{base}/filings/vat/2027-01-01");
    assert!(!listed(&b.ok("GET", &q1, None).await), "nothing claimed while it is to be paid in cash");
    file_vat(&mut b, &base, "2027-01-01", "2027-04-15").await;
    let paid = json!({ "date": "2027-04-20", "amount": "126000", "method": "bank_transfer" });
    b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(paid)).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2027-04-01"), None).await;
    assert!(listed(&q2), "{}", q2["checks"]);
    assert_eq!(q2["unverified_input_tax"], "6000.00");
}

/// B177 with a quarter that recovers nothing of residual input tax: Q4 2026 has 100 taxable input tax, Q1 2027 100
/// exempt and an unverified purchase with 1,000 residual VAT, at 0% that quarter. Its hold is recorded at nil when Q1
/// is filed, so its 500 share of the year's 50% wash-up waits for its checks in the April return.
#[tokio::test]
async fn a_hold_at_nil_keeps_its_wash_up_share_waiting() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let buy = |date: &str, net: &str, vat: &str, attribution: &str, supplier: (&str, &str)| {
        json!({ "date": date, "supplier_name": supplier.0, "supplier_trn": supplier.1, "description": "Goods",
            "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
            "recoverable_percent": "100", "attribution": attribution, "document_number": format!("{}-{date}", supplier.0) })
    };
    let gulf = ("Gulf Supplies", "100999888700003");
    b.ok("POST", &format!("{base}/expenses"), Some(buy("2026-10-05", "2000", "100", "taxable", gulf))).await;
    b.ok("POST", &format!("{base}/expenses"), Some(buy("2027-01-05", "2000", "100", "exempt", gulf))).await;
    let echo = ("Echo Trading", "100000000005003");
    let held = id(&b
        .ok("POST", &format!("{base}/expenses"), Some(buy("2027-01-06", "20000", "1000", "residual", echo)))
        .await);
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert!(refs_of(&q1, "input_tax_deferred").is_some_and(|x| x.1.contains(&held)), "{}", q1["checks"]);
    file_vat(&mut b, &base, "2027-01-01", "2027-04-15").await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2027-04-01"), None).await;
    let r = &q2["vat"]["recovery"];
    let n =
        |v: &Value| v.as_str().and_then(|x| x.parse::<rust_decimal::Decimal>().ok()).map(|x| x.normalize().to_string());
    assert_eq!(
        (n(&r["annual"]["adjustment"]), n(&r["annual"]["deferred"]), n(&r["adjustment"])),
        (Some("500".into()), Some("500".into()), Some("0".into())),
        "{r}"
    );
}

/// Input tax deferred until verified and never released by the two returns that could take it is listed in every later
/// return (`deferred_input_tax_expired`) until marked handled (a voluntary disclosure, or given up): with a reason,
/// audited, and taken back.
#[tokio::test]
async fn expired_deferred_input_tax_is_marked_handled() {
    let Some((app, mut b, base, run)) = setup(true).await else { return };
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let supplier =
        json!({ "name": "Echo Trading", "trn": "100000000005003", "address": dubai, "expected_annual_aed":"120000" });
    b.ok("POST", &format!("{base}/suppliers"), Some(supplier)).await;
    let body = json!({ "date": "2026-10-05", "supplier_name": "Echo Trading", "supplier_trn": "100000000005003",
        "description": "Goods", "category": "cost_of_sales", "currency": "AED", "net_amount": "8000", "vat_amount": "400",
        "treatment": "standard", "document_number": "E-1" });
    let bill = id(&b.ok("POST", &format!("{base}/expenses"), Some(body)).await);
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    file_vat(&mut b, &base, "2026-10-01", "2027-01-15").await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert!(refs_of(&q1, "deferred_input_tax_expired").is_none(), "Q1 2027 may still take it");
    file_vat(&mut b, &base, "2027-01-01", "2027-04-15").await;
    let q2 = format!("{base}/filings/vat/2027-04-01");
    assert_eq!(
        refs_of(&b.ok("GET", &q2, None).await, "deferred_input_tax_expired"),
        Some(("warning".into(), vec![bill.clone()]))
    );
    let mark = format!("{base}/expenses/{bill}/late-recovery");
    let (status, err) = b.call("POST", &mark, Some(json!({ "reason": " " }))).await;
    assert_eq!((status, err["fields"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let mut viewer = member(&app, &mut b, &base, "viewer", &run).await;
    assert_eq!(viewer.call("POST", &mark, Some(json!({ "reason": "VD" }))).await.0, StatusCode::FORBIDDEN);
    // Marked although its period is filed: no figure changes.
    let marked =
        b.ok("POST", &mark, Some(json!({ "reason": "Voluntary disclosure VD-2027-1 of the Q1 2027 return" }))).await;
    assert_eq!(marked["late_recovery"]["reason"], "Voluntary disclosure VD-2027-1 of the Q1 2027 return");
    assert!(refs_of(&b.ok("GET", &q2, None).await, "deferred_input_tax_expired").is_none());
    let audit = b.ok("GET", &format!("{base}/audit?action=expense.late_recovery_handled"), None).await;
    assert_eq!(audit[0]["details"], json!({ "expense_id": bill }));
    b.ok("DELETE", &mark, None).await;
    assert!(refs_of(&b.ok("GET", &q2, None).await, "deferred_input_tax_expired").is_some());
    assert_eq!(b.call("DELETE", &mark, None).await.0, StatusCode::NOT_FOUND, "nothing to take back");
}

/// B177 for residual input tax: an unverified purchase paid when bought, all of its 1,000 VAT residual, recovers 500 at
/// the quarter's 50%; those 500 are deferred (out of box 9, in 1310) until verified, then released once.
#[tokio::test]
async fn residual_input_vat_deferred_until_verified() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let echo = b
        .ok(
            "POST",
            &format!("{base}/suppliers"),
            Some(json!({ "name": "Echo Trading", "trn": "100000000005003", "address": dubai })),
        )
        .await;
    // 50% whatever the tax year: the standard method moves to supplies from tax years after October 2027.
    let approved =
        json!({ "kind": "alternative", "reference": "FTA/ITA/2026/50", "percent": "50", "from": "2026-10-01" });
    b.ok(
        "PUT",
        &format!("{base}/tax-settings/recovery"),
        Some(json!({ "exempt_supplies": true, "special": approved })),
    )
    .await;
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    let [(q, q_end), (next, next_end)] = deferral_quarters();
    let bought = format!("{}05", &q[..8]);
    let buy = |supplier: &str, trn: &str, net: &str, vat: &str, attribution: &str| {
        json!({ "date": bought, "supplier_name": supplier, "supplier_trn": trn, "description": "Goods",
            "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
            "attribution": attribution, "document_number": format!("{attribution}-{net}") })
    };
    for usage in ["taxable", "exempt"] {
        b.ok(
            "POST",
            &format!("{base}/expenses"),
            Some(buy("Gulf Supplies LLC", "100999888700003", "2000", "100", usage)),
        )
        .await;
    }
    let mixed = id(&b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(buy("Echo Trading", "100000000005003", "20000", "1000", "residual")),
        )
        .await);
    let q4 = format!("{base}/filings/vat/{q}");
    let box9 = |r: &Value| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        (row["vat"].as_str().unwrap().to_string(), row["adjustment"].as_str().unwrap().to_string())
    };
    let on = b.ok("GET", &q4, None).await;
    assert_eq!(on["vat"]["recovery"]["recoverable"], "500.00", "{}", on["vat"]["recovery"]);
    assert_eq!(box9(&on), ("600.00".to_string(), "-500.00".to_string()), "{}", on["vat"]);
    assert_eq!(refs_of(&on, "input_tax_deferred").unwrap().1, vec![mixed.clone()]);
    assert_eq!(balance(&mut b, &base, &q_end, "1310").await, "500.00");
    assert_eq!(on["vat_accounts"]["ok"], true, "{}", on["vat_accounts"]);
    file_vat(&mut b, &base, &q, &next).await;
    let check = json!({ "performed_on": fiscenvo::filings::today().to_string(), "person": "legal", "incorporation": true,
                        "identity_document": true, "premises": "visit", "premises_fit": true });
    b.ok("POST", &format!("{base}/suppliers/{}/checks", id(&echo)), Some(check)).await;
    let supply = json!({ "commercial_reason": "Our regular wholesaler", "market_price": true, "licensed_activity": true, "goods_origin": true });
    b.ok("PUT", &format!("{base}/expenses/{mixed}/verification"), Some(supply)).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/{next}"), None).await;
    assert_eq!((box9(&q1).1.as_str(), q1["released_input_tax"].as_str()), ("500.00", Some("500.00")), "{}", q1["vat"]);
    assert_eq!(balance(&mut b, &base, &next_end, "1310").await, "0.00");
}

/// B177 with partial exemption: a purchase's share of its tax year's wash-up is input tax of that purchase, so while the
/// purchase is deferred until verified (FTA Decision 13/2026) its share waits with it. The year (April to March) recovers
/// 67% (400 of 600 attributable); January to March recovered 50% of the unverified purchase's 1,000 residual, deferred;
/// the return holding 1 April defers its 170 more too, and once verified releases both.
#[tokio::test]
async fn a_wash_up_share_waits_for_its_purchase_to_be_verified() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let dubai = json!({ "street": "Al Quoz 3", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let echo = b
        .ok(
            "POST",
            &format!("{base}/suppliers"),
            Some(json!({ "name": "Echo Trading", "trn": "100000000005003", "address": dubai })),
        )
        .await;
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12, "defer_unverified_vat": true });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    // The first 1 April after today: its quarter's return can still release what is verified today.
    let today = fiscenvo::filings::today();
    let year = if u8::from(today.month()) >= 4 { today.year() + 1 } else { today.year() };
    let (october, january, april) = (format!("{}-10-05", year - 1), format!("{year}-01-05"), format!("{year}-04-01"));
    let buy = |date: &str, supplier: &str, trn: &str, net: &str, vat: &str, attribution: &str| {
        json!({ "date": date, "supplier_name": supplier, "supplier_trn": trn, "description": "Goods",
            "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
            "attribution": attribution, "document_number": format!("{date}-{attribution}-{net}") })
    };
    for (date, net, vat, usage) in [
        (&october, "6000", "300", "taxable"),
        (&october, "2000", "100", "exempt"),
        (&january, "2000", "100", "taxable"),
        (&january, "2000", "100", "exempt"),
    ] {
        b.ok(
            "POST",
            &format!("{base}/expenses"),
            Some(buy(date, "Gulf Supplies LLC", "100999888700003", net, vat, usage)),
        )
        .await;
    }
    let mixed = id(&b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(buy(&january, "Echo Trading", "100000000005003", "20000", "1000", "residual")),
        )
        .await);
    let q1 = format!("{base}/filings/vat/{year}-01-01");
    let r = b.ok("GET", &q1, None).await;
    assert_eq!(r["vat"]["recovery"]["recoverable"], "500.00", "{}", r["vat"]["recovery"]);
    assert_eq!(refs_of(&r, "input_tax_deferred").unwrap().1, vec![mixed.clone()]);
    file_vat(&mut b, &base, &format!("{year}-01-01"), &april).await;
    let q2 = format!("{base}/filings/vat/{april}");
    let adjustment = |r: &Value| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "9").unwrap().clone();
        row["adjustment"].as_str().unwrap().to_string()
    };
    let r = b.ok("GET", &q2, None).await;
    let annual = &r["vat"]["recovery"]["annual"];
    assert_eq!(
        (annual["adjustment"].as_str(), annual["deferred"].as_str()),
        (Some("170.00"), Some("170.00")),
        "{annual}"
    );
    assert_eq!(adjustment(&r), "0.00", "nothing of the unverified purchase is claimed: {}", r["vat"]);
    // (Its books post the wash-up once 1 April has come: `recovery::tests` checks those entries.)
    // Verified: its own deferral and its share of the wash-up are released, in the same return.
    let check = json!({ "performed_on": today.to_string(), "person": "legal", "incorporation": true,
                        "identity_document": true, "premises": "visit", "premises_fit": true });
    b.ok("POST", &format!("{base}/suppliers/{}/checks", id(&echo)), Some(check)).await;
    let supply = json!({ "commercial_reason": "Our regular wholesaler", "market_price": true, "licensed_activity": true, "goods_origin": true });
    b.ok("PUT", &format!("{base}/expenses/{mixed}/verification"), Some(supply)).await;
    let r = b.ok("GET", &q2, None).await;
    assert_eq!(
        (
            adjustment(&r).as_str(),
            r["released_input_tax"].as_str(),
            r["vat"]["recovery"]["annual"]["deferred"].as_str()
        ),
        ("670.00", Some("500.00"), Some("0.00")),
        "{}",
        r["vat"]
    );
}

#[tokio::test]
async fn archived_evidence_cannot_be_moved_to_an_unmanaged_folder() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    // Keep an older archive's longer retention without reusing its folder.
    let legacy = json!({"name":"Tax archive", "area":"tax", "retention_years":10});
    let old = b.ok("POST", &format!("{base}/files/folders"), Some(legacy)).await;
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    assert_ne!(archive["folder_id"], old["id"]);
    assert_eq!(archive["retention_years"], 10);
    let evidence = &archive["periods"][0]["files"][0];
    let target =
        b.ok("POST", &format!("{base}/files/folders"), Some(json!({"name":"Other", "retention_years":10}))).await;
    // Its retention can later be switched off and its access is different.
    let to = json!({"name":evidence["name"], "folder_id":target["id"]});
    let (status, err) = b.call("PUT", &format!("{base}/files/{}", id(evidence)), Some(to)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("retention")));
}

/// What the archive holds supports the Corporate Tax return, kept seven years after its Tax Period ends (Decree-Law
/// 47/2022 Art. 56(1)): evidence of 10 October 2026 until 30 June 2034 when the year ends in June, and until 31 December
/// 2033 when it is the calendar year. A folder of the company's own counts calendar years only.
#[tokio::test]
async fn archived_evidence_is_kept_seven_years_after_its_tax_period() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    let evidence = id(&archive["periods"][0]["files"][0]);
    let folder = json!({ "name": "Own", "retention_years": 7 });
    let folder = b.ok("POST", &format!("{base}/files/folders"), Some(folder)).await;
    let own = json!({ "filename": "own.csv", "file": "data:text/csv;base64,YSxiCjEsMgo=", "folder_id": folder["id"] });
    let own = id(&b.ok("POST", &format!("{base}/files"), Some(own)).await);
    for sql in [
        "UPDATE files SET created_at = '2026-10-10 08:00+04' WHERE id = ANY($1::uuid[])",
        "UPDATE file_versions SET created_at = '2026-10-10 08:00+04' WHERE file_id = ANY($1::uuid[])",
    ] {
        sqlx::query(sql).bind(vec![evidence.clone(), own.clone()]).execute(&db).await.unwrap();
    }
    for (year_end, until) in [(6, "2034-06-30"), (12, "2033-12-31")] {
        sqlx::query("UPDATE companies SET ct_year_end_month = $2 WHERE id = $1::uuid")
            .bind(base.rsplit('/').next().unwrap())
            .bind(year_end)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(b.ok("GET", &format!("{base}/files/{evidence}"), None).await["keep_until"], until);
        assert_eq!(b.ok("GET", &format!("{base}/files/{own}"), None).await["keep_until"], "2033-12-31");
    }
}

/// Filing a VAT return keeps its audit file, seal, return files and audit trail in a retained folder.
/// The period-close checklist verifies what's open and archives the closed days.
#[tokio::test]
async fn capital_at_close() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({"code":"3300","name":"Statutory reserve","type":"equity"})),
    )
    .await;
    let journal = async |b: &mut Browser, date: &str, dr: &str, cr: &str, amount: &str| {
        b.ok("POST",&format!("{base}/ledger/journals"),Some(json!({"date":date,"memo":"Year end","lines":[{"account":dr,"debit":amount},{"account":cr,"credit":amount}]}))).await;
    };
    journal(&mut b, "2025-01-01", "1010", "3000", "1000").await;
    journal(&mut b, "2025-06-30", "6950", "1010", "500").await;
    let at = async |b: &mut Browser, date: &str| b.ok("GET", &format!("{base}/close/{date}"), None).await;
    let check =
        |report: Value, key: &str| report["checks"].as_array().unwrap().iter().find(|r| r["key"] == key).cloned();
    let june = at(&mut b, "2025-06-30").await;
    assert!(check(june.clone(), "statutory_reserve").is_none());
    let loss = check(june, "loss_llc").unwrap();
    assert_eq!(loss["amount"], "500.00");
    assert_eq!(loss["blocking"], false);
    journal(&mut b, "2025-11-30", "1010", "4000", "2500").await;
    let end = "2025-12-31";
    for (paid, left) in [("0", "100.00"), ("40", "60.00"), ("60", "0.00")] {
        if paid != "0" {
            journal(&mut b, end, "3100", "3300", paid).await;
        }
        let reserve = check(at(&mut b, end).await, "statutory_reserve").unwrap();
        assert_eq!(reserve["amount"], "100.00");
        assert_eq!(reserve["remaining"], left);
        assert_eq!(reserve["ok"], left == "0.00");
        assert_eq!(reserve["blocking"], false);
        assert!(reserve["half_capital"].is_null(), "100 of 500");
    }
    // The reserve holds half the capital of 1,000; a profit of 1,000 in 2026 still has its 5% to set aside until the
    // partners decide to stop.
    journal(&mut b, end, "3100", "3300", "400").await;
    journal(&mut b, "2026-06-30", "1010", "4000", "1000").await;
    let end = "2026-12-31";
    for left in ["50.00", "0.00"] {
        if left == "0.00" {
            journal(&mut b, "2026-06-30", "3100", "3300", "50").await;
        }
        let reserve = check(at(&mut b, end).await, "statutory_reserve").unwrap();
        assert_eq!((reserve["amount"].as_str(), reserve["remaining"].as_str()), (Some("50.00"), Some(left)));
        assert_eq!((reserve["half_capital"].as_str(), reserve["ok"].as_bool()), (Some("500.00"), Some(left == "0.00")));
    }
    // Distribute the 1,500 of prior profit left after the 500 moved to the reserve.
    journal(&mut b, "2026-01-01", "3200", "1010", "1500").await;
    assert!(check(at(&mut b, "2026-01-31").await, "loss_llc").is_none());
    journal(&mut b, "2026-02-01", "6950", "1010", "600").await;
    assert_eq!(check(at(&mut b, "2026-02-28").await, "loss_llc").unwrap()["amount"], "600.00");
}

/// Goods that leave in December on an invoice of January move stock in December.
#[tokio::test]
async fn a_draft_whose_goods_left_in_the_period_blocks_its_close() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let item = async |b: &mut Browser, name: &str, tracked: bool| {
        let item = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "10", "cost": "4",
                           "hs_code": "480256", "track_stock": tracked });
        id(&b.ok("POST", &format!("{base}/items"), Some(item)).await)
    };
    let (paper, cups) = (item(&mut b, "Paper", true).await, item(&mut b, "Cups", false).await);
    let opening = json!({ "kind": "opening", "date": "2025-11-01", "quantity": "10", "unit_cost": "4" });
    b.ok("POST", &format!("{base}/items/{paper}/movements"), Some(opening)).await;
    let customer = sell(&mut b, &base, "2026-01-02", None, "100").await["customer_id"].clone();
    let draft = |item: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-01-05", "supply_date": "2026-01-05",
                "stock_release_date": "2025-12-28", "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "480256",
                "quantity": "10", "unit_code": "H87", "unit_price": "10", "tax_category": "S", "item_id": item }] })
    };
    let close = format!("{base}/close/2025-12-31");
    let drafts = async |b: &mut Browser| {
        let c = b.ok("GET", &close, None).await;
        c["checks"].as_array().unwrap().iter().find(|x| x["key"] == "draft_invoices").unwrap()["count"].as_u64()
    };
    b.ok("POST", &format!("{base}/invoices"), Some(draft(&cups))).await;
    assert_eq!(drafts(&mut b).await, Some(0), "no stock is kept of the cups");
    let goods = id(&b.ok("POST", &format!("{base}/invoices"), Some(draft(&paper))).await);
    assert_eq!(drafts(&mut b).await, Some(1));
    let refused = b.call("POST", &format!("{close}/close"), Some(json!({}))).await;
    assert_eq!(code(refused), (StatusCode::CONFLICT, Some("close_checks_failed".into())));
    b.ok("POST", &format!("{base}/invoices/{goods}/issue"), None).await;
    assert_eq!(drafts(&mut b).await, Some(0));
    b.ok("POST", &format!("{close}/close"), Some(json!({}))).await;
}

#[tokio::test]
async fn signed_close_range() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"books_closed_until":"2026-01-31"}))).await;
    let close = format!("{base}/close/2026-02-28");
    for r in [
        b.ok("GET", &close, None).await,
        b.ok("POST", &format!("{close}/close"), Some(json!({}))).await,
        b.ok("GET", &close, None).await,
    ] {
        assert_eq!(r["period_start"], "2026-02-01");
        assert_eq!(r["period_end"], "2026-02-28");
    }
}

#[tokio::test]
async fn the_tax_archive_and_the_close_checklist() {
    let Some((app, mut b, base, run)) = setup(true).await else { return };
    let folders = format!("{base}/files/folders");
    let ordinary = b.ok("POST", &folders, Some(json!({"name":"Tax archive","managed_archive":true}))).await;
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    assert_ne!(archive["folder_id"], ordinary["id"], "an ordinary folder must never receive the archive");
    let all = b.ok("GET", &folders, None).await;
    let folder = |id: &Value| all.as_array().unwrap().iter().find(|f| f["id"] == *id).unwrap().clone();
    assert!(folder(&ordinary["id"])["retention_years"].is_null());
    assert_eq!(folder(&ordinary["id"])["managed_archive"], false);
    let mut managed = folder(&archive["folder_id"]);
    assert_eq!(managed["managed_archive"], true);
    let path = format!("{folders}/{}", id(&managed));
    let mut renamed = managed.clone();
    renamed["name"] = json!("Public");
    let (status, err) = b.call("PUT", &path, Some(renamed)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("managed_archive")));
    managed["retention_years"] = json!(6);
    let (status, err) = b.call("PUT", &path, Some(managed.clone())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"]["retention_years"], "out_of_range");
    managed["retention_years"] = json!(15);
    assert_eq!(b.ok("PUT", &path, Some(managed)).await["keep_years"], 15);
    let period = archive["periods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "VAT 2026-01-01 – 2026-03-31")
        .unwrap()
        .clone();
    let names: Vec<&str> = period["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    for want in [
        "100123456700003_FAF_2026-01-01_2026-03-31.csv",
        "100123456700003_FAF_2026-01-01_2026-03-31.csv.seal",
        "VAT201-2026-01-01-2026-03-31.json",
        "VAT201-2026-01-01-2026-03-31.csv",
        "VAT201-2026-01-01-2026-03-31.xlsx",
    ] {
        assert!(names.contains(&want), "{want}: {names:?}");
    }
    // Seven full years: what a Corporate Tax return rests on (Decree-Law 47/2022 Art. 56(1)).
    assert_eq!(archive["retention_years"], 7);
    // The archived audit file's seal verifies, and later activity does not change it.
    let faf = period["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"].as_str().unwrap().ends_with("_FAF_2026-01-01_2026-03-31.csv"))
        .unwrap();
    let content = download(&b, &format!("{base}/files/{}/content", id(faf))).await;
    let seal_file =
        period["files"].as_array().unwrap().iter().find(|f| f["name"].as_str().unwrap().ends_with(".seal")).unwrap();
    let seal = String::from_utf8(download(&b, &format!("{base}/files/{}/content", id(seal_file))).await).unwrap();
    let encoded = format!("data:text/csv;base64,{}", base64::engine::general_purpose::STANDARD.encode(&content));
    let checked = b
        .ok("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": encoded, "seal": seal.trim() })))
        .await;
    assert_eq!(checked["status"], "unchanged", "{checked}");
    sell(&mut b, &base, "2026-05-10", None, "500").await;
    assert_eq!(download(&b, &format!("{base}/files/{}/content", id(faf))).await, content);
    // Kept: the folder's retention refuses the deletion.
    let (status, err) = code(b.call("DELETE", &format!("{base}/files/{}", id(faf)), None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("retention")));
    // Owners and admins only: it holds the audit trail, which an accountant does not read.
    let trail = period["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"].as_str().unwrap().starts_with("audit-trail-"))
        .unwrap()
        .clone();
    let mut accountant = member(&app, &mut b, &base, "accountant", &run).await;
    assert_eq!(accountant.ok("GET", &format!("{base}/filings/archive"), None).await, Value::Null);
    let got = accountant.call("GET", &format!("{base}/files/{}/content", id(&trail)), None).await.0;
    assert_eq!(got, StatusCode::NOT_FOUND);

    // The close checklist of May: an unreconciled line and a draft invoice block it.
    let account = b
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })),
        )
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               12/05/2026;PARKING;P1;50.00;;950.00\n";
    b.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", id(&account)),
        Some(json!({ "content": csv, "filename": "s" })),
    )
    .await;
    let customers = b.ok("GET", &format!("{base}/customers"), None).await;
    let customer = customers.as_array().or_else(|| customers["items"].as_array()).unwrap()[0]["id"].clone();
    let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-05-20", "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
        "unit_price": "100", "tax_category": "S" }] });
    let mut later = draft.clone();
    later["issue_date"] = json!("2026-06-05");
    later["supply_date"] = json!("2026-05-28");
    let later_id = id(&b.ok("POST", &format!("{base}/invoices"), Some(later)).await);
    let draft_id = id(&b.ok("POST", &format!("{base}/invoices"), Some(draft)).await);
    let close = format!("{base}/close/2026-05-31");
    let c = b.ok("GET", &close, None).await;
    let failing: Vec<&str> = c["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["blocking"] == true && x["ok"] == false)
        .map(|x| x["key"].as_str().unwrap())
        .collect();
    assert_eq!(failing, ["bank_unreconciled", "draft_invoices"], "{c}");
    assert_eq!(c["checks"].as_array().unwrap().iter().find(|x| x["key"] == "draft_invoices").unwrap()["count"], 2);
    assert_eq!(c["ready"], false);
    // Each check opens where its records are: the drafts of the period; the bank page, or the archived account
    // that alone holds the lines, which is named.
    let check =
        |c: &Value, key: &str| c["checks"].as_array().unwrap().iter().find(|x| x["key"] == key).unwrap().clone();
    let web = base.replace("/api/companies/", "/c/");
    // One of the drafts is dated in June: the list is not narrowed to the period.
    assert_eq!(check(&c, "draft_invoices")["href"], format!("{web}/invoices?filter=draft").as_str());
    let lines = check(&c, "bank_unreconciled");
    assert_eq!((lines["href"].as_str(), &lines["accounts"]), (Some(format!("{web}/bank").as_str()), &Value::Null));
    let archive = format!("{base}/bank/accounts/{}/archive", id(&account));
    b.ok("POST", &archive, Some(json!({ "archived": true }))).await;
    let lines = check(&b.ok("GET", &close, None).await, "bank_unreconciled");
    assert_eq!((lines["count"].as_i64(), lines["ok"].as_bool()), (Some(1), Some(false)), "archived, it still blocks");
    assert_eq!(lines["accounts"], json!(["Main"]));
    assert_eq!(lines["href"], format!("{web}/bank?account={}", id(&account)).as_str());
    b.ok("POST", &archive, Some(json!({ "archived": false }))).await;
    // An own task with its assignee; open, it blocks too.
    let me = b.ok("GET", "/api/me", None).await["user"]["id"].clone();
    let c = b
        .ok("PUT", &close, Some(json!({ "tasks": [{ "title": "Accrue May rent", "assignee": me, "status": "open" }] })))
        .await;
    let task = c["tasks"][0].clone();
    // A task another member saved is neither dropped by a save nor signed over by a screen that never showed it.
    let stale = json!({ "tasks": [{ "title": "Accrue May rent", "status": "done" }] });
    let empty = json!({ "tasks": [], "updated_at": null });
    let old = json!({ "tasks": [task], "updated_at": "2026-05-31T00:00:00Z" });
    for body in [stale, empty, old] {
        assert_eq!(code(b.call("PUT", &close, Some(body)).await), (StatusCode::CONFLICT, Some("close_changed".into())));
    }
    let reason = json!({ "reason": "Nothing left to do" });
    assert_eq!(
        code(b.call("POST", &format!("{close}/close"), Some(reason)).await),
        (StatusCode::CONFLICT, Some("close_changed".into()))
    );
    let mut both = json!({ "tasks": [task, { "title": "Check payroll accrual", "status": "open" }] });
    both["updated_at"] = c["updated_at"].clone();
    let two = b.ok("PUT", &close, Some(both.clone())).await;
    assert_eq!(code(b.call("PUT", &close, Some(both)).await), (StatusCode::CONFLICT, Some("close_changed".into())));
    let kept = b.ok("GET", &close, None).await;
    assert_eq!((kept["tasks"].as_array().unwrap().len(), kept["closed"].as_bool()), (2, Some(false)), "{kept}");
    assert_eq!(kept["updated_at"], two["updated_at"]);
    let one = json!({ "tasks": [task], "updated_at": two["updated_at"] });
    let seen = b.ok("PUT", &close, Some(one)).await["updated_at"].clone();
    let sign = json!({ "updated_at": seen });
    let (status, err) = code(b.call("POST", &format!("{close}/close"), Some(sign.clone())).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("close_checks_failed")));
    let mut admin = member(&app, &mut b, &base, "admin", &run).await;
    let (status, _) = admin
        .call("POST", &format!("{close}/close"), Some(json!({ "reason": "Year-end audit waits", "updated_at": seen })))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only an owner closes over failing checks");
    // Resolved: the line ignored, the draft deleted, the task done.
    let lines = b.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let line = id(lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "P1").unwrap());
    b.ok("POST", &format!("{base}/bank/transactions/{line}/ignore"), Some(json!({ "ignored": true }))).await;
    b.call("DELETE", &format!("{base}/invoices/{draft_id}"), None).await;
    let mut done = task.clone();
    done["status"] = json!("done");
    let seen = b.ok("PUT", &close, Some(json!({ "tasks": [done], "updated_at": seen }))).await["updated_at"].clone();
    let sign = json!({ "updated_at": seen });
    let (status, err) = code(admin.call("POST", &format!("{close}/close"), Some(sign.clone())).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("close_checks_failed")));
    b.call("DELETE", &format!("{base}/invoices/{later_id}"), None).await;
    // Only a credit note left as a draft: the link opens the list on the credit notes of the period.
    let note = json!({ "kind": "credit_note", "customer_id": customer, "issue_date": "2026-05-25", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000",
        "credit_note": { "original_number": "EXT-103", "original_issue_date": "2026-05-20", "previous_aed": "800",
                         "reason_code": "DL8.61.1.C", "event_date": "2026-05-24" },
        "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100",
                    "tax_category": "S" }] });
    let note = id(&b.ok("POST", &format!("{base}/invoices"), Some(note)).await);
    let c = b.ok("GET", &close, None).await;
    let from = c["period_start"].as_str().unwrap();
    assert_eq!(
        check(&c, "draft_invoices")["href"],
        format!("{web}/invoices?filter=draft&from={from}&to=2026-05-31&kind=credit_note").as_str()
    );
    b.ok("DELETE", &format!("{base}/invoices/{note}"), None).await;
    let c = b.ok("GET", &close, None).await;
    assert_eq!((c["ready"].as_bool(), c["tasks"][0]["done_by"].as_str()), (Some(true), Some("Aisha Owner")), "{c}");
    let c = admin.ok("POST", &format!("{close}/close"), Some(sign)).await;
    assert_eq!(
        (c["closed"].as_bool(), c["books_closed_until"].as_str(), c["signed"]["by"].as_str()),
        (Some(true), Some("2026-05-31"), Some("admin"))
    );
    let changed = b.call("PUT", &close, Some(json!({"tasks":[]}))).await;
    assert_eq!(code(changed), (StatusCode::CONFLICT, Some("already_closed".into())));
    let signed = b.ok("GET", &close, None).await;
    assert_eq!(signed["tasks"], c["tasks"]);
    assert_eq!(signed["signed"], c["signed"]);
    let (status, err) =
        code(b.call("POST", &format!("{base}/expenses"), Some(expense("2026-05-15", "Office Mart", None, None))).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("period_locked")));
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    assert_eq!(archive["retention_years"], 15);
    assert!(
        archive["periods"].as_array().unwrap().iter().any(|p| p["name"] == "Books closed 2026-01-01 – 2026-05-31"),
        "{archive}"
    );
}

#[tokio::test]
async fn the_tax_archive_keeps_every_audit_entry_in_sealed_parts() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let company = base.trim_start_matches("/api/companies/");
    sqlx::query(
        "INSERT INTO audit_log(company_id,action,created_at) \
        SELECT $1::uuid, 'archive.entry', '2026-01-01 00:00:00+04' FROM generate_series(1,100001)",
    )
    .bind(company)
    .execute(&db)
    .await
    .unwrap();
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    let files = archive["periods"][0]["files"].as_array().unwrap();
    let mut parts: Vec<_> = files.iter().filter(|f| f["name"].as_str().unwrap().starts_with("audit-trail-")).collect();
    assert!(parts.len() > 1, "the manual export limit must not truncate an archive");
    parts.sort_by_key(|f| f["name"].as_str().unwrap());
    let mut count = 0;
    let mut previous = 0;
    for file in parts {
        let bytes = download(&b, &format!("{base}/files/{}/content", id(file))).await;
        let encoded = format!("data:text/csv;base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes));
        let check = b.ok("POST", &format!("{base}/filings/check-file"), Some(json!({"file":encoded}))).await;
        assert_eq!(check["status"], "unchanged");
        for row in std::str::from_utf8(&bytes).unwrap().lines().filter(|s| s.contains("\"archive.entry\"")) {
            let id: i64 = row.split(',').next().unwrap().trim_matches('"').parse().unwrap();
            assert!(id > previous);
            previous = id;
            count += 1;
        }
    }
    assert_eq!(count, 100001);
}

#[tokio::test]
async fn closing_six_years_archives_adjacent_files_from_the_first_open_day() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let settings = format!("{base}/ledger/settings");
    for end in ["2019-12-31", "2025-12-31"] {
        b.ok("PUT", &settings, Some(json!({"books_closed_until":end}))).await;
    }
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    let period = archive["periods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Books closed 2020-01-01 – 2025-12-31")
        .expect("all six years are covered");
    let names: Vec<_> = period["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    for span in ["2020-01-01_2024-12-31", "2025-01-01_2025-12-31"] {
        let file = format!("100123456700003_FAF_{span}.csv");
        assert!(names.contains(&file.as_str()) && names.contains(&format!("{file}.seal").as_str()));
    }
    assert!(names.iter().any(|name| name.starts_with("audit-trail-2020-01-01-")));
}

/// B100: a purchase a bank line is matched to is reversed and entered again in one step, the match moving to the
/// corrected copy; the configuration's readiness.
#[tokio::test]
async fn reverse_and_re_enter_a_reconciled_purchase() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let account = b
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })),
        )
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               15/06/2026;OFFICE MART;OM1;105.00;;895.00\n";
    b.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", id(&account)),
        Some(json!({ "content": csv, "filename": "s" })),
    )
    .await;
    let lines = b.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let line = id(lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "OM1").unwrap());
    let mut wrong = expense("2026-06-15", "Office Mart", Some("100345678900003"), Some("OM-1"));
    wrong["category"] = json!("travel");
    let made = b.ok("POST", &format!("{base}/bank/transactions/{line}/expense"), Some(wrong.clone())).await;
    let original = id(&made["expense"]);
    let reverse = format!("{base}/expenses/{original}/reverse");
    let mut fixed = wrong.clone();
    fixed["category"] = json!("office");
    // Without the rematch: refused as before.
    let (status, err) = code(b.call("POST", &reverse, Some(json!({ "replacement": fixed }))).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("reconciled")));
    // Another amount cannot take the match.
    let mut other = fixed.clone();
    other["net_amount"] = json!("200");
    let got =
        refused(b.call("POST", &reverse, Some(json!({ "replacement": other, "rematch": true }))).await, "replacement");
    assert_eq!(got.1.as_deref(), Some("rematch_mismatch"));
    let out = b.ok("POST", &reverse, Some(json!({ "replacement": fixed, "rematch": true }))).await;
    let copy = id(&out["replacement"]);
    let lines = b.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let t = lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "OM1").unwrap().clone();
    assert_eq!((t["status"].as_str(), t["links"][0]["id"].as_str()), (Some("matched"), Some(copy.as_str())), "{t}");
    assert_eq!(out["reversed"]["reversal"]["replaced_by"].as_str(), Some(copy.as_str()));

    // Readiness: corrections by adjusting entries off can never be conforming.
    let r = b.ok("GET", &format!("{base}/certification"), None).await;
    let item =
        |r: &Value, k: &str| r["items"].as_array().unwrap().iter().find(|x| x["key"] == k).unwrap()["ok"].clone();
    assert_eq!((item(&r, "adjusting_entries_only"), r["conforming"].clone()), (json!(false), json!(false)));
    // Each item links to the page showing it: the build and the signing key are on Settings → Preferences.
    let href = |k: &str| r["items"].as_array().unwrap().iter().find(|x| x["key"] == k).unwrap()["href"].clone();
    let company = base.replace("/api/companies/", "/c/");
    for k in ["official_build", "vendor_metadata"] {
        assert_eq!(href(k), json!(format!("{company}/settings?tab=preferences")), "{k}");
    }
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;
    assert_eq!(item(&b.ok("GET", &format!("{base}/certification"), None).await, "adjusting_entries_only"), json!(true));
    // A company created with it on (the web app's onboarding, for a registrant).
    let profile = json!({ "legal_name": "Falcon Two LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "2", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let two = b.ok("POST", "/api/companies", Some(json!({ "profile": profile, "adjusting_entries_only": true }))).await
        ["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let s = b.ok("GET", &format!("/api/companies/{two}/ledger/settings"), None).await;
    assert_eq!(s["adjusting_entries_only"], true);
}

/// The blank VAT 201 template as EmaraTax gives it to download (its authors' names blanked).
const TEMPLATE: &[u8] = include_bytes!("fixtures/emaratax/vat201-template.xlsx");

/// Sends `file` to the template filler: the status, the file's name (Content-Disposition) and the body.
async fn fill(b: &Browser, path: &str, file: &[u8]) -> (StatusCode, String, Vec<u8>) {
    let data = base64::engine::general_purpose::STANDARD.encode(file);
    let body = json!({ "file": format!("data:application/octet-stream;base64,{data}") }).to_string();
    let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("POST", path, &body, true)).await.unwrap();
    let name = res.headers().get("content-disposition").map(|h| h.to_str().unwrap().to_string()).unwrap_or_default();
    (res.status(), name, axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec())
}

fn unzip(file: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(file)).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut part = zip.by_index(i).unwrap();
            let mut body = Vec::new();
            std::io::Read::read_to_end(&mut part, &mut body).unwrap();
            (part.name().unwrap().to_string(), body)
        })
        .collect()
}

/// B098: the EmaraTax offline template the user downloads, filled from the approved VAT return. Every box cell holds
/// the approved figure (box 1's relief as the positive number the form subtracts; box 10 has no adjustment, every
/// input tax adjustment is box 9's, and a new one in box 10 is refused), every other part is the template's, and the
/// file is kept with the return in the tax archive and audited. An open return, a viewer, another file and one over
/// 2 MB are refused.
#[tokio::test]
async fn the_emaratax_template_is_filled_from_the_approved_return() {
    let Some((app, mut b, base, run)) = setup(true).await else { return };
    let q1 = format!("{base}/filings/vat/2026-01-01");
    let path = format!("{q1}/emaratax-template");
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    let purchase = expense("2026-02-01", "DEWA", Some("100111222333003"), Some("D-1"));
    b.ok("POST", &format!("{base}/expenses"), Some(purchase)).await;
    let mut services = expense("2026-02-05", "Cloud Hosting Inc", None, Some("CH-7"));
    (services["supplier_country"], services["treatment"]) = (json!("US"), json!("reverse_charge"));
    (services["net_amount"], services["vat_amount"]) = (json!("2000"), json!("100"));
    b.ok("POST", &format!("{base}/expenses"), Some(services)).await;
    let got = refused(b.call("PUT", &q1, Some(json!({ "adjustments": { "10": "25" } }))).await, "adjustments.10");
    assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("use_box_9".into())), "EmaraTax has no box 10 adjustment");
    let entries = json!({ "adjustments": { "1b": "-10", "9": "7.50", "10": "0.00" },
        "box7": { "amount": "-200", "vat": "-10", "reference": "101-1", "note": "Customs reported an import twice" } });
    let f = b.ok("PUT", &q1, Some(entries)).await;
    assert_eq!(f["adjustments"], json!({ "1b": "-10.00", "9": "7.50" }), "a zero box 10 adjustment is dropped");
    let (status, _, body) = fill(&b, &path, TEMPLATE).await;
    let err = serde_json::from_slice::<Value>(&body).unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_approved")));
    approve_vat(&mut b, &base, "2026-01-01").await;
    let ret = b.ok("GET", &q1, None).await;

    // An accountant fills it too; two fills at once keep one file in the archive (`files::archive_file`'s lock).
    let mut accountant = member(&app, &mut b, &base, "accountant", &run).await;
    let ((status, name, filled), again) = tokio::join!(fill(&b, &path, TEMPLATE), fill(&accountant, &path, TEMPLATE));
    assert_eq!((status, again.0), (StatusCode::OK, StatusCode::OK), "{}", String::from_utf8_lossy(&filled));
    assert!(name.contains("filename=\"VAT201-100123456700003-2026-01-01-2026-03-31.xlsx\""), "{name}");
    let parts = unzip(&filled);
    let sheet = String::from_utf8(parts.iter().find(|p| p.0 == "xl/worksheets/sheet1.xml").unwrap().1.clone()).unwrap();
    let doc = roxmltree::Document::parse(&sheet).unwrap();
    let cell = |r: &str| -> String {
        let c = doc.descendants().find(|n| n.has_tag_name("c") && n.attribute("r") == Some(r));
        c.and_then(|c| c.children().find(|v| v.has_tag_name("v"))).and_then(|v| v.text()).unwrap_or("").into()
    };
    let figure = |id: &str, column: &str| -> String {
        let row = ret["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == id).unwrap();
        row[column].as_str().unwrap_or("").into()
    };
    let dec = |s: String| s.parse::<rust_decimal::Decimal>().unwrap();
    for (id, row) in [("1a", 13), ("1b", 15), ("1c", 17), ("1d", 19), ("1e", 21), ("1f", 23), ("1g", 25)] {
        assert_eq!((cell(&format!("H{row}")), cell(&format!("K{row}"))), (figure(id, "amount"), figure(id, "vat")));
        assert_eq!(dec(cell(&format!("O{row}"))), -dec(figure(id, "adjustment")), "{id}: the relief, positive");
    }
    for (id, row, columns) in
        [("3", 29, "HK"), ("4", 31, "H"), ("5", 33, "H"), ("7", 37, "HK"), ("9", 45, "HKN"), ("10", 47, "HK")]
    {
        for c in columns.chars() {
            let column = match c {
                'H' => "amount",
                'K' => "vat",
                _ => "adjustment",
            };
            assert_eq!(cell(&format!("{c}{row}")), figure(id, column), "box {id} {column}");
        }
    }
    assert_eq!(
        [
            cell("H15"),
            cell("K15"),
            cell("O15"),
            cell("H37"),
            cell("N45"),
            cell("H47"),
            cell("K47"),
            cell("D63"),
            cell("D70")
        ],
        ["1000.00", "50.00", "10.00", "-200.00", "7.50", "2000.00", "100.00", "2", "2"]
    );
    // The totals' cached values: box 11's VAT and the payable tax (box 14), as the formulas add them up.
    assert_eq!((cell("K49"), cell("H58")), (figure("11", "vat"), figure("14", "vat")));
    assert!(figure("10", "adjustment").is_empty() && cell("N47").is_empty(), "box 10 has no adjustment");
    // Every other part is the template's; the workbook recalculates its totals on open.
    let template = unzip(TEMPLATE);
    assert_eq!(template.iter().map(|p| &p.0).collect::<Vec<_>>(), parts.iter().map(|p| &p.0).collect::<Vec<_>>());
    for ((name, a), (_, z)) in template.iter().zip(&parts) {
        match name.as_str() {
            "xl/worksheets/sheet1.xml" => {}
            "xl/workbook.xml" => {
                assert!(String::from_utf8_lossy(z).contains("<calcPr fullCalcOnLoad=\"1\" calcId=\"191029\"/>"))
            }
            _ => assert!(a == z, "{name}"),
        }
    }
    // The return files show box 10 without an adjustment too.
    let csv = String::from_utf8(download(&b, &format!("{q1}/export?format=csv")).await).unwrap();
    assert!(
        csv.contains("\"10\",\"Supplies subject to the reverse charge provisions\",\"2000.00\",\"100.00\",\"\"\n"),
        "{csv}"
    );
    let xml = String::from_utf8(download(&b, &format!("{q1}/export?format=xml")).await).unwrap();
    assert!(xml.contains("<Box id=\"10\"><Label>Supplies subject to the reverse charge provisions</Label><Amount>2000.00</Amount><VAT>100.00</VAT></Box>"), "{xml}");

    // Kept with the return (filled again: a new version of the same file) and audited, identifiers only.
    let archive = b.ok("GET", &format!("{base}/filings/archive"), None).await;
    let period =
        archive["periods"].as_array().unwrap().iter().find(|p| p["name"] == "VAT 2026-01-01 – 2026-03-31").unwrap();
    let kept: Vec<&Value> = period["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["name"] == "VAT201-100123456700003-2026-01-01-2026-03-31.xlsx")
        .collect();
    assert_eq!(kept.len(), 1, "{period}");
    assert_eq!(download(&b, &format!("{base}/files/{}/content", id(kept[0]))).await.len(), filled.len());
    let audit = b.ok("GET", &format!("{base}/audit?action=filing.template_filled"), None).await;
    let audit = audit.as_array().unwrap();
    assert_eq!(audit.len(), 2);
    assert_eq!(
        (&audit[0]["details"]["kind"], &audit[0]["details"]["period_start"]),
        (&json!("vat"), &json!("2026-01-01"))
    );
    assert_eq!(audit[0]["details"]["file_id"], kept[0]["id"]);

    // Refused: a viewer; another file (Fiscenvo's own export, not a workbook); one over 2 MB; no data URL.
    let viewer = member(&app, &mut b, &base, "viewer", &run).await;
    assert_eq!(fill(&viewer, &path, TEMPLATE).await.0, StatusCode::FORBIDDEN);
    let field = |(status, _, body): (StatusCode, String, Vec<u8>)| {
        (status, serde_json::from_slice::<Value>(&body).unwrap()["fields"]["file"].as_str().map(str::to_string))
    };
    let unrecognised = (StatusCode::UNPROCESSABLE_ENTITY, Some("template_unrecognised".to_string()));
    let ours = download(&b, &format!("{q1}/export?format=xlsx")).await;
    assert_eq!(field(fill(&b, &path, &ours).await), unrecognised);
    assert_eq!(field(fill(&b, &path, b"Box,Amount\n1a,0\n").await), unrecognised);
    assert_eq!(field(fill(&b, &path, &vec![b'x'; 2 * 1024 * 1024]).await), unrecognised, "2 MB is read");
    let large = (StatusCode::UNPROCESSABLE_ENTITY, Some("too_large".to_string()));
    assert_eq!(field(fill(&b, &path, &vec![b'x'; 2 * 1024 * 1024 + 1]).await), large);
    let (status, err) = accountant.call("POST", &path, Some(json!({ "file": "VAT 201" }))).await;
    assert_eq!((status, err["fields"]["file"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
}

/// Every change of a tax document names the version its screen showed (`revision`: the version stored and the figures
/// shown) and is refused (`409`) once either moved on, whatever the path: a return never saved opened on two screens, a
/// save, a checklist item, a review request, an approval, a reopening, a submission or a filing from an older screen,
/// an approval of figures the books changed since; a disclosure saved, approved or submitted from a screen another
/// member changed and approved since, or one whose figures another disclosure of the return moved after approval (it
/// is approved again first). Without a revision (an API script) a change acts on what is stored. The FTA account tells
/// two disclosures of one period apart by their references; a VAT report ending before it starts is refused.
#[tokio::test]
async fn stale_screens_are_refused() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "1000000").await;
    let path = format!("{base}/filings/vat/2026-01-01");
    let rev = |v: &Value| v["revision"].as_str().unwrap().to_string();
    let changed = |r: (StatusCode, Value)| code(r) == (StatusCode::CONFLICT, Some("filing_changed".into()));
    // A and B open the return before anything was saved: its version is "new", sent back as such.
    let a = rev(&b.ok("GET", &path, None).await);
    assert!(a.starts_with("new."), "{a}");
    let saved = b.ok("PUT", &path, Some(json!({ "adjustments": { "1b": "-100" }, "revision": a }))).await;
    // Every change from A's first screen is refused, and B's reduction stays.
    let item = fiscenvo::filings::VAT_CHECKLIST[0];
    for (action, body) in [
        ("", json!({ "adjustments": {}, "notes": "A" })),
        ("/confirm", json!({ "item": item })),
        ("/request-review", json!({})),
        ("/approve", json!({})),
        ("/reopen", json!({})),
    ] {
        let mut body = body;
        body["revision"] = json!(a);
        let method = if action.is_empty() { "PUT" } else { "POST" };
        assert!(changed(b.call(method, &format!("{path}{action}"), Some(body)).await), "{action}");
    }
    assert_eq!(b.ok("GET", &path, None).await["adjustments"]["1b"], "-100.00");
    let bad = b.call("PUT", &path, Some(json!({ "notes": "A", "revision": "yesterday" }))).await;
    assert!(changed(bad));
    // Each confirmation is a new version, confirmed from the screen the last one returned.
    let mut shown = saved;
    for item in fiscenvo::filings::VAT_CHECKLIST {
        let body = json!({ "item": item, "revision": rev(&shown) });
        shown = b.ok("POST", &format!("{path}/confirm"), Some(body)).await;
    }
    // An invoice issued in the period after the screen was shown: the stored return is the same, its figures are not;
    // approving them unseen is refused, the figures shown again are approved.
    sell(&mut b, &base, "2026-03-10", None, "1000").await;
    let approve = format!("{path}/approve");
    assert!(changed(b.call("POST", &approve, Some(json!({ "revision": rev(&shown) }))).await));
    let fresh = b.ok("GET", &path, None).await;
    let stored = |r: &str| r.split_once('.').unwrap().0.to_string();
    assert_eq!((stored(&rev(&fresh)), rev(&fresh) == rev(&shown)), (stored(&rev(&shown)), false));
    let approved = b.ok("POST", &approve, Some(json!({ "revision": rev(&fresh) }))).await;
    assert_eq!(approved["vat"]["payable"], fresh["vat"]["payable"]);
    // A's screen shows that approval; B reopens the return and approves it again. A's submission, filing or reopening
    // of the approval it shows is refused: it is not the one in force.
    let reopened = b.ok("POST", &format!("{path}/reopen"), Some(json!({ "revision": rev(&approved) }))).await;
    let again = b.ok("POST", &approve, Some(json!({ "revision": rev(&reopened) }))).await;
    let filed = json!({ "reference": "FTA-1", "filed_at": "2026-04-20" });
    for (action, body) in [("/mark-filed", filed.clone()), ("/submit", json!({})), ("/reopen", json!({}))] {
        let mut body = body;
        body["revision"] = json!(rev(&approved));
        assert!(changed(b.call("POST", &format!("{path}{action}"), Some(body)).await), "{action}");
    }
    // From the screen showing the approval in force it is filed.
    let mut body = filed;
    body["revision"] = json!(rev(&again));
    assert_eq!(b.ok("POST", &format!("{path}/mark-filed"), Some(body)).await["status"], "filed");

    // Disclosures: A's screen of a draft of AED 5,000; B changes it to 10,000 and approves it. A's save, approval or
    // submission is refused.
    let list = format!("{base}/filings/vat/2026-01-01/disclosures");
    let body = |vat: &str, revision: Option<&String>| {
        json!({ "rows": [{ "box": "1b", "amount": "100000", "vat": vat }], "reason": "Invoices left out",
                "aware_on": "2026-08-03", "book_to": "7900", "revision": revision })
    };
    let made = b.ok("POST", &list, Some(body("5000", None))).await;
    let vid = id(&made);
    let vd = format!("{base}/disclosures/{vid}");
    // Another draft found the same day: one deadline notice for both (two would be one bell item twice).
    let other = id(&b.ok("POST", &list, Some(body("1", None))).await);
    let notices = b.ok("GET", &format!("{base}/filings"), None).await["notices"].clone();
    let due = notices.as_array().unwrap().iter().filter(|n| n["code"] == "disclosure_due").count();
    assert_eq!(due, 1, "{notices}");
    b.ok("DELETE", &format!("{base}/disclosures/{other}"), None).await;
    let theirs = b.ok("PUT", &vd, Some(body("10000", Some(&rev(&made))))).await;
    let ok = b.ok("POST", &format!("{vd}/approve"), Some(json!({ "revision": rev(&theirs) }))).await;
    let submit = |reference: &str, on: &str, revision: Option<String>| json!({ "reference": reference, "submitted_on": on, "revision": revision });
    let vchanged = |r: (StatusCode, Value)| code(r) == (StatusCode::CONFLICT, Some("disclosure_changed".into()));
    for (method, action, body) in [
        ("PUT", "", body("5000", Some(&rev(&made)))),
        ("POST", "/approve", json!({ "revision": rev(&made) })),
        ("POST", "/submit", submit("VD-1", "2026-08-21", Some(rev(&made)))),
    ] {
        assert!(vchanged(b.call(method, &format!("{vd}{action}"), Some(body)).await), "{action}");
    }
    assert_eq!(b.ok("GET", &vd, None).await["after"]["payable"], ok["after"]["payable"]);
    // A second disclosure of the return, submitted first, moves the first one's figures (it starts from it): the
    // approval no longer covers them, with or without a revision, until it is approved again.
    let second = id(&b.ok("POST", &list, Some(body("10000", None))).await);
    b.ok("POST", &format!("{base}/disclosures/{second}/approve"), None).await;
    b.ok("POST", &format!("{base}/disclosures/{second}/submit"), Some(submit("VD-2", "2026-08-20", None))).await;
    let now = b.ok("GET", &vd, None).await;
    assert_eq!((now["status"].as_str(), now["changed_since_approval"].as_bool()), (Some("approved"), Some(true)));
    assert_ne!(now["before"]["payable"], ok["before"]["payable"]);
    for revision in [Some(rev(&ok)), Some(rev(&now)), None] {
        assert!(vchanged(b.call("POST", &format!("{vd}/submit"), Some(submit("VD-1", "2026-08-21", revision))).await));
    }
    let again = b.ok("POST", &format!("{vd}/approve"), Some(json!({ "revision": rev(&now) }))).await;
    assert_eq!(again["changed_since_approval"], false);
    let sent = b.ok("POST", &format!("{vd}/submit"), Some(submit("VD-1", "2026-08-21", Some(rev(&again))))).await;
    assert_eq!((sent["status"].as_str(), sent["difference"].as_str()), (Some("submitted"), Some("10000.00")));
    // Two disclosures of the period, as much and due the same day: told apart by their references.
    let account = b.ok("GET", &format!("{base}/tax-account"), None).await;
    let reference = |d: &str| {
        let o = account["obligations"].as_array().unwrap().iter().find(|o| o["disclosure_id"] == d).unwrap();
        o["reference"].as_str().map(str::to_string)
    };
    assert_eq!((reference(&vid), reference(&second)), (Some("VD-1".into()), Some("VD-2".into())));

    // A VAT report whose end comes before its start (a browser ahead of the UAE at a quarter's turn) is refused.
    let inverted = b.call("GET", &format!("{base}/reports/vat?from=2027-01-01&to=2026-12-31"), None).await;
    assert_eq!(refused(inverted, "to"), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range".into())));
}

/// CD 49/2021 Table 1 item 12(2)(a): a disclosure submitted before 14 April 2026 after an audit notice has its 4% a
/// month estimated to the submission until the tax assessment's day is known; recorded later, the penalty runs to it,
/// the estimate stays booked on the submission day and the rest is booked the day it is recorded.
#[tokio::test]
async fn an_assessment_received_after_the_submission() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "1000000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-05").await;
    let body = json!({ "rows": [{ "box": "1b", "amount": "200000", "vat": "10000" }], "reason": "Left out",
                       "aware_on": "2026-04-06", "audit_notified": true, "book_to": "7900" });
    let vid = id(&b.ok("POST", &format!("{base}/filings/vat/2026-01-01/disclosures"), Some(body)).await);
    let vd = format!("{base}/disclosures/{vid}");
    // Not before the submission: a draft takes the day itself.
    let early = b.call("POST", &format!("{vd}/assessment"), Some(json!({ "assessment_on": "2026-06-10" }))).await;
    assert_eq!(code(early).0, StatusCode::CONFLICT);
    b.ok("POST", &format!("{vd}/approve"), None).await;
    // Before it is recorded, the penalty of the submission day typed: today's rule is not the one of 10 April.
    assert_eq!(b.ok("GET", &vd, None).await["penalty"]["rule"], "2026");
    let previewed = b.ok("GET", &format!("{vd}?submitted_on=2026-04-10"), None).await;
    for (day, field) in [("2026-04-05", "out_of_range"), ("2099-01-01", "out_of_range"), ("x", "invalid_date")] {
        let bad = b.call("GET", &format!("{vd}?submitted_on={day}"), None).await;
        assert_eq!(refused(bad, "submitted_on").1.as_deref(), Some(field), "{day}");
    }
    let sent =
        b.ok("POST", &format!("{vd}/submit"), Some(json!({ "reference": "VD-9", "submitted_on": "2026-04-10" }))).await;
    // Due 28 April: submitted before it, the estimate is the 50% alone, as previewed.
    let p = &sent["penalty"];
    assert_eq!(
        (p["rule"].as_str(), p["amount"].as_str(), p["provisional"].as_bool()),
        (Some("2021"), Some("5000.00"), Some(true))
    );
    assert_eq!(&previewed["penalty"], p);
    for (day, field) in [("2026-04-09", "out_of_range"), ("2099-01-01", "out_of_range"), ("x", "invalid_date")] {
        let bad = b.call("POST", &format!("{vd}/assessment"), Some(json!({ "assessment_on": day }))).await;
        assert_eq!(refused(bad, "assessment_on").1.as_deref(), Some(field), "{day}");
    }
    // Received 10 June: two months or part from 29 April at 4% more, 800, booked today. Two members record it at once,
    // 10 June and 10 July, both having read it without one: the first is kept, the second is refused (it would replace
    // a final penalty).
    let assess = format!("{vd}/assessment");
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM disclosures WHERE id = $1::uuid FOR UPDATE")
        .bind(&vid)
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut x, mut y, db_ref) = (b.clone(), b.clone(), &db);
    let (done, second, _) = tokio::join!(
        x.call("POST", &assess, Some(json!({ "assessment_on": "2026-06-10" }))),
        async {
            common::wait_behind(db_ref, holder, 1).await;
            y.call("POST", &assess, Some(json!({ "assessment_on": "2026-07-10" }))).await
        },
        async move {
            common::wait_behind(db_ref, holder, 2).await;
            hold.rollback().await.unwrap();
        }
    );
    assert_eq!(done.0, StatusCode::OK, "{}", done.1);
    assert_eq!(code(second), (StatusCode::CONFLICT, Some("disclosure_changed".into())));
    let done = done.1;
    let p = &done["penalty"];
    assert_eq!(
        (p["months"].as_u64(), p["amount"].as_str(), p["provisional"].as_bool()),
        (Some(2), Some("5800.00"), Some(false))
    );
    assert_eq!(done["assessment_on"], "2026-06-10");
    assert_eq!(balance(&mut b, &base, "2026-04-30", "7370").await, "5000.00", "the estimate on its day");
    let now = fiscenvo::filings::today().to_string();
    assert_eq!(balance(&mut b, &base, &now, "7370").await, "5800.00", "the rest when known");
    // Once known it stays.
    let again = b.call("POST", &format!("{vd}/assessment"), Some(json!({ "assessment_on": "2026-06-11" }))).await;
    assert_eq!(code(again).0, StatusCode::CONFLICT);
}

fn vat_entry(entry: &str, amount: &str, day: &str) -> Value {
    json!({ "entry": entry, "kind": "vat", "amount": amount, "on_date": day })
}

#[tokio::test]
async fn transitional_and_late_credit_claims_keep_their_own_deadlines() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let entries = format!("{base}/tax-account/entries");
    let mut held = vat_entry("opening", "20000", "2020-12-31");
    held["origin_end"] = json!("2020-12-31");
    let mut invalid = held.clone();
    invalid["authority_decision"] = json!(true);
    let response = b.call("POST", &entries, Some(invalid)).await;
    assert_eq!(refused(response, "arose_on").1.as_deref(), Some("required"));
    b.ok("POST", &entries, Some(held)).await;
    let a = b.ok("POST", &entries, Some(vat_entry("refund_requested", "20000", "2026-06-01"))).await;
    assert_eq!(a["lots"][0]["expires_on"], "2026-12-31");
    assert_eq!(a["lots"][0]["refunded"], "20000.00");

    for (arose, decision, deadline) in [
        ("2026-10-02", true, "2026-12-31"),
        ("2026-10-03", true, "2027-10-03"),
        ("2026-11-20", true, "2027-11-20"),
        ("2026-11-20", false, "2027-02-18"),
    ] {
        let mut opening = vat_entry("opening", "500", "2026-11-20");
        opening["origin_end"] = json!("2021-12-31");
        opening["arose_on"] = json!(arose);
        opening["authority_decision"] = json!(decision);
        let a = b.ok("POST", &entries, Some(opening)).await;
        let lot = a["lots"].as_array().unwrap().last().unwrap();
        assert_eq!(lot["expires_on"], "2026-12-31");
        assert_eq!(lot["refund_by"], deadline);
    }
}

#[tokio::test]
async fn filing_reserves_only_the_credit_left_after_older_liabilities() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-01-10", None, "12000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let mut input = expense("2026-05-10", "Steel Works", Some("100234567800003"), Some("SW-1"));
    (input["net_amount"], input["vat_amount"]) = (json!("20000"), json!("1000"));
    b.ok("POST", &format!("{base}/expenses"), Some(input)).await;
    b.ok("PUT", &format!("{base}/filings/vat/2026-04-01"), Some(json!({ "refund_requested": true }))).await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let a = b.ok("GET", &format!("{base}/tax-account"), None).await;
    assert_eq!(a["refunds"][0]["amount"], "400.00");
    assert_eq!(a["lots"][0]["offset"], "600.00");
    assert_eq!(a["obligations"][0]["outstanding"], "0.00");
}

#[tokio::test]
async fn a_box_fifteen_application_reserves_its_returns_credit() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let mut opening = vat_entry("opening", "1000", "2026-01-01");
    opening["origin_end"] = json!("2021-12-31");
    b.ok("POST", &format!("{base}/tax-account/entries"), Some(opening)).await;
    let mut input = expense("2026-05-10", "Steel Works", Some("100234567800003"), Some("SW-1"));
    (input["net_amount"], input["vat_amount"]) = (json!("20000"), json!("1000"));
    b.ok("POST", &format!("{base}/expenses"), Some(input)).await;
    b.ok("PUT", &format!("{base}/filings/vat/2026-04-01"), Some(json!({"refund_requested":true}))).await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let account = b.ok("GET", &format!("{base}/tax-account"), None).await;
    assert_eq!(account["lots"][0]["remaining"], "1000.00");
    assert_eq!(account["lots"][1]["refunded"], "1000.00");
}

#[tokio::test]
async fn backdated_draws_must_be_funded_when_they_happen() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let entries = format!("{base}/tax-account/entries");
    let mut opening = vat_entry("opening", "1000", "2026-04-01");
    opening["origin_end"] = json!("2026-03-31");
    b.ok("POST", &entries, Some(opening)).await;
    let a = b.ok("POST", &entries, Some(vat_entry("refund_requested", "1000", "2026-05-01"))).await;
    let mut refusal = vat_entry("refund_decided", "0", "2026-07-01");
    refusal["refund_id"] = a["refunds"][0]["id"].clone();
    b.ok("POST", &entries, Some(refusal)).await;
    for day in ["2026-06-01", "2026-04-10"] {
        let rejected = b.call("POST", &entries, Some(vat_entry("offset", "1000", day))).await;
        assert_eq!(refused(rejected, "amount").1.as_deref(), Some("above_available_credit"));
    }
    let a = b.ok("POST", &entries, Some(vat_entry("offset", "1000", "2026-07-02"))).await;
    assert_eq!(a["available"]["vat"], "0.00");
    let credit = id(a["entries"].as_array().unwrap().iter().find(|e| e["entry"] == "opening").unwrap());
    assert_eq!(b.call("DELETE", &format!("{entries}/{credit}"), None).await.0, StatusCode::CONFLICT);
}

async fn account_writers_queued(db: &sqlx::PgPool, blocker: i32, count: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "WITH waiting AS (SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))
                 SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
                 AND (pid IN (SELECT pid FROM waiting) OR pg_blocking_pids(pid) && ARRAY(SELECT pid FROM waiting))",
            ).bind(blocker).fetch_one(db).await.unwrap();
            if waiting >= count { break; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("writers should wait for the same lock");
}

#[tokio::test]
async fn a_request_cannot_be_removed_while_its_payment_is_posting() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let entries = format!("{base}/tax-account/entries");
    let mut opening = vat_entry("opening", "1000", "2026-04-01");
    opening["origin_end"] = json!("2026-03-31");
    b.ok("POST", &entries, Some(opening)).await;
    let a = b.ok("POST", &entries, Some(vat_entry("refund_requested", "1000", "2026-05-01"))).await;
    let request = id(&a["refunds"][0]);
    let mut payment = vat_entry("refund_paid", "1000", "2026-06-01");
    payment["refund_id"] = json!(request);

    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut held = db.begin().await.unwrap();
    let blocker: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("tax-account:{}", base.rsplit('/').next().unwrap()))
            .fetch_one(&mut *held)
            .await
            .unwrap();
    let mut other = b.clone();
    let post = b.call("POST", &entries, Some(payment));
    let remove = async {
        account_writers_queued(&db, blocker, 1).await;
        other.call("DELETE", &format!("{entries}/{request}"), None).await
    };
    let release = async {
        account_writers_queued(&db, blocker, 2).await;
        held.commit().await.unwrap()
    };
    let ((paid, _), deleted, _) = tokio::join!(post, remove, release);
    assert_eq!(paid, StatusCode::CREATED);
    assert_eq!(code(deleted), (StatusCode::CONFLICT, Some("refund_answered".into())));
    let mut direct = db.begin().await.unwrap();
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE").execute(&mut *direct).await.unwrap();
    let failure = sqlx::query("DELETE FROM tax_account_entries WHERE id=$1::uuid")
        .bind(request)
        .execute(&mut *direct)
        .await
        .unwrap_err();
    assert!(failure.as_database_error().unwrap().is_foreign_key_violation());
}

#[tokio::test]
async fn a_bank_reset_queued_first_prevents_a_stale_fta_payment() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-01-10", None, "20000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let account = b
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })),
        )
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               20/05/2026;FTA VAT PAYMENT;VATP;1000.00;;1000.00\n";
    b.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", id(&account)),
        Some(json!({ "content": csv, "filename": "s" })),
    )
    .await;
    let lines = b.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let line = id(&lines["items"][0]);
    b.ok("POST", &format!("{base}/bank/transactions/{line}/categorise"), Some(json!({ "account": "2100" }))).await;
    let mut payment = vat_entry("payment", "1000", "2026-05-20");
    payment["bank_tx_id"] = json!(line);
    payment["period_start"] = json!("2026-01-01");
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut held = db.begin().await.unwrap();
    let blocker: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM bank_transactions WHERE id=$1::uuid FOR UPDATE")
            .bind(&line)
            .fetch_one(&mut *held)
            .await
            .unwrap();
    let mut other = b.clone();
    let reset = async { b.ok("POST", &format!("{base}/bank/transactions/{line}/reset"), None).await };
    let add = async {
        account_writers_queued(&db, blocker, 1).await;
        other.call("POST", &format!("{base}/tax-account/entries"), Some(payment)).await
    };
    let release = async {
        account_writers_queued(&db, blocker, 2).await;
        held.commit().await.unwrap()
    };
    let (_, posted, _) = tokio::join!(reset, add, release);
    assert_eq!(refused(posted, "bank_tx_id").1.as_deref(), Some("invalid"));
    let a = b.ok("GET", &format!("{base}/tax-account"), None).await;
    assert_eq!(a["outstanding"]["vat"], "1000.00");
}

#[tokio::test]
async fn registration_keeps_the_first_reasonable_expectation_date() {
    let Some((_, mut b, base, _)) = setup(false).await else { return };
    let today = fiscenvo::filings::today();
    let start = today - time::Duration::days(12);
    let buyer = json!({"kind":"individual","name":"Walk-in",
        "address":{"street":"Marina Walk","city":"Dubai","emirate":"DXB","country":"AE"}});
    let customer = id(&b.ok("POST", &format!("{base}/customers"), Some(buyer)).await);
    let sale = |day: time::Date, amount: &str| {
        json!({"kind":"invoice","customer_id":customer,
        "issue_date":day.to_string(),"currency":"AED","payment_means":"10","transaction_flags":"00000000",
        "lines":[{"description":"Design work","item_type":"S","quantity":"1","unit_code":"C62",
        "unit_price":amount,"tax_category":"O"}]})
    };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let filings = format!("{base}/filings");
    for (day, amount) in [(today, "375000.00"), (today + time::Duration::days(3), "0.01")] {
        let invoice = b.ok("POST", &format!("{base}/invoices"), Some(sale(day, amount))).await;
        sqlx::query(
            "UPDATE invoices SET created_at=($2::date + time '12:00') AT TIME ZONE 'Asia/Dubai' WHERE id=$1::uuid",
        )
        .bind(id(&invoice))
        .bind(start)
        .execute(&db)
        .await
        .unwrap();
        let o = b.ok("GET", &filings, None).await;
        let r = &o["registration"];
        if day == today {
            assert_ne!(r["status"], "expected");
        } else {
            assert_eq!(r["upcoming"], "0.01");
            assert_eq!(r["status"], "expected");
            assert_eq!(r["since"], start.to_string());
            // 30 days, and the next working day after a weekend.
            let mut by = start + time::Duration::days(30);
            while matches!(by.weekday(), time::Weekday::Saturday | time::Weekday::Sunday) {
                by += time::Duration::days(1);
            }
            assert_eq!(r["apply_by"], by.to_string());
        }
    }

    // A binding contract the business had before recording those drafts.
    let mut profile = b.ok("GET", &base, None).await["profile"].clone();
    let signed = start.previous_day().unwrap();
    profile["vat_expected_on"] = json!(signed.to_string());
    b.ok("PUT", &base, Some(json!({"profile":profile}))).await;
    let o = b.ok("GET", &filings, None).await;
    assert_eq!(o["registration"]["since"], signed.to_string());
    profile["vat_expected_on"] = json!(today.next_day().unwrap().to_string());
    let res = b.call("PUT", &base, Some(json!({"profile":profile}))).await;
    assert_eq!(res.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn registration_forecast_includes_concerned_imports_within_thirty_days() {
    let Some((_, mut b, base, _)) = setup(false).await else { return };
    let today = fiscenvo::filings::today();
    let filings = format!("{base}/filings");
    for days in [31, 30] {
        let when = today + time::Duration::days(days);
        let import = json!({"date":when.to_string(), "supplier_name":"Shenzhen Parts Ltd", "supplier_country":"CN",
            "document_number":format!("PO-{days}"), "description":"Parts", "category":"cost_of_sales", "currency":"AED",
            "net_amount":"370000", "import_value":"375000.01", "vat_amount":"18750", "treatment":"import_goods",
            "customs":"paid_at_customs", "recoverable_percent":"0", "permit_no":format!("101-26-12345{days}")});
        b.ok("POST", &format!("{base}/expenses"), Some(import)).await;
        let f = b.ok("GET", &filings, None).await;
        if days == 31 {
            assert_ne!(f["registration"]["status"], "expected");
        } else {
            assert_eq!(f["registration"]["upcoming"], "375000.01");
            assert_eq!(f["registration"]["since"], today.to_string());
            let by = fiscenvo::filings::business_day(&Default::default(), when);
            assert_eq!(f["registration"]["apply_by"], by.to_string());
        }
    }
}

#[tokio::test]
async fn disclosures_and_return_corrections_net_each_emirate_separately() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let list = format!("{base}/filings/vat/2026-01-01/disclosures");
    let row = |name: &str, amount: &str, vat: &str| json!({"period":"2026-01-01","box":name,"amount":amount,"vat":vat,"note":"Error found"});
    for (other, expected) in [("10", "next_return"), ("1b", "next_return"), ("1c", "required")] {
        let rows = json!([row("1b", "1000", "50"), row(other, "-1000", "-50")]);
        let body = json!({"rows":rows,"reason":"Correct box totals","aware_on":"2026-05-01"});
        let disclosure = b.ok("POST", &list, Some(body)).await;
        assert_eq!(disclosure["route"], expected);
        if other == "10" {
            assert_eq!(disclosure["difference"], "100.00");
        }
        let edit = json!({"adjustments":{},"corrections":rows});
        let filing = b.ok("PUT", &format!("{base}/filings/vat/2026-04-01"), Some(edit)).await;
        let error = filing["checks"].as_array().unwrap().iter().any(|c| c["code"] == "correction_no_tax_difference");
        assert_eq!(error, expected == "required");
    }
}

#[tokio::test]
async fn purchase_csv_keeps_customs_value_and_the_original_supply_date() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let goods = json!({"date":"2026-04-02","supply_date":"2026-03-31","supplier_name":"Parts Ltd","supplier_country":"CN",
        "document_number":"IMP-1","description":"Cans","category":"cost_of_sales","currency":"AED",
        "net_amount":"400","import_value":"900","vat_amount":"45","treatment":"import_goods",
        "customs":"reverse_charge","permit_no":"101-26-1234567"});
    b.ok("POST", &format!("{base}/expenses"), Some(goods)).await;
    let csv = String::from_utf8(download(&b, &format!("{base}/export/expenses.csv")).await).unwrap();
    let mut rows = csv.lines();
    let header = rows.next().unwrap();
    let cells = rows.next().unwrap();
    let field = |key: &str| {
        header
            .split(',')
            .zip(cells.split(','))
            .find_map(|(h, v)| (h.trim_matches('"') == key).then(|| v.trim_matches('"')))
    };
    assert_eq!(field("net_amount"), Some("400"));
    assert_eq!(field("import_value"), Some("900"));
    assert_eq!(field("customs"), Some("reverse_charge"));
    assert_eq!(field("permit_no"), Some("101-26-1234567"));
    assert_eq!(field("supply_date"), Some("2026-03-31"));
}

/// Purchases exported from one company and read into another as the import page sends them: an unpaid bill of 420, a client
/// dinner of 315 paid when bought and a bill of 210 with 60 paid leave the same trial balance: 570 owed, 375 paid.
#[tokio::test]
async fn exported_purchases_keep_what_is_owed_and_their_category() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let Some((_, mut other, copy, _)) = setup(true).await else { return };
    let bought = |n: &str, category: &str, net: &str, vat: &str| {
        json!({ "date": "2026-03-10", "supplier_name": "Gulf Paper", "document_number": n, "description": n,
                "category": category, "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard" })
    };
    let mut unpaid = bought("B-1", "office", "400", "20");
    unpaid["due_date"] = json!("2026-04-10");
    b.ok("POST", &format!("{base}/expenses"), Some(unpaid)).await;
    b.ok("POST", &format!("{base}/expenses"), Some(bought("B-2", "entertainment", "300", "15"))).await;
    let mut part = bought("B-3", "cost_of_sales", "200", "10");
    part["due_date"] = json!("2026-04-10");
    let part = b.ok("POST", &format!("{base}/expenses"), Some(part)).await;
    let pay = json!({ "date": "2026-03-20", "amount": "60", "method": "bank_transfer" });
    b.ok("POST", &format!("{base}/expenses/{}/payments", part["id"].as_str().unwrap()), Some(pay)).await;

    let rows = purchase_rows(&download(&b, &format!("{base}/export/expenses.csv")).await);
    let mut said: Vec<_> = rows
        .iter()
        .map(|r| {
            let get = |k: &str| r[k].as_str().unwrap_or_default().to_string();
            (get("document_number"), get("category"), get("due_date"), get("paid"), get("paid_at"))
        })
        .collect();
    said.sort();
    let s = |v: [&str; 5]| (v[0].into(), v[1].into(), v[2].into(), v[3].into(), v[4].into());
    let expected: [(String, String, String, String, String); 3] = [
        s(["B-1", "office", "2026-04-10", "0", ""]),
        s(["B-2", "entertainment", "", "315", "2026-03-10"]),
        s(["B-3", "cost_of_sales", "2026-04-10", "60", "2026-03-20"]),
    ];
    assert_eq!(said, expected);
    let done = other.ok("POST", &format!("{copy}/import/expenses"), Some(json!({ "rows": rows }))).await;
    assert_eq!((done["created"]["expenses"].as_u64(), &done["errors"]), (Some(3), &json!([])), "{done}");
    let first = balances(&mut b, &base, "2026-03-31").await;
    assert_eq!(first, balances(&mut other, &copy, "2026-03-31").await);
    // 420 + 150 owed; 315 + 60 out of the bank; no VAT is recovered on the dinner, so it costs 315.
    assert_eq!(["2000", "1010", "6500"].map(|c| on(&first, c)), [-570.0, -375.0, 315.0], "{first:?}");
}

/// The rows of an exported purchase file as the import page sends them (`mapExpense` in web/src/lib/importers.ts).
fn purchase_rows(csv: &[u8]) -> Vec<Value> {
    let text = std::str::from_utf8(csv).unwrap().trim_start_matches('\u{feff}');
    let cells = |line: &str| line.split(',').map(|c| c.trim_matches('"').to_string()).collect::<Vec<_>>();
    let mut lines = text.lines();
    let head = cells(lines.next().unwrap());
    lines
        .map(|l| {
            let mut out = json!({});
            for (key, cell) in head.iter().zip(cells(l)).filter(|(_, c)| !c.is_empty()) {
                match key.as_str() {
                    "document_type" => out["credit_note"] = json!(cell == "credit_note"),
                    "paid_in_cash" => out[key] = json!(cell == "true"),
                    "net_aed" | "recoverable_vat_aed" | "total_aed" => {} // not mapped
                    _ => out[key] = json!(cell),
                }
            }
            out
        })
        .collect()
}

/// Every account with a balance on `day`, debit positive.
async fn balances(b: &mut Browser, base: &str, day: &str) -> Vec<(String, rust_decimal::Decimal)> {
    let r = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={day}&basis=accrual"), None).await;
    let mut rows: Vec<(String, rust_decimal::Decimal)> = r["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|a| {
            let n = |k: &str| a[k].as_str().and_then(|x| x.parse().ok()).unwrap_or(rust_decimal::Decimal::ZERO);
            (a["code"].as_str().unwrap().to_string(), n("debit") - n("credit"))
        })
        .collect();
    rows.retain(|(_, net)| !net.is_zero());
    rows.sort();
    rows
}

fn on(rows: &[(String, rust_decimal::Decimal)], code: &str) -> f64 {
    rows.iter().find(|(c, _)| c == code).map_or(0.0, |(_, net)| net.to_string().parse().unwrap())
}

/// Purchases of every kind of payment written to a file and read into another company leave the same bank, payables,
/// advances, exchange difference and VAT returns. What an advance settled is owed again and named, and applying the advance
/// there makes the books equal to the end.
#[tokio::test]
async fn purchases_survive_a_round_trip_through_a_file() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let Some((_, mut other, copy, _)) = setup(true).await else { return };
    let (due, today) = ("2028-03-31", fiscenvo::invoices::today().to_string());
    let line =
        |d: &str| json!({ "description": d, "category": "office", "net_amount": "100", "treatment": "standard" });
    // Each purchase as typed, and its payment.
    let typed: [(Value, Option<Value>); 10] = [
        // VAT left out: 50.
        (
            json!({ "date": "2026-03-02", "document_number": "R-1", "net_amount": "1000", "treatment": "standard", "due_date": due }),
            Some(json!({ "date": "2026-03-20", "amount": "600" })),
        ),
        // Two lines: 210, of which 160 paid.
        (
            json!({ "date": "2026-03-03", "document_number": "R-2", "lines": [line("Paper"), line("Ink")], "due_date": due }),
            Some(json!({ "date": "2026-03-20", "amount": "160" })),
        ),
        // EUR 1,000 bought at 4.00 and paid at 4.10.
        (
            json!({ "date": "2026-03-04", "document_number": "R-3", "supplier_country": "DE", "currency": "EUR", "exchange_rate": "4.00",
                    "net_amount": "1000", "vat_amount": "0", "treatment": "out_of_scope", "due_date": due }),
            Some(json!({ "date": "2026-03-20", "amount": "1000", "rate": "4.10" })),
        ),
        (
            json!({ "date": "2026-03-05", "document_number": "ADV", "category": "supplier_advance", "net_amount": "500",
                    "vat_amount": "0", "treatment": "out_of_scope" }),
            None,
        ),
        (
            json!({ "date": "2026-03-06", "document_number": "R-4", "net_amount": "1000", "treatment": "standard", "due_date": due }),
            None,
        ),
        // Dated in March, its tax invoice received in April: recovered in the second quarter.
        (
            json!({ "date": "2026-03-30", "document_number": "R-5", "net_amount": "1000", "treatment": "standard", "due_date": due,
                    "received_on": "2026-04-02" }),
            None,
        ),
        (
            json!({ "date": "2026-03-08", "document_number": "R-6", "net_amount": "100", "treatment": "standard", "payment_method": "cash" }),
            None,
        ),
        // Paid by an employee in cash and not paid back yet.
        (
            json!({ "date": "2026-03-09", "document_number": "R-7", "net_amount": "100", "treatment": "standard",
                    "payment_method": "employee", "paid_in_cash": true }),
            None,
        ),
        // A bill of 1,050 paid in part in cash, the rest to be paid in cash as well.
        (
            json!({ "date": "2026-03-10", "document_number": "R-8", "net_amount": "1000", "treatment": "standard", "due_date": due,
                    "intended_payment_method": "cash" }),
            Some(json!({ "date": "2026-03-20", "amount": "200", "method": "cash" })),
        ),
        // Steel to be paid in cash above the limit of 2027: none of its 6,000 is recovered.
        (
            json!({ "date": "2027-01-05", "document_number": "R-9", "net_amount": "120000", "treatment": "standard", "due_date": due,
                    "intended_payment_method": "cash" }),
            None,
        ),
    ];
    let mut ids = std::collections::HashMap::new();
    for (mut purchase, payment) in typed {
        purchase["supplier_name"] = json!("Gulf Paper");
        purchase["description"] = purchase["document_number"].clone();
        let made = b.ok("POST", &format!("{base}/expenses"), Some(purchase)).await;
        if let Some(mut p) = payment {
            p.as_object_mut().unwrap().entry("method").or_insert(json!("bank_transfer"));
            b.ok("POST", &format!("{base}/expenses/{}/payments", id(&made)), Some(p)).await;
        }
        ids.insert(made["document_number"].as_str().unwrap().to_string(), id(&made));
    }
    let apply = async |b: &mut Browser, base: &str, bill: &str, advance: &str| {
        b.ok("POST", &format!("{base}/expenses/{bill}/apply-credit"), Some(json!({ "credit_note_id": advance }))).await
    };
    let settled = apply(&mut b, &base, &ids["R-4"], &ids["ADV"]).await;
    assert_eq!(settled["open_balance"], "550.00");

    let rows = purchase_rows(&download(&b, &format!("{base}/export/expenses.csv")).await);
    let said = |n: &str, k: &str| rows.iter().find(|r| r["document_number"] == n).unwrap()[k].clone();
    // Only money that moved is paid; the rate is the payment's; what the advance settled has its own column.
    assert_eq!((said("R-3", "paid"), said("R-3", "paid_rate")), (json!("1000"), json!("4.1")));
    assert_eq!((said("R-4", "paid"), said("R-4", "applied")), (json!("0"), json!("500.00")));
    assert_eq!((said("ADV", "paid"), said("ADV", "applied")), (json!("500"), Value::Null));
    assert_eq!((said("R-5", "received_on"), said("R-6", "payment_method")), (json!("2026-04-02"), json!("cash")));
    // No day for what the employee waits for.
    assert_eq!((said("R-7", "paid_at"), said("R-7", "paid_in_cash")), (Value::Null, json!(true)));

    let done = other.ok("POST", &format!("{copy}/import/expenses"), Some(json!({ "rows": rows }))).await;
    assert_eq!((done["created"]["expenses"].as_u64(), &done["errors"]), (Some(10), &json!([])), "{done}");
    let at = rows.iter().position(|r| r["document_number"] == "R-4").unwrap();
    assert_eq!(done["applied"], json!([{ "row": at, "amount": "500.00", "currency": "AED" }]));

    // Before the advance is applied (today): 600 + 160 + 4,100 + 500 out of the bank and 105 + 200 out of the till; 450 + 50 +
    // 1,050 + 1,050 + 850 owed to suppliers and 105 to the employee; 500 advanced; 100 lost on the euros.
    let june = balances(&mut b, &base, "2026-06-30").await;
    assert_eq!(
        ["1010", "1000", "2000", "2210", "1450", "7300"].map(|c| on(&june, c)),
        [-5360.0, -305.0, -3450.0, -105.0, 500.0, 100.0]
    );
    assert_eq!(june, balances(&mut other, &copy, "2026-06-30").await);
    // On the cash basis nothing of the employee's purchase is in the books yet: 5,360 and 305 less the 500 advanced.
    let spent = async |b: &mut Browser, base: &str| {
        let url = format!("{base}/ledger/reports/trial-balance?as_of=2026-06-30&basis=cash");
        b.ok("GET", &url, None).await["rows"].clone()
    };
    let cash = spent(&mut b, &base).await;
    assert!(cash.as_array().unwrap().iter().all(|r| r["code"] != "2210"), "{cash}");
    assert_eq!(cash, spent(&mut other, &copy).await);
    // Box 9: 1,000 + 200 + 1,000 + 100 + 100 + 1,000 at 5% in the first quarter, R-5's 1,000 in the second, and nothing for the
    // steel in 2027.
    for (quarter, net, vat) in
        [("2026-01-01", "3400.00", "170.00"), ("2026-04-01", "1000.00", "50.00"), ("2027-01-01", "0.00", "0.00")]
    {
        for (b, base) in [(&mut b, &base), (&mut other, &copy)] {
            let f = b.ok("GET", &format!("{base}/filings/vat/{quarter}"), None).await;
            assert_eq!(vat_box(&f, "9"), (net.into(), vat.into()), "{quarter} of {base}");
        }
    }

    let list = other.ok("GET", &format!("{copy}/expenses"), None).await;
    let there = |n: &str| list.as_array().unwrap().iter().find(|e| e["document_number"] == n).unwrap().clone();
    let (bill, advance) = (there("R-4"), there("ADV"));
    assert_eq!((bill["open_balance"].as_str(), advance["open_balance"].as_str()), (Some("1050.00"), Some("500.00")));
    let was = balances(&mut other, &copy, &today).await;
    apply(&mut other, &copy, &id(&bill), &id(&advance)).await;
    let now = balances(&mut b, &base, &today).await;
    assert_eq!((on(&now, "2000") - on(&was, "2000"), on(&now, "1450")), (500.0, 0.0), "550 of R-4 is left");
    assert_eq!(now, balances(&mut other, &copy, &today).await);

    // Lines of different VAT cannot be said in one row: refused, not read as if they were alike.
    let mut books = line("Books");
    books["treatment"] = json!("zero");
    let mixed = json!({ "date": "2026-03-09", "supplier_name": "Gulf Paper", "document_number": "R-10", "description": "Two rates",
                        "lines": [line("Paper"), books] });
    b.ok("POST", &format!("{base}/expenses"), Some(mixed)).await;
    let rows = purchase_rows(&download(&b, &format!("{base}/export/expenses.csv")).await);
    let row = rows.iter().find(|r| r["document_number"] == "R-10").unwrap();
    let r = other.ok("POST", &format!("{copy}/import/expenses"), Some(json!({ "rows": [row], "dry_run": true }))).await;
    assert_eq!(
        (r["created"]["expenses"].as_u64(), r["errors"][0]["fields"]["treatment"].as_str()),
        (Some(0), Some("invalid"))
    );
}

/// What another app's file says is owed or paid of a document counts against what the document comes to: all its lines
/// together, with the VAT the file leaves out.
#[tokio::test]
async fn a_balance_in_a_purchase_file_is_of_the_whole_document() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let import = format!("{base}/import/expenses");
    let row = |n: &str, net: &str, more: Value| {
        let mut r = json!({ "date": "2026-03-10", "supplier_name": "Gulf Paper", "document_number": n, "description": n,
                            "category": "office", "currency": "AED", "net_amount": net, "treatment": "standard" });
        r.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        r
    };
    let rows = json!([
        row("B-1", "1000", json!({ "open": "450", "paid_at": "2026-03-20" })), // 1,050 less 450
        row("B-2", "100", json!({ "description": "Paper", "vat_amount": "0", "open": "50" })), // two lines of 100, 50 left
        row("B-2", "100", json!({ "description": "Ink", "vat_amount": "0", "open": "50" })),
        row("B-3", "1000", json!({ "open": "0" })), // paid when bought
        row("B-4", "1000", json!({ "open": "0", "due_date": "2026-04-10" })), // a bill, paid
        row("B-5", "1000", json!({ "owed": true })), // the person said it is not paid
        row("B-6", "1000", json!({ "owed": false })),
        row("B-7", "1000", json!({ "open": "1050.01" })), // more than it comes to
        row("B-8", "1000", json!({ "paid": "#VALUE!" })),
        row("B-9", "1000", json!({ "paid": "100", "payment_method": "employee" })),
        // 300 of the 1,050 credited, 550 left: 200 was paid.
        row("B-10", "1000", json!({ "applied": "300", "open": "550", "due_date": "2026-04-10" })),
        // An advance is what was given: 500 of which 200 is no advance of 500.
        row("B-11", "500", json!({ "category": "supplier_advance", "treatment": "out_of_scope", "paid": "200" })),
        row("B-12", "500", json!({ "category": "supplier_advance", "treatment": "out_of_scope", "paid": "500" })),
    ]);
    let done = b.ok("POST", &import, Some(json!({ "rows": rows }))).await;
    assert_eq!(done["created"]["expenses"], 8, "{done}");
    let errors: Vec<(u64, &Value)> =
        done["errors"].as_array().unwrap().iter().map(|e| (e["row"].as_u64().unwrap(), &e["fields"])).collect();
    let expected = [
        json!({ "open": "out_of_range" }),
        json!({ "paid": "invalid" }),
        json!({ "payment_method": "invalid" }),
        json!({ "paid": "out_of_range" }),
    ];
    assert_eq!(errors, [(7, &expected[0]), (8, &expected[1]), (9, &expected[2]), (11, &expected[3])]);
    let list = b.ok("GET", &format!("{base}/expenses"), None).await;
    let got = |n: &str| {
        let e = list.as_array().unwrap().iter().find(|e| e["document_number"] == n).unwrap();
        let paid = e["payments"].as_array().and_then(|p| p.first()).map(|p| (p["amount"].clone(), p["date"].clone()));
        (e["due_date"].as_str().map(str::to_string), e["open_balance"].as_str().map(str::to_string), paid)
    };
    let bill = |due: &str, open: &str, paid: Option<(&str, &str)>| {
        (Some(due.to_string()), Some(open.to_string()), paid.map(|(a, d)| (json!(a), json!(d))))
    };
    assert_eq!(got("B-1"), bill("2026-03-10", "450.00", Some(("600.00", "2026-03-20"))));
    assert_eq!(got("B-2"), bill("2026-03-10", "50.00", Some(("150", "2026-03-10"))));
    assert_eq!(got("B-3"), (None, None, None));
    assert_eq!(got("B-4"), bill("2026-04-10", "0.00", Some(("1050.00", "2026-03-10"))));
    assert_eq!(got("B-5"), bill("2026-03-10", "1050.00", None));
    assert_eq!(got("B-6"), (None, None, None));
    assert_eq!(got("B-10"), bill("2026-04-10", "850.00", Some(("200.00", "2026-03-10"))));
}

/// Two members of a VAT group share its TRN and have a TIN each, which the customers file says: both come back.
#[tokio::test]
async fn members_of_a_vat_group_survive_a_round_trip_through_a_file() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let Some((_, mut other, copy, _)) = setup(true).await else { return };
    let address = json!({ "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    for (name, tin) in [("Oasis LLC", "1001111111"), ("Palm LLC", "1002222222")] {
        let member = json!({ "kind": "business", "name": name, "legal_name": name, "trn": "100999999900003", "tin": tin, "address": address });
        b.ok("POST", &format!("{base}/customers"), Some(member)).await;
    }
    let file = String::from_utf8(download(&b, &format!("{base}/export/customers.csv")).await).unwrap();
    let mut lines = file
        .trim_start_matches('\u{feff}')
        .lines()
        .map(|l| l.split(',').map(|c| c.trim_matches('"')).collect::<Vec<_>>());
    let head = lines.next().unwrap();
    let rows: Vec<Value> = lines
        .map(|cells| {
            let at = |k: &str| cells[head.iter().position(|h| *h == k).unwrap()];
            json!({ "kind": "business", "name": at("name"), "legal_name": at("legal_name"), "trn": at("trn"), "tin": at("tin"), "address": address })
        })
        .filter(|r| r["trn"] == "100999999900003")
        .collect();
    let done = other.ok("POST", &format!("{copy}/import/customers"), Some(json!({ "rows": rows }))).await;
    assert_eq!((done["created"]["customers"].as_u64(), done["skipped"].as_u64()), (Some(2), Some(0)), "{done}");
    let list = other.ok("GET", &format!("{copy}/customers"), None).await;
    let mut tins: Vec<&str> = list.as_array().unwrap().iter().filter_map(|c| c["tin"].as_str()).collect();
    tins.sort();
    assert_eq!(tins, ["1001111111", "1002222222"]);
}

/// Two businesses of one name in two countries are told apart by their own tax numbers, as two in the UAE are by their TRNs;
/// the same file read again adds nobody.
#[tokio::test]
async fn foreign_tax_numbers_tell_customers_of_one_name_apart() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let row = |country: &str, number: Option<&str>| {
        json!({ "kind": "business", "name": "Pearl", "legal_name": "Pearl", "foreign_tax_id": number,
                "address": { "street": "1", "city": "X", "region": "X", "country": country } })
    };
    let import = format!("{base}/import/customers");
    let both = json!({ "rows": [row("DE", Some("DE811234567")), row("LU", Some("LU26888617"))] });
    let first = b.ok("POST", &import, Some(both.clone())).await;
    assert_eq!((first["created"]["customers"].as_u64(), first["skipped"].as_u64()), (Some(2), Some(0)), "{first}");
    let again = b.ok("POST", &import, Some(both)).await;
    assert_eq!((again["created"]["customers"].as_u64(), again["skipped"].as_u64()), (Some(0), Some(2)), "{again}");
    // The same number without its country's letters, and one row that does not say which Pearl it is.
    let rest = json!({ "rows": [row("DE", Some("811234567")), row("DE", None)] });
    let rest = b.ok("POST", &import, Some(rest)).await;
    assert_eq!((rest["created"]["customers"].as_u64(), rest["skipped"].as_u64()), (Some(0), Some(1)), "{rest}");
    assert_eq!(rest["errors"][0]["fields"]["contact"], "several_customers");
}

#[tokio::test]
async fn faf_preserves_signed_foreign_income_parts_from_the_bank() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let bank = format!("{base}/bank");
    let account = b
        .ok("POST", &format!("{bank}/accounts"), Some(json!({"name":"USD", "currency":"USD","exchange_rate":"3.6725"})))
        .await;
    let csv = "Transaction Date;Description;Ref No.;Debit;Credit\n\
               10/02/2026;DEPOSIT INTEREST;I1;;100.00\n11/02/2026;REVERSAL;I2;51.00;\n";
    b.ok("POST", &format!("{bank}/accounts/{}/import", id(&account)), Some(json!({"content":csv,"filename":"s"})))
        .await;
    let lines = b.ok("GET", &format!("{bank}/transactions"), None).await;
    for t in lines["items"].as_array().unwrap() {
        let data = if t["reference"] == "I1" {
            json!({"account":"4100","vat":"exempt"})
        } else {
            json!({"lines":[{"account":"4100","amount":"50","vat":"exempt"},{"account":"6600","amount":"1"}]})
        };
        b.ok("POST", &format!("{bank}/transactions/{}/categorise", id(t)), Some(data)).await;
    }
    let file = b.ok("GET", &format!("{base}/faf?from=2026-01-01&to=2026-03-31"), None).await;
    let csv = file["content"].as_str().unwrap();
    assert!(csv.contains(",I1,1,DEPOSIT INTEREST,367.25,0.00,EX,,USD,100.00,0.00"));
    assert!(csv.contains(",I2,1,REVERSAL,-183.63,0.00,EX,,USD,-50.00,0.00"));
}

#[tokio::test]
async fn excise_faf_stock_codes_cannot_merge_products_after_truncation() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok(
        "PUT",
        &format!("{base}/excise/settings"),
        Some(json!({"registered":true,"trn":"100234567800003",
        "registered_from":"2026-01-01","activities":["importer"],"export_evidence":true})),
    )
    .await;
    for name in ["Mango", "Guava"] {
        let item=b.ok("POST",&format!("{base}/items"),Some(json!({"name":name,
            "sku":format!("Fruit Juice 330ml Orange label {name}"),"item_type":"G","unit_code":"H87","price":"30","hs_code":"220299",
            "track_stock":true,"excise":{"category":"sweetened","retail_price":"3","volume_l":"0.33","sugar_g":"9"}}))).await;
        b.ok(
            "POST",
            &format!("{base}/items/{}/movements", id(&item)),
            Some(json!({"kind":"receipt","quantity":"10",
            "date":"2026-01-10","unit_cost":"1","excise":"import"})),
        )
        .await;
    }
    let mut previous = None;
    for from in ["2026-01-01", "2026-01-09"] {
        let file = b.ok("GET", &format!("{base}/faf/excise?from={from}&to=2026-01-31"), None).await;
        let mut products = std::collections::BTreeSet::new();
        for row in
            file["content"].as_str().unwrap().split("SFStart\r\n").nth(1).unwrap().lines().take_while(|r| *r != "SFEnd")
        {
            let code = row.split(',').nth(1).unwrap();
            assert!(code.chars().count() <= 20);
            products.insert(code.to_string());
        }
        assert_eq!(products.len(), 2);
        if let Some(first) = previous {
            assert_eq!(first, products);
        }
        previous = Some(products);
    }
}

#[tokio::test]
async fn disclosures_stop_at_five_years_but_keep_the_actual_submission_day() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({"vat_period_months":3,
        "vat_first_period_start":"2020-07-01","ct_year_end_month":12})),
    )
    .await;
    file_vat(&mut b, &base, "2020-07-01", "2020-10-15").await;
    let list = format!("{base}/filings/vat/2020-07-01/disclosures");
    let mut body = json!({"aware_on":"2026-10-02","reason":"Missing invoices",
        "rows":[{"box":"1b","amount":"400000","vat":"20000","note":"Domestic sales"}]});
    let d = b.ok("POST", &list, Some(body.clone())).await;
    assert_eq!(d["route"], "time_barred");
    assert!(d["deadline"].is_null());
    let notices = b.ok("GET", &format!("{base}/filings"), None).await;
    assert!(!notices["notices"].as_array().unwrap().iter().any(|n| n["code"] == "disclosure_due"));
    // A timely filing that was made earlier may still be recorded with its FTA reference.
    body["aware_on"] = json!("2025-09-24");
    let path = format!("{base}/disclosures/{}", id(&d));
    b.ok("PUT", &path, Some(body)).await;
    let approved = b.ok("POST", &format!("{path}/approve"), None).await;
    assert_eq!(approved["last_submission"], "2025-09-30");
    for (on, status) in [("2025-10-01", StatusCode::CONFLICT), ("2025-09-30", StatusCode::OK)] {
        let response =
            b.call("POST", &format!("{path}/submit"), Some(json!({"reference":"VD-25","submitted_on":on}))).await;
        assert_eq!(response.0, status);
        if status == StatusCode::CONFLICT {
            assert_eq!(response.1["error"], "disclosure_time_barred");
        }
    }
}

#[tokio::test]
async fn only_an_overclaimed_undecided_refund_of_the_period_extends_disclosure() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({"vat_period_months":3,
        "vat_first_period_start":"2020-07-01","ct_year_end_month":12})),
    )
    .await;
    let mut input = expense("2020-07-02", "Supplier", Some("100000000005003"), Some("GEN-1"));
    (input["net_amount"], input["vat_amount"]) = (json!("600000"), json!("30000"));
    b.ok("POST", &format!("{base}/expenses"), Some(input)).await;
    let ret = format!("{base}/filings/vat/2020-07-01");
    b.ok("PUT", &ret, Some(json!({"refund_requested":true}))).await;
    file_vat(&mut b, &base, "2020-07-01", "2020-10-15").await;
    let account = b.ok("GET", &format!("{base}/tax-account"), None).await;
    let request = id(&account["refunds"][0]);
    let data = json!({"aware_on":"2026-08-01","reason":"Refund overstated","refund_id":request,
        "rows":[{"box":"9","amount":"-400000","vat":"-20000","note":"Disallowed recovery"}]});
    let d = b.ok("POST", &format!("{ret}/disclosures"), Some(data)).await;
    assert_eq!(d["refund_id"], request);
    assert_eq!(d["route"], "required");
    let path = format!("{base}/disclosures/{}", id(&d));
    b.ok("POST", &format!("{path}/approve"), None).await;
    let decision =
        json!({"entry":"refund_decided","amount":"10000","on_date":"2026-08-12","kind":"vat","refund_id":request});
    b.ok("POST", &format!("{base}/tax-account/entries"), Some(decision)).await;
    let late =
        b.call("POST", &format!("{path}/submit"), Some(json!({"reference":"VD-26","submitted_on":"2026-08-13"}))).await;
    assert_eq!(late.1["error"], "disclosure_time_barred");
    b.ok("POST", &format!("{path}/submit"), Some(json!({"reference":"VD-26","submitted_on":"2026-08-11"}))).await;
}

#[tokio::test]
async fn transitional_refund_disclosure_has_a_two_year_limit() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    b.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({"vat_period_months":3, "vat_first_period_start":"2020-07-01","ct_year_end_month":12})),
    )
    .await;
    file_vat(&mut b, &base, "2020-07-01", "2020-10-15").await;
    let entries = format!("{base}/tax-account/entries");
    let mut opening = vat_entry("opening", "30000", "2026-01-01");
    opening["origin_end"] = json!("2020-09-30");
    b.ok("POST", &entries, Some(opening)).await;
    let account = b.ok("POST", &entries, Some(vat_entry("refund_requested", "30000", "2026-06-01"))).await;
    let data = json!({"aware_on":"2026-08-01","reason":"Refund overstated","refund_id":account["refunds"][0]["id"],
        "rows":[{"box":"1b","amount":"400000","vat":"20000","note":"Missed sales"}]});
    let d = b.ok("POST", &format!("{base}/filings/vat/2020-07-01/disclosures"), Some(data)).await;
    assert_eq!(d["last_submission"], "2028-06-01");
    let path = format!("{base}/disclosures/{}", id(&d));
    b.ok("POST", &format!("{path}/approve"), None).await;
    let submit = |day: &str| Some(json!({"reference":"VD-28","submitted_on":day}));
    let refused = b.call("POST", &format!("{path}/submit"), submit("2028-06-02")).await;
    assert_eq!(refused.1["error"], "disclosure_time_barred");
    b.ok("POST", &format!("{path}/submit"), submit("2028-06-01")).await;
}

#[tokio::test]
async fn a_tax_reminder_retries_only_the_recipients_smtp_refused() {
    let Some((app1, mut b, base, run)) = setup(false).await else { return };
    member(&app1, &mut b, &base, "admin", &run).await;
    let today = fiscenvo::filings::today();
    let buyer = json!({"kind":"individual","name":"Walk-in",
        "address":{"street":"Marina Walk","city":"Dubai","emirate":"DXB","country":"AE"}});
    let customer = id(&b.ok("POST", &format!("{base}/customers"), Some(buyer)).await);
    let invoice = json!({"kind":"invoice","customer_id":customer,"issue_date":(today+time::Duration::days(10)).to_string(),
        "currency":"AED","payment_means":"10","transaction_flags":"00000000",
        "lines":[{"description":"Design work","item_type":"S","quantity":"1","unit_code":"C62",
            "unit_price":"400000","tax_category":"O"}]});
    b.ok("POST", &format!("{base}/invoices"), Some(invoice)).await;
    let url = std::env::var("DATABASE_URL_TEST").unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let admin = format!("admin-{run}@falcon.ae");
    let owner = format!("owner-{run}@falcon.ae");
    for reject in [true, false] {
        let (smtp, inbox) = common::smtp_rejecting(reject.then(|| admin.clone())).await;
        let mut cfg = test_config(url.clone());
        cfg.smtp_url = Some(smtp);
        b.app = app(AppState::new(db.clone(), cfg));
        let res = b.ok("POST", &format!("{base}/automation/run"), None).await;
        assert_eq!(res["tax"]["sent"], if reject { 0 } else { 1 });
        let again = if reject { None } else { Some(b.ok("POST", &format!("{base}/automation/run"), None).await) };
        if let Some(res) = again {
            assert_eq!(res["tax"]["sent"], 0);
        }
        let count =
            |who: &str| inbox.lock().unwrap().iter().filter(|m| m.contains(who) && m.contains("375,000")).count();
        assert_eq!((count(&owner), count(&admin)), if reject { (1, 0) } else { (0, 1) });
    }
}

/// A return filed just before the server stopped has no archive: the notices say so, and the next visit of an owner or
/// admin makes it, once, with the return as it was approved (1,000.00 of supplies, 50.00 payable). When the books give
/// other figures by then, the notice says that instead.
#[tokio::test]
async fn a_filed_return_without_its_archive_is_archived_by_the_next_visit() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let cid = &base["/api/companies/".len()..];
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let files = async |b: &mut Browser| {
        let all = b.ok("GET", &format!("{base}/filings/archive"), None).await;
        let of = |p: &Value| p["files"].as_array().unwrap().clone();
        let mut files =
            all["periods"].as_array().map(|p| p.iter().flat_map(of).collect::<Vec<_>>()).unwrap_or_default();
        files.sort_by_key(|f| f["name"].to_string());
        files
    };
    let names = |files: &[Value]| files.iter().map(|f| f["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let notices = async |b: &mut Browser| {
        let n = b.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
        let mine = |x: &&Value| x["code"].as_str().unwrap_or_default().starts_with("archive_");
        let found = n["notices"].as_array().unwrap().iter().filter(mine);
        found
            .map(|x| (x["code"].as_str().unwrap().to_string(), x["kind"].to_string(), x["date"].to_string()))
            .collect::<Vec<_>>()
    };
    let whole = names(&files(&mut b).await);
    assert_eq!(whole.len(), 6, "{whole:?}");
    // As the server left it that stopped after the return was marked filed, a while ago.
    let lose = async || {
        for sql in [
            "DELETE FROM files WHERE company_id = $1::uuid",
            "DELETE FROM file_folders WHERE company_id = $1::uuid",
            "DELETE FROM audit_log WHERE company_id = $1::uuid AND action = 'filing.archived'",
            "UPDATE filings SET updated_at = now() - interval '11 minutes' WHERE company_id = $1::uuid",
        ] {
            sqlx::query(sql).bind(cid).execute(&db).await.unwrap();
        }
    };
    let told = |code: &str| vec![(code.to_string(), "\"vat\"".to_string(), "\"2026-03-31\"".to_string())];
    lose().await;
    assert_eq!(files(&mut b).await.len(), 0);
    assert_eq!(notices(&mut b).await, told("archive_missing"));
    let run = format!("{base}/automation/run");
    assert_eq!(b.ok("POST", &run, None).await["tax_archive"]["archived"], 1);
    assert_eq!(names(&files(&mut b).await), whole);
    assert!(notices(&mut b).await.is_empty());
    assert_eq!(b.ok("POST", &run, None).await["tax_archive"]["archived"], 0, "once");

    // The sale is out of the books by then: the return's own file still says what was approved.
    lose().await;
    sqlx::query("UPDATE invoices SET deleted_at = now() WHERE company_id = $1::uuid")
        .bind(cid)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(b.ok("POST", &run, None).await["tax_archive"]["archived"], 1);
    let kept = files(&mut b).await;
    let json = kept.iter().find(|f| f["name"] == "VAT201-2026-01-01-2026-03-31.json").unwrap();
    let doc: Value =
        serde_json::from_slice(&download(&b, &format!("{base}/files/{}/content", id(json))).await).unwrap();
    assert_eq!(doc["figures"]["payable"], "50.00", "{doc}");
    assert_eq!(notices(&mut b).await, told("archive_differs"));
}

/// A return marked filed with a mistyped reference and date: both are corrected, with a reason, and the FTA account's
/// assessment follows; a mark set by mistake is taken back while nothing rests on it. Sales of 1,000 and a purchase of
/// 100 owe 50 - 5 = 45; with another purchase of 100, 40.
#[tokio::test]
async fn a_filed_mark_is_corrected_and_taken_back() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "1000").await;
    let bought = |n: &str| expense("2026-03-05", "Stationers", Some("100222333400003"), Some(n));
    let purchases = format!("{base}/expenses");
    b.ok("POST", &purchases, Some(bought("S-1"))).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-10").await;
    let q1 = format!("{base}/filings/vat/2026-01-01");
    let (mark, back) = (format!("{q1}/mark-filed"), format!("{q1}/take-back"));
    let account = format!("{base}/tax-account");

    // The reference and the date: with a reason, after the period and not in the future.
    let right = |at: &str, reason: &str| json!({ "reference": "VAT-2026-Q1", "filed_at": at, "reason": reason });
    assert_eq!(refused(b.call("PUT", &mark, Some(right("2026-04-20", ""))).await, "reason").0.as_u16(), 422);
    let early = refused(b.call("PUT", &mark, Some(right("2026-03-31", "Typing error"))).await, "filed_at");
    assert_eq!(early.1.as_deref(), Some("out_of_range"));
    let f = b.ok("PUT", &mark, Some(right("2026-04-20", "Typing error"))).await;
    assert_eq!(
        (f["status"].as_str(), f["filing"]["reference"].as_str(), f["filing"]["filed_at"].as_str()),
        (Some("filed"), Some("VAT-2026-Q1"), Some("2026-04-20"))
    );
    let was = &f["filing_changes"][0];
    assert_eq!(
        (was["action"].as_str(), was["reference"].as_str(), was["filed_at"].as_str(), was["reason"].as_str()),
        (Some("corrected"), Some("FTA-1"), Some("2026-04-10"), Some("Typing error"))
    );
    let a = b.ok("GET", &account, None).await;
    assert_eq!(
        (a["entries"][0]["on_date"].as_str(), a["obligations"][0]["outstanding"].as_str()),
        (Some("2026-04-20"), Some("45.00"))
    );
    assert_eq!(code(b.call("POST", &purchases, Some(bought("S-2"))).await).1.as_deref(), Some("period_locked"));

    // A payment recorded against it is named and goes first.
    let pay = json!({ "entry": "payment", "kind": "vat", "period_start": "2026-01-01", "on_date": "2026-04-21", "amount": "45" });
    let paid = b.ok("POST", &format!("{account}/entries"), Some(pay)).await;
    let payment = id(paid["entries"].as_array().unwrap().iter().find(|e| e["entry"] == "payment").unwrap());
    let why = json!({ "reason": "Marked by mistake, never filed" });
    let (status, err) = b.call("POST", &back, Some(why.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("tax_account_entries")));
    assert_eq!((err["entries"][0]["id"].as_str(), err["entries"].as_array().unwrap().len()), (Some(&*payment), 1));
    b.ok("DELETE", &format!("{account}/entries/{payment}"), None).await;

    // Approved as before, its period open, no assessment, its files kept and marked, and the integrity check in order.
    let f = b.ok("POST", &back, Some(why.clone())).await;
    assert_eq!((f["status"].as_str(), f["vat"]["payable"].as_str()), (Some("approved"), Some("45.00")));
    assert!(f["approved"].is_object() && f["filing"].is_null(), "{f}");
    assert_eq!(f["filing_changes"][1]["action"], "taken_back");
    assert_eq!(b.ok("GET", &account, None).await["entries"], json!([]));
    let archive = async |b: &mut Browser| {
        let a = b.ok("GET", &format!("{base}/filings/archive"), None).await;
        let of = |p: &Value| (p["name"].as_str().unwrap().to_string(), !p["files"].as_array().unwrap().is_empty());
        a["periods"].as_array().unwrap().iter().map(of).collect::<Vec<_>>()
    };
    let title = "VAT 2026-01-01 – 2026-03-31";
    let kept = archive(&mut b).await;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].0.starts_with(&format!("{title} (taken back ")) && kept[0].1, "{kept:?}");
    assert_eq!(b.ok("GET", &format!("{base}/integrity"), None).await["ok"], true);
    assert_eq!(code(b.call("POST", &back, Some(why.clone())).await).1.as_deref(), Some("not_filed"));

    // Corrected and filed again: 50 - 10 = 40, with files of its own.
    b.ok("POST", &purchases, Some(bought("S-2"))).await;
    b.ok("POST", &format!("{q1}/reopen"), None).await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-22").await;
    assert_eq!(b.ok("GET", &account, None).await["obligations"][0]["outstanding"], "40.00");
    assert!(archive(&mut b).await.iter().any(|(n, files)| n == title && *files));

    // Nothing is taken back from under a later return, a disclosure or closed books.
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let later = code(b.call("POST", &back, Some(why.clone())).await);
    assert_eq!(later, (StatusCode::CONFLICT, Some("later_return_filed".into())));
    let q2 = format!("{base}/filings/vat/2026-04-01");
    let rows = json!([{ "box": "1b", "amount": "240000", "vat": "12000", "note": "Left out" }]);
    let vd = json!({ "rows": rows, "reason": "An invoice was left out", "aware_on": "2026-08-03" });
    let vd = id(&b.ok("POST", &format!("{q2}/disclosures"), Some(vd)).await);
    let held = code(b.call("POST", &format!("{q2}/take-back"), Some(why.clone())).await);
    assert_eq!(held.1.as_deref(), Some("return_disclosed"));
    b.ok("DELETE", &format!("{base}/disclosures/{vd}"), None).await;
    let settings = format!("{base}/ledger/settings");
    b.ok("PUT", &settings, Some(json!({ "books_closed_until": "2026-06-30" }))).await;
    let closed = code(b.call("POST", &format!("{q2}/take-back"), Some(why.clone())).await);
    assert_eq!(closed.1.as_deref(), Some("books_closed"));
    let open = json!({ "books_closed_until": null, "reason": "The return was never filed" });
    b.ok("PUT", &settings, Some(open)).await;
    assert_eq!(b.ok("POST", &format!("{q2}/take-back"), Some(why)).await["status"], "approved");
}

/// A Corporate Tax return's filed mark is taken back the same way: 1,000,000 of profit owes 9% of what exceeds 375,000,
/// 56,250, until then.
#[tokio::test]
async fn a_corporate_tax_mark_is_taken_back() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let journal = json!({ "date": "2025-06-30", "memo": "Income of the year", "lines": [
        { "account": "1010", "debit": "1000000" }, { "account": "4100", "credit": "1000000" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{ct}/approve"), None).await;
    b.ok("POST", &format!("{ct}/mark-filed"), Some(json!({ "reference": "CT-25", "filed_at": "2026-03-01" }))).await;
    let account = format!("{base}/tax-account");
    assert_eq!(b.ok("GET", &account, None).await["obligations"][0]["assessed"], "56250.00");
    let f = b.ok("POST", &format!("{ct}/take-back"), Some(json!({ "reason": "Marked the wrong year" }))).await;
    assert_eq!((f["status"].as_str(), f["ct"]["payable"].as_str()), (Some("approved"), Some("56250.00")));
    assert_eq!(b.ok("GET", &account, None).await["obligations"], json!([]));
}

/// A financial year ending in March, closed for the first time: the checklist looks at it from April, so a draft of
/// December is found. Reopened, the sign-off ends and is kept; the settings cannot close those days without a new one, the
/// checklist gives it.
#[tokio::test]
async fn a_first_close_covers_the_year_and_reopening_ends_its_sign_off() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 3 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let customer = sell(&mut b, &base, "2026-01-02", None, "100").await["customer_id"].clone();
    let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2025-12-10", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] });
    let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(draft)).await);
    let path = format!("{base}/close/2026-03-31");
    let drafts = |c: &Value| {
        let row = c["checks"].as_array().unwrap().iter().find(|x| x["key"] == "draft_invoices").unwrap().clone();
        row["count"].as_u64()
    };
    let c = b.ok("GET", &path, None).await;
    assert_eq!((c["period_start"].as_str(), drafts(&c)), (Some("2025-04-01"), Some(1)), "{c}");
    b.ok("DELETE", &format!("{base}/invoices/{draft}"), None).await;

    let sign = format!("{path}/close");
    let task = |title: &str, at: &Value| json!({ "tasks": [{ "title": title, "assignee": null, "status": "done" }], "updated_at": at });
    let c = b.ok("PUT", &path, Some(task("Count the till", &Value::Null))).await;
    let c = b.ok("POST", &sign, Some(json!({ "updated_at": c["updated_at"] }))).await;
    assert_eq!((c["signed"]["by"].as_str(), c["signed_before"].clone()), (Some("Aisha Owner"), json!([])));
    let settings = format!("{base}/ledger/settings");
    let until = |day: Value| json!({ "books_closed_until": day, "reason": "A late bill" });
    b.ok("PUT", &settings, Some(until(json!("2026-02-28")))).await;
    let c = b.ok("GET", &path, None).await;
    assert_eq!((c["closed"].as_bool(), &c["signed"]), (Some(false), &Value::Null), "{c}");
    assert_eq!(c["signed_before"][0]["by"], "Aisha Owner");
    let c = b.ok("PUT", &path, Some(task("Count the safe", &c["updated_at"]))).await;
    // Not without a new sign-off, to that day or past it; the days before it stay free.
    for day in ["2026-03-31", "2026-04-30"] {
        let refused = b.call("PUT", &settings, Some(until(json!(day)))).await;
        assert_eq!(code(refused), (StatusCode::CONFLICT, Some("sign_off_needed".into())), "{day}");
    }
    b.ok("PUT", &settings, Some(until(json!("2026-03-15")))).await;
    let c = b.ok("POST", &sign, Some(json!({ "updated_at": c["updated_at"] }))).await;
    assert_eq!((c["period_start"].as_str(), c["closed"].as_bool()), (Some("2026-03-16"), Some(true)));
    assert_eq!(
        (c["signed"]["by"].as_str(), c["signed_before"].as_array().map(Vec::len)),
        (Some("Aisha Owner"), Some(1))
    );
}

/// A sale of 20,000 left out of Q1 is corrected in Q2, filed; another of 240,000 is found in August. The errors are
/// independent and add up (Tax Procedures Executive Regulation Art. 10(1)): 1,000 leaves room for 9,000 more in a return,
/// the 12,000 is disclosed from what the first one left, 13,000 in all, and the return that took the first stays filed.
#[tokio::test]
async fn another_error_of_a_corrected_box_is_disclosed() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    sell(&mut b, &base, "2026-02-10", None, "1000000").await;
    file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
    let row = |amount: &str, vat: &str| {
        json!({ "adjustments": {}, "corrections": [
            { "period": "2026-01-01", "box": "1b", "amount": amount, "vat": vat, "note": "Invoice left out" }] })
    };
    b.ok("PUT", &format!("{base}/filings/vat/2026-04-01"), Some(row("20000", "1000"))).await;
    file_vat(&mut b, &base, "2026-04-01", "2026-07-20").await;
    let q3 = format!("{base}/filings/vat/2026-07-01");
    let code_ = "correction_needs_voluntary_disclosure";
    let r = b.ok("PUT", &q3, Some(row("180000", "9000"))).await;
    assert!(has_check(&r, code_).is_none(), "10,000 together: {}", r["checks"]);
    let r = b.ok("PUT", &q3, Some(row("190000", "9500"))).await;
    assert!(has_check(&r, code_).is_some(), "10,500 together: {}", r["checks"]);
    b.ok("PUT", &q3, Some(json!({ "adjustments": {}, "corrections": [] }))).await;

    let body = json!({ "rows": [{ "box": "1b", "amount": "240000", "vat": "12000", "note": "Second invoice" }],
                       "reason": "Another invoice was left out", "aware_on": "2026-08-03" });
    let vd = b.ok("POST", &format!("{base}/filings/vat/2026-01-01/disclosures"), Some(body)).await;
    let vat = |f: &Value| {
        f["boxes"].as_array().unwrap().iter().find(|r| r["box"] == "1b").unwrap()["vat"].as_str().unwrap().to_string()
    };
    let figures = |vd: &Value| (vat(&vd["before"]), vat(&vd["after"]), vd["difference"].as_str().unwrap().to_string());
    let want = ("51000.00".to_string(), "63000.00".to_string(), "12000.00".to_string());
    assert_eq!(figures(&vd), want, "{vd}");
    assert_eq!(vd["route"], "required");
    assert_eq!(vd["before"]["corrected_in_returns"], "1000.00");
    let held = &vd["before"]["corrections_in_returns"][0];
    assert_eq!((&held["return_end"], &held["vat"]), (&json!("2026-06-30"), &json!("1000.00")));
    let path = format!("{base}/disclosures/{}", id(&vd));
    b.ok("POST", &format!("{path}/approve"), None).await;
    let submit = json!({ "reference": "VD-1", "submitted_on": "2026-08-20" });
    b.ok("POST", &format!("{path}/submit"), Some(submit)).await;
    assert_eq!(figures(&b.ok("GET", &path, None).await), want, "as submitted");
    let account = b.ok("GET", &format!("{base}/tax-account"), None).await;
    let owed = account["obligations"].as_array().unwrap().iter().find(|o| o["disclosure_id"] == vd["id"]).unwrap();
    assert_eq!(owed["assessed"], "12000.00", "the 1,000 was paid with Q2");
    // The disclosure restated the return with both: an error found later is measured on its own.
    let r = b.ok("PUT", &q3, Some(row("190000", "9500"))).await;
    assert!(has_check(&r, code_).is_none(), "{}", r["checks"]);
    let back = json!({ "reason": "Marked by mistake" });
    let (status, err) = code(b.call("POST", &format!("{base}/filings/vat/2026-04-01/take-back"), Some(back)).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("return_disclosed")));
}

/// Registered in September with effect from 1 August: two invoices of August were issued out of scope. The first return
/// asks what each was; the sale of 105,000 was taxable with its price holding the VAT (Executive Regulation Art. 7(4),
/// (7)): 100,000 and 5,000 in August's return, the customer owing what it owed. The other was made abroad.
#[tokio::test]
async fn sales_made_before_a_backdated_registration_are_declared() {
    let Some((_, mut b, base, _)) = setup(false).await else { return };
    let mut profile = b.ok("GET", &base, None).await["profile"].clone();
    profile["tin"] = json!("1001234567");
    b.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    let buyer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                        "legal_id": "55", "legal_id_type": "TL", "legal_id_authority": "DET",
                        "address": { "street": "Khalifa St", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = id(&b.ok("POST", &format!("{base}/customers"), Some(buyer)).await);
    let mut sold = Vec::new();
    for (date, price) in [("2026-07-31", "50"), ("2026-08-10", "105000"), ("2026-08-20", "1000")] {
        let body = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": date, "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
            "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "O" }] });
        let draft = id(&b.ok("POST", &format!("{base}/invoices"), Some(body)).await);
        b.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
        sold.push(draft);
    }
    let charge = |n: usize| format!("{base}/invoices/{}/charge-vat", sold[n]);
    let included = json!({ "price": "included" });
    let refused_ = code(b.call("POST", &charge(1), Some(included.clone())).await);
    assert_eq!(refused_, (StatusCode::CONFLICT, Some("nothing_to_charge".into())), "not registered yet");
    let mut profile = b.ok("GET", &base, None).await["profile"].clone();
    (profile["vat_registered"], profile["trn"]) = (json!(true), json!("100123456700003"));
    b.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-08-01",
                           "vat_first_period_end": "2026-10-31", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;

    let ret = format!("{base}/filings/vat/2026-08-01");
    let open =
        |r: &Value| has_check(r, "sales_before_registration").map(|c| (c["severity"].clone(), c["refs"].clone()));
    let r = b.ok("GET", &ret, None).await;
    assert_eq!(open(&r), Some((json!("error"), json!([sold[1], sold[2]]))), "{}", r["checks"]);
    assert_eq!(vat_box(&r, "1b"), ("0.00".into(), "0.00".into()));
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{ret}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (status, err) = code(b.call("POST", &format!("{ret}/approve"), None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("unregistered_sales")));
    let answer = |n: usize| json!({ "adjustments": {}, "out_of_scope_sales": [sold[n]] });
    let bad = refused(b.call("PUT", &ret, Some(answer(0))).await, "out_of_scope_sales");
    assert_eq!(bad.1.as_deref(), Some("invalid"), "July is before the registration");
    let r = b.ok("PUT", &ret, Some(answer(2))).await;
    assert_eq!(open(&r), Some((json!("error"), json!([sold[1]]))));

    assert_eq!(refused(b.call("POST", &charge(1), Some(json!({}))).await, "price").1.as_deref(), Some("required"));
    // The books of August may be closed: nothing posts there.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-08-31" }))).await;
    let done = b.ok("POST", &charge(1), Some(included.clone())).await;
    assert_eq!(done["credit_note"]["totals"]["tax_inclusive"], "105000.00", "{done}");
    let t = &done["invoice"]["totals"];
    assert_eq!(
        (&t["tax_exclusive"], &t["tax_total"], &t["due"]),
        (&json!("100000.00"), &json!("5000.00"), &json!("105000.00"))
    );
    let r = b.ok("GET", &ret, None).await;
    assert_eq!(open(&r), None, "{}", r["checks"]);
    assert_eq!(vat_box(&r, "1b"), ("100000.00".into(), "5000.00".into()));
    assert_eq!(r["vat_accounts"]["ok"], true, "{}", r["vat_accounts"]);
    // Once: 50 + 1,000 + 100,000 sold, 5,000 of VAT, 106,050 owed.
    let today = fiscenvo::filings::today().to_string();
    let mut held = Vec::new();
    for account in ["4000", "2100", "1100"] {
        held.push(balance(&mut b, &base, &today, account).await);
    }
    assert_eq!(held, ["-101050.00", "-5000.00", "106050.00"]);
    // August keeps the sale it had until the credit note of today.
    assert_eq!(balance(&mut b, &base, "2026-08-31", "4000").await, "-106050.00");
    let again = code(b.call("POST", &charge(1), Some(included)).await);
    assert_eq!(again, (StatusCode::CONFLICT, Some("charge_by_hand".into())));
    b.ok("POST", &format!("{ret}/approve"), None).await;
}

/// Work of 10,000, 2,000 more on a debit note, 10,000 with a setup charge of 2,000, and 105,000, all billed in August
/// before a registration from the 1st of that month: each is asked for until its VAT is charged. A credit of the 10,000
/// leaves the charge of 2,000 open. A charge that cannot be issued (the customer is on hold) keeps its sale open, in the
/// return of August, until it is.
#[tokio::test]
async fn a_sale_before_the_registration_waits_until_its_charge_is_issued() {
    let Some((_, mut b, base, _)) = setup(false).await else { return };
    let mut profile = b.ok("GET", &base, None).await["profile"].clone();
    profile["tin"] = json!("1001234567");
    b.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    let buyer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                        "legal_id": "55", "legal_id_type": "TL", "legal_id_authority": "DET",
                        "address": { "street": "Khalifa St", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = id(&b.ok("POST", &format!("{base}/customers"), Some(buyer)).await);
    let line = |name: &str, price: &str| {
        json!([{ "description": name, "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price,
                 "tax_category": "O" }])
    };
    let issue = async |b: &mut Browser, mut draft: Value, changes: Value| {
        for (k, v) in changes.as_object().unwrap() {
            draft[k] = v.clone();
        }
        let path = format!("{base}/invoices/{}", id(&draft));
        b.ok("PUT", &path, Some(draft)).await;
        id(&b.ok("POST", &format!("{path}/issue"), None).await)
    };
    let mut sales = Vec::new();
    for (date, price, setup) in
        [("2026-08-10", "10000", false), ("2026-08-12", "10000", true), ("2026-08-20", "105000", false)]
    {
        let charge = json!([{ "charge": true, "reason": "Setup", "amount": "2000", "tax_category": "O" }]);
        let body = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": date, "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000", "lines": line("Work", price),
            "adjustments": if setup { charge } else { json!([]) } });
        let draft = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
        sales.push(issue(&mut b, draft, json!({})).await);
    }
    let [work, with_setup, big] = &sales[..] else { panic!() };
    let note = b.ok("POST", &format!("{base}/invoices/{work}/debit-note"), None).await;
    let more = issue(&mut b, note, json!({ "issue_date": "2026-08-15", "lines": line("More work", "2000") })).await;
    let credit = b.ok("POST", &format!("{base}/invoices/{with_setup}/credit-note"), None).await;
    issue(&mut b, credit, json!({ "issue_date": "2026-08-16", "adjustments": [] })).await;

    let mut profile = b.ok("GET", &base, None).await["profile"].clone();
    (profile["vat_registered"], profile["trn"]) = (json!(true), json!("100123456700003"));
    b.ok("PUT", &base, Some(json!({ "profile": profile }))).await;
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-08-01",
                           "vat_first_period_end": "2026-10-31", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let ret = format!("{base}/filings/vat/2026-08-01");
    let open = |r: &Value| {
        let rows = has_check(r, "sales_before_registration").map_or(json!([]), |c| c["refs"].clone());
        let mut ids: Vec<String> = serde_json::from_value(rows).unwrap();
        ids.sort();
        ids
    };
    let sorted = |ids: &[&String]| {
        let mut ids: Vec<String> = ids.iter().map(|x| x.to_string()).collect();
        ids.sort();
        ids
    };
    let r = b.ok("GET", &ret, None).await;
    assert_eq!(open(&r), sorted(&[work, &more, with_setup, big]), "{}", r["checks"]);

    // 5% on top of the 10,000 and of the 2,000 more.
    let charge = |sale: &str| format!("{base}/invoices/{sale}/charge-vat");
    let on_top = json!({ "price": "on_top" });
    for sale in [work, &more] {
        b.ok("POST", &charge(sale), Some(on_top.clone())).await;
    }
    let r = b.ok("GET", &ret, None).await;
    assert_eq!(vat_box(&r, "1b"), ("12000.00".into(), "600.00".into()));
    assert_eq!(open(&r), sorted(&[with_setup, big]));
    // Credited in part, the setup charge is billed again by hand.
    let (status, err) = code(b.call("POST", &charge(with_setup), Some(on_top)).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("charge_by_hand")));
    let credit = b.ok("POST", &format!("{base}/invoices/{with_setup}/credit-note"), None).await;
    issue(&mut b, credit, json!({ "adjustments": [], "lines": line("Setup", "2000") })).await;

    b.ok("PUT", &format!("{base}/sales/settings"), Some(json!({ "credit": { "mode": "block" } }))).await;
    let hold = async |b: &mut Browser, on: bool| {
        let path = format!("{base}/customers/{buyer}");
        let mut c = b.ok("GET", &path, None).await;
        c["credit_hold"] = json!(on);
        b.ok("PUT", &path, Some(c)).await;
    };
    hold(&mut b, true).await;
    let included = json!({ "price": "included" });
    let done = b.ok("POST", &charge(big), Some(included.clone())).await;
    assert_eq!(
        (&done["credit_note"]["status"], &done["invoice"]["status"], &done["refused"]["error"]),
        (&json!("issued"), &json!("draft"), &json!("credit_hold")),
        "{done}"
    );
    let draft = id(&done["invoice"]);
    let waits = async |b: &mut Browser, r: Value| {
        assert_eq!(open(&r), sorted(&[big]), "{}", r["checks"]);
        let row = has_check(&r, "sales_before_registration").unwrap()["detail"][0].clone();
        assert_eq!(row["charge"], json!(draft));
        let (status, err) = code(b.call("POST", &format!("{ret}/approve"), None).await);
        assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("unregistered_sales")));
    };
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{ret}/confirm"), Some(json!({ "item": item }))).await;
    }
    let r = b.ok("GET", &ret, None).await;
    waits(&mut b, r).await;
    let outside = json!({ "adjustments": {}, "out_of_scope_sales": [big] });
    let r = b.ok("PUT", &ret, Some(outside)).await;
    waits(&mut b, r).await;
    let (status, err) = code(b.call("POST", &charge(big), Some(included)).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("charge_draft")));
    let path = format!("{base}/invoices/{draft}");
    let (status, err) = code(b.call("DELETE", &path, None).await);
    assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("charge_not_issued")));
    hold(&mut b, false).await;
    b.ok("POST", &format!("{path}/issue"), None).await;
    let r = b.ok("GET", &ret, None).await;
    assert_eq!(open(&r), Vec::<String>::new(), "{}", r["checks"]);
    // 12,000 and 600 with 100,000 and 5,000.
    assert_eq!(vat_box(&r, "1b"), ("112000.00".into(), "5600.00".into()));
    b.ok("POST", &format!("{ret}/approve"), None).await;
}

/// Two returns approved with corrections of the first one, 1,000 and 9,500: each fits the AED 10,000 alone, together they
/// do not. Whichever is filed first, the other is refused until its correction is taken out (or was filed as approved),
/// for VAT and Excise. The 9,500 go in a disclosure, which keeps its route once submitted.
#[tokio::test]
async fn corrections_of_two_approved_returns_are_added_up_as_they_are_filed() {
    for (kind, later, first) in [("vat", ["2026-04-01", "2026-07-01"], 0), ("vat", ["2026-04-01", "2026-07-01"], 1)]
        .into_iter()
        .chain([("excise", ["2026-02-01", "2026-03-01"], 0), ("excise", ["2026-02-01", "2026-03-01"], 1)])
    {
        let Some((_, mut b, base, _)) = setup(true).await else { return };
        let checklist: Vec<&str> = match kind {
            "vat" => fiscenvo::filings::VAT_CHECKLIST.to_vec(),
            _ => fiscenvo::excise::CHECKLIST.to_vec(),
        };
        if kind == "vat" {
            sell(&mut b, &base, "2026-02-10", None, "1000000").await;
            file_vat(&mut b, &base, "2026-01-01", "2026-04-20").await;
        } else {
            let excise = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                                 "activities": ["importer"], "export_evidence": true });
            b.ok("PUT", &format!("{base}/excise/settings"), Some(excise)).await;
        }
        let path = |n: usize| format!("{base}/filings/{kind}/{}", later[n]);
        let approve = async |b: &mut Browser, n: usize, rows: Value| {
            b.ok("PUT", &path(n), Some(json!({ "adjustments": {}, "corrections": rows }))).await;
            for item in &checklist {
                b.ok("POST", &format!("{}/confirm", path(n)), Some(json!({ "item": item }))).await;
            }
            b.ok("POST", &format!("{}/approve", path(n)), None).await;
        };
        for (n, amount, vat) in [(0, "20000", "1000"), (1, "190000", "9500")] {
            let box_ = if kind == "vat" { "1b" } else { "1" };
            let rows =
                json!([{ "period": "2026-01-01", "box": box_, "amount": amount, "vat": vat, "note": "Left out" }]);
            approve(&mut b, n, rows).await;
        }
        let mark = json!({ "reference": "FTA-2", "filed_at": "2026-10-20" });
        b.ok("POST", &format!("{}/mark-filed", path(first)), Some(mark.clone())).await;
        let second = path(1 - first);
        let (status, err) = code(b.call("POST", &format!("{second}/mark-filed"), Some(mark.clone())).await);
        assert_eq!((status, err.as_deref()), (StatusCode::CONFLICT, Some("correction_limit")), "{kind} {first}");
        if first == 1 {
            // It went to the FTA like that before anybody noticed.
            let mut mark = mark.clone();
            mark["accept_changes"] = json!(true);
            assert_eq!(b.ok("POST", &format!("{second}/mark-filed"), Some(mark)).await["status"], "filed");
            continue;
        }
        b.ok("POST", &format!("{second}/reopen"), None).await;
        approve(&mut b, 1, json!([])).await;
        b.ok("POST", &format!("{second}/mark-filed"), Some(mark)).await;
        if kind != "vat" {
            continue;
        }
        let body = json!({ "rows": [{ "box": "1b", "amount": "190000", "vat": "9500", "note": "Left out" }],
                           "reason": "An invoice was left out", "aware_on": "2026-10-21" });
        let vd = b.ok("POST", &format!("{base}/filings/vat/2026-01-01/disclosures"), Some(body)).await;
        assert_eq!((&vd["difference"], &vd["route"]), (&json!("9500.00"), &json!("required")), "10,500 together");
        let path = format!("{base}/disclosures/{}", id(&vd));
        b.ok("POST", &format!("{path}/approve"), None).await;
        let submit = json!({ "reference": "VD-1", "submitted_on": "2026-10-25" });
        b.ok("POST", &format!("{path}/submit"), Some(submit)).await;
        let vd = b.ok("GET", &path, None).await;
        assert_eq!((&vd["status"], &vd["route"]), (&json!("submitted"), &json!("required")));
    }
}
