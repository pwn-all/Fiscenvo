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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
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
    owner.ok("POST", &format!("{base}/payroll/runs/{pay_run}/approve"), None).await;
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
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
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
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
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
    // Saves waiting for that lock can hold every database connection: the one holding it reads on its own.
    let url_db = std::env::var("DATABASE_URL_TEST").unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect(&url_db)
        .await
        .unwrap();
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
    common::wait_blocked(&db, 2, "pg_advisory_xact_lock").await;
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
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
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
    let note = id(&owner.ok("POST", &format!("{base}/invoices/{}/credit-note", id(&paid)), None).await);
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

async fn download(b: &Browser, path: &str) -> Vec<u8> {
    let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("GET", path, "", true)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "{path}");
    axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()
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
    b.app = app(AppState::new(sqlx::PgPool::connect(&url).await.unwrap(), cfg));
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

/// A file import and a purchase typed in at the same moment take the same lock (2.17): whichever takes it first
/// records the bill, and the other sees it, so the document is recorded once.
#[tokio::test]
async fn an_import_and_a_purchase_typed_in_at_once() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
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

    // A supplier's e-credit note dated in the filed quarter but received now counts on the day it is received.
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
    assert_eq!((late["credit_note"].as_bool(), late["date"].as_str()), (Some(true), Some(today.as_str())), "{late}");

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

/// RD crosswalk D4: income booked straight from a bank line reaches the return by its VAT treatment (box 5 exempt by
/// default, box 4 zero-rated, out of scope in no box) and the FAF supply listing; VAT accounts take no manual journal.
#[tokio::test]
async fn income_from_bank_lines_reaches_the_return() {
    let Some((_, mut b, base, _)) = setup(true).await else { return };
    let bank = format!("{base}/bank");
    let account = b
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })))
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               10/02/2026;DEPOSIT INTEREST;I1;;1000.00;1000.00\n11/02/2026;DIVIDEND;D1;;500.00;1500.00\n\
               12/02/2026;EXPORT COMMISSION;Z1;;300.00;1800.00\n13/02/2026;INTEREST REVERSAL;I2;100.00;;1700.00\n";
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
    for (r, vat) in [("I1", None), ("D1", Some("out_of_scope")), ("Z1", Some("zero")), ("I2", None)] {
        b.ok("POST", &categorise(r), Some(json!({ "account": "4100", "vat": vat }))).await;
    }
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    let amount = |b: &str| {
        q1["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == b).unwrap()["amount"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!((amount("5"), amount("4")), ("900.00".to_string(), "300.00".to_string()), "interest less its reversal");
    let check = q1["checks"].as_array().unwrap().iter().find(|c| c["code"] == "bank_income").unwrap();
    assert_eq!(check["count"], 3, "the dividend is out of scope: {check}");
    // The FAF lists them and still reconciles with the return.
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-01-01&to=2026-03-31"), None).await;
    assert_eq!(faf["summary"]["supplies"]["ok"], true, "{}", faf["summary"]);
    let content = faf["content"].as_str().unwrap();
    for row in [
        ",10-02-2026,I1,1,DEPOSIT INTEREST,1000.00,0.00,EX,",
        ",12-02-2026,Z1,1,EXPORT COMMISSION,300.00,0.00,ZR,",
        ",13-02-2026,I2,1,INTEREST REVERSAL,-100.00,0.00,EX,",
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
/// listings; above AED 10,000 of payable tax for one period the return warns that a voluntary disclosure is needed.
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
    assert_eq!((&c["severity"], &c["refs"]), (&json!("warning"), &json!(["2026-01-01"])));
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
