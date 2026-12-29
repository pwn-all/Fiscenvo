//! End-to-end test of bank accounts, statement import (CSV, MT940, CAMT.053) and reconciliation.
//! `DATABASE_URL_TEST=postgres://… cargo test --test bank` (skipped when unset).

mod common;
#[path = "scenarios/support.rs"]
mod support;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

async fn issue(b: &mut Browser, base: &str, customer: &Value) -> Value {
    let body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                       "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let d = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await
}

const CSV: &str = "Gulf Trust Bank Account Statement\nAccount;AE070331234567890123456\n\n\
Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
05/12/2026;\"TT FROM OASIS RETAIL INV-00001\";R1;;1,050.00;2,050.00\n\
06/12/2026;DEWA ELECTRICITY;R2;1,050.00;;1,000.00\n\
07/12/2026;SALIK TOPUP;R3;100.00;;900.00\n\
07/12/2026;MONTHLY ACCOUNT FEE;R4;26.25;;873.75\n\
08/12/2026;TRANSFER FROM CLIENT;R5;;1,050.00;1,923.75\n";

const MT940: &str = ":20:STMT\n:25:AE070331234567890123456\n:28C:2/1\n:60F:C261208AED1923,75\n\
:61:2612091209D315,00NMSCNONREF\n:86:CAREEM BUSINESS RIDES\n\
:61:2612101210C40,00NINTNONREF\n:86:INTEREST\n:62F:C261210AED1648,75\n-";

const CAMT: &str = r#"<?xml version="1.0"?><Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.08"><BkToCstmrStmt><Stmt>
<Acct><Id><IBAN>AE460260001015333439601</IBAN></Id><Ccy>AED</Ccy></Acct>
<Ntry><Amt Ccy="AED">12.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><BookgDt><Dt>2026-12-11</Dt></BookgDt><AcctSvcrRef>C1</AcctSvcrRef>
<AddtlNtryInf>SMS ALERT FEE</AddtlNtryInf></Ntry></Stmt></BkToCstmrStmt></Document>"#;

fn lines_by_ref(list: &Value) -> std::collections::HashMap<String, Value> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["reference"].as_str().or(t["description"].as_str()).unwrap().to_string(), t.clone()))
        .collect()
}

#[tokio::test]
async fn bank_import_and_reconciliation() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), pw).await;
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
    let bank = format!("{base}/bank");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let inv1 = issue(&mut ceo, &base, &customer).await;
    let inv2 = issue(&mut ceo, &base, &customer).await;
    assert_eq!(
        (inv1["number"].as_str(), inv1["totals"]["tax_inclusive"].as_str()),
        (Some("INV-00001"), Some("1050.00"))
    );
    let expense = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-12-04", "supplier_name": "Dubai Electricity & Water Authority", "document_number": "DEWA-99",
                         "description": "Electricity", "category": "utilities", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
                         "treatment": "standard" })),
        )
        .await;

    // --- Accounts ------------------------------------------------------------------------------
    let (status, err) = ceo
        .call("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main", "iban": "AE070331234567890123457" })))
        .await;
    assert_eq!((status, err["fields"]["iban"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_iban")));
    let (status, err) =
        ceo.call("POST", &format!("{bank}/accounts"), Some(json!({ "name": "USD", "currency": "USD" }))).await;
    assert_eq!((status, err["fields"]["exchange_rate"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let acc = ceo
        .ok(
            "POST",
            &format!("{bank}/accounts"),
            Some(json!({ "name": "Gulf Trust Bank current", "bank": "Gulf Trust Bank", "iban": "AE07 0331 2345 6789 0123 456", "opening_balance": "1000" })),
        )
        .await;
    assert_eq!((acc["ledger_code"].as_str(), acc["iban"].as_str()), (Some("1010"), Some("AE070331234567890123456")));
    let acc_id = acc["id"].as_str().unwrap().to_string();
    let usd = ceo
        .ok(
            "POST",
            &format!("{bank}/accounts"),
            Some(json!({ "name": "USD", "currency": "USD", "exchange_rate": "3.6725" })),
        )
        .await;
    assert_eq!(usd["ledger_code"], "1011");

    // --- Rules ---------------------------------------------------------------------------------
    let (status, _) =
        ceo.call("POST", &format!("{bank}/rules"), Some(json!({ "contains": "fee", "account": "9999" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{bank}/rules"),
            Some(json!({ "contains": "salary", "direction": "in", "supplier": "X", "category": "rent" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "expense rules are for money out");
    ceo.ok("POST", &format!("{bank}/rules"), Some(json!({ "contains": "salik", "account": "6600", "auto": true })))
        .await;

    // --- CSV import: preview, automation, duplicates ---------------------------------------------
    let import =
        |format: Option<&str>, content: &str| json!({ "content": content, "format": format, "filename": "statement" });
    let p = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/preview"), Some(import(None, CSV))).await;
    assert_eq!((p["format"].as_str(), p["new"].as_u64(), p["duplicates"].as_u64()), (Some("csv"), Some(5), Some(0)));
    assert_eq!((p["mapping"]["header_row"].as_u64(), p["mapping"]["debit"].as_u64()), (Some(2), Some(3)));
    assert_eq!(p["lines"][1]["amount"], "-1050.00");
    let r = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(None, CSV))).await;
    assert_eq!(r["imported"], 5);
    assert_eq!((r["automation"]["rules"].as_u64(), r["automation"]["invoices"].as_u64()), (Some(1), Some(1)), "{r}");
    let paid = ceo.ok("GET", &format!("{base}/invoices/{}", inv1["id"].as_str().unwrap()), None).await;
    assert_eq!(paid["payment_status"], "paid");
    assert_eq!(paid["payments"].as_array().unwrap().len(), 1, "exactly one payment recorded");
    assert_eq!(paid["payments"][0]["method"], "30");
    assert!(paid["payments"][0]["reference"].as_str().unwrap().starts_with("R1 · "), "the bank reference and the line");
    // The automation's lease is released before the answer (B166): a second import at once runs its automation too.
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM job_leases WHERE key = $1")
        .bind(format!("automate:bank:{cid}"))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(held, 0, "the automation lease outlived the import");
    let again = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(None, CSV))).await;
    assert_eq!((again["imported"].as_u64(), again["duplicates"].as_u64()), (Some(0), Some(5)));
    assert!(again["automation"]["skipped"].is_null(), "{again}");
    let mapped = ceo.ok("GET", &format!("{bank}/accounts"), None).await;
    assert_eq!(mapped["accounts"][0]["has_mapping"], true, "the CSV mapping is remembered");

    let list = ceo.ok("GET", &format!("{bank}/transactions?account_id={acc_id}"), None).await;
    let tx = lines_by_ref(&list);
    assert_eq!((tx["R1"]["status"].as_str(), tx["R1"]["by"].as_str()), (Some("matched"), Some("auto")));
    assert_eq!((tx["R3"]["status"].as_str(), tx["R3"]["account"].as_str()), (Some("categorised"), Some("6600")));
    for r in ["R2", "R4", "R5"] {
        assert_eq!(tx[r]["status"], "unmatched", "{r}");
    }
    let id = |r: &str| tx[r]["id"].as_str().unwrap().to_string();

    // --- Expense match ---------------------------------------------------------------------------
    let s = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", id("R2")), None).await;
    assert_eq!(
        (s[0]["kind"].as_str(), s[0]["id"].as_str(), s[0]["confidence"].as_str()),
        (Some("expense"), expense["id"].as_str(), Some("high"))
    );
    let m = ceo
        .ok(
            "POST",
            &format!("{bank}/transactions/{}/match", id("R2")),
            Some(json!({ "links": [{ "kind": "expense", "id": expense["id"] }] })),
        )
        .await;
    assert_eq!(m["status"], "matched");
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{bank}/transactions/{}/match", id("R2")),
            Some(json!({ "links": [{ "kind": "expense", "id": expense["id"] }] })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")));

    // --- Invoice allocation must equal the line; then a manual match ------------------------------
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{bank}/transactions/{}/match", id("R5")),
            Some(json!({ "links": [{ "kind": "invoice", "id": inv2["id"], "amount": "500" }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount"))
    );
    let accepted = ceo.ok("POST", &format!("{bank}/accept-suggestions"), Some(json!({}))).await;
    assert_eq!(accepted["matched"], 0, "an anonymous transfer is not a clear match");
    ceo.ok(
        "POST",
        &format!("{bank}/transactions/{}/match", id("R5")),
        Some(json!({ "links": [{ "kind": "invoice", "id": inv2["id"] }] })),
    )
    .await;
    assert_eq!(
        ceo.ok("GET", &format!("{base}/invoices/{}", inv2["id"].as_str().unwrap()), None).await["payment_status"],
        "paid"
    );

    // --- Categorise --------------------------------------------------------------------------------
    let (status, _) = ceo
        .call("POST", &format!("{bank}/transactions/{}/categorise", id("R4")), Some(json!({ "account": "1010" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "a line cannot be posted to its own bank account");
    let c = ceo
        .ok("POST", &format!("{bank}/transactions/{}/categorise", id("R4")), Some(json!({ "account": "7100" })))
        .await;
    assert_eq!(c["status"], "categorised");

    // --- Undo: reconciliation then import -----------------------------------------------------------
    let batch = r["import_id"].as_str().unwrap();
    let (status, _) = ceo.call("DELETE", &format!("{bank}/imports/{batch}"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "reconciled lines protect their import");
    let undone = ceo.ok("POST", &format!("{bank}/transactions/{}/reset", id("R1")), None).await;
    assert_eq!(undone["status"], "unmatched");
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", inv1["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (inv["payment_status"].as_str(), inv["payments"].as_array().unwrap().len()),
        (Some("unpaid"), 0),
        "the payment is removed"
    );
    let accepted = ceo.ok("POST", &format!("{bank}/accept-suggestions"), Some(json!({ "account_id": acc_id }))).await;
    assert_eq!(accepted["matched"], 1, "amount + number + name is a clear match");

    // --- MT940 and an expense created from a line -------------------------------------------------
    let r2 = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(None, MT940))).await;
    assert_eq!(r2["imported"], 2);
    let list = ceo.ok("GET", &format!("{bank}/transactions?status=unmatched"), None).await;
    let rides =
        list["items"].as_array().unwrap().iter().find(|t| t["description"] == "CAREEM BUSINESS RIDES").unwrap().clone();
    assert_eq!(rides["amount"], "-315.00");
    let made = ceo
        .ok(
            "POST",
            &format!("{bank}/transactions/{}/expense", rides["id"].as_str().unwrap()),
            Some(json!({ "date": "2026-12-09", "supplier_name": "Careem", "description": "Rides", "category": "travel", "currency": "AED",
                         "net_amount": "300", "vat_amount": "15", "treatment": "standard" })),
        )
        .await;
    assert_eq!(
        (made["transaction"]["status"].as_str(), made["expense"]["supplier_name"].as_str()),
        (Some("matched"), Some("Careem"))
    );

    // --- CAMT.053: account warning and undo of an unreconciled import ------------------------------
    let p = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/preview"), Some(import(None, CAMT))).await;
    assert_eq!((p["format"].as_str(), p["warnings"][0].as_str()), (Some("camt053"), Some("other_account")));
    assert_eq!(p["lines"][0]["amount"], "-12.00");
    let r3 = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(Some("camt053"), CAMT))).await;
    assert_eq!(r3["imported"], 1);
    let (status, _) = ceo.call("DELETE", &format!("{bank}/imports/{}", r3["import_id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // --- A line reconciled once is voided and kept with its history when its import is undone --------
    let r4 = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(Some("camt053"), CAMT))).await;
    assert_eq!(r4["imported"], 1, "the untouched line went with its import");
    let batch4 = r4["import_id"].as_str().unwrap().to_string();
    let list = ceo.ok("GET", &format!("{bank}/transactions?status=unmatched"), None).await;
    let fee = list["items"].as_array().unwrap().iter().find(|t| t["import_id"] == batch4.as_str()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{bank}/transactions/{fee}/categorise"), Some(json!({ "account": "7100" }))).await;
    ceo.ok("POST", &format!("{bank}/transactions/{fee}/reset"), None).await;
    let (status, _) = ceo.call("DELETE", &format!("{bank}/imports/{batch4}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let kept: (bool, bool) =
        sqlx::query_as("SELECT voided_at IS NOT NULL, import_id IS NULL FROM bank_transactions WHERE id = $1::uuid")
            .bind(&fee)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(kept, (true, true), "voided, not deleted");
    let history = ceo.ok("GET", &format!("{base}/history/bank_transactions/{fee}"), None).await;
    assert_eq!(history.as_array().unwrap().len(), 2, "categorised, then undone: {history}");
    let listed = ceo.ok("GET", &format!("{bank}/transactions"), None).await;
    assert!(listed["items"].as_array().unwrap().iter().all(|t| t["id"] != fee.as_str()), "out of the lists");
    let (status, _) =
        ceo.call("POST", &format!("{bank}/transactions/{fee}/categorise"), Some(json!({ "account": "7100" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "and out of reconciliation");
    // The statement imported again brings the line back as a new one; an untouched import still goes whole.
    let r5 = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(Some("camt053"), CAMT))).await;
    assert_eq!((r5["imported"].as_i64(), r5["duplicates"].as_i64()), (Some(1), Some(0)));
    let (status, _) = ceo.call("DELETE", &format!("{bank}/imports/{}", r5["import_id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // --- Balances -------------------------------------------------------------------------------
    let accounts = ceo.ok("GET", &format!("{bank}/accounts"), None).await;
    let main = &accounts["accounts"][0];
    // 1000 opening + 1050 - 1050 - 100 - 26.25 + 1050 - 315 + 40
    assert_eq!((main["balance"].as_str(), main["statement_balance"].as_str()), (Some("1648.75"), Some("1648.75")));
    assert_eq!(main["counts"]["unmatched"], 1, "only the interest line is left");
    assert!(accounts["ledger_accounts"].as_array().unwrap().iter().any(|a| a["code"] == "1011"));

    // --- Permissions ------------------------------------------------------------------------------
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("viewer-{run}@falcon.ae"), "role": "viewer" })),
        )
        .await;
    let mut viewer = Browser::new(&app);
    viewer.register("Vera", &format!("viewer-{run}@falcon.ae"), pw).await;
    viewer.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    viewer.ok("GET", &format!("{bank}/accounts"), None).await;
    viewer.ok("GET", &format!("{bank}/transactions"), None).await;
    assert_eq!(
        viewer.call("POST", &format!("{bank}/accounts"), Some(json!({ "name": "X" }))).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        viewer.call("POST", &format!("{bank}/transactions/{}/reset", id("R2")), None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        viewer.call("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(None, CSV))).await.0,
        StatusCode::FORBIDDEN
    );

    // --- Key rotation keeps lines readable and duplicate detection working -------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let after = ceo.ok("GET", &format!("{bank}/transactions?account_id={acc_id}"), None).await;
    assert_eq!(after["total"], 7);
    let again = ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import(None, CSV))).await;
    assert_eq!(again["duplicates"], 5);
    let (status, _) = ceo.call("DELETE", &format!("{bank}/accounts/{acc_id}"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "an account with reconciled lines cannot be deleted");
}

/// A line is reconciled once, for what it says: a wrong amount cannot pay an imported bill, two matches
/// at once give one 409, and a retry reuses the payment an interrupted match left instead of adding one.
#[tokio::test]
async fn bank_match_is_exact_and_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("once-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, bank) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/bank"));
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let (x, y) = (issue(&mut ceo, &base, &customer).await, issue(&mut ceo, &base, &customer).await);
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-11-20", "supplier_name": "Gulf Supplies", "document_number": "B-1", "description": "Stock",
                         "category": "other", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" })),
        )
        .await;
    let bill_id = bill["id"].as_str().unwrap().to_string();
    // A bill to pay later, dated in books closed before its payment (below).
    let later = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-11-25", "supplier_name": "Desert Ink", "document_number": "DI-9", "description": "Ink",
                         "category": "office", "currency": "AED", "net_amount": "95.24", "vat_amount": "4.76", "treatment": "standard",
                         "paid_at": ahead(6), "payment_method": "bank_transfer" })),
        )
        .await;
    // An open bill brought over at a cut-over (docs/MIGRATION.md): the bank match is its payment.
    sqlx::query("UPDATE expenses SET imported_cutover = '2026-11-30' WHERE id = $1::uuid")
        .bind(&bill_id)
        .execute(&db)
        .await
        .unwrap();
    let acc = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current" }))).await;
    let statement = "Transaction Date;Description;Ref No.;Debit;Credit\n29/11/2026;GULF SUPPLIES;P0;1,050.00;\n\
                     05/12/2026;GULF SUPPLIES;P1;100.00;\n\
                     06/12/2026;GULF SUPPLIES;P2;1,050.00;\n07/12/2026;TRANSFER FROM CLIENT;C1;;1,050.00\n\
                     08/12/2026;GULF SUPPLIES;P3;1,500.00;\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", acc["id"].as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "statement" })),
    )
    .await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let line = |r: &str| tx[r]["id"].as_str().unwrap().to_string();
    let matching = |r: &str| format!("{bank}/transactions/{}/match", line(r));

    // Money out: an imported bill is paid by what a line allocates to it, never more than it owes (a part payment
    // leaves the rest open: tests/suppliers.rs).
    let to_bill = |amount: Option<&str>| json!({ "links": [{ "kind": "expense", "id": bill_id, "amount": amount }] });
    let (status, err) = ceo.call("POST", &matching("P3"), Some(to_bill(Some("1500")))).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("bill_amount_mismatch")),
        "AED 1,500 is more than the AED 1,050 it owes"
    );
    let (status, err) = ceo.call("POST", &matching("P1"), Some(to_bill(Some("1050")))).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount"))
    );
    // Paying the bill out of a larger withdrawal would leave AED 450 of it unaccounted for.
    let (status, err) = ceo.call("POST", &matching("P3"), Some(to_bill(Some("1050")))).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount")),
        "{err}"
    );
    // Open at the cut-over: no line of that day or before paid it (the payment would not post).
    let (status, err) = ceo.call("POST", &matching("P0"), Some(to_bill(None))).await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("before_cutover")));
    let bill_path = format!("{base}/expenses/{bill_id}");
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], Value::Null, "nothing was paid");
    assert_eq!(ceo.ok("POST", &matching("P2"), Some(to_bill(None))).await["status"], "matched");
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], "2026-12-06");

    // Money in: two different matches of one line at once; one wins, nothing lands on the other invoice.
    let to = |inv: &Value| json!({ "links": [{ "kind": "invoice", "id": inv["id"] }] });
    let (path, reset) = (matching("C1"), format!("{bank}/transactions/{}/reset", line("C1")));
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &path, Some(to(&x))), tab.call("POST", &path, Some(to(&y))));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    let (x_path, y_path) = (
        format!("{base}/invoices/{}", x["id"].as_str().unwrap()),
        format!("{base}/invoices/{}", y["id"].as_str().unwrap()),
    );
    let paid = |v: &Value| v["payments"].as_array().unwrap().len();
    let both = paid(&ceo.ok("GET", &x_path, None).await) + paid(&ceo.ok("GET", &y_path, None).await);
    assert_eq!(both, 1, "one payment in total");
    ceo.ok("POST", &reset, None).await;
    assert_eq!(paid(&ceo.ok("GET", &x_path, None).await) + paid(&ceo.ok("GET", &y_path, None).await), 0);

    // A match interrupted after recording its payment: the retry reuses it, or replaces it when the
    // amount changed, and never adds a second one.
    let leftover = |amount: &str| json!({ "date": "2026-12-07", "amount": amount, "method": "30", "reference": format!("C1 · {}", line("C1")) });
    let pay = format!("{x_path}/payments");
    let left = ceo.ok("POST", &pay, Some(leftover("1050"))).await["payments"][0]["id"].clone();
    let m = ceo.ok("POST", &path, Some(to(&x))).await;
    let inv = ceo.ok("GET", &x_path, None).await;
    assert_eq!((paid(&inv), inv["payment_status"].as_str()), (1, Some("paid")));
    assert_eq!(m["links"][0]["payment_id"], left, "the payment is reused");
    ceo.ok("POST", &reset, None).await;
    ceo.ok("POST", &pay, Some(leftover("400"))).await;
    ceo.ok("POST", &path, Some(to(&x))).await;
    let inv = ceo.ok("GET", &x_path, None).await;
    assert_eq!((paid(&inv), inv["payments"][0]["amount"].as_str()), (1, Some("1050.00")), "replaced: {inv}");

    // Paid early in an open period, a bill dated in closed books: only its payment moves, so the match is allowed.
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    let early = json!({ "links": [{ "kind": "expense", "id": later["id"] }] });
    assert_eq!(ceo.ok("POST", &matching("P1"), Some(early)).await["status"], "matched");
    let later = ceo.ok("GET", &format!("{base}/expenses/{}", later["id"].as_str().unwrap()), None).await;
    assert_eq!(later["paid_at"], "2026-12-05");
}

/// A withdrawal that settles an imported bill must add up exactly: each bill once, self-assessed VAT
/// left out, supplier credits netted. A reset never races an in-flight match, and a bill in the trash
/// loses the payment of a line that is reset, so restoring it does not bring the payment back.
#[tokio::test]
async fn bank_bill_settlement_allocations() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("settle-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, bank) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/bank"));
    let path = format!("{base}/expenses");
    let mut expense = async |body: Value| ceo.ok("POST", &path, Some(body)).await["id"].as_str().unwrap().to_string();
    let bill = expense(
        json!({ "date": "2026-11-20", "supplier_name": "Gulf Supplies", "description": "Stock", "category": "other",
                               "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" }),
    )
    .await;
    let credit = expense(json!({ "date": "2026-12-01", "supplier_name": "Gulf Supplies", "description": "Returned stock", "category": "other",
                                 "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard", "credit_note": true }))
    .await;
    let cloud = expense(json!({ "date": "2026-12-01", "supplier_name": "Cloud Inc", "supplier_country": "US", "description": "Hosting",
                                "category": "other", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "reverse_charge" }))
    .await;
    let cash_credit = expense(json!({ "date": "2026-12-01", "supplier_name": "Gulf Supplies", "description": "Refunded in cash", "category": "other",
                                      "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard", "credit_note": true,
                                      "payment_method": "cash" }))
    .await;
    let pending_credit = expense(json!({ "date": "2026-12-01", "supplier_name": "Gulf Supplies", "description": "Awaiting approval", "category": "other",
                                         "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard", "credit_note": true }))
    .await;
    sqlx::query("UPDATE expenses SET imported_cutover = '2026-11-30' WHERE id = $1::uuid")
        .bind(&bill)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE expenses SET approval = 'pending' WHERE id = $1::uuid")
        .bind(&pending_credit)
        .execute(&db)
        .await
        .unwrap();
    let acc = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current" }))).await;
    let statement = "Transaction Date;Description;Ref No.;Debit;Credit\n05/12/2026;GULF SUPPLIES;P1;1,050.00;\n\
                     06/12/2026;GULF SUPPLIES;P2;2,100.00;\n07/12/2026;GULF SUPPLIES;P3;945.00;\n\
                     08/12/2026;GULF SUPPLIES;P4;1,150.00;\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", acc["id"].as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "statement" })),
    )
    .await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let line = |r: &str| tx[r]["id"].as_str().unwrap().to_string();
    let act = |r: &str, what: &str| format!("{bank}/transactions/{}/{what}", line(r));
    let link = |id: &str, amount: Option<&str>| json!({ "kind": "expense", "id": id, "amount": amount });
    let bill_path = format!("{base}/expenses/{bill}");

    // The same bill twice would let AED 2,100 leave the bank while only AED 1,050 is paid in the books.
    let twice = json!({ "links": [link(&bill, Some("1050")), link(&bill, Some("1050"))] });
    let (status, err) = ceo.call("POST", &act("P2", "match"), Some(twice)).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("duplicate")),
        "{err}"
    );
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], Value::Null);

    // A credit refunded in cash, or not booked yet (pending approval), leaves the bank's AED 1,050
    // in the books: it cannot explain why only AED 945 left the bank.
    for other in [&cash_credit, &pending_credit] {
        let (status, err) = ceo
            .call("POST", &act("P3", "match"), Some(json!({ "links": [link(&bill, Some("1050")), link(other, None)] })))
            .await;
        assert_eq!(
            (status, err["fields"]["links"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount")),
            "{err}"
        );
    }
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], Value::Null);

    // A supplier credit of AED 105 nets against the bill: AED 945 leaves the bank.
    let netted = json!({ "links": [link(&bill, Some("1050")), link(&credit, None)] });
    assert_eq!(ceo.ok("POST", &act("P3", "match"), Some(netted)).await["status"], "matched");
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], "2026-12-07");
    ceo.ok("POST", &act("P3", "reset"), None).await;

    // Reverse-charge VAT goes to the FTA, not the supplier: AED 1,050 + AED 100 is the withdrawal.
    let with_cloud = json!({ "links": [link(&bill, Some("1050")), link(&cloud, None)] });
    assert_eq!(ceo.ok("POST", &act("P4", "match"), Some(with_cloud)).await["status"], "matched");
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], "2026-12-08");

    // A match still writing its documents holds the line: a reset now would undo them under it.
    let key = format!("bank-line:{}", line("P4"));
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(&key)
    .execute(&db)
    .await
    .unwrap();
    let (status, err) = ceo.call("POST", &act("P4", "reset"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")), "{err}");
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], "2026-12-08", "the settlement stays");
    sqlx::query("DELETE FROM job_leases WHERE key = $1").bind(&key).execute(&db).await.unwrap();
    ceo.ok("POST", &act("P4", "reset"), None).await;
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], Value::Null);

    // A matched opening bill must keep its settlement and its place in the opening journal.
    assert_eq!(
        ceo.ok("POST", &act("P1", "match"), Some(json!({ "links": [link(&bill, None)] }))).await["status"],
        "matched"
    );
    let (status, err) = ceo.call("DELETE", &bill_path, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("opening_balance")));
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], "2026-12-05");
    // An earlier version could have put it in the trash. Reset still removes that payment.
    sqlx::query("UPDATE expenses SET deleted_at = now() WHERE id = $1::uuid").bind(&bill).execute(&db).await.unwrap();
    ceo.ok("POST", &act("P1", "reset"), None).await;
    let (status, err) = ceo.call("POST", &format!("{base}/trash/expense/{bill}/restore"), None).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("opening_deleted")),
        "imported again instead"
    );
    sqlx::query("UPDATE expenses SET deleted_at = NULL WHERE id = $1::uuid").bind(&bill).execute(&db).await.unwrap();
    assert_eq!(ceo.ok("GET", &bill_path, None).await["paid_at"], Value::Null, "the old payment does not come back");
}

/// A bank match retires the invoice's Stripe link, but switches it off at Stripe only after the line is
/// released: up to 20 slow Stripe calls must not outlast the line's ten-minute lease while it writes.
#[tokio::test]
async fn bank_match_calls_stripe_outside_the_line_lock() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // Fake Stripe: one answer for every call; a link deactivation notes whether the line is locked.
    let key = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let locked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
    let (k, l, pool) = (key.clone(), locked.clone(), db.clone());
    let stripe = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let (k, l, pool) = (k.clone(), l.clone(), pool.clone());
        async move {
            if uri.path().starts_with("/v1/payment_links/") {
                let key = k.lock().unwrap().clone();
                let held: bool =
                    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM job_leases WHERE key = $1 AND until > now())")
                        .bind(key)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                l.lock().unwrap().push(held);
            }
            axum::Json(json!({ "id": "plink_1", "url": "https://buy.stripe.com/test_1", "data": [] }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = test_config(url);
    cfg.stripe_api_url = format!("http://{}", listener.local_addr().unwrap());
    cfg.plugins.key = None; // Payment Links (not on demand): the link is switched off at Stripe
    tokio::spawn(async move { axum::serve(listener, stripe).await.unwrap() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("stripe-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, bank) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/bank"));
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let inv = issue(&mut ceo, &base, &customer).await;
    let inv_path = format!("{base}/invoices/{}", inv["id"].as_str().unwrap());
    let settings = json!({ "provider": "stripe", "secret_key": "rk_test_123" });
    ceo.ok("PUT", &format!("{base}/payment-settings"), Some(settings)).await;
    assert_eq!(ceo.ok("POST", &format!("{inv_path}/payment-link"), None).await["online_payment"]["active"], true);
    let acc = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current" }))).await;
    let statement = "Transaction Date;Description;Ref No.;Debit;Credit\n07/12/2026;TRANSFER FROM CLIENT;C1;;1,050.00\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", acc["id"].as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "statement" })),
    )
    .await;
    let line = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await)["C1"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    *key.lock().unwrap() = format!("bank-line:{line}");
    let links = json!({ "links": [{ "kind": "invoice", "id": inv["id"] }] });
    assert_eq!(ceo.ok("POST", &format!("{bank}/transactions/{line}/match"), Some(links)).await["status"], "matched");
    assert_eq!(ceo.ok("GET", &inv_path, None).await["online_payment"]["active"], false);
    assert_eq!(*locked.lock().unwrap(), [false], "switched off once, with the line released");
}

/// Bank account codes are allocated once each (around custom accounts) and belong to the chart; a transfer
/// between accounts in two currencies books its spread; a new rate leaves posted lines alone; two lines
/// never settle one bill; reverse-charge expenses from rules self-assess their VAT; an import undone while
/// a line of it is categorised never leaves a categorised line behind.
#[tokio::test]
async fn bank_codes_fx_and_races() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("fx-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, bank) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/bank"));

    // --- Codes: around a custom account, distinct when created at once, part of the chart ----------
    ceo.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({ "code": "1011", "name": "Float", "type": "asset" })),
    )
    .await;
    let main = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main" }))).await;
    assert_eq!(main["ledger_code"], "1010");
    let (accounts, mut tab) = (format!("{bank}/accounts"), ceo.clone());
    let (usd, savings) = tokio::join!(
        ceo.ok("POST", &accounts, Some(json!({ "name": "USD", "currency": "USD", "exchange_rate": "3.6725" }))),
        tab.ok("POST", &accounts, Some(json!({ "name": "Savings" })))
    );
    let (usd_code, savings_code) = (usd["ledger_code"].as_str().unwrap(), savings["ledger_code"].as_str().unwrap());
    let mut codes = [usd_code, savings_code];
    codes.sort();
    assert_eq!(codes, ["1012", "1013"], "the custom 1011 is skipped, each account has its own code");
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/ledger/accounts"),
            Some(json!({ "code": usd_code, "name": "X", "type": "asset" })),
        )
        .await;
    assert_eq!((status, err["fields"]["code"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("taken")));
    let chart = ceo.ok("GET", &format!("{base}/ledger/settings"), None).await;
    assert!(chart["accounts"].as_array().unwrap().iter().any(|a| a["code"] == usd_code && a["name"] == "USD"));
    let opening = json!({ "date": "2026-12-01", "memo": "Savings opening", "lines": [
        { "account": savings_code, "debit": "500" }, { "account": "3000", "credit": "500" }] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(opening)).await;

    // --- A USD → AED transfer: AED 36,725 at the book rate left, AED 36,400 arrived ----------------
    let import = |id: &Value, content: &str| {
        (
            format!("{bank}/accounts/{}/import", id["id"].as_str().unwrap()),
            json!({ "content": content, "filename": "s" }),
        )
    };
    let head = "Transaction Date;Description;Ref No.;Debit;Credit\n";
    let (path, body) = import(&usd, &format!("{head}05/12/2026;TRANSFER TO MAIN;U1;10,000.00;\n"));
    ceo.ok("POST", &path, Some(body)).await;
    ceo.ok(
        "POST",
        &format!("{bank}/rules"),
        Some(json!({ "contains": "aws emea", "direction": "out", "supplier": "Amazon Web Services EMEA",
                     "category": "software", "treatment": "reverse_charge", "auto": true })),
    )
    .await;
    let (path, body) = import(
        &main,
        &format!(
            "{head}06/12/2026;TRANSFER FROM USD;A1;;36,400.00\n07/12/2026;GULF SUPPLIES;P1;1,050.00;\n\
             07/12/2026;GULF SUPPLIES 2;P2;1,050.00;\n08/12/2026;AWS EMEA;W1;100.00;\n"
        ),
    );
    ceo.ok("POST", &path, Some(body)).await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let line = |r: &str| format!("{bank}/transactions/{}", tx[r]["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{}/categorise", line("U1")), Some(json!({ "account": "1010" }))).await;
    ceo.ok("POST", &format!("{}/categorise", line("A1")), Some(json!({ "account": usd_code }))).await;
    let tb = async |b: &mut Browser| {
        let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-06"), None).await;
        assert_eq!(tb["total_debit"], tb["total_credit"]);
        tb["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let n = |k: &str| r[k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
                (r["code"].as_str().unwrap().to_string(), (n("debit") - n("credit")).to_string())
            })
            .collect::<std::collections::HashMap<_, _>>()
    };
    let before = tb(&mut ceo).await;
    assert_eq!(
        (before["1010"].as_str(), before[usd_code].as_str(), before["7300"].as_str()),
        ("36400.00", "-36725.00", "325.00"),
        "the AED account shows what arrived, the spread is an FX loss: {before:?}"
    );
    // A new rate is for lines categorised from now on.
    let renamed = json!({ "name": "USD", "currency": "USD", "exchange_rate": "3.70" });
    ceo.ok("PUT", &format!("{bank}/accounts/{}", usd["id"].as_str().unwrap()), Some(renamed)).await;
    assert_eq!(tb(&mut ceo).await, before, "posted lines keep their rate");

    // --- Reverse charge from a rule: the 5% is self-assessed -------------------------------------
    let expenses = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let aws = expenses.as_array().unwrap().iter().find(|e| e["supplier_name"] == "Amazon Web Services EMEA").unwrap();
    assert_eq!(
        (aws["treatment"].as_str(), aws["net_amount"].as_str(), aws["vat_amount"].as_str()),
        (Some("reverse_charge"), Some("100.00"), Some("5.00"))
    );

    // --- Two lines matched to one bill at once: one wins ----------------------------------------
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-12-07", "supplier_name": "Gulf Supplies", "document_number": "G-7", "description": "Stock",
                         "category": "other", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" })),
        )
        .await;
    let to_bill = json!({ "links": [{ "kind": "expense", "id": bill["id"] }] });
    let (p1, p2, mut tab) = (format!("{}/match", line("P1")), format!("{}/match", line("P2")), ceo.clone());
    let (a, b) =
        tokio::join!(ceo.call("POST", &p1, Some(to_bill.clone())), tab.call("POST", &p2, Some(to_bill.clone())));
    assert_eq!([a.0, b.0].iter().filter(|s| **s == StatusCode::OK).count(), 1, "{} / {}", a.1, b.1);
    let matched = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions?status=matched"), None).await);
    assert_eq!(["P1", "P2"].iter().filter(|r| matched.contains_key(**r)).count(), 1, "one line settles the bill");

    // --- Undoing an import while one of its lines is categorised ---------------------------------
    let (path, body) = import(&main, &format!("{head}09/12/2026;BANK FEE;X1;12.00;\n"));
    let imported = ceo.ok("POST", &path, Some(body)).await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let categorise = format!("{bank}/transactions/{}/categorise", tx["X1"]["id"].as_str().unwrap());
    let undo = format!("{bank}/imports/{}", imported["import_id"].as_str().unwrap());
    let mut tab = ceo.clone();
    let (c, u) = tokio::join!(
        ceo.call("POST", &categorise, Some(json!({ "account": "7100" }))),
        tab.call("DELETE", &undo, None)
    );
    let left = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions?status=categorised"), None).await);
    let fee_posted = left.contains_key("X1");
    assert!(
        (u.0 == StatusCode::NO_CONTENT && !fee_posted) || (u.0 == StatusCode::CONFLICT && fee_posted),
        "undone and gone, or refused and kept: {:?} {} / {:?} {}",
        c.0,
        c.1,
        u.0,
        u.1
    );
}

/// What a reconciliation records is money of the statement's own account: a customer's payment, an imported
/// bill's settlement and an expense made from a line post to that bank account's ledger code, not 1010. The
/// bill's paid date, written as an edit of it is saved, keeps that edit.
#[tokio::test]
async fn bank_payments_post_to_the_line_account() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("split-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, bank) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/bank"));
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let inv = issue(&mut ceo, &base, &customer).await;
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-11-20", "supplier_name": "Gulf Supplies", "document_number": "B-1", "description": "Stock",
                         "category": "other", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" })),
        )
        .await;
    let bill_id: uuid::Uuid = bill["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE expenses SET imported_cutover = '2026-11-30' WHERE id = $1")
        .bind(bill_id)
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main" }))).await;
    let savings = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Savings" }))).await;
    let code = savings["ledger_code"].as_str().unwrap().to_string();
    assert_ne!(code, "1010");
    let statement = "Transaction Date;Description;Ref No.;Debit;Credit\n05/12/2026;TRANSFER FROM CLIENT;C1;;1,050.00\n\
                     06/12/2026;GULF SUPPLIES;P1;1,050.00;\n07/12/2026;DEWA ELECTRICITY;D1;105.00;\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", savings["id"].as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "statement" })),
    )
    .await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let line = |r: &str| format!("{bank}/transactions/{}", tx[r]["id"].as_str().unwrap());
    ceo.ok(
        "POST",
        &format!("{}/match", line("C1")),
        Some(json!({ "links": [{ "kind": "invoice", "id": inv["id"] }] })),
    )
    .await;

    // The bill is edited (its notes) while the match settles it: the edit, saved first, is kept.
    let sealed = "SELECT data FROM expenses WHERE id = $1";
    let before: Vec<u8> = sqlx::query_scalar(sealed).bind(bill_id).fetch_one(&db).await.unwrap();
    let edited = json!({ "date": "2026-11-20", "supplier_name": "Gulf Supplies", "document_number": "B-1", "description": "Stock",
                         "category": "other", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard",
                         "notes": "Edited meanwhile" });
    ceo.ok("PUT", &format!("{base}/expenses/{bill_id}"), Some(edited)).await;
    let after: Vec<u8> = sqlx::query_scalar(sealed).bind(bill_id).fetch_one(&db).await.unwrap();
    sqlx::query("UPDATE expenses SET data = $2 WHERE id = $1").bind(bill_id).bind(&before).execute(&db).await.unwrap();
    let mut edit = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM expenses WHERE id = $1 FOR UPDATE").bind(bill_id).execute(&mut *edit).await.unwrap();
    let (mut tab, path) = (ceo.clone(), format!("{}/match", line("P1")));
    let to_bill = json!({ "links": [{ "kind": "expense", "id": bill_id }] });
    let settle = tokio::spawn(async move { tab.call("POST", &path, Some(to_bill)).await });
    let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                   AND wait_event_type = 'Lock' AND query LIKE '%expenses%')";
    let until_waiting = async {
        while !sqlx::query_scalar::<_, bool>(waiting).fetch_one(&db).await.unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), until_waiting).await.expect("the match waits on the bill");
    sqlx::query("UPDATE expenses SET data = $2, updated_at = now() WHERE id = $1")
        .bind(bill_id)
        .bind(&after)
        .execute(&mut *edit)
        .await
        .unwrap();
    edit.commit().await.unwrap();
    let (status, body) = settle.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    let paid = ceo.ok("GET", &format!("{base}/expenses/{bill_id}"), None).await;
    assert_eq!((paid["paid_at"].as_str(), paid["notes"].as_str()), (Some("2026-12-06"), Some("Edited meanwhile")));

    let draft = json!({ "date": "2026-12-07", "supplier_name": "DEWA", "description": "Electricity", "category": "utilities",
                        "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard" });
    ceo.ok("POST", &format!("{}/expense", line("D1")), Some(draft)).await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    let balance = |c: &str| {
        tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == c).map(|r| {
            let n = |k: &str| r[k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
            (n("debit") - n("credit")).to_string()
        })
    };
    assert_eq!(balance(&code).as_deref(), Some("-105.00"), "in 1,050, out 1,050 and 105: {tb}");
    assert_eq!(balance("1010"), None, "nothing moved on the main account: {tb}");
}

/// A capitalised bill paid later by matching its bank line: the payment is a purchase of property, plant and equipment
/// (investing, IAS 7.16(a)), its VAT included, not operating, as when such a purchase is paid on its day; the booking
/// itself moved no cash.
#[tokio::test]
async fn bank_payment_of_a_capitalised_bill_is_investing() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut ceo, base, _, acc) = falcon(&app, "capex").await;
    let bill = json!({ "date": "2026-11-20", "supplier_name": "Gulf Motors", "document_number": "V-1", "description": "Van",
                       "category": "other", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard",
                       "capitalize": true, "useful_life_months": 36 });
    let bill = ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let tx = statement(&mut ceo, &base, &acc, "06/12/2026;GULF MOTORS;V1;1,050.00;\n").await;
    let link = json!({ "links": [{ "kind": "expense", "id": bill["id"] }] });
    let matched = format!("{base}/bank/transactions/{}/match", tx["V1"]["id"].as_str().unwrap());
    assert_eq!(ceo.ok("POST", &matched, Some(link)).await["status"], "matched");
    let cf = ceo
        .ok("GET", &format!("{base}/ledger/reports/statement?kind=cash_flow&from=2026-11-01&to=2026-12-31"), None)
        .await;
    let row = |key: &str| {
        let r = cf["rows"].as_array().unwrap().iter().find(|r| r["key"] == key && r["kind"] != "heading");
        r.map_or(dec("0"), |r| dec(r["amounts"][0].as_str().unwrap()))
    };
    assert_eq!(
        (row("purchases"), row("investing_activities"), row("operating_activities")),
        (dec("-1050"), dec("-1050"), dec("0")),
        "{cf}"
    );
}

/// A signed-in owner's company (Falcon Trading, Dubai), its first bank account (1010, AED) and a customer.
async fn falcon(app: &axum::Router, who: &str) -> (Browser, String, Value, String) {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(app);
    ceo.register("Aisha", &format!("{who}-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let acc = json!({ "name": "Current", "iban": "AE070331234567890123456" });
    let acc = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(acc)).await;
    (ceo, base, customer, acc["id"].as_str().unwrap().to_string())
}

/// An invoice of 60 days ago to the wrong customer, paid by a bank line 40 days ago: credited and re-issued to the right
/// one. The new invoice states the day of the supply, or none in closed books or where that day belongs to an earlier VAT
/// return (the credit note counts in today's), and then says which it left off; the line pays it
/// on its own day either way, without a second VAT, and the books end as if it had been right at once.
#[tokio::test]
async fn a_payment_follows_the_invoice_that_replaces_a_wrong_one() {
    // The months of a VAT return; none set: each month counts as one.
    for (closed, months) in [(false, Some(12)), (true, Some(12)), (false, Some(1)), (false, None)] {
        let Some((_db, mut b, base, wrong, acc)) = bank_fixture("replaced").await else { return };
        let right = json!({ "kind": "business", "name": "Desert Rose", "legal_name": "Desert Rose LLC", "trn": "100222333400003",
            "address": { "street": "Corniche", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
        let right = b.ok("POST", &format!("{base}/customers"), Some(right)).await;
        let (supplied, paid) = (ahead(-60), ahead(-40));
        let calendar = |months: i32| {
            json!({ "vat_period_months": months, "vat_first_period_start": format!("{}-01", &supplied[..7]),
                    "ct_year_end_month": 12 })
        };
        if let Some(months) = months {
            b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(months))).await;
        }
        let csv = {
            let d: Vec<&str> = paid.split('-').collect();
            format!("{}/{}/{};DESERT ROSE;R1;;1050.00\n", d[2], d[1], d[0])
        };
        let line = statement(&mut b, &base, &acc, &csv).await["R1"]["id"].as_str().unwrap().to_string();
        let line = format!("{base}/bank/transactions/{line}");
        let first = sale(&mut b, &base, &wrong, &supplied, "1000").await;
        let link = |id: &Value| json!({ "links": [{ "kind": "invoice", "id": id }] });
        b.ok("POST", &format!("{line}/match"), Some(link(&first["id"]))).await;
        if closed {
            let close = json!({ "books_closed_until": ahead(-50) });
            b.ok("PUT", &format!("{base}/ledger/settings"), Some(close)).await;
        }
        let first = format!("{base}/invoices/{}", first["id"].as_str().unwrap());
        let mut draft = b.ok("POST", &format!("{first}/reissue"), Some(json!({}))).await["draft"].clone();
        let said = (draft["supply_date"].as_str(), draft["supply_dropped"].as_str());
        let day = Some(supplied.as_str());
        assert_eq!(said, if closed || months != Some(12) { (None, day) } else { (day, None) }, "{draft}");
        draft["customer_id"] = right["id"].clone();
        // Twice as much sold in the closed case: only what the first invoice declared was paid before it.
        draft["lines"][0]["quantity"] = json!(if closed { "2" } else { "1" });
        let new = format!("{base}/invoices/{}", draft["id"].as_str().unwrap());
        b.ok("PUT", &new, Some(draft.clone())).await;
        let issued = b.ok("POST", &format!("{new}/issue"), None).await;
        let stated = day.filter(|_| closed || months != Some(12));
        assert_eq!(
            (issued["supply_dropped"].as_str(), &issued["issued_late_days"]),
            (stated, &Value::Null),
            "{issued}"
        );
        b.ok("POST", &format!("{line}/reset"), None).await;
        b.ok("POST", &format!("{line}/match"), Some(link(&draft["id"]))).await;
        let settled = b.ok("GET", &new, None).await;
        assert_eq!(settled["payments"][0]["date"], paid, "on its own day");
        // Bank 1,050, sales 1,000 and VAT 50; nobody owes anything. Twice as much: 2,000, 100, and 1,050 owed.
        let twice = if closed { ["1050", "-2000", "-100", "1050"] } else { ["1050", "-1000", "-50", "0"] };
        for (code, want) in ["1010", "4000", "2100", "1100"].into_iter().zip(twice) {
            assert_eq!(balance(&mut b, &base, &ahead(0), code).await, dec(want), "{code}, closed: {closed}");
        }
        if months.is_none() {
            // A calendar set afterwards finds the VAT in the month of the supply, and none in this one: -50 and 50.
            b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(1))).await;
            for (day, vat) in [(&supplied, "50"), (&ahead(0), "0")] {
                let r = b.ok("GET", &format!("{base}/filings/vat/{}-01", &day[..7]), None).await;
                let boxes = r["vat"]["boxes"].as_array().unwrap().iter();
                // Boxes 1a to 1g.
                let sales = boxes.filter(|x| matches!(x["box"].as_str().unwrap().as_bytes(), [b'1', b'a'..=b'g']));
                let sum: rust_decimal::Decimal = sales.filter_map(|x| x["vat"].as_str()).map(dec).sum();
                assert_eq!(sum, dec(vat), "{day}: {}", r["vat"]["boxes"]);
            }
        }
        if closed {
            // A receipt beyond the first invoice's 1,050 before the new one is an advance.
            let more = json!({ "date": paid, "amount": "1", "method": "30" });
            let (status, err) = b.call("POST", &format!("{new}/payments"), Some(more)).await;
            assert_eq!(
                (status, err["fields"]["date"].as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, Some("advance_required"))
            );
        }
    }
}

/// The summary invoice of a month whose VAT return came before, credited and re-issued: the copy keeps the month as what it was
/// for, is no summary invoice and says which day it left off. It is issued, and all of the 1,000 stays in that month, the
/// credit note and the copy cancelling out today.
#[tokio::test]
async fn a_summary_invoice_of_an_earlier_return_is_re_issued() {
    let Some((_db, mut b, base, customer, _)) = bank_fixture("summary").await else { return };
    let this = fiscenvo::invoices::today().replace_day(1).unwrap();
    let last = this.previous_day().unwrap();
    let first = last.replace_day(1).unwrap().to_string();
    let last = last.to_string();
    let sale = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": last, "supply_date": last,
        "period_start": first, "period_end": last, "currency": "AED", "payment_means": "30", "transaction_flags": "00010000",
        "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let sale = b.ok("POST", &format!("{base}/invoices"), Some(sale)).await;
    let sale = format!("{base}/invoices/{}", sale["id"].as_str().unwrap());
    b.ok("POST", &format!("{sale}/issue"), None).await;
    let draft = b.ok("POST", &format!("{sale}/reissue"), Some(json!({}))).await["draft"].clone();
    assert_eq!(
        (&draft["transaction_flags"], &draft["supply_date"], &draft["supply_dropped"], &draft["period_end"]),
        (&json!("00000000"), &Value::Null, &json!(last), &json!(last))
    );
    let copy = b.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (&copy["supply_date"], &copy["supply_dropped"]),
        (&Value::Null, &json!(last)),
        "stated, not counted there"
    );
    for day in [&last, &ahead(0)] {
        assert_eq!(balance(&mut b, &base, day, "4000").await, dec("-1000"), "{day}");
        assert_eq!(balance(&mut b, &base, day, "2100").await, dec("-50"), "{day}");
    }
}

/// The debit-less-credit balance of `code` in the accrual trial balance at `as_of`.
async fn balance(b: &mut Browser, base: &str, as_of: &str, code: &str) -> rust_decimal::Decimal {
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
    let d = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    tb["rows"].as_array().unwrap().iter().filter(|r| r["code"] == code).map(|r| d(&r["debit"]) - d(&r["credit"])).sum()
}

/// `days` after today (UAE time): a purchase saved with a payment date ahead is a bill due then, with one already
/// passed a purchase paid that day.
fn ahead(days: i64) -> String {
    (fiscenvo::invoices::today() + time::Duration::days(days)).to_string()
}

fn dec(s: &str) -> rust_decimal::Decimal {
    s.parse().unwrap()
}

/// USD 1,000 held at 3.6725 and restated at 3.70 on 31 March: 27.50 unrealised. Once April is closed, no edit of the
/// account and no account opened with a balance then moves that day; a name, a rate for later lines and an account opened
/// later do not touch it.
#[tokio::test]
async fn closed_books_keep_what_a_revaluation_restated() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url)));
    let (mut b, base, ..) = falcon(&app, "closed-fx").await;
    let accounts = format!("{base}/bank/accounts");
    let usd = |balance: &str, from: &str| json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.6725", "opening_balance": balance, "opening_date": from });
    let one = b.ok("POST", &accounts, Some(usd("1000", "2026-01-01"))).await;
    let account = format!("{accounts}/{}", one["id"].as_str().unwrap());
    let run = json!({ "date": "2026-03-31", "rates": { "USD": "3.70" } });
    b.ok("POST", &format!("{base}/ledger/fx-revaluations"), Some(run)).await;
    assert_eq!(balance(&mut b, &base, "2026-03-31", "7310").await, dec("-27.50"));
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-04-30" }))).await;
    let mut euros = usd("1000", "2026-01-01");
    euros["currency"] = json!("EUR");
    for (method, path, body) in [
        ("PUT", &account, usd("100000", "2026-01-01")),
        ("PUT", &account, usd("1000", "2026-04-15")),
        ("PUT", &account, euros.clone()),
        ("POST", &accounts, usd("500", "2026-01-01")),
    ] {
        let (status, err) = b.call(method, path, Some(body.clone())).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{body}: {err}");
    }
    let mut renamed = usd("1000", "2026-01-01");
    (renamed["name"], renamed["exchange_rate"]) = (json!("Dollars, main"), json!("3.68"));
    b.ok("PUT", &account, Some(renamed)).await;
    b.ok("POST", &accounts, Some(usd("500", "2026-05-01"))).await;
    b.ok("POST", &accounts, Some(euros)).await;
    assert_eq!(balance(&mut b, &base, "2026-03-31", "7310").await, dec("-27.50"));
}

/// B011: a write runs to its end when the client goes away. A bank match whose request is dropped after 1 ms still
/// records the payment with the line (the line matched and the invoice paid together); a second match of the same
/// invoice is answered `already_linked`-style (`amount_exceeds_due`), never "being matched". Mark-sent of a batch its
/// credit note covers, dropped at once, still ends paid.
#[tokio::test]
async fn bank_writes_finish_when_the_client_disconnects() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, customer, acc) = falcon(&app, "disconnect").await;
    let (bank, inv) = (format!("{base}/bank"), issue(&mut ceo, &base, &customer).await);
    let statement = "Date,Description,Amount\n2026-12-05,TT OASIS RETAIL,1050.00\n2026-12-06,TT OASIS AGAIN,1050.00\n";
    ceo.ok("POST", &format!("{bank}/accounts/{acc}/import"), Some(json!({ "content": statement }))).await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let line = tx["TT OASIS RETAIL"]["id"].as_str().unwrap().to_string();
    let body = json!({ "links": [{ "kind": "invoice", "id": inv["id"] }] }).to_string();
    let req = ceo.request("POST", &format!("{bank}/transactions/{line}/match"), &body, true);
    use tower::ServiceExt;
    let cut = tokio::time::timeout(std::time::Duration::from_millis(1), app.clone().oneshot(req)).await;
    assert!(cut.is_err(), "the client went away before the answer");
    let inv_url = format!("{base}/invoices/{}", inv["id"].as_str().unwrap());
    let mut done = false;
    for _ in 0..200 {
        let l = ceo.ok("GET", &format!("{bank}/transactions?status=matched"), None).await;
        let paid = ceo.ok("GET", &inv_url, None).await["payment_status"] == "paid";
        let matched = l["items"].as_array().unwrap().iter().any(|t| t["id"] == line.as_str());
        if matched && paid {
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(done, "the match ran to its end");
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "1010").await, dec("1050.00"));
    let again = tx["TT OASIS AGAIN"]["id"].as_str().unwrap().to_string();
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{bank}/transactions/{again}/match"),
            Some(json!({ "links": [{ "kind": "invoice", "id": inv["id"] }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("amount_exceeds_due"))
    );

    // A batch its credit note covers (nothing for a bank line to pay): sent and dropped at once, it ends paid.
    ceo.ok(
        "POST",
        &format!("{base}/suppliers"),
        Some(json!({ "name": "Omicron Ltd", "iban": "AE110300000000555666777" })),
    )
    .await;
    let doc = |number: &str, credit: bool| {
        json!({ "date": "2026-12-01", "supplier_name": "Omicron Ltd", "document_number": number,
        "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5",
        "treatment": "standard", "credit_note": credit, "paid_at": ahead(16), "payment_method": "bank_transfer" })
    };
    let bill = ceo.ok("POST", &format!("{base}/expenses"), Some(doc("OM-1", false))).await;
    ceo.ok("POST", &format!("{base}/expenses"), Some(doc("OM-C1", true))).await;
    let batch = ceo
        .ok("POST", &format!("{base}/payment-batches"), Some(json!({ "account_id": acc, "expense_ids": [bill["id"]] })))
        .await;
    assert_eq!(batch["total"], "0.00", "{batch}");
    let b = batch["id"].as_str().unwrap();
    let req = ceo.request("POST", &format!("{base}/payment-batches/{b}/mark-sent"), "", true);
    let _ = tokio::time::timeout(std::time::Duration::from_millis(1), app.clone().oneshot(req)).await;
    let mut status = String::new();
    for _ in 0..200 {
        status =
            ceo.ok("GET", &format!("{base}/payment-batches/{b}"), None).await["status"].as_str().unwrap().to_string();
        if status == "paid" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(status, "paid", "sent and settled, though nobody waited for the answer");
}

/// B064 and B063 on the bank side. Cheques recorded into undeposited funds (1170) on 5 and 6 December are deposited
/// by one line on 8 December: suggested together, matched as recorded payments (`payment`), 1170 nets to zero and
/// the bank is debited on the 8th; a second line cannot reconcile them again (`409 already_reconciled`); undoing the
/// line puts them back in 1170. A transfer typed on its invoice (1010) moves to the line's account and date. A USD
/// invoice at 3.6725 paid AED 3,680 into the AED account books a 7.50 gain.
#[tokio::test]
async fn bank_matches_recorded_receipts_and_other_currencies() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, customer, acc) = falcon(&app, "receipts").await;
    let bank = format!("{base}/bank");
    let second = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Savings" }))).await;
    assert_eq!(second["ledger_code"], "1011");
    let (a, b, c) = (
        issue(&mut ceo, &base, &customer).await,
        issue(&mut ceo, &base, &customer).await,
        issue(&mut ceo, &base, &customer).await,
    );
    let pay = |inv: &Value| format!("{base}/invoices/{}/payments", inv["id"].as_str().unwrap());
    // Deposit accounts: a bank account, cash, undeposited funds; nothing else.
    let (status, err) = ceo
        .call(
            "POST",
            &pay(&a),
            Some(json!({ "date": "2026-12-05", "amount": "1050", "method": "20", "account": "1100" })),
        )
        .await;
    assert_eq!((status, err["fields"]["account"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let (status, err) = ceo
        .call("POST", &pay(&a), Some(json!({ "date": "2026-12-05", "amount": "1050", "method": "20", "rate": "3.7" })))
        .await;
    assert_eq!(
        (status, err["fields"]["rate"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "AED: no rate"
    );
    ceo.ok("POST", &pay(&a), Some(json!({ "date": "2026-12-05", "amount": "1050", "method": "20", "reference": "CHQ 101", "account": "1170" }))).await;
    ceo.ok("POST", &pay(&b), Some(json!({ "date": "2026-12-06", "amount": "1050", "method": "20", "reference": "CHQ 102", "account": "1170" }))).await;
    ceo.ok(
        "POST",
        &pay(&c),
        Some(json!({ "date": "2026-12-03", "amount": "1050", "method": "30", "reference": "TT-77" })),
    )
    .await;
    assert_eq!(balance(&mut ceo, &base, "2026-12-07", "1170").await, dec("2100.00"));
    let statement =
        "Date,Description,Amount\n2026-12-08,CHEQUE DEPOSIT 2 ITEMS,2100.00\n2026-12-09,CHEQUE DEPOSIT AGAIN,2100.00\n";
    ceo.ok("POST", &format!("{bank}/accounts/{acc}/import"), Some(json!({ "content": statement }))).await;
    let savings = "Date,Description,Amount\n2026-12-04,TT-77 OASIS RETAIL,1050.00\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", second["id"].as_str().unwrap()),
        Some(json!({ "content": savings })),
    )
    .await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let id = |d: &str| tx[d]["id"].as_str().unwrap().to_string();
    let sugg = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", id("CHEQUE DEPOSIT 2 ITEMS")), None).await;
    let set = sugg
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "payment" && s["links"].is_array())
        .unwrap_or_else(|| panic!("{sugg}"));
    let links = set["links"].clone();
    assert_eq!(links.as_array().unwrap().len(), 2, "{set}");
    ceo.ok(
        "POST",
        &format!("{bank}/transactions/{}/match", id("CHEQUE DEPOSIT 2 ITEMS")),
        Some(json!({ "links": links })),
    )
    .await;
    assert_eq!(balance(&mut ceo, &base, "2026-12-07", "1170").await, dec("2100.00"), "in hand until the deposit");
    assert_eq!(balance(&mut ceo, &base, "2026-12-08", "1170").await, dec("0"));
    assert_eq!(balance(&mut ceo, &base, "2026-12-08", "1010").await, dec("2100.00"));
    // A deposited payment is taken back by undoing the line, not deleted on its own.
    let pid = format!(
        "{base}/invoices/{}/payments/{}",
        links[0]["id"].as_str().unwrap(),
        links[0]["payment_id"].as_str().unwrap()
    );
    let (status, err) = ceo.call("DELETE", &pid, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("payment_linked")));
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{bank}/transactions/{}/match", id("CHEQUE DEPOSIT AGAIN")),
            Some(json!({ "links": links })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")), "{err}");
    ceo.ok("POST", &format!("{bank}/transactions/{}/reset", id("CHEQUE DEPOSIT 2 ITEMS")), None).await;
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "1170").await, dec("2100.00"), "undone: in hand again");
    // The transfer typed on its invoice (1010, 3 December) arrived in savings on the 4th: its reference is in the
    // bank's text, so the import's automation matched it, moving it to the line's account and date.
    assert_eq!(
        (tx["TT-77 OASIS RETAIL"]["status"].as_str(), tx["TT-77 OASIS RETAIL"]["by"].as_str()),
        (Some("matched"), Some("auto"))
    );
    let c_url = format!("{base}/invoices/{}", c["id"].as_str().unwrap());
    let moved = ceo.ok("GET", &c_url, None).await;
    assert_eq!(
        (moved["payments"][0]["date"].as_str(), moved["payments"][0]["account"].as_str()),
        (Some("2026-12-04"), Some("1011"))
    );
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "1011").await, dec("1050.00"));
    let moved_url = format!("{c_url}/payments/{}", moved["payments"][0]["id"].as_str().unwrap());
    let (status, err) = ceo.call("DELETE", &moved_url, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("payment_linked")));
    ceo.ok("POST", &format!("{bank}/transactions/{}/reset", id("TT-77 OASIS RETAIL")), None).await;
    let back = ceo.ok("GET", &c_url, None).await;
    assert_eq!(
        (back["payments"][0]["date"].as_str(), back["payments"][0]["account"].as_str()),
        (Some("2026-12-03"), None)
    );
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "1011").await, dec("0"));
    let tt = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", id("TT-77 OASIS RETAIL")), None).await;
    assert_eq!((tt[0]["kind"].as_str(), tt[0]["confidence"].as_str()), (Some("payment"), Some("high")), "{tt}");

    // Between claim and the first line write, deletion must contend on the same payment.
    let key = format!("bank-doc:{}", moved["payments"][0]["id"].as_str().unwrap());
    let lease = fiscenvo::try_lock(&db, &key).await.unwrap().unwrap();
    let (status, _) = ceo.call("DELETE", &moved_url, None).await;
    lease.release().await;
    assert_eq!(status, StatusCode::CONFLICT);
    ceo.ok("DELETE", &moved_url, None).await;

    // B063: a USD invoice paid in dirhams. Matched without its dollar amount: refused.
    let usd = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "USD",
                      "exchange_rate": "3.6725", "payment_means": "30", "transaction_flags": "00000000",
                      "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                 "unit_price": "952.38", "tax_category": "S" }] });
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(usd)).await;
    let inv = ceo.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
    assert_eq!(inv["totals"]["tax_inclusive"], "1000.00");
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{acc}/import"),
        Some(json!({ "content": "Date,Description,Amount\n2026-12-10,USD CLIENT,3680.00\n" })),
    )
    .await;
    let tx = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions"), None).await);
    let line = tx["USD CLIENT"]["id"].as_str().unwrap().to_string();
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{bank}/transactions/{line}/match"),
            Some(json!({ "links": [{ "kind": "invoice", "id": inv["id"] }] })),
        )
        .await;
    assert_eq!((status, err["fields"]["links"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("amount_required")));
    let body = json!({ "links": [{ "kind": "invoice", "id": inv["id"], "amount": "1000" }] });
    ceo.ok("POST", &format!("{bank}/transactions/{line}/match"), Some(body)).await;
    let paid = ceo.ok("GET", &format!("{base}/invoices/{}", inv["id"].as_str().unwrap()), None).await;
    assert_eq!(paid["payment_status"], "paid");
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "7300").await, dec("-7.50"), "a gain of 7.50");
    let report = ceo.ok("GET", &format!("{base}/ledger/reports/fx?from=2026-12-01&to=2026-12-31"), None).await;
    assert_eq!(
        (report["currencies"][0]["currency"].as_str(), report["currencies"][0]["realised"].as_str()),
        (Some("USD"), Some("7.50")),
        "{report}"
    );
    let gl = ceo
        .ok("GET", &format!("{base}/ledger/reports/general-ledger?account=1100&from=2026-12-01&to=2026-12-31"), None)
        .await;
    let fcy: Vec<&Value> = gl["lines"].as_array().unwrap().iter().filter_map(|l| l.get("fcy")).collect();
    assert!(fcy.iter().any(|f| f["currency"] == "USD" && f["amount"] == "1000.00"), "{gl}");
}

/// An issued invoice of one service line at `price` (5% VAT) on `date`.
async fn sale(b: &mut Browser, base: &str, customer: &Value, date: &str, price: &str) -> Value {
    let body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED", "payment_means": "30",
                       "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": "S" }] });
    let d = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await
}

/// Imports `csv` (`Date;Description;Reference;Debit;Credit`) into account `acc`; the lines by reference.
async fn statement(b: &mut Browser, base: &str, acc: &str, csv: &str) -> std::collections::HashMap<String, Value> {
    let content = format!("Date;Description;Reference;Debit;Credit\n{csv}");
    b.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(json!({ "content": content }))).await;
    lines_by_ref(&b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}&limit=500"), None).await)
}

#[tokio::test]
async fn transaction_pages() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("pages").await else { return };
    let mut csv = String::from("Date,Description,Reference,Amount\n01/01/2026,Start,FirstOnly,-1\n");
    for i in 0..1000 {
        csv.push_str(&format!("02/01/2026,Shop,R{i},-2\n"));
    }
    b.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(json!({"content":csv}))).await;
    let url = format!("{base}/bank/transactions?account_id={acc}");
    let page = b.ok("GET", &format!("{url}&offset=1000&limit=10"), None).await;
    assert_eq!(page["total"], 1001);
    let past = b.ok("GET", &format!("{url}&offset=1001&limit=10"), None).await;
    assert_eq!(past, json!({"items":[],"total":1001}));
    let first = &page["items"][0];
    assert_eq!(first["reference"], "FirstOnly");
    for filter in ["q=firstonly".to_string(), format!("line={}", first["id"].as_str().unwrap())] {
        let r = b.ok("GET", &format!("{url}&{filter}"), None).await;
        assert_eq!(r["total"], 1);
        assert_eq!(&r["items"][0], first);
    }
}

/// B077: several documents for one line with what they leave written off (no VAT moves), a line split across accounts,
/// money back on a supplier credit note suggested and settling it, the search over open documents; B079: a rule with
/// conditions and a split, tried on past lines and applied.
#[tokio::test]
async fn bank_workspace_differences_splits_rules_and_refunds() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut ceo, base, customer, acc) = falcon(&app, "b077").await;
    let bank = format!("{base}/bank");
    let a = sale(&mut ceo, &base, &customer, "2026-12-01", "952.38").await;
    let b = sale(&mut ceo, &base, &customer, "2026-12-01", "1904.76").await;
    assert_eq!(
        (a["totals"]["tax_inclusive"].as_str(), b["totals"]["tax_inclusive"].as_str()),
        (Some("1000.00"), Some("2000.00"))
    );
    let credit = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-12-02", "supplier_name": "Gulf Office Supplies", "supplier_trn": "100222333444003",
                         "document_number": "CN-77", "description": "Chairs returned", "category": "office", "currency": "AED",
                         "net_amount": "200", "vat_amount": "10", "treatment": "standard", "credit_note": true, "due_date": "2026-12-31" })),
        )
        .await;
    assert_eq!(credit["open_balance"], "210.00", "{credit}");
    // The two DEWA bills are recent whenever this runs: a rule's dry run reads the last 90 days.
    let recent = fiscenvo::invoices::today().format(time::macros::format_description!("[day]/[month]/[year]")).unwrap();
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        &format!(
            "10/12/2026;TT OASIS RETAIL;W1;;2,985.00\n11/12/2026;LOAN INSTALMENT;W2;5,000.00;\n\
             12/12/2026;REFUND GULF OFFICE CN77;W3;;210.00\n{recent};DEWA BILL 1;W4;100.00;\n{recent};DEWA BILL 2;W5;150.00;\n\
             14/12/2026;CARD SETTLEMENT;W6;;1,000.00\n"
        ),
    )
    .await;
    let id = |r: &str| lines[r]["id"].as_str().unwrap().to_string();
    let vat_before = balance(&mut ceo, &base, "2026-12-31", "2100").await;

    // 2,985 for invoices of 1,000 and 2,000: without a difference it does not add up; with 15 to bank charges, both are
    // paid, the bank holds what arrived and the VAT stays.
    let links = json!([{ "kind": "invoice", "id": a["id"], "amount": "1000" }, { "kind": "invoice", "id": b["id"], "amount": "2000" }]);
    let m = format!("{bank}/transactions/{}/match", id("W1"));
    let (status, err) = ceo.call("POST", &m, Some(json!({ "links": links }))).await;
    assert_eq!(
        (status, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount"))
    );
    let (status, err) = ceo
        .call("POST", &m, Some(json!({ "links": links, "difference": { "account": "7100", "amount": "14" } })))
        .await;
    assert_eq!((status, err["fields"]["difference"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("amount")));
    let (status, err) = ceo
        .call("POST", &m, Some(json!({ "links": links, "difference": { "account": "2100", "amount": "15" } })))
        .await;
    assert_eq!(
        (status, err["fields"]["difference"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("account")),
        "no VAT effect"
    );
    let (status, err) = ceo
        .call("POST", &m, Some(json!({ "links": links, "difference": { "account": "4100", "amount": "15" } })))
        .await;
    assert_eq!(
        (status, err["fields"]["difference"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("account")),
        "income is consideration the return would not show"
    );
    let t =
        ceo.ok("POST", &m, Some(json!({ "links": links, "difference": { "account": "7100", "amount": "15" } }))).await;
    assert_eq!((t["status"].as_str(), t["difference"]["amount"].as_str()), (Some("matched"), Some("-15.00")));
    for inv in [&a, &b] {
        let i = ceo.ok("GET", &format!("{base}/invoices/{}", inv["id"].as_str().unwrap()), None).await;
        assert_eq!(i["totals"]["due"], "0.00", "{i}");
    }
    assert_eq!(
        (balance(&mut ceo, &base, "2026-12-31", "7100").await, balance(&mut ceo, &base, "2026-12-31", "1010").await),
        (dec("15.00"), dec("2985.00"))
    );
    assert_eq!(
        (balance(&mut ceo, &base, "2026-12-31", "2100").await, balance(&mut ceo, &base, "2026-12-31", "1100").await),
        (vat_before, dec("0.00"))
    );
    // Undo takes back the payments and the write-off.
    ceo.ok("POST", &format!("{bank}/transactions/{}/reset", id("W1")), None).await;
    assert_eq!(
        (balance(&mut ceo, &base, "2026-12-31", "7100").await, balance(&mut ceo, &base, "2026-12-31", "1100").await),
        (dec("0"), dec("3000.00"))
    );

    // The search lists every open invoice for money in, by text.
    let found = ceo.ok("GET", &format!("{bank}/transactions/{}/candidates?q=INV-00002", id("W1")), None).await;
    assert_eq!(found.as_array().unwrap().iter().map(|c| c["id"].clone()).collect::<Vec<_>>(), [b["id"].clone()]);

    // 5,000 split into 4,200 principal and 800 interest: two accounts, one entry.
    let cat = format!("{bank}/transactions/{}/categorise", id("W2"));
    let split =
        |p: &str, i: &str| json!({ "lines": [{ "account": "2610", "amount": p }, { "account": "7150", "amount": i }] });
    let (status, err) = ceo.call("POST", &cat, Some(split("4200", "799.99"))).await;
    assert_eq!(
        (status, err["fields"]["lines"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount"))
    );
    let t = ceo.ok("POST", &cat, Some(split("4200", "800"))).await;
    assert_eq!((t["status"].as_str(), t["splits"].as_array().map(Vec::len)), (Some("categorised"), Some(2)));
    assert_eq!(
        (balance(&mut ceo, &base, "2026-12-31", "2610").await, balance(&mut ceo, &base, "2026-12-31", "7150").await),
        (dec("4200.00"), dec("800.00"))
    );

    // Money back on the supplier's credit note: suggested, and accepting it settles the note.
    let s = ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", id("W3")), None).await;
    assert_eq!((s[0]["kind"].as_str(), &s[0]["id"]), (Some("expense"), &credit["id"]), "{s}");
    ceo.ok(
        "POST",
        &format!("{bank}/transactions/{}/match", id("W3")),
        Some(json!({ "links": [{ "kind": "expense", "id": credit["id"] }] })),
    )
    .await;
    let note = ceo.ok("GET", &format!("{base}/expenses/{}", credit["id"].as_str().unwrap()), None).await;
    assert_eq!(note["open_balance"], "0.00", "{note}");
    assert_eq!(balance(&mut ceo, &base, "2026-12-31", "2000").await, dec("0.00"), "the payable of the note is settled");

    // B079: amount between 99 and 101 and DEWA in the text: the 100.00 line, not the 150.00 one. Tried first, then applied.
    let rule = json!({ "direction": "out", "conditions": [{ "field": "amount", "op": "between", "value": "99", "to": "101" },
                       { "field": "text", "op": "contains", "value": "dewa" }], "account": "6200", "auto": true });
    let tried = ceo.ok("POST", &format!("{bank}/rules/test"), Some(rule.clone())).await;
    assert_eq!(tried["matched"], 1, "{tried}");
    // A settlement split: 2.5% fees, the rest the sales the provider collected; allocations must cover the line.
    let (status, err) = ceo
        .call("POST", &format!("{bank}/rules"), Some(json!({ "contains": "settlement", "splits": [{ "account": "1160", "percent": "60" }, { "account": "7100", "percent": "30" }] })))
        .await;
    assert_eq!(
        (status, err["fields"]["splits"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount"))
    );
    ceo.ok("POST", &format!("{bank}/rules"), Some(rule)).await;
    let fees = json!({ "contains": "card settlement", "direction": "in", "priority": 10, "auto": true,
                       "splits": [{ "account": "4100" }, { "account": "7100", "percent": "2.5" }] });
    ceo.ok("POST", &format!("{bank}/rules"), Some(fees)).await;
    ceo.ok("POST", &format!("{bank}/rules/apply"), None).await;
    let now = lines_by_ref(&ceo.ok("GET", &format!("{bank}/transactions?account_id={acc}"), None).await);
    assert_eq!((now["W4"]["account"].as_str(), now["W5"]["status"].as_str()), (Some("6200"), Some("unmatched")));
    let settled: Vec<&str> =
        now["W6"]["splits"].as_array().unwrap().iter().map(|s| s["amount"].as_str().unwrap()).collect();
    assert_eq!(settled, ["975.00", "25.00"], "{}", now["W6"]);
    // The rules come back highest priority first.
    let rules = ceo.ok("GET", &format!("{bank}/rules"), None).await;
    assert_eq!(rules[0]["priority"], 10);
}

/// B080: a petty cash float (1001) with its keeper, topped up from the bank as one transfer, purchases paid from it
/// (entered on it, and from the purchase form), a count posting the shortage to 7350, its balance from the books, its
/// entries in the general ledger, and none in closed books.
#[tokio::test]
async fn bank_cash_floats_entries_and_counts() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut ceo, base, _customer, acc) = falcon(&app, "b080").await;
    let bank = format!("{base}/bank");
    let float = ceo
        .ok(
            "POST",
            &format!("{bank}/accounts"),
            Some(json!({ "name": "Petty cash · Dubai office", "kind": "cash", "custodian": "Lina Haddad", "iban": "AE070331234567890123456", "opening_balance": "50" })),
        )
        .await;
    assert_eq!(
        (float["ledger_code"].as_str(), float["custodian"].as_str(), &float["iban"], float["opening_balance"].as_str()),
        (Some("1001"), Some("Lina Haddad"), &Value::Null, Some("0")),
        "{float}"
    );
    let fid = float["id"].as_str().unwrap().to_string();
    let entries = format!("{bank}/accounts/{fid}/entries");
    // Topped up from the bank: entered on the float, and the bank's statement shows it: one transfer.
    let top = json!({ "date": "2026-12-01", "amount": "2000", "description": "Top-up", "transfer_account_id": acc });
    let t = ceo.ok("POST", &entries, Some(top)).await;
    assert_eq!(
        (t["status"].as_str(), t["account"].as_str(), t["manual"].as_bool()),
        (Some("categorised"), Some("1010"), Some(true))
    );
    let lines = statement(&mut ceo, &base, &acc, "01/12/2026;CASH WITHDRAWAL;C1;2,000.00;\n").await;
    let c1 = lines["C1"]["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{bank}/transactions/{c1}/categorise"), Some(json!({ "account": "1001" }))).await;
    assert_eq!(
        (balance(&mut ceo, &base, "2026-12-31", "1001").await, balance(&mut ceo, &base, "2026-12-31", "1010").await),
        (dec("2000.00"), dec("-2000.00"))
    );

    // Three purchases out of it: two entered on the float (one with its 5% VAT), one from the purchase form.
    let stationery = json!({ "date": "2026-12-02", "supplier_name": "Al Futtaim Stationery", "supplier_trn": "100333444555003",
                             "description": "Stationery", "category": "office", "currency": "AED", "net_amount": "100",
                             "vat_amount": "5", "treatment": "standard" });
    let t = ceo
        .ok(
            "POST",
            &entries,
            Some(json!({ "date": "2026-12-02", "amount": "-105", "description": "Stationery", "expense": stationery })),
        )
        .await;
    assert_eq!(t["status"], "matched");
    ceo.ok(
        "POST",
        &entries,
        Some(json!({ "date": "2026-12-03", "amount": "-50", "description": "Taxi", "account": "6400" })),
    )
    .await;
    let (status, err) =
        ceo.call("POST", &entries, Some(json!({ "date": "2026-12-03", "amount": "0", "description": "x" }))).await;
    assert_eq!((status, err["fields"]["amount"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let wash = |code: &str| {
        json!({ "date": "2026-12-04", "supplier_name": "Shine Car Wash", "description": "Van wash", "category": "vehicles",
                "currency": "AED", "net_amount": "345", "vat_amount": "0", "treatment": "out_of_scope", "paid_account": code })
    };
    let (status, err) = ceo.call("POST", &format!("{base}/expenses"), Some(wash("1002"))).await;
    assert_eq!((status, err["fields"]["paid_account"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let e = ceo.ok("POST", &format!("{base}/expenses"), Some(wash("1001"))).await;
    assert_eq!((e["paid_account"].as_str(), e["payment_method"].as_str()), (Some("1001"), Some("cash")), "{e}");
    // The float holds what the books say: 2,000 less 105, 50 and 345.
    let accounts = ceo.ok("GET", &format!("{bank}/accounts"), None).await;
    let shown = accounts["accounts"].as_array().unwrap().iter().find(|a| a["id"] == fid.as_str()).unwrap().clone();
    assert_eq!((shown["kind"].as_str(), shown["balance"].as_str()), (Some("cash"), Some("1500.00")), "{shown}");
    // Not offered to bank lines: it never was on the bank.
    let lines = statement(&mut ceo, &base, &acc, "05/12/2026;SHINE CAR WASH;C2;345.00;\n").await;
    let s =
        ceo.ok("GET", &format!("{bank}/transactions/{}/suggestions", lines["C2"]["id"].as_str().unwrap()), None).await;
    assert!(s.as_array().unwrap().iter().all(|c| c["id"] != e["id"]), "{s}");

    // Counted 1,480 against 1,500 in the books: 20 short, to 7350.
    let count = format!("{bank}/accounts/{fid}/count");
    let c = ceo.ok("POST", &count, Some(json!({ "date": "2026-12-05", "counted": "1480" }))).await;
    assert_eq!(
        (c["book"].as_str(), c["difference"].as_str(), c["line"]["account"].as_str()),
        (Some("1500.00"), Some("-20.00"), Some("7350"))
    );
    assert_eq!(
        (balance(&mut ceo, &base, "2026-12-31", "7350").await, balance(&mut ceo, &base, "2026-12-31", "1001").await),
        (dec("20.00"), dec("1480.00"))
    );
    let c = ceo.ok("POST", &count, Some(json!({ "date": "2026-12-05", "counted": "1480" }))).await;
    assert_eq!((c["difference"].as_str(), &c["line"]), (Some("0.00"), &Value::Null), "counted again: nothing to post");
    let (status, _) = ceo
        .call("POST", &format!("{bank}/accounts/{acc}/count"), Some(json!({ "date": "2026-12-05", "counted": "1" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "a bank account is not counted");
    // The general ledger of the float lists each movement.
    let gl = ceo
        .ok("GET", &format!("{base}/ledger/reports/general-ledger?account=1001&from=2026-12-01&to=2026-12-31"), None)
        .await;
    assert_eq!(gl["lines"].as_array().map(Vec::len), Some(5), "{gl}");
    // An entry nobody reconciled can be removed; one in closed books cannot be made.
    let t = ceo
        .ok("POST", &entries, Some(json!({ "date": "2026-12-06", "amount": "-10", "description": "To check" })))
        .await;
    assert_eq!(t["status"], "unmatched");
    let (status, _) = ceo.call("DELETE", &format!("{bank}/transactions/{c1}"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "a statement line is not removed by hand");
    let (status, _) = ceo.call("DELETE", &format!("{bank}/transactions/{}", t["id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-12-06" }))).await;
    let (status, err) = ceo
        .call(
            "POST",
            &entries,
            Some(json!({ "date": "2026-12-06", "amount": "-10", "description": "Late", "account": "6400" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// B078: as at a statement date, an uncleared cheque (in the books, not on the statement) and a bank fee (on the
/// statement, not in the books) reconcile the ledger to the bank with no difference; signing off locks the lines it
/// covers until an owner reopens it (audited); the statement comes as PDF and XLSX.
#[tokio::test]
async fn bank_reconciliation_statements_are_signed_off() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, _customer, acc) = falcon(&app, "b078").await;
    let bank = format!("{base}/bank");
    ceo.ok(
        "PUT",
        &format!("{bank}/accounts/{acc}"),
        Some(json!({ "name": "Current", "iban": "AE070331234567890123456", "opening_balance": "10000", "opening_date": "2026-12-01" })),
    )
    .await;
    let journal = json!({ "date": "2026-11-30", "memo": "Opening balance", "lines": [{ "account": "1010", "debit": "10000" }, { "account": "3000", "credit": "10000" }] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    // A cheque handed over on 3 December, not cleared yet.
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(json!({ "date": "2026-12-03", "supplier_name": "Al Noor Printing", "description": "Brochures", "category": "marketing",
                     "currency": "AED", "net_amount": "500", "vat_amount": "0", "treatment": "out_of_scope", "payment_method": "cheque" })),
    )
    .await;
    let lines = statement(&mut ceo, &base, &acc, "05/12/2026;ACCOUNT FEE;F1;25.00;\n").await;
    let fee = lines["F1"]["id"].as_str().unwrap().to_string();
    let preview =
        |amount: &str| format!("{bank}/accounts/{acc}/reconciliation?date=2026-12-10&statement_balance={amount}");
    let r = ceo.ok("GET", &preview("9975"), None).await;
    assert_eq!((r["ledger_balance"].as_str(), r["difference"].as_str()), (Some("9500.00"), Some("0.00")), "{r}");
    assert_eq!(
        (r["outstanding"][0]["amount"].as_str(), r["unmatched"][0]["amount"].as_str()),
        (Some("-500.00"), Some("-25.00"))
    );
    assert_eq!(ceo.ok("GET", &preview("9970"), None).await["difference"], "-5.00");
    let save = format!("{bank}/accounts/{acc}/reconciliations");
    let (status, err) =
        ceo.call("POST", &save, Some(json!({ "date": "2026-12-10", "statement_balance": "9970" }))).await;
    assert_eq!(
        (status, err["fields"]["statement_balance"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("difference"))
    );
    let saved = ceo.ok("POST", &save, Some(json!({ "date": "2026-12-10", "statement_balance": "9975" }))).await;
    assert_eq!((saved["status"].as_str(), saved["by"].as_str()), (Some("locked"), Some("Aisha")));
    // A mixed import is refused as a whole. A retry of an existing line remains harmless.
    let import = format!("{bank}/accounts/{acc}/import");
    let csv = |rows: &str| json!({"content": format!("Date;Description;Reference;Debit;Credit\n{rows}")});
    let (status, err) =
        ceo.call("POST", &import, Some(csv("10/12/2026;Late;L1;0.01;\n11/12/2026;Next;L2;0.01;\n"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("reconciliation_locked")));
    assert_eq!(ceo.ok("POST", &import, Some(csv("11/12/2026;Next;L2;0.01;\n"))).await["imported"], 1);
    // It covers its own date, not the day after.
    let entries = format!("{bank}/accounts/{acc}/entries");
    let (status, err) = ceo
        .call("POST", &entries, Some(json!({ "date": "2026-12-10", "amount": "-5", "description": "Late fee" })))
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("reconciliation_locked")));
    ceo.ok("POST", &entries, Some(json!({ "date": "2026-12-11", "amount": "-5", "description": "Next day's fee" })))
        .await;
    let (status, err) =
        ceo.call("POST", &save, Some(json!({ "date": "2026-12-10", "statement_balance": "9975" }))).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_after_last")));
    // The fee line it covers is locked: categorising (or ignoring) it needs the owner to reopen first.
    let cat = format!("{bank}/transactions/{fee}/categorise");
    let (status, err) = ceo.call("POST", &cat, Some(json!({ "account": "7100" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("reconciliation_locked")));
    let (status, _) =
        ceo.call("POST", &format!("{bank}/transactions/{fee}/ignore"), Some(json!({ "ignored": true }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    for format in ["pdf", "xlsx"] {
        let (status, _) = ceo
            .call("GET", &format!("{bank}/reconciliations/{}?format={format}", saved["id"].as_str().unwrap()), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{format}");
    }
    let list = ceo.ok("GET", &format!("{bank}/reconciliations?account_id={acc}"), None).await;
    assert_eq!((list[0]["outstanding"].as_u64(), list[0]["status"].as_str()), (Some(1), Some("locked")));
    let reopen = format!("{bank}/reconciliations/{}/reopen", saved["id"].as_str().unwrap());
    // Rotation has the company lock, but has not written this statement yet.
    // Reopening with the earlier key must stop before it can replace the record.
    let mut hold = db.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM bank_reconciliations WHERE id=$1 FOR UPDATE")
        .bind(saved["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    let (mut owner, path) = (ceo.clone(), format!("{base}/rotate-key"));
    let rotate = tokio::spawn(async move { owner.ok("POST", &path, None).await });
    common::wait_behind(&db, pid, 1).await;
    let (mut tab, path) = (ceo.clone(), reopen.clone());
    let attempt = tokio::spawn(async move { tab.call("POST", &path, None).await });
    common::wait_behind(&db, pid, 2).await;
    hold.commit().await.unwrap();
    rotate.await.unwrap();
    let (status, err) = attempt.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("key_rotated")));
    assert_eq!(ceo.ok("GET", reopen.trim_end_matches("/reopen"), None).await["status"], "locked");
    let r = ceo.ok("POST", &reopen, None).await;
    assert_eq!((r["status"].as_str(), r["reopened_by"].as_str()), (Some("reopened"), Some("Aisha")));
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'bank.reconciliation_reopened' AND company_id = $1",
    )
    .bind(uuid::Uuid::parse_str(base.rsplit('/').next().unwrap()).unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, 1);
    ceo.ok("POST", &cat, Some(json!({ "account": "7100" }))).await;
    // With the fee in the books, the statement reconciles with only the cheque outstanding.
    let r = ceo.ok("GET", &preview("9975"), None).await;
    assert_eq!((r["difference"].as_str(), r["unmatched"].as_array().map(Vec::len)), (Some("0.00"), Some(0)));
}

/// B065: after the company's e-invoicing go-live, zero-rated income booked from a bank line needs an e-invoice:
/// refused without a reason, booked and audited with one (a consumer), or the line becomes an issued, paid invoice.
#[tokio::test]
async fn bank_zero_rated_income_after_golive_needs_an_einvoice() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (mut ceo, base, customer, acc) = falcon(&app, "b065").await;
    let bank = format!("{base}/bank");
    let lines = statement(&mut ceo, &base, &acc, "30/06/2026;EXPORT SERVICES;Z0;;500.00\n10/12/2026;EXPORT SERVICES;Z1;;800.00\n11/12/2026;EXPORT SERVICES;Z2;;900.00\n12/12/2026;EXPORT SERVICES;Z3;;700.00\n01/07/2026;EXPORT SERVICES;Z4;;300.00\n").await;
    let id = |r: &str| lines[r]["id"].as_str().unwrap().to_string();
    let zero = json!({ "account": "4100", "vat": "zero" });
    // Booked before the company's go-live was set: kept, and named by the return below.
    ceo.ok("POST", &format!("{bank}/transactions/{}/categorise", id("Z3")), Some(zero.clone())).await;
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2026-07-01" }))).await;
    // The day before the go-live: as before; the go-live day itself needs the e-invoice.
    ceo.ok("POST", &format!("{bank}/transactions/{}/categorise", id("Z0")), Some(zero.clone())).await;
    let (status, err) =
        ceo.call("POST", &format!("{bank}/transactions/{}/categorise", id("Z4")), Some(zero.clone())).await;
    assert_eq!((status, err["fields"]["vat"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("needs_einvoice")));
    let (status, err) =
        ceo.call("POST", &format!("{bank}/transactions/{}/categorise", id("Z1")), Some(zero.clone())).await;
    assert_eq!((status, err["fields"]["vat"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("needs_einvoice")));
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{bank}/transactions/{}/categorise", id("Z1")),
            Some(json!({ "account": "4100", "vat": "zero", "einvoice_reason": "nobody" })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["einvoice_reason"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    // Exempt income (deposit interest) needs none.
    let t = ceo
        .ok(
            "POST",
            &format!("{bank}/transactions/{}/categorise", id("Z1")),
            Some(json!({ "account": "4100", "vat": "out_of_scope" })),
        )
        .await;
    assert_eq!(t["status"], "categorised");
    ceo.ok("POST", &format!("{bank}/transactions/{}/reset", id("Z1")), None).await;
    let t = ceo
        .ok(
            "POST",
            &format!("{bank}/transactions/{}/categorise", id("Z1")),
            Some(json!({ "account": "4100", "vat": "zero", "einvoice_reason": "consumer" })),
        )
        .await;
    assert_eq!(t["einvoice_reason"], "consumer");
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'bank.zero_rated_without_einvoice' AND company_id = $1",
    )
    .bind(uuid::Uuid::parse_str(base.rsplit('/').next().unwrap()).unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, 1);
    // The VAT return names zero-rated income after the go-live that records no reason.
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let flagged = vat["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code"] == "bank_income_zero_rated")
        .cloned()
        .unwrap_or_default();
    assert_eq!(flagged["refs"], json!([id("Z3")]), "{}", vat["checks"]);
    // Or the line becomes its invoice: issued, zero-rated, paid by the line, waiting for its e-invoice.
    let path = format!("{bank}/transactions/{}/invoice/issue", id("Z2"));
    let body = json!({ "customer_id": customer["id"], "description": "Consulting for a client abroad" });
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &path, Some(body.clone())), tab.call("POST", &path, Some(body.clone())));
    let (r, other) = if a.0 == StatusCode::OK { (a.1, b) } else { (b.1, a) };
    assert_eq!(other.0, StatusCode::CONFLICT, "{}", other.1);
    let invoices: i64 =
        sqlx::query_scalar("SELECT count(*) FROM invoices WHERE company_id = $1 AND number IS NOT NULL")
            .bind(uuid::Uuid::parse_str(base.rsplit('/').next().unwrap()).unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(invoices, 1, "one bank receipt issues only one invoice");
    assert_eq!(r["transaction"]["status"], "matched", "{r}");
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", r["invoice_id"].as_str().unwrap()), None).await;
    assert_eq!(
        (inv["status"].as_str(), inv["totals"]["due"].as_str(), inv["totals"]["tax_inclusive"].as_str()),
        (Some("issued"), Some("0.00"), Some("900.00"))
    );
    assert!(inv["einvoice_due"].is_string(), "queued for transmission: {inv}");
    assert_eq!(inv["issue_date"], fiscenvo::invoices::today().to_string());
    assert_eq!(inv["supply_date"], "2026-12-11");
    assert_eq!(inv["payments"][0]["date"], "2026-12-11");
    // Reset removes the receipt; the invoice stays when asked to. A retry resumes the issued sale even when its match is
    // missing.
    ceo.undo(&format!("{bank}/transactions/{}/reset", id("Z2")), "keep").await;
    let changed = json!({ "customer_id": customer["id"], "description": "Different service" });
    let (status, err) = ceo.call("POST", &path, Some(changed)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invoice_changed")));
    assert_eq!(ceo.ok("POST", &path, Some(body)).await["invoice_id"], r["invoice_id"]);
}

/// A line that created a purchase asks, when undone, whether the purchase goes too: kept, it stays paid from the bank;
/// removed, the books are as before the line was touched, by deletion or, where a purchase in the books may no longer be
/// deleted, by its reversal. AED 5,000 of rent is 4,761.90 and 238.10 of VAT.
#[tokio::test]
async fn undoing_a_line_asks_about_the_purchase_it_created() {
    let Some((db, mut b, base, _, acc)) = bank_fixture("created-purchase").await else { return };
    let lines = statement(
        &mut b,
        &base,
        &acc,
        "10/11/2026;TRF OWNER;R1;5000.00;\n11/11/2026;TRF OWNER;R2;5000.00;\n12/11/2026;TRF OWNER;R3;5000.00;\n",
    )
    .await;
    let path = |r: &str| format!("{base}/bank/transactions/{}", lines[r]["id"].as_str().unwrap());
    let rent = |date: &str| {
        json!({ "date": date, "supplier_name": "Landlord", "description": "Rent", "category": "rent", "currency": "AED",
                "net_amount": "4761.90", "vat_amount": "238.10", "treatment": "standard" })
    };
    let answer = |a: &str| Some(json!({ "created_document": a }));
    let books = async |b: &mut Browser| {
        let mut out = Vec::new();
        for code in ["1010", "6100", "1300", "3200"] {
            out.push(balance(b, &base, "2026-12-31", code).await);
        }
        out
    };
    let is = |a: [&str; 4]| a.map(dec).to_vec();

    let made = b.ok("POST", &format!("{}/expense", path("R1")), Some(rent("2026-11-10"))).await["expense"].clone();
    let booked = is(["-5000", "4761.90", "238.10", "0"]);
    assert_eq!(books(&mut b).await, booked);
    // Without an answer nothing changes, and the refusal says what the line created.
    let (status, err) = b.call("POST", &format!("{}/reset", path("R1")), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("created_document")), "{err}");
    let doc = &err["document"];
    assert_eq!((&doc["id"], &doc["kind"], &doc["action"]), (&made["id"], &json!("expense"), &json!("delete")));
    assert_eq!((doc["label"].as_str(), dec(doc["amount"].as_str().unwrap())), (Some("Landlord"), dec("5000")));
    let (status, err) = b.call("POST", &format!("{}/reset", path("R1")), answer("perhaps")).await;
    assert_eq!((status.as_u16(), err["fields"]["created_document"].as_str()), (422, Some("invalid")));
    assert_eq!(books(&mut b).await, booked);
    // Kept: the purchase stays in the books, paid from the bank. Matched again, the line still knows it made it.
    assert_eq!(b.undo(&format!("{}/reset", path("R1")), "keep").await["status"], "unmatched");
    assert_eq!(books(&mut b).await, booked);
    let again = json!({ "links": [{ "kind": "expense", "id": made["id"] }] });
    b.ok("POST", &format!("{}/match", path("R1")), Some(again.clone())).await;
    // Removed: the books are as before, and the line takes the account it belongs to.
    assert_eq!(b.undo(&format!("{}/reset", path("R1")), "remove").await["status"], "unmatched");
    assert_eq!(books(&mut b).await, is(["0", "0", "0", "0"]));
    let purchase = format!("{base}/expenses/{}", made["id"].as_str().unwrap());
    assert_eq!(b.call("GET", &purchase, None).await.0, StatusCode::NOT_FOUND);
    b.ok("POST", &format!("{}/categorise", path("R1")), Some(json!({ "account": "3200" }))).await;
    assert_eq!(books(&mut b).await, is(["-5000", "0", "0", "5000"]));
    // A purchase the line was only matched to is no creation of the line: undone without a question.
    let own = b.ok("POST", &format!("{base}/expenses"), Some(rent("2026-11-11"))).await;
    let link = json!({ "links": [{ "kind": "expense", "id": own["id"] }] });
    b.ok("POST", &format!("{}/match", path("R2")), Some(link)).await;
    b.ok("POST", &format!("{}/reset", path("R2")), None).await;
    b.ok("DELETE", &format!("{base}/expenses/{}", own["id"].as_str().unwrap()), None).await;

    // The audit trail says so too, which a line matched before it kept what it created relies on.
    let made = b.ok("POST", &format!("{}/expense", path("R2")), Some(rent("2026-11-11"))).await["expense"].clone();
    let line: uuid::Uuid = lines["R2"]["id"].as_str().unwrap().parse().unwrap();
    let said: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action = 'bank.matched' AND details->>'transaction_id' = $1 \
         AND details->>'expense_id' = $2 AND details->>'created' = 'true'",
    )
    .bind(line.to_string())
    .bind(made["id"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(said, 1);
    b.undo(&format!("{}/reset", path("R2")), "remove").await;

    // Corrections by adjusting entries only: reversed, not deleted.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;
    let made = b.ok("POST", &format!("{}/expense", path("R3")), Some(rent("2026-11-12"))).await["expense"].clone();
    let (_, err) = b.call("POST", &format!("{}/reset", path("R3")), None).await;
    assert_eq!(err["document"]["action"], "reverse", "{err}");
    b.undo(&format!("{}/reset", path("R3")), "remove").await;
    let kept = b.ok("GET", &format!("{base}/expenses/{}", made["id"].as_str().unwrap()), None).await;
    assert!(kept["reversal"].is_object(), "{kept}");
    assert_eq!(books(&mut b).await, is(["-5000", "0", "0", "5000"]));
    // Nothing goes in a closed period, and no question is asked there.
    let made = b.ok("POST", &format!("{}/expense", path("R3")), Some(rent("2026-11-12"))).await["expense"].clone();
    let close = json!({ "adjusting_entries_only": true, "books_closed_until": "2026-11-30" });
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(close)).await;
    for body in [None, answer("remove"), answer("keep")] {
        let (status, err) = b.call("POST", &format!("{}/reset", path("R3")), body).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{err}");
    }
    let kept = b.ok("GET", &format!("{base}/expenses/{}", made["id"].as_str().unwrap()), None).await;
    assert!(kept["reversal"].is_null());
}

/// Two accountants at one line: the first is asked about the purchase of AED 5,000 it created; the second takes that one
/// back and creates another from the line. The first one's answer is about a document that is not there any more, so the
/// question comes again, about the new purchase, and that one stays until the answer names it, as it is now.
#[tokio::test]
async fn an_answer_is_about_the_document_it_was_asked_about() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("stale-undo").await else { return };
    let lines = statement(&mut b, &base, &acc, "10/11/2026;TRF OWNER;R1;5000.00;\n").await;
    let path = format!("{base}/bank/transactions/{}", lines["R1"]["id"].as_str().unwrap());
    let reset = format!("{path}/reset");
    let rent = |supplier: &str| {
        json!({ "date": "2026-11-10", "supplier_name": supplier, "description": "Rent", "category": "rent",
                "currency": "AED", "net_amount": "4761.90", "vat_amount": "238.10", "treatment": "standard" })
    };
    let answer = |a: &str, d: &Value| {
        Some(json!({ "created_document": a, "document": { "id": d["id"], "updated_at": d["updated_at"] } }))
    };
    b.ok("POST", &format!("{path}/expense"), Some(rent("Landlord"))).await;
    let first = b.call("POST", &reset, None).await.1["document"].clone();

    b.ok("POST", &reset, answer("remove", &first)).await;
    // The line is free: the old answer undoes nothing that is there now.
    let (status, err) = b.call("POST", &reset, answer("remove", &first)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")), "{err}");
    let second = b.ok("POST", &format!("{path}/expense"), Some(rent("Cleaner"))).await["expense"].clone();
    let there = format!("{base}/expenses/{}", second["id"].as_str().unwrap());
    let unnamed = Some(json!({ "created_document": "remove" }));
    for body in [answer("remove", &first), answer("keep", &first), unnamed] {
        let (status, err) = b.call("POST", &reset, body).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("created_document")), "{err}");
        assert_eq!((&err["document"]["id"], err["document"]["label"].as_str()), (&second["id"], Some("Cleaner")));
    }
    assert_eq!(balance(&mut b, &base, "2026-12-31", "6100").await, dec("4761.90"), "the second one stays");

    // Changed since it was asked about: asked again.
    let asked = b.call("POST", &reset, None).await.1["document"].clone();
    let mut changed = b.ok("GET", &there, None).await;
    changed["notes"] = json!("Contract 7");
    b.ok("PUT", &there, Some(changed)).await;
    let (status, err) = b.call("POST", &reset, answer("remove", &asked)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("created_document")), "{err}");
    assert_eq!(b.ok("POST", &reset, answer("remove", &err["document"])).await["status"], "unmatched");
    assert_eq!(b.call("GET", &there, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(balance(&mut b, &base, "2026-12-31", "6100").await, dec("0"));
}

/// An invoice a line created cannot be deleted once issued: undone with it, the line is free and a credit note of all of
/// it cancels the sale (900 of 900), in one transaction.
#[tokio::test]
async fn undoing_a_line_credits_the_invoice_it_created() {
    let Some((_, mut b, base, customer, acc)) = bank_fixture("created-invoice").await else { return };
    let lines = statement(&mut b, &base, &acc, "11/12/2026;EXPORT SERVICES;E1;;900.00\n").await;
    let path = format!("{base}/bank/transactions/{}", lines["E1"]["id"].as_str().unwrap());
    let body = json!({ "customer_id": customer["id"], "description": "Consulting for a client abroad" });
    let made = b.ok("POST", &format!("{path}/invoice/issue"), Some(body.clone())).await;
    let (status, err) = b.call("POST", &format!("{path}/reset"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("created_document")));
    let doc = &err["document"];
    assert_eq!((&doc["kind"], &doc["id"], &doc["action"]), (&json!("invoice"), &made["invoice_id"], &json!("credit")));
    let undone = b.undo(&format!("{path}/reset"), "remove").await;
    assert_eq!(undone["status"], "unmatched");
    let day = &fiscenvo::invoices::today().to_string();
    for code in ["1010", "1100", "4000"] {
        assert_eq!(balance(&mut b, &base, day, code).await, dec("0"), "{code}");
    }
    let sale = b.ok("GET", &format!("{base}/invoices/{}", made["invoice_id"].as_str().unwrap()), None).await;
    assert_eq!((sale["totals"]["due"].as_str(), sale["payments"].as_array().unwrap().len()), (Some("0.00"), 1));
    // The line can make another invoice now.
    let next = b.ok("POST", &format!("{path}/invoice/issue"), Some(body)).await;
    assert_ne!(next["invoice_id"], made["invoice_id"]);
    assert_eq!(balance(&mut b, &base, day, "1010").await, dec("900"));
    assert_eq!(balance(&mut b, &base, day, "4000").await, dec("-900"));
}

async fn bank_fixture(who: &str) -> Option<(sqlx::PgPool, Browser, String, Value, String)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let (b, base, customer, acc) = falcon(&app, who).await;
    Some((db, b, base, customer, acc))
}

#[tokio::test]
async fn bank_invoice_uses_the_supply_rate_and_the_receipt_keeps_the_bank_rate() {
    let Some((db, mut owner, base, customer, _)) = bank_fixture("receipt-rate").await else { return };
    let bank = format!("{base}/bank");
    let eur = owner
        .ok(
            "POST",
            &format!("{bank}/accounts"),
            Some(json!({"name":"Euro account","currency":"EUR","exchange_rate":"4"})),
        )
        .await;
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate)
                 VALUES ('cbuae', '2026-03-19', 'EUR', 'AED', 4.2) ON CONFLICT DO NOTHING",
    )
    .execute(&db)
    .await
    .unwrap();
    let lines = statement(&mut owner, &base, eur["id"].as_str().unwrap(), "19/03/2026;Export;EX;;100.00\n").await;
    let path = format!("{bank}/transactions/{}/invoice/issue", lines["EX"]["id"].as_str().unwrap());
    let sale = owner.ok("POST", &path, Some(json!({"customer_id":customer["id"],"description":"Export"}))).await;
    let inv = owner.ok("GET", &format!("{base}/invoices/{}", sale["invoice_id"].as_str().unwrap()), None).await;
    assert_eq!(inv["exchange_rate"], "4.2");
    assert_eq!(inv["fx_source"]["date"], "2026-03-19");
    assert_eq!(inv["payments"][0]["rate"], "4");
    let day = &fiscenvo::invoices::today().to_string();
    assert_eq!(balance(&mut owner, &base, day, "4000").await, dec("-420"));
    assert_eq!(balance(&mut owner, &base, day, "7300").await, dec("20"));
    assert_eq!(balance(&mut owner, &base, day, "1100").await, dec("0"));
}

/// IAS 21.21 and Decree-Law Art. 69: income booked from a line of an account in another currency converts at the
/// Central Bank's rate of the line's date, as an invoice does, not at the rate kept on the account (box 4 and the
/// ledger alike). A day with no published rate in the week before takes the account's rate.
#[tokio::test]
async fn foreign_bank_income_converts_at_the_central_bank_rate_of_its_date() {
    let Some((db, mut b, base, _, _)) = bank_fixture("income-rate").await else { return };
    let calendar = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12});
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let chf = json!({"name":"Franc account","currency":"CHF","exchange_rate":"4"});
    let account = b.ok("POST", &format!("{base}/bank/accounts"), Some(chf)).await;
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate)
                 VALUES ('cbuae', '2026-05-15', 'CHF', 'AED', 4.25) ON CONFLICT DO NOTHING",
    )
    .execute(&db)
    .await
    .unwrap();
    let id = account["id"].as_str().unwrap();
    let lines = statement(&mut b, &base, id, "15/05/2026;Export;EX;;100000.00\n20/01/2026;Interest;IN;;10.00\n").await;
    for (r, vat) in [("EX", "zero"), ("IN", "exempt")] {
        let path = format!("{base}/bank/transactions/{}/categorise", lines[r]["id"].as_str().unwrap());
        b.ok("POST", &path, Some(json!({ "account": "4100", "vat": vat }))).await;
    }
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let four = q2["vat"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "4").unwrap();
    assert_eq!(dec(four["amount"].as_str().unwrap()), dec("425000"), "{four}");
    assert_eq!(balance(&mut b, &base, "2026-05-15", "4100").await, dec("-425040"), "and 10 at the account's 4");
    let code = account["ledger_code"].as_str().unwrap();
    assert_eq!(balance(&mut b, &base, "2026-05-15", code).await, dec("425040"));
}

#[tokio::test]
async fn ofx_ids() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("ofx-ids").await else { return };
    for (id, count) in [("X1", 1), ("X2", 1), ("X1", 0)] {
        let content = format!(
            "<OFX><STMTRS><CURDEF>AED<STMTTRN><DTPOSTED>20261205<TRNAMT>-50<FITID>{id}<REFNUM>R<NAME>Shop</STMTTRN>"
        );
        let r = b.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(json!({"content":content}))).await;
        assert_eq!(r["imported"], count);
    }
    let rows = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
    assert_eq!(rows["total"], 2);
    assert_eq!(rows["items"][0]["reference"], "R");
}

#[tokio::test]
async fn camt_cannot_mix_accounts_or_currencies() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("camt-mixed").await else { return };
    let path = format!("{base}/bank/accounts/{acc}");
    for text in [
        "<OFX><STMTRS><ACCTID>A<STMTRS><ACCTID>B",
        "<OFX><STMTRS><CURDEF>AED<CCSTMTRS><CURDEF>USD",
        ":20:X\n:25:B\n:61:261203C5,00NTRF\n:25:A",
        ":60F:C261201USD0,\n:61:261203C5,00NTRF\n:60M:C261201AED0,",
    ] {
        for op in ["preview", "import"] {
            let (s, err) = b.call("POST", &format!("{path}/{op}"), Some(json!({"content":text}))).await;
            assert_eq!(
                (s, err["fields"]["content"].as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, Some("mixed_statement"))
            );
        }
    }
    let stmt = CAMT.split_once("<Stmt>").unwrap().1.split_once("</Stmt>").unwrap().0;
    for other in [stmt.replace("AED", "USD"), stmt.replace("AE460260001015333439601", "AE070331234567890123456")] {
        let xml = CAMT.replace("<Stmt>", &format!("<Stmt>{other}</Stmt><Stmt>"));
        for op in ["preview", "import"] {
            let (s, err) = b.call("POST", &format!("{path}/{op}"), Some(json!({"content":xml}))).await;
            assert_eq!(
                (s, err["fields"]["content"].as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, Some("mixed_statement"))
            );
        }
    }
    for xml in [CAMT.replace("Ccy=\"AED\"", "Ccy=\"USD\""), CAMT.replace("AED", "USD")] {
        let (s, _) = b.call("POST", &format!("{path}/import"), Some(json!({"content":xml}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await["total"], 0);
    let same = CAMT.replace("</Stmt>", &format!("</Stmt><Stmt>{}</Stmt>", stmt.replace("C1", "C2")));
    let done = b.ok("POST", &format!("{path}/import"), Some(json!({"content":same}))).await;
    assert_eq!(done["imported"], 2);
}

#[tokio::test]
async fn camt_batch_is_left_for_manual_allocation() {
    let Some((_, mut b, base, customer, acc)) = bank_fixture("camt-batch").await else { return };
    let inv = issue(&mut b, &base, &customer).await;
    let details = format!(
        r#"<NtryDtls><TxDtls><Refs><EndToEndId>{}</EndToEndId></Refs></TxDtls>
        <TxDtls><Refs><EndToEndId>OTHER</EndToEndId></Refs></TxDtls></NtryDtls>"#,
        inv["number"].as_str().unwrap()
    );
    let xml = CAMT.replace("12.00", "1050.00").replace("DBIT", "CRDT").replace("</Ntry>", &(details + "</Ntry>"));
    let bank = format!("{base}/bank");
    let r = b.ok("POST", &format!("{bank}/accounts/{acc}/import"), Some(json!({"content":xml}))).await;
    assert_eq!(r["imported"], 1);
    assert_eq!(r["automation"]["invoices"], 0);
    assert_eq!(
        b.ok("POST", &format!("{bank}/accept-suggestions"), Some(json!({"account_id":acc}))).await["matched"],
        0
    );
    let tx = b.ok("GET", &format!("{bank}/transactions?account_id={acc}"), None).await;
    let line = &tx["items"][0];
    assert_eq!(line["status"], "unmatched");
    assert_eq!(line["reference"], "C1");
    assert!(line["description"].as_str().unwrap().contains("OTHER"));
    let manual = json!({"links":[{"kind":"invoice","id":inv["id"]}]});
    let path = format!("{bank}/transactions/{}/match", line["id"].as_str().unwrap());
    assert_eq!(b.ok("POST", &path, Some(manual)).await["status"], "matched");
}

#[tokio::test]
async fn hidden_invoice_number_still_blocks_automatic_matching() {
    let Some((_, mut b, base, customer, acc)) = bank_fixture("named-candidates").await else { return };
    let first = issue(&mut b, &base, &customer).await;
    let longer = format!("05/12/2026;REF {}0;LONG;;1050.00\n", first["number"].as_str().unwrap());
    assert_eq!(statement(&mut b, &base, &acc, &longer).await["LONG"]["status"], "unmatched");
    let part = issue(&mut b, &base, &customer).await;
    b.ok(
        "POST",
        &format!("{base}/invoices/{}/payments", part["id"].as_str().unwrap()),
        Some(json!({"method":"30","amount":"500","date":"2026-12-03"})),
    )
    .await;
    for _ in 0..4 {
        issue(&mut b, &base, &customer).await;
    }
    let text =
        format!("05/12/2026;{} {};T;;1050.00\n", first["number"].as_str().unwrap(), part["number"].as_str().unwrap());
    let lines = statement(&mut b, &base, &acc, &text).await;
    assert_eq!(lines["T"]["status"], "unmatched");
    let bank = format!("{base}/bank");
    let path = format!("{bank}/transactions/{}/suggestions", lines["T"]["id"].as_str().unwrap());
    assert_eq!(b.ok("GET", &path, None).await.as_array().unwrap().len(), 5);
    assert_eq!(
        b.ok("POST", &format!("{bank}/accept-suggestions"), Some(json!({"account_id":acc}))).await["matched"],
        0
    );
}

#[tokio::test]
async fn immediate_foreign_expenses_match_their_booked_dirhams() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("expense-foreign").await else { return };
    let e = b.ok("POST",&format!("{base}/expenses"),Some(json!({"date":"2026-12-04","supplier_name":"Software Co",
       "supplier_country":"IE","description":"Subscription","category":"software","currency":"USD","exchange_rate":"3.6725",
       "net_amount":"299","vat_amount":"14.95","treatment":"reverse_charge"}))).await;
    let lines =
        statement(&mut b, &base, &acc, "04/12/2026;Software;F1;1098.09;\n04/12/2026;Subscription;F2;1098.08;\n").await;
    let path = |key: &str| format!("{base}/bank/transactions/{}/match", lines[key]["id"].as_str().unwrap());
    let links = json!({"links":[{"kind":"expense","id":e["id"]}]});
    assert_eq!(b.call("POST", &path("F1"), Some(links.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    b.ok("POST", &path("F2"), Some(links)).await;
    assert_eq!(balance(&mut b, &base, "2026-12-04", "1010").await, dec("-1098.08"));
}

/// A bill of EUR 1,000 at 4.10 on 10 December and EUR 400 of it paid at 3.90, entered as paid on the 15th: a debt settled, 4,100
/// of cost and a gain of 80. The statement says the money left on the 5th: paid ahead, the cost is 4,020. The match undone,
/// the advance has its own day again.
#[tokio::test]
async fn a_bank_line_that_dates_an_advance_dates_it_on_its_bill() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("advance-day").await else { return };
    let expenses = format!("{base}/expenses");
    let purchase = |date: &str, category: &str, rate: &str, net: &str| {
        json!({ "date": date, "supplier_name": "Hetzner", "supplier_country": "DE", "description": "Hosting", "category": category,
            "treatment": "out_of_scope", "currency": "EUR", "exchange_rate": rate, "net_amount": net, "vat_amount": "0" })
    };
    let mut bill = purchase("2026-12-10", "office", "4.1", "1000");
    bill["due_date"] = json!("2027-12-31");
    let bill = b.ok("POST", &expenses, Some(bill)).await;
    let mut advance = purchase("2026-12-15", "supplier_advance", "3.9", "400");
    advance["paid_at"] = json!("2026-12-15");
    let advance = b.ok("POST", &expenses, Some(advance)).await;
    let apply = format!("{expenses}/{}/apply-credit", bill["id"].as_str().unwrap());
    b.ok("POST", &apply, Some(json!({ "credit_note_id": advance["id"] }))).await;
    let books = async |b: &mut Browser| {
        [balance(b, &base, &ahead(0), "7000").await, balance(b, &base, &ahead(0), "7300").await]
    };
    assert_eq!(books(&mut b).await, ["4100", "-80"].map(dec));
    let lines = statement(&mut b, &base, &acc, "05/12/2026;Hetzner deposit;D1;1560.00;\n").await;
    let line = format!("{base}/bank/transactions/{}", lines["D1"]["id"].as_str().unwrap());
    let links = json!({ "links": [{ "kind": "expense", "id": advance["id"] }] });
    b.ok("POST", &format!("{line}/match"), Some(links)).await;
    assert_eq!(books(&mut b).await, ["4020", "0"].map(dec));
    b.ok("POST", &format!("{line}/reset"), None).await;
    assert_eq!(books(&mut b).await, ["4100", "-80"].map(dec));
}

#[tokio::test]
async fn a_close_expense_match_requires_an_explicit_difference() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("expense-gap").await else { return };
    let bill = json!({"date":"2026-12-04","supplier_name":"Dubai Electricity","document_number":"DEWA-99",
        "description":"Electricity","category":"utilities","currency":"AED","net_amount":"1000","vat_amount":"50",
        "treatment":"standard"});
    let e = b.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let lines = statement(&mut b, &base, &acc, "04/12/2026;Dubai Electricity DEWA-99;F;1050.01;\n").await;
    let bank = format!("{base}/bank");
    let path = format!("{bank}/transactions/{}/match", lines["F"]["id"].as_str().unwrap());
    assert_eq!(
        b.ok("POST", &format!("{bank}/accept-suggestions"), Some(json!({"account_id":acc}))).await["matched"],
        0
    );
    let mut links = json!({"links":[{"kind":"expense","id":e["id"]}]});
    let (s, err) = b.call("POST", &path, Some(links.clone())).await;
    assert_eq!(
        (s, err["fields"]["links"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("allocations_must_equal_amount"))
    );
    links["difference"] = json!({"account":"7100","amount":"0.01"});
    b.ok("POST", &path, Some(links)).await;
    assert_eq!(balance(&mut b, &base, "2026-12-04", "1010").await, dec("-1050.01"));
    assert_eq!(balance(&mut b, &base, "2026-12-04", "7100").await, dec("0.01"));
}

#[tokio::test]
async fn foreign_bill_bank_balance() {
    let Some((_, mut b, base, _, _)) = bank_fixture("bill-revalue").await else { return };
    let bank=b.ok("POST",&format!("{base}/bank/accounts"),Some(json!({"name":"Euros","currency":"EUR","exchange_rate":"4","opening_balance":"5000","opening_date":"2026-11-01"}))).await;
    let code = bank["ledger_code"].as_str().unwrap();
    let journal = json!({"date":"2026-11-01","memo":"Opening balance","lines":[{"account":code,"debit":"20000"},{"account":"3000","credit":"20000"}]});
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let bill=b.ok("POST",&format!("{base}/expenses"),Some(json!({"date":"2026-11-02","supplier_name":"Hotel","description":"Paris stay",
        "category":"travel","currency":"EUR","exchange_rate":"4","net_amount":"1000","vat_amount":"0","treatment":"out_of_scope","due_date":"2026-11-20"}))).await;
    let payments = format!("{base}/expenses/{}/payments", bill["id"].as_str().unwrap());
    let paid =
        b.ok("POST", &payments, Some(json!({"amount":"1000","account":code,"rate":"4","date":"2026-11-20"}))).await;
    let runs = format!("{base}/ledger/fx-revaluations");
    assert_eq!(balance(&mut b, &base, "2026-11-29", code).await, dec("16000"));
    let early = b.ok("POST", &runs, Some(json!({"date":"2026-11-29","rates":{"EUR":"4.1"}}))).await;
    assert_eq!(early["effect"]["EUR"], "400.00");
    assert_eq!(balance(&mut b, &base, "2026-11-29", code).await, dec("16400"));
    // A bank match records its own payment. Replace the manual payment in the open period.
    b.ok("DELETE", &format!("{payments}/{}", paid["payments"][0]["id"].as_str().unwrap()), None).await;
    let lines = statement(&mut b, &base, bank["id"].as_str().unwrap(), "20/11/2026;Hotel;H;1000;\n").await;
    b.ok(
        "POST",
        &format!("{base}/bank/transactions/{}/match", lines["H"]["id"].as_str().unwrap()),
        Some(json!({"links":[{"kind":"expense","id":bill["id"]}]})),
    )
    .await;
    let run = b.ok("POST", &runs, Some(json!({"date":"2026-11-30","rates":{"EUR":"4.1"}}))).await;
    assert_eq!(run["effect"]["EUR"], "400.00");
    assert_eq!(balance(&mut b, &base, "2026-11-30", code).await, dec("16400"));
}

/// An imported EUR bill paid by a bank line, whose link has no payment id: the match was interrupted (the payment names
/// the line), or it was made before bills had payments (the bill has only the day and account it was paid from). The
/// EUR 1,000 left the account once: 4,000 at 4.00 are 16,000.00, at 4.10 16,400.00.
#[tokio::test]
async fn an_imported_foreign_bill_paid_by_a_line_is_revalued_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("old-bill-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let recovery = made["recovery_key"].as_str().unwrap();
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let euros = json!({ "name": "Euros", "currency": "EUR", "exchange_rate": "4", "opening_balance": "5000",
                        "opening_date": "2026-11-01" });
    let bank = b.ok("POST", &format!("{base}/bank/accounts"), Some(euros)).await;
    let code = bank["ledger_code"].as_str().unwrap();
    let journal = json!({ "date": "2026-11-01", "memo": "Opening balance",
                          "lines": [{ "account": code, "debit": "20000" }, { "account": "3000", "credit": "20000" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let bill = json!({ "date": "2026-10-15", "supplier_name": "Hotel", "description": "Paris stay", "category": "travel",
                       "currency": "EUR", "exchange_rate": "4", "net_amount": "1000", "vat_amount": "0",
                       "treatment": "out_of_scope", "due_date": "2026-11-20" });
    let bill = b.ok("POST", &format!("{base}/expenses"), Some(bill)).await["id"].as_str().unwrap().to_string();
    sqlx::query("UPDATE expenses SET imported_cutover = '2026-10-31' WHERE id = $1::uuid")
        .bind(&bill)
        .execute(&db)
        .await
        .unwrap();
    let lines = statement(&mut b, &base, bank["id"].as_str().unwrap(), "20/11/2026;Hotel;H;1000;\n").await;
    let line = lines["H"]["id"].as_str().unwrap();
    let links = json!({ "links": [{ "kind": "expense", "id": bill }] });
    b.ok("POST", &format!("{base}/bank/transactions/{line}/match"), Some(links)).await;
    common::edit_sealed(&db, &base, recovery, "bank_transactions", line, |t| {
        t["links"][0].as_object_mut().unwrap().remove("payment_id").unwrap();
    })
    .await;
    let runs = format!("{base}/ledger/fx-revaluations");
    let run = b.ok("POST", &runs, Some(json!({ "date": "2026-11-29", "rates": { "EUR": "4.1" } }))).await;
    assert_eq!(run["effect"]["EUR"], "400.00", "interrupted");
    common::edit_sealed(&db, &base, recovery, "expenses", &bill, |e| {
        e.as_object_mut().unwrap().remove("payments").unwrap();
        (e["paid_at"], e["paid_account"], e["payment_method"]) =
            (json!("2026-11-20"), json!(code), json!("bank_transfer"));
    })
    .await;
    let run = b.ok("POST", &runs, Some(json!({ "date": "2026-11-30", "rates": { "EUR": "4.1" } }))).await;
    assert_eq!(run["effect"]["EUR"], "400.00", "before bills had payments");
    assert_eq!(balance(&mut b, &base, "2026-11-30", code).await, dec("16400"));
}

#[tokio::test]
async fn a_matched_receipt_is_revalued_from_its_posted_bank_amount() {
    let Some((_, mut b, base, customer, _)) = bank_fixture("receipt-revalue").await else { return };
    let accounts = format!("{base}/bank/accounts");
    let eur = |rate: &str| json!({"name":"Euros","currency":"EUR","exchange_rate":rate});
    let bank = b.ok("POST", &accounts, Some(eur("3.9"))).await;
    let code = bank["ledger_code"].as_str().unwrap();
    let account = bank["id"].as_str().unwrap();
    let body = json!({"kind":"invoice","customer_id":customer["id"],"issue_date":"2026-11-01","currency":"EUR",
        "exchange_rate":"4","payment_means":"30","transaction_flags":"00000000",
        "lines":[{"description":"Work","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"1000","tax_category":"S"}]});
    let draft = b.ok("POST", &format!("{base}/invoices"), Some(body)).await;
    let inv = format!("{base}/invoices/{}", draft["id"].as_str().unwrap());
    b.ok("POST", &format!("{inv}/issue"), None).await;
    let pay = json!({"date":"2026-11-20","amount":"1050","method":"30","rate":"4","account":code});
    let paid = b.ok("POST", &format!("{inv}/payments"), Some(pay)).await;
    let early = b
        .ok("POST", &format!("{base}/ledger/fx-revaluations"), Some(json!({"date":"2026-11-29","rates":{"EUR":"4.1"}})))
        .await;
    assert_eq!(early["effect"]["EUR"], "105.00");
    assert_eq!(balance(&mut b, &base, "2026-11-29", code).await, dec("4305"));
    let lines = statement(&mut b, &base, account, "20/11/2026;Wire;F;;1050;\n").await;
    let path = format!("{base}/bank/transactions/{}/match", lines["F"]["id"].as_str().unwrap());
    let links = json!({"links":[{"kind":"payment","id":draft["id"],"payment_id":paid["payments"][0]["id"]}]});
    b.ok("POST", &path, Some(links)).await;
    assert_eq!(balance(&mut b, &base, "2026-11-30", code).await, dec("4200"));
    let runs = format!("{base}/ledger/fx-revaluations");
    let run = b.ok("POST", &runs, Some(json!({"date":"2026-11-30","rates":{"EUR":"4.1"}}))).await;
    assert_eq!(run["effect"]["EUR"], "105.00");
    b.ok("PUT", &format!("{accounts}/{account}"), Some(eur("3.8"))).await;
    assert_eq!(balance(&mut b, &base, "2026-11-30", code).await, dec("4305"));
    assert_eq!(balance(&mut b, &base, "2026-12-01", code).await, dec("4200"));
}

#[tokio::test]
async fn an_expense_created_from_a_debit_must_pay_that_debit() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("expense-paid").await else { return };
    let lines = statement(&mut b, &base, &acc, "04/12/2026;Electricity;F;105;\n").await;
    let path = format!("{base}/bank/transactions/{}/expense", lines["F"]["id"].as_str().unwrap());
    let expense = json!({"date":"2026-12-04","supplier_name":"Dubai Electricity","description":"Electricity",
        "category":"utilities","currency":"AED","net_amount":"100","vat_amount":"5","treatment":"standard"});
    for (field, value) in [
        ("due_date", json!("2026-12-20")),
        ("pay_later", json!(true)),
        ("net_amount", json!("99.99")),
        ("payment_method", json!("cash")),
        ("credit_note", json!(true)),
        ("currency", json!("USD")),
    ] {
        let mut invalid = expense.clone();
        invalid[field] = value;
        let (s, _) = b.call("POST", &path, Some(invalid)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
    }
    assert!(b.ok("GET", &format!("{base}/expenses"), None).await.as_array().unwrap().is_empty());
    assert_eq!(b.ok("POST", &path, Some(expense)).await["transaction"]["status"], "matched");
    assert_eq!(balance(&mut b, &base, "2026-12-04", "1010").await, dec("-105"));
    assert_eq!(balance(&mut b, &base, "2026-12-04", "2000").await, dec("0"));
}

#[tokio::test]
async fn a_bank_code_with_journal_history_cannot_be_reassigned() {
    let Some((db, mut b, base, _, _)) = bank_fixture("used-code").await else { return };
    let accounts = format!("{base}/bank/accounts");
    let bank = b.ok("POST", &accounts, Some(json!({"name":"A"}))).await;
    let code = bank["ledger_code"].as_str().unwrap();
    let journal = json!({"date":"2026-11-30","memo":"Opening balance",
        "lines":[{"account":code,"debit":"50000"},{"account":"3000","credit":"50000"}]});
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let path = format!("{accounts}/{}", bank["id"].as_str().unwrap());
    let (s, err) = b.call("DELETE", &path, None).await;
    assert_eq!((s, err["error"].as_str()), (StatusCode::CONFLICT, Some("lines_kept")));
    let archived = b.ok("POST", &format!("{path}/archive"), Some(json!({"archived":true}))).await;
    assert_eq!(archived["archived"], true);
    let new = b.ok("POST", &accounts, Some(json!({"name":"B"}))).await;
    assert_ne!(new["ledger_code"], code);
    assert_eq!(balance(&mut b, &base, "2026-12-01", code).await, dec("50000"));
    assert_eq!(balance(&mut b, &base, "2026-12-01", new["ledger_code"].as_str().unwrap()).await, dec("0"));

    // An older database can already have an orphaned journal. Its code remains reserved.
    sqlx::query("DELETE FROM bank_accounts WHERE id = $1::uuid")
        .bind(bank["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let another = b.ok("POST", &accounts, Some(json!({"name":"C"}))).await;
    assert_ne!(another["ledger_code"], code);
}

#[tokio::test]
async fn the_first_import_cannot_overwrite_a_currency_change() {
    let Some((db, mut b, base, _, acc)) = bank_fixture("account-currency").await else { return };
    let path = format!("{base}/bank/accounts/{acc}");
    let mut edit = db.begin().await.unwrap();
    let row = "SELECT data FROM bank_accounts WHERE id = $1::uuid";
    let original: Vec<u8> = sqlx::query_scalar(row).bind(&acc).fetch_one(&db).await.unwrap();
    b.ok("PUT", &path, Some(json!({"name":"Euros","currency":"EUR","exchange_rate":"4"}))).await;
    let euros: Vec<u8> = sqlx::query_scalar(row).bind(&acc).fetch_one(&db).await.unwrap();
    let write = "UPDATE bank_accounts SET data = $1 WHERE id = $2::uuid";
    sqlx::query(write).bind(&original).bind(&acc).execute(&db).await.unwrap();
    sqlx::query("SELECT 1 FROM bank_accounts WHERE id = $1::uuid FOR UPDATE")
        .bind(&acc)
        .execute(&mut *edit)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *edit).await.unwrap();
    let mut tab = b.clone();
    let import = format!("{path}/import");
    let statement = json!({"content":"Date,Description,Amount\n2026-12-01,Incoming,1000\n"});
    let request = statement.clone();
    let other = tokio::spawn(async move { tab.call("POST", &import, Some(request)).await });
    let waiting = async {
        while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))")
            .bind(pid).fetch_one(&db).await.unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
        .await
        .expect("import waits on the edited account");
    sqlx::query(write).bind(&euros).bind(&acc).execute(&mut *edit).await.unwrap();
    edit.commit().await.unwrap();
    let (status, err) = other.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("account_changed")));
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM bank_transactions WHERE account_id=$1::uuid")
        .bind(&acc)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let account = &b.ok("GET", &format!("{base}/bank/accounts"), None).await["accounts"][0];
    assert_eq!((&account["currency"], &account["name"]), (&json!("EUR"), &json!("Euros")));
    let mut stale = statement.clone();
    stale["expected_currency"] = json!("AED");
    assert_eq!(b.call("POST", &format!("{path}/import"), Some(stale)).await.0, StatusCode::CONFLICT);
    b.ok("POST", &format!("{path}/import"), Some(statement)).await;
    let (s, err) = b.call("PUT", &path, Some(json!({"name":"Dirhams","currency":"AED"}))).await;
    assert_eq!((s, err["fields"]["currency"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("locked")));
}

#[tokio::test]
async fn remembered_columns_require_the_same_header() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("csv-header").await else { return };
    let path = format!("{base}/bank/accounts/{acc}");
    let initial = json!({"content":"Date,Amount,Balance\n2026-12-01,100.00,5100.00\n"});
    b.ok("POST", &format!("{path}/import"), Some(initial)).await;
    let swapped = json!({"content":"Date,Balance,Amount\n2026-12-02,5000.00,-100.00\n"});
    let p = b.ok("POST", &format!("{path}/preview"), Some(swapped.clone())).await;
    assert_eq!(p["mapping"]["amount"], 2);
    assert_eq!(p["lines"][0]["amount"], "-100.00");
    b.ok("POST", &format!("{path}/import"), Some(swapped)).await;
    let current = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
    assert!(current["items"].as_array().unwrap().iter().any(|l| l["amount"] == "-100.00"));
    let custom = json!({"content":"Day,Value,Closing\n03/12/2026,1.00,5001.00\n",
                        "mapping":{"header_row":0,"date":0,"amount":1,"balance":2,"date_format":"dmy"}});
    b.ok("POST", &format!("{path}/import"), Some(custom)).await;
    let same_header = json!({"content":"Day,Value,Closing\n04/12/2026,2.00,5003.00\n"});
    let p = b.ok("POST", &format!("{path}/preview"), Some(same_header)).await;
    assert_eq!(p["lines"][0]["amount"], "2.00");
    let changed = json!({"content":"Day,Closing,Value\n04/12/2026,5003.00,2.00\n"});
    let p = b.ok("POST", &format!("{path}/preview"), Some(changed)).await;
    assert_eq!(p["new"], 0);
    assert_eq!(p["errors"][0]["problem"], "mapping_required");
}

#[tokio::test]
async fn bank_claims_receipts_before_checking_other_matches() {
    let Some((db, mut ceo, base, customer, acc)) = bank_fixture("claims").await else { return };
    let lines =
        statement(&mut ceo, &base, &acc, "05/12/2026;Transfer;A;;200.00\n06/12/2026;Transfer;B;;100.00\n").await;
    let inv = issue(&mut ceo, &base, &customer).await;
    let url = format!("{base}/invoices/{}/payments", inv["id"].as_str().unwrap());
    let pay = json!({"method":"30","amount":"100","date":"2026-12-03"});
    ceo.ok("POST", &url, Some(pay.clone())).await;
    let paid = ceo.ok("POST", &url, Some(pay)).await;
    let pid = |i: usize| paid["payments"][i]["id"].as_str().unwrap();
    let link = |i| json!({"kind":"payment","id":inv["id"],"payment_id":pid(i)});
    let path = |r: &str| format!("{base}/bank/transactions/{}/match", lines[r]["id"].as_str().unwrap());

    // Pause A on its first payment until B finishes matching the second one.
    let mut gate = db.begin().await.unwrap();
    sqlx::query("INSERT INTO job_leases (key, until, owner) VALUES ($1, now(), gen_random_uuid())")
        .bind(format!("bank-doc:{}", pid(0)))
        .execute(&mut *gate)
        .await
        .unwrap();
    let mut tab = ceo.clone();
    let a = path("A");
    let ((status, err), ()) = tokio::join!(ceo.call("POST", &a, Some(json!({"links":[link(0),link(1)]}))), async {
        common::wait_blocked(&db, 1, "INSERT INTO job_leases").await;
        tab.ok("POST", &path("B"), Some(json!({"links":[link(1)]}))).await;
        gate.rollback().await.unwrap();
    });
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_reconciled")));
    assert_eq!(balance(&mut ceo, &base, "2026-12-05", "1010").await, dec("100"));
}

#[tokio::test]
async fn bank_reset_recovers_interrupted_bill_payment() {
    let Some((mut co, acc, ..)) = falcon_co("Falcon Interrupted LLC").await else { return };
    let (db, base) = (co.db.clone(), co.base.clone());
    let ceo = &mut co.owner.b;
    let lines = statement(ceo, &base, &acc, "05/12/2026;Transfer;P;40.00;\n").await;
    let line = lines["P"]["id"].as_str().unwrap();
    let path = format!("{base}/bank/transactions/{line}");
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({
                "date":"2026-12-01", "due_date":"2026-12-31","supplier_name":"Al Noor", "description":"Printing",
                "category":"marketing","currency":"AED","net_amount":"100","vat_amount":"0","treatment":"out_of_scope"
            })),
        )
        .await;
    let id = bill["id"].as_str().unwrap();
    let bill_path = format!("{base}/expenses/{id}");
    let body = json!({"links":[{"kind":"expense","id":id,"amount":"40"}]});
    let matching = format!("{path}/match");
    ceo.ok("POST", &matching, Some(body.clone())).await;
    // As a version that saved the planned link before the payment left it when it was cut off after the payment.
    common::edit_sealed(&db, &base, &co.recovery_key, "bank_transactions", line, |t| {
        t["links"][0]["payment_id"] = Value::Null;
    })
    .await;
    ceo.ok("POST", &format!("{path}/reset"), None).await;
    assert_eq!(ceo.ok("GET", &bill_path, None).await["payments"], json!([]));
    ceo.ok("POST", &matching, Some(body)).await;
    assert_eq!(ceo.ok("GET", &bill_path, None).await["open_balance"].as_str().map(dec), Some(dec("60")));
}

#[tokio::test]
async fn signing_requires_the_reviewed_statement_even_after_offsetting_entries() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("reviewed").await else { return };
    let account = format!("{base}/bank/accounts/{acc}");
    let preview = format!("{account}/reconciliation?date=2026-02-28&statement_balance=0.00");
    let sign = format!("{account}/reconciliations");
    let seen = b.ok("GET", &preview, None).await;
    let request = |r: &Value, date: &str| json!({"date":date,"statement_balance":"0.00","preview_hash":r["preview_hash"].as_str().unwrap_or("old")});
    // A changed date may still have the same balance.
    let (status, err) = b.call("POST", &sign, Some(request(&seen, "2026-03-01"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("reconciliation_changed")));
    statement(&mut b, &base, &acc, "05/02/2026;Charge;F1;25.00;\n06/02/2026;Refund;F2;;25.00\n").await;
    let (status, err) = b.call("POST", &sign, Some(request(&seen, "2026-02-28"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("reconciliation_changed")));
    let revised = b.ok("GET", &preview, None).await;
    assert_eq!(revised["unmatched"].as_array().unwrap().len(), 2);
    // A line after the reviewed day is outside this sign-off.
    statement(&mut b, &base, &acc, "01/03/2026;Next;F3;1.00;\n").await;
    let saved = b.ok("POST", &sign, Some(request(&revised, "2026-02-28"))).await;
    assert_eq!(saved["status"], "locked");
    assert_eq!(saved["unmatched"], revised["unmatched"]);
}

/// Closing names what the evidence leaves open, without blocking: an account whose lines no signed reconciliation covers up
/// to the day, and balances on 1100 and 2000 that no open document explains (docs/LEDGER.md "Closing a period").
#[tokio::test]
async fn the_close_compares_the_books_with_statements_and_documents() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("close-evidence").await else { return };
    let name = b.ok("GET", &format!("{base}/bank/accounts"), None).await["accounts"][0]["name"].clone();
    statement(&mut b, &base, &acc, "05/02/2026;Charge;F1;25.00;\n06/02/2026;Refund;F2;;25.00\n").await;
    let check = async |b: &mut Browser, key: &str| {
        let c = b.ok("GET", &format!("{base}/close/2026-02-28"), None).await;
        let found = c["checks"].as_array().unwrap().iter().find(|x| x["key"] == key).unwrap().clone();
        assert_eq!(found["blocking"], false, "{found}");
        (found["ok"].as_bool().unwrap(), found)
    };
    let sign = format!("{base}/bank/accounts/{acc}/reconciliations");
    let (ok, open) = check(&mut b, "reconciliation_not_signed").await;
    assert_eq!((ok, &open["accounts"]), (false, &json!([name])));
    b.ok("POST", &sign, Some(json!({ "date": "2026-02-05", "statement_balance": "-25" }))).await;
    assert!(!check(&mut b, "reconciliation_not_signed").await.0, "the line of the 6th is not covered");
    b.ok("POST", &sign, Some(json!({ "date": "2026-02-28", "statement_balance": "0" }))).await;
    assert!(check(&mut b, "reconciliation_not_signed").await.0);
    // Balances brought in by a journal have no documents behind them.
    for key in ["receivables_difference", "payables_difference"] {
        assert!(check(&mut b, key).await.0);
    }
    let journal = json!({ "date": "2026-02-10", "memo": "Old balances", "lines": [
        { "account": "1100", "debit": "300" }, { "account": "2000", "credit": "120" }, { "account": "3000", "credit": "180" }] });
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    for (key, amount) in [("receivables_difference", "300"), ("payables_difference", "120")] {
        let (ok, found) = check(&mut b, key).await;
        assert_eq!((ok, found["amount"].as_str().map(dec)), (false, Some(dec(amount))), "{found}");
    }
}

#[tokio::test]
async fn bank_keeps_accounts_with_statement_history() {
    let Some((db, mut ceo, base, _, acc)) = bank_fixture("history").await else { return };
    statement(&mut ceo, &base, &acc, "05/12/2026;Fee;F;25.00;\n").await;
    let account = format!("{base}/bank/accounts/{acc}");
    let saved = ceo
        .ok("POST", &format!("{account}/reconciliations"), Some(json!({"date":"2026-12-05","statement_balance":"-25"})))
        .await;
    let statement = format!("{base}/bank/reconciliations/{}", saved["id"].as_str().unwrap());
    for state in ["locked", "reopened"] {
        if state == "reopened" {
            ceo.ok("POST", &format!("{statement}/reopen"), None).await;
        }
        let (status, err) = ceo.call("DELETE", &account, None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("lines_kept")));
        assert_eq!(ceo.ok("GET", &statement, None).await["status"], state);
    }
    ceo.ok("POST", &format!("{account}/archive"), Some(json!({"archived":true}))).await;
    // The database refuses it too: deleting the account straight in SQL leaves its statements (migration 0300).
    let deleted = sqlx::query("DELETE FROM bank_accounts WHERE id = $1::uuid").bind(&acc).execute(&db).await;
    assert!(deleted.is_err(), "{deleted:?}");
    assert_eq!(ceo.ok("GET", &statement, None).await["status"], "reopened");
    // Deleting the whole company still removes both.
    let cid = base.rsplit('/').next().unwrap();
    sqlx::query("DELETE FROM companies WHERE id = $1::uuid").bind(cid).execute(&db).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM bank_reconciliations WHERE account_id = $1::uuid")
        .bind(&acc)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// An own ledger account made on 1001-1009 before cash floats took those codes stays an ordinary account: a split of a
/// bank line books to it, as a difference may; a float made later skips its code.
#[tokio::test]
async fn own_accounts_on_bank_codes_stay_ordinary() {
    let Some((_, mut ceo, base, _, acc)) = bank_fixture("own-codes").await else { return };
    // Made before floats existed: the code is the company's own (the chart refuses it now only once a float has it).
    ceo.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({"code":"1005","name":"Cash in transit","type":"asset"})),
    )
    .await;
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "05/12/2026;Cash run;CR;300.00;
",
    )
    .await;
    let line = lines["CR"]["id"].as_str().unwrap();
    let splits = json!({"lines":[{"account":"1005","amount":"250"},{"account":"7100","amount":"50"}]});
    ceo.ok("POST", &format!("{base}/bank/transactions/{line}/categorise"), Some(splits)).await;
    assert_eq!(balance(&mut ceo, &base, "2026-12-05", "1005").await, dec("250"));
    let float =
        ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({"name":"Petty cash","kind":"cash"}))).await;
    assert_ne!(float["ledger_code"], "1005", "{float}");
}

/// A payment provider's clearing account made before clearing accounts started at 1011 sits on 1010, where receipts
/// recorded without an account post too: the close checklist names it until it is archived.
#[tokio::test]
async fn clearing_account_on_1010_is_named_by_the_close_checklist() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("clearing-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let cid: uuid::Uuid = made["company"]["id"].as_str().unwrap().parse().unwrap();
    let base = format!("/api/companies/{cid}");
    let stripe = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Stripe balance" }))).await;
    assert_eq!(stripe["ledger_code"], "1010");
    // What an older version made: the same account as a clearing account.
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = fiscenvo::crypto::parse_recovery_key(made["recovery_key"].as_str().unwrap()).unwrap();
    let aad = fiscenvo::company::recovery_aad(cid, 1);
    let dek = fiscenvo::crypto::open_sealed_key(&fiscenvo::crypto::recovery_secret(&raw), &aad, &wrapped).unwrap();
    let id: uuid::Uuid = stripe["id"].as_str().unwrap().parse().unwrap();
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM bank_accounts WHERE id = $1").bind(id).fetch_one(&db).await.unwrap();
    let mut data: Value = fiscenvo::company::open_doc(&dek, "bank_accounts", id, &sealed).unwrap();
    (data["kind"], data["provider"]) = (json!("clearing"), json!("stripe"));
    sqlx::query("UPDATE bank_accounts SET data = $2 WHERE id = $1")
        .bind(id)
        .bind(fiscenvo::company::seal_doc(&dek, "bank_accounts", id, &data))
        .execute(&db)
        .await
        .unwrap();
    let check = async |b: &mut Browser| {
        let close = b.ok("GET", &format!("{base}/close/2026-11-30"), None).await;
        close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "clearing_on_bank_code").unwrap().clone()
    };
    let named = check(&mut ceo).await;
    assert_eq!((named["count"].clone(), named["accounts"].clone()), (json!(1), json!(["Stripe balance"])), "{named}");
    assert_eq!(named["blocking"], false);
    ceo.ok("POST", &format!("{base}/bank/accounts/{id}/archive"), Some(json!({ "archived": true }))).await;
    assert_eq!(check(&mut ceo).await["ok"], true);
}

#[tokio::test]
async fn matched_transfer_keeps_its_pair_and_books_the_frozen_spread() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("transfer-rate").await else { return };
    let bank = format!("{base}/bank");
    let eur = |rate: &str| json!({"name":"Euros","currency":"EUR","exchange_rate":rate});
    let other = b.ok("POST", &format!("{bank}/accounts"), Some(eur("4"))).await;
    let id = other["id"].as_str().unwrap();
    let code = other["ledger_code"].as_str().unwrap();
    let sent = statement(&mut b, &base, id, "01/12/2026;Transfer;S;1000;\n").await;
    let received = statement(&mut b, &base, &acc, "06/12/2026;Transfer;R;;4100\n06/12/2026;Transfer;X;;4100\n").await;
    let line = |v: &Value| format!("{bank}/transactions/{}", v["id"].as_str().unwrap());
    b.ok("POST", &format!("{}/categorise", line(&sent["S"])), Some(json!({"account":"1010"}))).await;
    b.ok("PUT", &format!("{bank}/accounts/{id}"), Some(eur("4.1"))).await;
    let pair = json!({"links":[{"kind":"transfer","id":sent["S"]["id"]}]});
    b.ok("POST", &format!("{}/match", line(&received["R"])), Some(pair.clone())).await;
    let as_of = "2026-12-06";
    assert_eq!(balance(&mut b, &base, as_of, "1010").await, dec("4100"));
    assert_eq!(balance(&mut b, &base, as_of, code).await, dec("-4000"));
    assert_eq!(balance(&mut b, &base, as_of, "7300").await, dec("-100"));
    let fx = b.ok("GET", &format!("{base}/ledger/reports/fx?from=2026-12-01&to={as_of}"), None).await;
    assert_eq!(dec(fx["total"].as_str().unwrap()), dec("100"));
    assert_eq!(fx["currencies"][0]["currency"], "EUR");
    assert_eq!(fx["currencies"][0]["items"][0]["source_id"], received["R"]["id"]);
    let other_line = format!("{}/match", line(&received["X"]));
    let (status, _) = b.call("POST", &other_line, Some(pair.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT, "one counterpart per transfer");
    b.ok("POST", &format!("{}/reset", line(&received["R"])), None).await;
    assert_eq!(balance(&mut b, &base, as_of, "1010").await, dec("4000"));
    b.ok("POST", &other_line, Some(pair)).await;
    assert_eq!(balance(&mut b, &base, as_of, "1010").await, dec("4100"));
}

#[tokio::test]
async fn confirmed_spread() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("transfer-wide").await else { return };
    let bank = format!("{base}/bank");
    let other = b
        .ok("POST", &format!("{bank}/accounts"), Some(json!({"name":"USD","currency":"USD","exchange_rate":"3.6725"})))
        .await;
    let code = other["ledger_code"].as_str().unwrap();
    let r = statement(&mut b, &base, other["id"].as_str().unwrap(), "31/01/2026;Receipt;R;;1000\n").await;
    let s = statement(&mut b, &base, &acc, "31/01/2026;Sent;S;3750;\n").await;
    let path = |x: &Value| format!("{bank}/transactions/{}", x["id"].as_str().unwrap());
    b.ok("POST", &format!("{}/categorise", path(&s["S"])), Some(json!({"account":code}))).await;
    let p = path(&r["R"]);
    let (_, err) = b.call("POST", &format!("{p}/categorise"), Some(json!({"account":"1010"}))).await;
    assert_eq!(err["fields"]["account"], "confirm_transfer");
    let suggestions = b.ok("GET", &format!("{p}/suggestions"), None).await;
    assert!(suggestions[0]["detail"].as_str().unwrap().contains("-77.50"));
    b.ok("POST", &format!("{p}/match"), Some(json!({"links":[{"kind":"transfer","id":s["S"]["id"]}]}))).await;
    for (account, want) in [("1010", "-3750"), (code, "3672.50"), ("7300", "77.50")] {
        assert_eq!(balance(&mut b, &base, "2026-01-31", account).await, dec(want));
    }
}

#[tokio::test]
async fn confirmed_transfer_fee() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("transfer-fee").await else { return };
    let bank = format!("{base}/bank");
    let other =
        b.ok("POST", &format!("{bank}/accounts"), Some(json!({"name":"Savings","opening_date":"2026-01-01"}))).await;
    let target = other["id"].as_str().unwrap();
    let sent = statement(&mut b, &base, &acc, "30/01/2026;Sent;S;10000;\n").await;
    let received = statement(&mut b, &base, target, "31/01/2026;Received;R;;9975\n").await;
    let path = |x: &Value| format!("{bank}/transactions/{}", x["id"].as_str().unwrap());
    let s = path(&sent["S"]);
    let r = path(&received["R"]);
    b.ok("POST", &format!("{s}/categorise"), Some(json!({"account":"1011"}))).await;
    let (status, err) = b.call("POST", &format!("{r}/categorise"), Some(json!({"account":"1010"}))).await;
    assert_eq!(
        (status, err["fields"]["account"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("confirm_transfer"))
    );
    let suggestion = b.ok("GET", &format!("{r}/suggestions"), None).await;
    assert_eq!(suggestion[0]["id"], sent["S"]["id"]);
    assert!(suggestion[0]["detail"].as_str().unwrap().contains("7100 AED 25.00"));
    b.ok("POST", &format!("{r}/match"), Some(json!({"links":[{"kind":"transfer","id":sent["S"]["id"]}]}))).await;
    for (account, want) in [("1010", "-10000"), ("1011", "9975"), ("7100", "25"), ("7300", "0")] {
        assert_eq!(balance(&mut b, &base, "2026-01-31", account).await, dec(want));
    }
    let report = b
        .ok("GET", &format!("{bank}/accounts/{target}/reconciliation?date=2026-01-31&statement_balance=9975"), None)
        .await;
    assert_eq!(report["outstanding"], json!([]));
    assert_eq!(report["difference"], "0.00");
    b.ok("POST", &format!("{s}/reset"), None).await;
    assert_eq!(balance(&mut b, &base, "2026-01-31", "7100").await, dec("0"));
    // AED 500 is no AED 10,000 less a bank fee: another transfer, whose own debit is not imported yet.
    b.ok("POST", &format!("{r}/reset"), None).await;
    b.ok("POST", &format!("{s}/categorise"), Some(json!({"account":"1011"}))).await;
    let other = statement(&mut b, &base, target, "01/02/2026;Small;Q;;500\n").await;
    b.ok("POST", &format!("{}/categorise", path(&other["Q"])), Some(json!({"account":"1010"}))).await;
    assert_eq!(balance(&mut b, &base, "2026-02-01", "1010").await, dec("-10500"));
}

#[tokio::test]
async fn locked_transfer() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("transfer-locked").await else { return };
    let bank = format!("{base}/bank");
    let other = b.ok("POST", &format!("{bank}/accounts"), Some(json!({"name":"Savings"}))).await;
    let code = other["ledger_code"].as_str().unwrap();
    let r = statement(&mut b, &base, other["id"].as_str().unwrap(), "31/01/2026;Receipt;R;;10000\n").await;
    let s = statement(&mut b, &base, &acc, "01/02/2026;Sent;S;10000;\n").await;
    let path = |x: &Value| format!("{bank}/transactions/{}/categorise", x["id"].as_str().unwrap());
    b.ok("POST", &path(&r["R"]), Some(json!({"account":"1010"}))).await;
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"books_closed_until":"2026-01-31"}))).await;
    let (status, err) = b.call("POST", &path(&s["S"]), Some(json!({"account":code}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(balance(&mut b, &base, "2026-01-31", code).await, dec("10000"));
}

#[tokio::test]
async fn one_bank_credit_clears_only_one_of_two_equal_transfers() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("transfer-leg").await else { return };
    let bank = format!("{base}/bank");
    let other =
        b.ok("POST", &format!("{bank}/accounts"), Some(json!({"name":"Savings","opening_date":"2026-01-01"}))).await;
    let target = other["id"].as_str().unwrap();
    let sent = statement(&mut b, &base, &acc, "30/01/2026;Sent;A;10000;\n31/01/2026;Sent;B;10000;\n").await;
    let received = statement(&mut b, &base, target, "31/01/2026;Received;C;;10000\n").await;
    for (line, account) in
        [(&sent["A"], &other["ledger_code"]), (&sent["B"], &other["ledger_code"]), (&received["C"], &json!("1010"))]
    {
        let path = format!("{bank}/transactions/{}/categorise", line["id"].as_str().unwrap());
        b.ok("POST", &path, Some(json!({"account":account}))).await;
    }
    let path = format!("{bank}/accounts/{target}/reconciliation?date=2026-01-31&statement_balance=10000");
    let r = b.ok("GET", &path, None).await;
    assert_eq!(r["outstanding"].as_array().unwrap().len(), 1);
    assert_eq!(r["outstanding"][0]["amount"], "10000.00");
    assert_eq!(r["difference"], "0.00");
}

#[tokio::test]
async fn exact_transfer() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("transfer-exact").await else { return };
    let bank = format!("{base}/bank");
    let other =
        b.ok("POST", &format!("{bank}/accounts"), Some(json!({"name":"Savings","opening_date":"2026-01-01"}))).await;
    let target = other["id"].as_str().unwrap();
    let sent = statement(&mut b, &base, &acc, "30/01/2026;Sent;A;10000;\n31/01/2026;Sent;B;10050;\n").await;
    let received = statement(&mut b, &base, target, "31/01/2026;Received;C;;10000\n").await;
    for (line, account) in
        [(&sent["A"], &other["ledger_code"]), (&sent["B"], &other["ledger_code"]), (&received["C"], &json!("1010"))]
    {
        let path = format!("{bank}/transactions/{}/categorise", line["id"].as_str().unwrap());
        b.ok("POST", &path, Some(json!({"account":account}))).await;
    }
    let path = format!("{bank}/accounts/{target}/reconciliation?date=2026-01-31&statement_balance=10000");
    let r = b.ok("GET", &path, None).await;
    assert_eq!(r["outstanding"].as_array().unwrap().len(), 1);
    assert_eq!(r["outstanding"][0]["amount"], "10050.00");
    assert_eq!(balance(&mut b, &base, "2026-01-31", "7300").await, dec("0"));
    assert_eq!(r["difference"], "0.00");
}

#[tokio::test]
async fn bank_transfer_stays_after_cutover() {
    let Some((db, mut ceo, base, customer, acc)) = bank_fixture("cutover").await else { return };
    let lines = statement(
        &mut ceo,
        &base,
        &acc,
        "29/11/2026;Transfer;A;;105.00\n30/11/2026;Transfer;B;;105.00\n01/12/2026;Transfer;C;;105.00\n",
    )
    .await;
    let inv = sale(&mut ceo, &base, &customer, "2026-11-20", "100").await;
    let id = inv["id"].as_str().unwrap();
    sqlx::query("UPDATE invoices SET imported_cutover='2026-11-30' WHERE id=$1::uuid")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let paid = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{id}/payments"),
            Some(json!({
                "method":"30","amount":"105","date":"2026-12-02"
            })),
        )
        .await;
    let body = json!({"links":[{"kind":"payment","id":id,"payment_id":paid["payments"][0]["id"]}]});
    let path = |r: &str| format!("{base}/bank/transactions/{}", lines[r]["id"].as_str().unwrap());
    for r in ["A", "B"] {
        let (status, err) = ceo.call("POST", &format!("{}/match", path(r)), Some(body.clone())).await;
        assert_eq!(
            (status, err["fields"]["links"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("before_cutover"))
        );
        assert_eq!(ceo.ok("GET", &format!("{}/candidates?kind=payment", path(r)), None).await, json!([]));
    }
    assert_eq!(balance(&mut ceo, &base, "2026-12-02", "1010").await, dec("105"));
    ceo.ok("POST", &format!("{}/match", path("C")), Some(body)).await;
    assert_eq!(balance(&mut ceo, &base, "2026-12-01", "1010").await, dec("105"));
}

#[tokio::test]
async fn bank_void_and_statement_signoff_are_serialized() {
    let Some((db, mut ceo, base, _, acc)) = bank_fixture("signoff").await else { return };
    let account = format!("{base}/bank/accounts/{acc}");
    let line = ceo
        .ok(
            "POST",
            &format!("{account}/entries"),
            Some(json!({"date":"2026-12-05","amount":"-25","description":"Fee"})),
        )
        .await;
    let id = line["id"].as_str().unwrap();
    let mut gate = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM bank_transactions WHERE id=$1::uuid FOR UPDATE")
        .bind(id)
        .execute(&mut *gate)
        .await
        .unwrap();
    let mut tab = ceo.clone();
    let path = format!("{base}/bank/transactions/{id}");
    let ((deleted, _), (signed, err)) = tokio::join!(ceo.call("DELETE", &path, None), async {
        common::wait_blocked(&db, 1, "UPDATE bank_transactions t SET voided_at").await;
        let save = format!("{account}/reconciliations");
        let req = tab.call("POST", &save, Some(json!({"date":"2026-12-05","statement_balance":"-25"})));
        tokio::pin!(req);
        // Sign-off must wait for the pending void, then compute without this line.
        tokio::select! {
            result = &mut req => { gate.rollback().await.unwrap(); result }
            () = common::wait_blocked(&db,1,"FROM companies WHERE id = $1 FOR UPDATE") => {
                gate.rollback().await.unwrap();
                req.await
            }
        }
    });
    assert_eq!(deleted, StatusCode::NO_CONTENT);
    assert_eq!(
        (signed, err["fields"]["statement_balance"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("difference"))
    );
}

#[tokio::test]
async fn bank_invoice_from_line_starts_again_after_its_draft_is_deleted() {
    let Some((db, mut ceo, base, customer, acc)) = bank_fixture("redraft").await else { return };
    let cid = uuid::Uuid::parse_str(base.rsplit('/').next().unwrap()).unwrap();
    let lines = statement(&mut ceo, &base, &acc, "05/12/2026;Transfer;R;;300.00\n").await;
    let line = lines["R"]["id"].as_str().unwrap();
    let path = format!("{base}/bank/transactions/{line}/invoice/issue");
    let body = json!({ "customer_id": customer["id"], "description": "Consulting" });
    // The connection dies while numbering: the draft and its link to the line are saved, the number is not.
    let mut gate = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR NO KEY UPDATE").bind(cid).execute(&mut *gate).await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *gate).await.unwrap();
    let mut tab = ceo.clone();
    let ((status, _), ()) = tokio::join!(tab.call("POST", &path, Some(body.clone())), async {
        common::wait_blocked(&db, 1, "SET invoice_seq").await;
        sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))")
            .bind(holder)
            .execute(&db)
            .await
            .unwrap();
    });
    gate.rollback().await.unwrap();
    assert!(status.is_server_error(), "{status}");
    let draft: uuid::Uuid = sqlx::query_scalar("SELECT id FROM invoices WHERE company_id = $1 AND number IS NULL")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    let (status, _) = ceo.call("DELETE", &format!("{base}/invoices/{draft}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // The deleted draft never had a number: the line issues a new invoice instead of pointing at it forever.
    let r = ceo.ok("POST", &path, Some(body)).await;
    assert_ne!(r["invoice_id"], json!(draft));
    assert_eq!(r["transaction"]["status"], "matched", "{r}");
    let numbered: i64 =
        sqlx::query_scalar("SELECT count(*) FROM invoices WHERE company_id = $1 AND number IS NOT NULL")
            .bind(cid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(numbered, 1);
}

/// A receipt in hand deposited by a line is the one entry that line stands for on its invoice: a second receipt of
/// the same invoice typed straight to the bank on the line's day, for the same amount, stays outstanding until a line
/// of its own comes, so the statement expected is the deposit alone.
#[tokio::test]
async fn bank_deposit_line_stands_for_its_own_receipt_only() {
    let Some((_db, mut ceo, base, customer, acc)) = bank_fixture("deposit-once").await else { return };
    let inv = issue(&mut ceo, &base, &customer).await;
    let pay = format!("{base}/invoices/{}/payments", inv["id"].as_str().unwrap());
    let cash =
        json!({ "date": "2026-12-05", "amount": "525", "method": "20", "reference": "CHQ 7", "account": "1170" });
    let held = ceo.ok("POST", &pay, Some(cash)).await["payments"][0]["id"].clone();
    ceo.ok("POST", &pay, Some(json!({ "date": "2026-12-08", "amount": "525", "method": "30", "reference": "TT-9" })))
        .await;
    let lines = statement(&mut ceo, &base, &acc, "08/12/2026;CHEQUE DEPOSIT;D1;;525.00\n").await;
    let line = lines["D1"]["id"].as_str().unwrap();
    let link = json!({ "kind": "payment", "id": inv["id"], "payment_id": held });
    ceo.ok("POST", &format!("{base}/bank/transactions/{line}/match"), Some(json!({ "links": [link] }))).await;
    let r = ceo
        .ok("GET", &format!("{base}/bank/accounts/{acc}/reconciliation?date=2026-12-08&statement_balance=525"), None)
        .await;
    assert_eq!((r["ledger_balance"].as_str(), r["difference"].as_str()), (Some("1050.00"), Some("0.00")), "{r}");
    let outstanding = r["outstanding"].as_array().unwrap();
    assert_eq!((outstanding.len(), outstanding[0]["amount"].as_str()), (1, Some("525.00")), "{r}");
}

/// A sign-off and a line's undo exclude each other: a line held by its match or undo keeps the statement from being
/// signed off (409), and an undo that started while a sign-off covering its line was being saved finds it signed off
/// and changes nothing (the invoice keeps the payment its line recorded).
#[tokio::test]
async fn bank_reset_and_statement_signoff_exclude_each_other() {
    let Some((db, mut ceo, base, customer, acc)) = bank_fixture("signoff-reset").await else { return };
    let cid = uuid::Uuid::parse_str(base.rsplit('/').next().unwrap()).unwrap();
    let inv = issue(&mut ceo, &base, &customer).await;
    let lines = statement(&mut ceo, &base, &acc, "05/12/2026;TRANSFER OASIS;T1;;1050.00\n").await;
    let line = lines["T1"]["id"].as_str().unwrap();
    let link = json!({ "kind": "invoice", "id": inv["id"] });
    ceo.ok("POST", &format!("{base}/bank/transactions/{line}/match"), Some(json!({ "links": [link] }))).await;
    let invoice = format!("{base}/invoices/{}", inv["id"].as_str().unwrap());
    assert_eq!(ceo.ok("GET", &invoice, None).await["payments"].as_array().unwrap().len(), 1);

    let save = format!("{base}/bank/accounts/{acc}/reconciliations");
    let signoff = json!({ "date": "2026-12-05", "statement_balance": "1050" });
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(format!("bank-line:{line}"))
    .execute(&db)
    .await
    .unwrap();
    let (status, err) = ceo.call("POST", &save, Some(signoff.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("line_in_progress")), "{err}");
    sqlx::query("DELETE FROM job_leases WHERE key = $1").bind(format!("bank-line:{line}")).execute(&db).await.unwrap();

    // A sign-off being saved (the company row held exclusively, as `reconciliations` holds it) while the line is undone.
    let mut gate = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(cid).execute(&mut *gate).await.unwrap();
    sqlx::query(
        "INSERT INTO bank_reconciliations (id, company_id, account_id, statement_date, status, data) \
         VALUES (gen_random_uuid(), $1, $2::uuid, '2026-12-05', 'locked', '\\x00')",
    )
    .bind(cid)
    .bind(&acc)
    .execute(&mut *gate)
    .await
    .unwrap();
    let mut tab = ceo.clone();
    let reset = format!("{base}/bank/transactions/{line}/reset");
    let ((status, err), ()) = tokio::join!(tab.call("POST", &reset, None), async {
        common::wait_blocked(&db, 1, "FROM companies").await;
        gate.commit().await.unwrap();
    });
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("reconciliation_locked")), "{err}");
    assert_eq!(ceo.ok("GET", &invoice, None).await["payments"].as_array().unwrap().len(), 1, "the payment stays");
    let txs = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
    assert_eq!(txs["items"][0]["status"], "matched");
}

/// A company of `support` (members, `fails`) with a current account, a customer and an issued invoice of AED 1,050.
async fn falcon_co(name: &str) -> Option<(support::Co, String, String, String)> {
    let mut co =
        support::Co::start("Aisha Al Mansoori", support::profile(name, "شركة الصقر", "100123456700003")).await?;
    let base = co.base.clone();
    let u = &mut co.owner;
    let acc = json!({ "name": "Current", "iban": "AE070331234567890123456" });
    let acc = support::id(&u.post(&format!("{base}/bank/accounts"), acc).await);
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = support::id(&u.post(&format!("{base}/customers"), customer).await);
    let inv = issue(&mut u.b, &base, &json!({ "id": customer })).await;
    Some((co, acc, customer, support::id(&inv)))
}

/// Imports `csv` lines (`Date;Description;Reference;Debit;Credit`) into `acc`; the line ids by reference.
async fn import_lines(
    u: &mut support::User,
    base: &str,
    acc: &str,
    csv: &str,
) -> std::collections::HashMap<String, String> {
    let content = format!("Date;Description;Reference;Debit;Credit\n{csv}");
    u.post(&format!("{base}/bank/accounts/{acc}/import"), json!({ "content": content })).await;
    let all = u.get(&format!("{base}/bank/transactions?account_id={acc}&limit=500")).await;
    lines_by_ref(&all).into_iter().map(|(k, v)| (k, v["id"].as_str().unwrap().to_string())).collect()
}

/// Money lent to an employee before any payroll is payroll's too: an accountant without payroll totals gets no book figures
/// that leave it out. The float it was paid from holds what is left of it for everyone, or a count would post a shortage.
#[tokio::test]
async fn an_advance_from_a_float_is_hidden_as_payroll_and_counted_as_cash() {
    let Some((mut co, acc, _, _)) = falcon_co("Falcon Advances LLC").await else { return };
    let (base, today) = (co.base.clone(), support::today().to_string());
    let (bank, balances) = (format!("{base}/bank"), format!("{base}/bank/balances"));
    let u = &mut co.owner;
    let float = u.post(&format!("{bank}/accounts"), json!({ "name": "Petty cash", "kind": "cash" })).await;
    let (code, float) = (float["ledger_code"].clone(), support::id(&float));
    let top_up = json!({ "date": today, "amount": "500", "description": "Top-up", "transfer_account_id": acc });
    u.post(&format!("{bank}/accounts/{float}/entries"), top_up).await;
    let employee = json!({ "name": "Lina Haddad", "nationality": "JO", "person_id": "12345679", "joining_date": "2025-06-01",
        "routing_code": "302620101", "iban": "AE070331234567890123456", "basic": "7000", "housing": "3000",
        "transport": "500", "other_allowances": "0" });
    let employee = support::id(&u.post(&format!("{base}/employees"), employee).await);
    let mut omar = co.member("Omar Haddad", "accountant", None).await;
    assert_eq!(support::d(&omar.get(&balances).await["books"]["cash"]), dec("500"));
    let advance = json!({ "employee_id": employee, "kind": "advance", "date": today, "amount": "120", "instalment": "120",
        "start_month": &today[..7], "paid_from": code });
    co.owner.post(&format!("{base}/payroll/loans"), advance).await;
    let (whole, seen) = (co.owner.get(&balances).await, omar.get(&balances).await);
    assert_eq!([&whole["books"]["cash"], &whole["totals"]["cash"]].map(support::d), [dec("380"); 2]);
    assert_eq!((&seen["books"], support::d(&seen["totals"]["cash"])), (&Value::Null, dec("380")), "{seen}");
    assert_eq!(omar.get(&format!("{base}/dashboard")).await["payroll_hidden"], true);
    let count = json!({ "date": today, "counted": "380" });
    let count = omar.post(&format!("{bank}/accounts/{float}/count"), count).await;
    assert_eq!((support::d(&count["difference"]), &count["line"]), (dec("0"), &Value::Null), "{count}");
}

/// The bank summary of the dashboard: each account in use with what its lines and the books say it holds, and the totals
/// in AED by kind. A card is money owed, a float holds what the books say, an archived account leaves the totals, and a
/// payment recorded without an account is named.
#[tokio::test]
async fn balances_total_every_account_in_use() {
    let Some((mut co, acc, customer, inv)) = falcon_co("Falcon Balances LLC").await else { return };
    let (base, today) = (co.base.clone(), support::today().to_string());
    let (bank, balances) = (format!("{base}/bank"), format!("{base}/bank/balances"));
    let u = &mut co.owner;
    let mut ids = Vec::new();
    for a in [
        json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.6725", "opening_balance": "1000" }),
        json!({ "name": "Petty cash", "kind": "cash" }),
        json!({ "name": "Visa", "kind": "card" }),
        json!({ "name": "Closed", "opening_balance": "70000" }),
        json!({ "name": "Dollar loan", "currency": "USD", "exchange_rate": "3.70", "opening_balance": "-1000" }),
    ] {
        ids.push(support::id(&u.post(&format!("{bank}/accounts"), a).await));
    }
    let [_, float, card, closed, _] = &ids[..] else { unreachable!() };
    u.post(&format!("{bank}/accounts/{closed}/archive"), json!({ "archived": true })).await;
    import_lines(u, &base, &acc, "05/12/2026;Oasis;R1;;1050.00\n06/12/2026;DEWA;R2;300.00;\n").await;
    import_lines(u, &base, card, "07/12/2026;Salik;R3;200.00;\n").await;
    // 500 from the bank to the float, not on the statement yet, and the invoice paid by hand into 1010.
    let top_up = json!({ "date": today, "amount": "500", "description": "Top-up", "transfer_account_id": acc });
    u.post(&format!("{bank}/accounts/{float}/entries"), top_up).await;
    let paid = json!({ "date": "2026-12-05", "amount": "1050", "method": "30" });
    u.post(&format!("{base}/invoices/{inv}/payments"), paid).await;

    let got = u.get(&balances).await;
    let rows: Vec<_> = got["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let [name, kind, books] = ["name", "kind", "books"].map(|k| a[k].as_str().unwrap());
            let figures = [&a["balance"], &a["balance_aed"]].map(support::d);
            (name, kind, figures, dec(books), a["unmatched"].as_u64().unwrap())
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("Current", "bank", [dec("750"), dec("750")], dec("550"), 2),
            ("Dollars", "bank", [dec("1000"), dec("3672.5")], dec("0"), 0),
            ("Petty cash", "cash", [dec("500"), dec("500")], dec("500"), 0),
            ("Visa", "card", [dec("-200"), dec("-200")], dec("0"), 1),
            // At the rate of the other dollar account, not at its own 3.70: 1,000 held and 1,000 owed are nothing.
            ("Dollar loan", "bank", [dec("-1000"), dec("-3672.5")], dec("0"), 0),
        ],
        "{got}"
    );
    let totals = |v: &Value| ["bank", "cash", "clearing", "card"].map(|k| support::d(&v[k]));
    assert_eq!(totals(&got["totals"]), [dec("750"), dec("500"), dec("0"), dec("-200")]);
    assert_eq!(totals(&got["books"]), [dec("550"), dec("500"), dec("0"), dec("0")]);
    assert_eq!((got["as_of"].as_str(), &got["unassigned"]), (Some(today.as_str()), &Value::Null));
    assert_eq!(got["accounts"][0]["last_date"], "2026-12-06");
    assert_eq!(balance(&mut u.b, &base, &today, "1010").await, dec("550"), "the trial balance's figure");

    // Dated ahead, a movement is not today's money, on the card or on the Bank page.
    let later = (support::today() + time::Duration::days(2)).to_string();
    let expected = json!({ "date": later, "amount": "50000", "description": "Expected" });
    u.post(&format!("{bank}/accounts/{acc}/entries"), expected).await;
    let now = u.get(&balances).await;
    assert_eq!([&now["accounts"][0]["balance"], &now["totals"]["bank"]].map(support::d), [dec("750"), dec("750")]);
    assert_eq!(now["accounts"][0]["last_date"], "2026-12-06");
    assert_eq!(support::d(&u.get(&format!("{bank}/accounts")).await["accounts"][0]["balance"]), dec("750"));

    // Once payroll has run, an accountant's books leave the salaries paid out: no book figures, unless granted totals.
    let employee = json!({ "name": "Omar Haddad", "nationality": "JO", "person_id": "12345678", "joining_date": "2025-06-01",
        "routing_code": "302620101", "iban": "AE070331234567890123456", "basic": "7000", "housing": "3000",
        "transport": "500", "other_allowances": "0" });
    u.post(&format!("{base}/employees"), employee).await;
    let run = support::id(&u.post(&format!("{base}/payroll/runs"), json!({ "month": "2026-11" })).await);
    let mut omar = co.member("Omar Haddad", "accountant", None).await;
    assert_eq!(omar.get(&balances).await["books"]["bank"], got["books"]["bank"], "a draft run posts nothing");
    co.owner.b.approve_payroll(&format!("{base}/payroll/runs/{run}")).await;
    let hidden = omar.get(&balances).await;
    assert_eq!((&hidden["books"], &hidden["accounts"][0]["books"]), (&Value::Null, &Value::Null), "{hidden}");
    assert_eq!(hidden["totals"], got["totals"]);
    let access = format!("{base}/members/{}/access", omar.id);
    co.owner.put(&access, json!({ "access": { "payroll": "totals" } })).await;
    assert_eq!(omar.get(&balances).await["books"], got["books"]);

    // An account no statement was imported into: its opening balance and what the books moved since, with an opening
    // journal or without.
    let u = &mut co.owner;
    let savings = json!({ "name": "Savings", "opening_balance": "100" });
    let savings = support::id(&u.post(&format!("{bank}/accounts"), savings).await);
    let row = async |u: &mut support::User| {
        let now = u.get(&balances).await;
        let row = now["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Savings").unwrap().clone();
        (support::d(&row["balance"]), row["from_books"].as_bool().unwrap(), support::d(&now["totals"]["bank"]))
    };
    assert_eq!(row(u).await, (dec("100"), false, dec("850")));
    let into = json!({ "date": today, "amount": "-260", "description": "To savings", "transfer_account_id": savings });
    u.post(&format!("{bank}/accounts/{float}/entries"), into).await;
    assert_eq!(row(u).await, (dec("360"), true, dec("1110")));
    let code = u.get(&format!("{bank}/accounts")).await["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Savings")
        .unwrap()["ledger_code"]
        .clone();
    let opening = json!({ "date": "2026-01-01", "memo": "Opening balance",
        "lines": [{ "account": code, "debit": "100" }, { "account": "3000", "credit": "100" }] });
    u.post(&format!("{base}/ledger/journals"), opening).await;
    assert_eq!(row(u).await, (dec("360"), true, dec("1110")));
    // Emptied, it holds nothing, not its opening balance again.
    let out = |amount: &str| json!({ "date": today, "amount": amount, "description": "Withdrawn", "account": "3200" });
    u.post(&format!("{bank}/accounts/{savings}/entries"), out("-360")).await;
    assert_eq!(row(u).await, (dec("0"), true, dec("750")));
    u.post(&format!("{bank}/accounts/{savings}/entries"), out("360")).await;
    assert_eq!(row(u).await, (dec("360"), true, dec("1110")));
    // One in dollars: the 1,000 it opened with and the 300 received in it, 1,101.75 in the books, as a revaluation has it.
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "USD",
        "exchange_rate": "3.6725", "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "300",
                    "tax_category": "S" }] });
    let sale = support::id(&u.post(&format!("{base}/invoices"), sale).await);
    u.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    let accounts = u.get(&format!("{bank}/accounts")).await["accounts"].clone();
    let dollars = accounts.as_array().unwrap().iter().find(|a| a["name"] == "Dollars").unwrap()["ledger_code"].clone();
    let paid = json!({ "date": "2026-12-05", "amount": "300", "method": "30", "account": dollars });
    u.post(&format!("{base}/invoices/{sale}/payments"), paid).await;
    let now = u.get(&balances).await;
    let held = now["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Dollars").unwrap();
    assert_eq!(held["from_books"], true);
    let figures = [&held["balance"], &held["balance_aed"], &held["books"], &now["totals"]["bank"]].map(support::d);
    assert_eq!(figures, ["1300", "4774.25", "1101.75", "2211.75"].map(dec));
    // An entry by hand is no statement: a fee of 10 comes off what the books hold, one dated ahead waits for its day.
    let fee = |date: &str| json!({ "date": date, "amount": "-10", "description": "Bank fee", "account": "7100" });
    for (date, held) in [(&today, "350"), (&later, "350")] {
        u.post(&format!("{bank}/accounts/{savings}/entries"), fee(date)).await;
        assert_eq!(row(u).await, (dec(held), true, dec("2201.75")), "{date}");
    }
    u.post(&format!("{bank}/accounts/{}/entries", ids[0]), fee(&today)).await;
    let now = u.get(&balances).await;
    let held = now["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Dollars").unwrap();
    assert_eq!((support::d(&held["balance"]), &held["from_books"]), (dec("1290"), &json!(true)), "{held}");

    // No account on 1010: what was recorded there is named and stays in the books' total.
    let Some(mut other) =
        support::Co::start("Sara", support::profile("No Accounts LLC", "بلا حسابات", "100123456700003")).await
    else {
        return;
    };
    let base = other.base.clone();
    let u = &mut other.owner;
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = u.post(&format!("{base}/customers"), customer).await;
    let inv = support::id(&issue(&mut u.b, &base, &customer).await);
    let paid = json!({ "date": "2026-12-05", "amount": "1050", "method": "30" });
    u.post(&format!("{base}/invoices/{inv}/payments"), paid).await;
    let got = u.get(&format!("{base}/bank/balances")).await;
    assert_eq!(got["accounts"], json!([]));
    assert_eq!([&got["unassigned"], &got["books"]["bank"]].map(support::d), [dec("1050"); 2]);
    assert_eq!(support::d(&got["totals"]["bank"]), dec("0"));
}

/// Money the books have on an account in another currency is in the bank total from its first entry, which equals the
/// books: AED 36,725 sent to a dollar account at 3.6725 is 10,000 there before its own line and after, and 3,672.50 put in
/// by a journal another 1,000. A revaluation counts it too: AED 4,000 sent to a euro account at 4.00 and an invoice of
/// AED 1,050 paid into it are EUR 1,262.50, worth 126.25 more at 4.10.
#[tokio::test]
async fn money_moved_to_a_foreign_account_stays_in_the_total() {
    let Some((mut co, acc, _, inv)) = falcon_co("Falcon Transfers LLC").await else { return };
    let (base, day) = (co.base.clone(), "2026-12-05");
    let (bank, balances) = (format!("{base}/bank"), format!("{base}/bank/balances"));
    let u = &mut co.owner;
    let account = async |u: &mut support::User, body: Value| {
        let a = u.post(&format!("{bank}/accounts"), body).await;
        (support::id(&a), a["ledger_code"].as_str().unwrap().to_string())
    };
    let journal = async |u: &mut support::User, memo: &str, date: &str, code: &str, amount: &str| {
        let lines = json!([{ "account": code, "debit": amount }, { "account": "3000", "credit": amount }]);
        u.post(&format!("{base}/ledger/journals"), json!({ "date": date, "memo": memo, "lines": lines })).await;
    };
    // What each account holds, and the bank total here and in the books.
    let held = async |u: &mut support::User| {
        let got = u.get(&balances).await;
        let of = |v: &Value| -> Vec<rust_decimal::Decimal> {
            v["accounts"].as_array().unwrap().iter().map(|a| support::d(&a["balance"])).collect()
        };
        let rows = of(&got);
        // The list of accounts, which the assistant reads too, has the figures of the dashboard.
        assert_eq!(of(&u.get(&format!("{bank}/accounts")).await), rows);
        (rows, support::d(&got["totals"]["bank"]), support::d(&got["books"]["bank"]))
    };
    let dollars = json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.6725" });
    let (usd, usd_code) = account(u, dollars).await;
    journal(u, "Capital paid in", "2026-12-01", "1010", "100000").await;
    let all = dec("100000");
    assert_eq!(held(u).await, (vec![all, dec("0")], all, all));
    let entry = |amount: &str, to: &str| json!({ "date": day, "amount": amount, "description": "Transfer", "transfer_account_id": to });
    u.post(&format!("{bank}/accounts/{acc}/entries"), entry("-36725", &usd)).await;
    assert_eq!(held(u).await, (vec![dec("63275"), dec("10000")], all, all));
    u.post(&format!("{bank}/accounts/{usd}/entries"), entry("10000", &acc)).await;
    assert_eq!(held(u).await, (vec![dec("63275"), dec("10000")], all, all));
    journal(u, "Capital paid in", "2026-12-06", &usd_code, "3672.50").await;
    assert_eq!(held(u).await, (vec![dec("63275"), dec("11000")], dec("103672.50"), dec("103672.50")));

    let euros = json!({ "name": "Euros", "currency": "EUR", "exchange_rate": "4" });
    let (eur, eur_code) = account(u, euros).await;
    u.post(&format!("{bank}/accounts/{acc}/entries"), entry("-4000", &eur)).await;
    let paid = json!({ "date": day, "amount": "1050", "method": "30", "account": eur_code });
    u.post(&format!("{base}/invoices/{inv}/payments"), paid).await;
    assert_eq!(held(u).await.0, ["59275", "11000", "1262.50"].map(dec));
    let run = json!({ "date": "2026-12-07", "rates": { "EUR": "4.1", "USD": "3.6725" } });
    let run = u.post(&format!("{base}/ledger/fx-revaluations"), run).await;
    assert_eq!(support::d(&run["effect"]["EUR"]), dec("126.25"), "{run}");

    // The bank began with 10,000, the ledger with 9,500, on the same day or the day before: a cheque of 500 not presented
    // is the only difference, and the statement is signed as it is.
    for (i, (name, date)) in [("Savings", "2026-01-01"), ("Reserve", "2025-12-31")].into_iter().enumerate() {
        let opened = json!({ "name": name, "opening_balance": "10000", "opening_date": "2026-01-01" });
        let (savings, code) = account(u, opened).await;
        journal(u, "Opening balances", date, &code, "9500").await;
        assert_eq!(held(u).await.0[3 + i], dec("10000"));
        let savings = format!("{bank}/accounts/{savings}");
        let signed = u.get(&format!("{savings}/reconciliation?date={day}&statement_balance=10000")).await;
        assert_eq!(support::d(&signed["difference"]), dec("0"), "{signed}");
        let outstanding = signed["outstanding"].as_array().unwrap();
        assert_eq!(outstanding.iter().map(|i| support::d(&i["amount"])).collect::<Vec<_>>(), [dec("-500")]);
        u.post(&format!("{savings}/reconciliations"), json!({ "date": day, "statement_balance": "10000" })).await;
    }

    // The only account is in dollars, on 1010: 5,000 less a purchase of 100 paid at once, and AED 1,050 received
    // without naming an account, 285.91 at 3.6725. In the books 18,362.50 - 367.25 + 1,050.
    let profile = support::profile("Dollar Only LLC", "دولار فقط", "100123456700003");
    let Some(mut other) = support::Co::start("Sara", profile).await else { return };
    let base = other.base.clone();
    let u = &mut other.owner;
    let opened = json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.6725", "opening_balance": "5000",
        "opening_date": "2026-12-01" });
    let code = u.post(&format!("{base}/bank/accounts"), opened).await["ledger_code"].clone();
    assert_eq!(code, "1010");
    let opening = json!({ "date": "2026-12-01", "memo": "Opening balances",
        "lines": [{ "account": code, "debit": "18362.50" }, { "account": "3000", "credit": "18362.50" }] });
    u.post(&format!("{base}/ledger/journals"), opening).await;
    let software = json!({ "date": day, "supplier_name": "Software Co", "supplier_country": "US", "category": "software",
        "description": "Subscription", "currency": "USD", "exchange_rate": "3.6725", "net_amount": "100", "vat_amount": "0",
        "treatment": "out_of_scope", "payment_method": "bank_transfer" });
    u.post(&format!("{base}/expenses"), software).await;
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = u.post(&format!("{base}/customers"), customer).await;
    let inv = support::id(&issue(&mut u.b, &base, &customer).await);
    let paid = json!({ "date": day, "amount": "1050", "method": "30" });
    u.post(&format!("{base}/invoices/{inv}/payments"), paid).await;
    let got = u.get(&format!("{base}/bank/balances")).await;
    let figures = [&got["accounts"][0]["balance"], &got["totals"]["bank"], &got["books"]["bank"]].map(support::d);
    assert_eq!(figures, ["5185.91", "19045.25", "19045.25"].map(dec), "{got}");
}

/// No rate for the euro is published: AED 1,000 put into the euro account in use, at 5, is EUR 200 for the dashboard, the
/// list of accounts and the assistant, though an older euro account at 4 is archived.
#[tokio::test]
async fn an_archived_account_lends_no_rate_to_the_one_in_use() {
    let profile = support::profile("Two Euros LLC", "يوروان", "100123456700003");
    let Some(mut co) = support::Co::start("Sara", profile).await else { return };
    let (app, base) = (co.app.clone(), co.base.clone());
    let u = &mut co.owner;
    let mut made = Vec::new();
    for (name, rate) in [("Old euros", "4"), ("Euros", "5")] {
        let a = json!({ "name": name, "currency": "EUR", "exchange_rate": rate });
        made.push(u.post(&format!("{base}/bank/accounts"), a).await);
    }
    let old = support::id(&made[0]);
    u.post(&format!("{base}/bank/accounts/{old}/archive"), json!({ "archived": true })).await;
    let lines =
        json!([{ "account": made[1]["ledger_code"], "debit": "1000" }, { "account": "3000", "credit": "1000" }]);
    let capital = json!({ "date": "2026-12-05", "memo": "Capital paid in", "lines": lines });
    u.post(&format!("{base}/ledger/journals"), capital).await;
    u.put(&format!("{base}/ai/enabled"), json!({ "enabled": true, "consent": true })).await;
    let token = json!({ "name": "Assistant", "scope": "read", "expires_days": 30 });
    let token = u.post(&format!("{base}/tokens"), token).await["token"].as_str().unwrap().to_string();
    let (failed, told) = mcp(&app, &token, "list_bank_accounts", json!({})).await;
    assert!(!failed, "{told}");
    let told: Value = serde_json::from_str(&told).unwrap();
    for all in [u.get(&format!("{base}/bank/balances")).await, u.get(&format!("{base}/bank/accounts")).await, told] {
        let row = all["accounts"].as_array().unwrap().iter().find(|a| a["id"] == made[1]["id"]).unwrap();
        assert_eq!(support::d(&row["balance"]), dec("200"), "{all}");
    }
}

/// EUR 10,000 at 4.00 and 1,000 of it spent on 30 November at 4.00: revalued at 4.10 that day, 9,000 gain 900. November is
/// closed; the bank shows the purchase on 2 December. Its match, and the undo of it, leave November as it was closed, and
/// from the line on the money is gone once.
#[tokio::test]
async fn a_match_leaves_the_closed_revaluation_alone() {
    let profile = support::profile("Euro Only LLC", "يورو فقط", "100123456700003");
    let Some(mut co) = support::Co::start("Sara", profile).await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let opened = json!({ "name": "Euros", "currency": "EUR", "exchange_rate": "4", "opening_balance": "10000",
        "opening_date": "2026-11-01" });
    let a = u.post(&format!("{base}/bank/accounts"), opened).await;
    let (acc, code) = (support::id(&a), a["ledger_code"].as_str().unwrap().to_string());
    assert_eq!(code, "1010", "a purchase paid without naming an account is on it");
    let opening = json!({ "date": "2026-11-01", "memo": "Opening balances",
        "lines": [{ "account": code, "debit": "40000" }, { "account": "3000", "credit": "40000" }] });
    u.post(&format!("{base}/ledger/journals"), opening).await;
    let hotel = json!({ "date": "2026-11-30", "supplier_name": "Hotel", "supplier_country": "FR", "category": "travel",
        "description": "Paris stay", "currency": "EUR", "exchange_rate": "4", "net_amount": "1000", "vat_amount": "0",
        "treatment": "out_of_scope", "payment_method": "bank_transfer" });
    let hotel = support::id(&u.post(&format!("{base}/expenses"), hotel).await);
    let runs = format!("{base}/ledger/fx-revaluations");
    let run = u.post(&runs, json!({ "date": "2026-11-30", "rates": { "EUR": "4.1" } })).await;
    assert_eq!(support::d(&run["effect"]["EUR"]), dec("900"), "{run}");
    u.put(&format!("{base}/ledger/settings"), json!({ "books_closed_until": "2026-11-30" })).await;
    let lines = import_lines(u, &base, &acc, "02/12/2026;HOTEL PARIS;H;1000.00;\n").await;
    let line = format!("{base}/bank/transactions/{}", lines["H"]);
    u.post(&format!("{line}/match"), json!({ "links": [{ "kind": "expense", "id": hotel }] })).await;
    // 36,000 dirhams carried and 900 of gain.
    assert_eq!(balance(&mut u.b, &base, "2026-11-30", &code).await, dec("36900"));
    let run = u.post(&runs, json!({ "date": "2026-12-02", "rates": { "EUR": "4.1" } })).await;
    assert_eq!(support::d(&run["effect"]["EUR"]), dec("900"), "{run}");
    u.post(&format!("{line}/reset"), json!({})).await;
    assert_eq!(balance(&mut u.b, &base, "2026-11-30", &code).await, dec("36900"));
}

/// An account no statement was imported into: an accountant without payroll totals sees what their own books hold on it, the
/// salaries left out as everywhere else, before and after 10,500 of salaries leave the 1,050 received.
#[tokio::test]
async fn an_accountant_keeps_the_balance_once_salaries_are_paid() {
    let Some((mut co, _, _, inv)) = falcon_co("Falcon Payday LLC").await else { return };
    let base = co.base.clone();
    let balances = format!("{base}/bank/balances");
    let paid = json!({ "date": "2026-12-05", "amount": "1050", "method": "30" });
    co.owner.post(&format!("{base}/invoices/{inv}/payments"), paid).await;
    let mut omar = co.member("Omar Haddad", "accountant", None).await;
    let seen = |v: &Value| (support::d(&v["totals"]["bank"]), v["accounts"][0]["from_books"].as_bool().unwrap());
    assert_eq!(seen(&omar.get(&balances).await), (dec("1050"), true));
    let employee = json!({ "name": "Lina Haddad", "nationality": "JO", "person_id": "12345679", "joining_date": "2025-06-01",
        "routing_code": "302620101", "iban": "AE070331234567890123456", "basic": "7000", "housing": "3000",
        "transport": "500", "other_allowances": "0" });
    co.owner.post(&format!("{base}/employees"), employee).await;
    let run = support::id(&co.owner.post(&format!("{base}/payroll/runs"), json!({ "month": "2026-11" })).await);
    co.owner.b.approve_payroll(&format!("{base}/payroll/runs/{run}")).await;
    co.owner.post(&format!("{base}/payroll/runs/{run}/paid"), json!({ "date": "2026-11-28" })).await;
    let (whole, own) = (co.owner.get(&balances).await, omar.get(&balances).await);
    assert_eq!((seen(&whole), seen(&own)), ((dec("-9450"), true), (dec("1050"), true)), "{own}");
    assert_eq!(own["books"], Value::Null);
}

/// What a bank line refuses before anything posts: categorisations that would overflow, split a transfer, or pay a
/// tax return that is not one (or with money in); matches mixing a cheque, transfer, payroll run or facility with
/// other documents, a difference on a whole-line match, a payroll run for money in or on a card, a recorded receipt
/// of another amount or document; an expense from money in, an invoice from money out, ignoring a posted line, and
/// paying a bill again that a cash float paid. A member without payroll totals never matches a payroll run.
#[tokio::test]
async fn bank_lines_refuse_what_they_cannot_be() {
    let Some((mut co, acc, customer, inv)) = falcon_co("Falcon Refusals LLC").await else { return };
    let base = co.base.clone();
    let bank = format!("{base}/bank");
    let u = &mut co.owner;
    let savings = u.post(&format!("{bank}/accounts"), json!({ "name": "Savings" })).await;
    let savings_code = savings["ledger_code"].as_str().unwrap().to_string();
    let paid = u
        .post(
            &format!("{base}/invoices/{inv}/payments"),
            json!({ "method": "30", "amount": "1050", "date": "2026-12-03" }),
        )
        .await;
    let pid = paid["payments"][0]["id"].as_str().unwrap().to_string();
    let draft = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "AED",
                        "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                    "unit_price": "1000", "tax_category": "S" }] });
    let draft = support::id(&u.post(&format!("{base}/invoices"), draft).await);
    u.post(&format!("{bank}/accounts"), json!({ "name": "Petty cash", "kind": "cash" })).await;
    let wash = json!({ "date": "2026-12-04", "supplier_name": "Shine Car Wash", "description": "Van wash", "category": "vehicles",
                       "currency": "AED", "net_amount": "345", "vat_amount": "0", "treatment": "out_of_scope", "paid_account": "1001" });
    let wash = support::id(&u.post(&format!("{base}/expenses"), wash).await);
    let lines = import_lines(
        u,
        &base,
        &acc,
        "05/12/2026;TT IN ALPHA;A;;1,050.00\n06/12/2026;PAYMENT BRAVO;B;345.00;\n07/12/2026;CHARGES CHARLIE;C;50.00;\n",
    )
    .await;
    let (a, b, c) = (&lines["A"], &lines["B"], &lines["C"]);
    let nobody = "00000000-0000-7000-8000-000000000001";

    let split = |account: &str, amount: &str| json!({ "account": account, "amount": amount });
    let categorisations = [
        (c, json!({ "account": "6100", "note": "x".repeat(501) }), "note", "too_long"),
        (
            c,
            json!({ "lines": ([vec![split("6100", "2"); 20], vec![split("6200", "10")]].concat()) }),
            "lines",
            "out_of_range",
        ),
        (c, json!({ "lines": [split(&savings_code, "25"), split("6100", "25")] }), "lines.0.account", "transfer"),
        (
            c,
            json!({ "lines": [{ "account": "6100", "amount": "25", "note": "y".repeat(201) }, split("6200", "25")] }),
            "lines.0.note",
            "too_long",
        ),
        (c, json!({ "account": "6100", "tax_period": "2026-13-01" }), "tax_period", "invalid_date"),
        (c, json!({ "account": "6100", "tax_period": "2026-10-01" }), "tax_period", "invalid"),
        (a, json!({ "account": "2100", "tax_period": "2026-10-01" }), "tax_period", "invalid"),
    ];
    for (line, body, field, code) in categorisations {
        let path = format!("{bank}/transactions/{line}/categorise");
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(body)).await;
        assert_eq!(err["fields"][field], code, "{field}: {err}");
    }
    let link = |kind: &str, id: &str| json!({ "kind": kind, "id": id });
    let receipt =
        |id: &str, amount: Option<&str>| json!({ "kind": "payment", "id": id, "payment_id": pid, "amount": amount });
    let difference = json!({ "account": "7100", "amount": "1" });
    let matches = [
        (c, json!({ "links": [link("transfer", nobody), link("invoice", &inv)] }), "links", "transfer_only"),
        (c, json!({ "links": [link("payroll_run", nobody), link("invoice", &inv)] }), "links", "payroll_only"),
        (c, json!({ "links": [link("facility", nobody), link("invoice", &inv)] }), "links", "facility_only"),
        (c, json!({ "links": [link("facility", nobody)], "difference": difference }), "difference", "invalid"),
        (c, json!({ "links": [link("claim", nobody)], "difference": difference }), "difference", "invalid"),
        (c, json!({ "links": [link("transfer", nobody)] }), "links", "invalid"),
        (c, json!({ "links": [link("payroll_return", nobody)] }), "links", "invalid"),
        (a, json!({ "links": [link("payroll_run", nobody)] }), "links", "money_in_matches_invoices"),
        (a, json!({ "links": [link("payment", &inv)] }), "links", "invalid"),
        (a, json!({ "links": [receipt(nobody, None)] }), "links", "invalid"),
        (a, json!({ "links": [receipt(&draft, None)] }), "links", "payment_not_matchable"),
        (a, json!({ "links": [receipt(&inv, Some("1000"))] }), "links", "allocations_must_equal_amount"),
        (b, json!({ "links": [link("expense", &wash)] }), "links", "paid_from_cash"),
        (a, json!({ "links": [link("expense", &wash)] }), "links", "bill_amount_mismatch"),
    ];
    for (line, body, field, code) in matches {
        let path = format!("{bank}/transactions/{line}/match");
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(body.clone())).await;
        assert_eq!(err["fields"][field], code, "{body}: {err}");
    }
    let err = u.fails(StatusCode::CONFLICT, "POST", &format!("{bank}/transactions/{a}/expense"), Some(json!({}))).await;
    assert_eq!(err["error"], "not_money_out");
    let to_invoice = json!({ "customer_id": customer, "description": "Services" });
    let err = u
        .fails(
            StatusCode::UNPROCESSABLE_ENTITY,
            "POST",
            &format!("{bank}/transactions/{c}/invoice/issue"),
            Some(to_invoice),
        )
        .await;
    assert_eq!(err["fields"]["amount"], "money_in_only");
    u.post(&format!("{bank}/transactions/{c}/categorise"), json!({ "account": "6100" })).await;
    let err = u
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &format!("{bank}/transactions/{c}/ignore"),
            Some(json!({ "ignored": true })),
        )
        .await;
    assert_eq!(err["error"], "already_reconciled");
    // A card's payment out is no salary run.
    let card = support::id(&u.post(&format!("{bank}/accounts"), json!({ "name": "Visa", "kind": "card" })).await);
    let card_lines = import_lines(u, &base, &card, "08/12/2026;WPS SALARY DELTA;D;3,000.00;\n").await;
    let path = format!("{bank}/transactions/{}/match", card_lines["D"]);
    let err = u
        .fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(json!({ "links": [link("payroll_run", nobody)] })))
        .await;
    assert_eq!(err["fields"]["links"], "invalid");
    // Only those who see payroll totals match a salary run.
    let mut clerk = co.member("Clerk Salim", "accountant", None).await;
    let path = format!("{bank}/transactions/{b}/match");
    let err = clerk
        .fails(StatusCode::FORBIDDEN, "POST", &path, Some(json!({ "links": [link("payroll_run", nobody)] })))
        .await;
    assert_eq!(err["error"], "area_restricted");
    // Only the line categorised by hand moved the books.
    let u = &mut co.owner;
    let tb = support::tb(u, &base, "2026-12-31").await;
    assert_eq!((tb.get("1010"), tb.get("6100"), tb.get("2100")), (dec("1000"), dec("50"), dec("-50")), "{:?}", tb.bal);
}

/// Accounts, rules and hand entries keep their checks: an unknown kind, a payment provider's account without a known
/// provider, its fees' VAT or its switch date; payouts only of a provider's account; at most nine cash floats; an
/// account with a cheque book is archived, not deleted; a rule updated in place (never another company's) and an
/// expense rule tried on recent lines; entries on an archived float, with two actions, a transfer to itself, split
/// across accounts (a split that does not add up leaves no line); a new rate for lines categorised from then on.
#[tokio::test]
async fn bank_accounts_rules_and_entries_keep_their_checks() {
    let Some((mut co, acc, _, _)) = falcon_co("Falcon Accounts LLC").await else { return };
    let base = co.base.clone();
    let bank = format!("{base}/bank");
    let u = &mut co.owner;
    let accounts = format!("{bank}/accounts");
    let err = u
        .fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &accounts, Some(json!({ "name": "X", "kind": "savings" })))
        .await;
    assert_eq!(err["fields"]["kind"], "invalid");
    let clearing = |extra: Value| {
        let mut a =
            json!({ "name": "Provider", "kind": "clearing", "provider": "stripe", "opening_date": "2026-01-01" });
        for (k, v) in extra.as_object().unwrap() {
            a[k] = v.clone();
        }
        a
    };
    for (extra, field, code) in [
        (json!({ "provider": "acme-pay" }), "provider", "invalid"),
        (json!({ "fee_vat": "half" }), "fee_vat", "invalid"),
        (json!({ "opening_date": null }), "opening_date", "required"),
        (json!({ "provider": null }), "provider", "required"),
    ] {
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &accounts, Some(clearing(extra))).await;
        assert_eq!(err["fields"][field], code, "{err}");
    }
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "GET", &format!("{accounts}?payouts={acc}"), None).await;
    assert_eq!(err["fields"]["payouts"], "invalid");
    let stripe = json!({ "name": "Stripe", "kind": "clearing", "provider": "stripe", "opening_date": "2026-01-01" });
    let stripe = support::id(&u.post(&accounts, stripe).await);
    let (status, csv) = u.b.call("GET", &format!("{accounts}?payouts={stripe}"), None).await;
    assert_eq!(status, StatusCode::OK, "a provider's payouts download: {csv}");
    let mut floats = Vec::new();
    for n in 1..=9 {
        floats.push(support::id(&u.post(&accounts, json!({ "name": format!("Float {n}"), "kind": "cash" })).await));
    }
    let err =
        u.fails(StatusCode::CONFLICT, "POST", &accounts, Some(json!({ "name": "Float 10", "kind": "cash" }))).await;
    assert_eq!(err["error"], "too_many_accounts");
    let second = support::id(&u.post(&accounts, json!({ "name": "Payroll account" })).await);
    u.post(&format!("{bank}/cheque-books"), json!({ "account_id": second, "first": "000100", "last": "000149" })).await;
    let err = u.fails(StatusCode::CONFLICT, "DELETE", &format!("{accounts}/{second}"), None).await;
    assert_eq!(err["error"], "lines_kept");

    // Entries on a float.
    let float = &floats[0];
    let entries = format!("{accounts}/{float}/entries");
    let stationery = json!({ "date": "2026-12-02", "supplier_name": "Al Futtaim Stationery", "description": "Stationery",
                             "category": "office", "currency": "AED", "net_amount": "50", "vat_amount": "0", "treatment": "out_of_scope" });
    let entry = |extra: Value| {
        let mut e = json!({ "date": "2026-12-02", "amount": "-50", "description": "Stationery" });
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    for (extra, field) in [
        (json!({ "account": "6100", "expense": stationery }), "account"),
        (json!({ "transfer_account_id": float }), "transfer_account_id"),
        (json!({ "transfer_account_id": "00000000-0000-7000-8000-000000000001" }), "transfer_account_id"),
        (json!({ "amount": "50", "expense": stationery }), "expense"),
        (json!({ "facility": { "kind": "invoice", "id": "00000000-0000-7000-8000-000000000001" } }), "facility"),
    ] {
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &entries, Some(entry(extra))).await;
        assert!(err["fields"][field].is_string(), "{field}: {err}");
    }
    let split = json!({ "lines": [{ "account": "6100", "amount": "30" }, { "account": "6200", "amount": "20" }] });
    let t = u.post(&entries, entry(split)).await;
    assert_eq!((t["status"].as_str(), t["splits"].as_array().map(Vec::len)), (Some("categorised"), Some(2)), "{t}");
    let short = json!({ "lines": [{ "account": "6100", "amount": "30" }, { "account": "6200", "amount": "10" }] });
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &entries, Some(entry(short))).await;
    assert_eq!(err["fields"]["lines"], "allocations_must_equal_amount");
    let on_float = u.get(&format!("{bank}/transactions?account_id={float}")).await;
    assert_eq!(on_float["items"].as_array().unwrap().len(), 1, "the refused entry is not kept: {on_float}");
    let err = u.fails(StatusCode::CONFLICT, "DELETE", &format!("{bank}/transactions/{}", support::id(&t)), None).await;
    assert_eq!(err["error"], "already_reconciled");
    let err = u
        .fails(
            StatusCode::UNPROCESSABLE_ENTITY,
            "POST",
            &format!("{accounts}/{float}/count"),
            Some(json!({ "date": "2026-02-30", "counted": "1" })),
        )
        .await;
    assert_eq!(err["fields"]["date"], "invalid_date");
    u.post(&format!("{accounts}/{}/archive", floats[1]), json!({ "archived": true })).await;
    let path = format!("{accounts}/{}/entries", floats[1]);
    let err = u.fails(StatusCode::CONFLICT, "POST", &path, Some(entry(json!({ "account": "6100" })))).await;
    assert_eq!(err["error"], "account_archived");
    let tb = support::tb(u, &base, "2026-12-31").await;
    assert_eq!((tb.get("1001"), tb.get("6100"), tb.get("6200")), (dec("-50"), dec("30"), dec("20")));

    // Rules: updated in place, not another company's; an expense rule tried on this quarter's lines.
    let today = fiscenvo::invoices::today();
    let day = format!("{:02}/{:02}/{}", today.day(), u8::from(today.month()), today.year());
    import_lines(u, &base, &acc, &format!("{day};DEWA ELECTRICITY;E1;300.00;\n{day};CHARLIE TRADING;E2;120.00;\n"))
        .await;
    let rule =
        u.post(&format!("{bank}/rules"), json!({ "contains": "DEWA", "direction": "out", "account": "6200" })).await;
    let rid = support::id(&rule);
    let changed = json!({ "contains": "DEWA ELECTRICITY", "direction": "out", "account": "6100", "priority": 5 });
    let r = u.put(&format!("{bank}/rules/{rid}"), changed.clone()).await;
    assert_eq!(
        (r["contains"].as_str(), r["account"].as_str(), r["priority"].as_i64()),
        (Some("DEWA ELECTRICITY"), Some("6100"), Some(5))
    );
    u.fails(
        StatusCode::NOT_FOUND,
        "PUT",
        &format!("{bank}/rules/00000000-0000-7000-8000-000000000001"),
        Some(changed.clone()),
    )
    .await;
    let Some((mut other, ..)) = falcon_co("Falcon Other LLC").await else { return };
    let theirs = format!("{}/bank/rules/{rid}", other.base);
    other.owner.fails(StatusCode::NOT_FOUND, "PUT", &theirs, Some(changed)).await;
    let u = &mut co.owner;
    assert_eq!(u.get(&format!("{bank}/rules")).await[0]["account"], "6100", "unchanged by the other company");
    let expense = json!({ "contains": "CHARLIE", "direction": "out", "supplier": "Charlie Trading", "category": "office",
                          "treatment": "standard" });
    let tried = u.post(&format!("{bank}/rules/test"), expense).await;
    assert_eq!(
        (tried["matched"].as_u64(), tried["lines"][0]["would"]["expense"].as_str()),
        (Some(1), Some("Charlie Trading")),
        "{tried}"
    );

    // A new rate is for lines categorised from then on: the posted ones keep theirs.
    let usd = json!({ "name": "Dollar", "currency": "USD", "exchange_rate": "3.6725" });
    let usd = support::id(&u.post(&accounts, usd).await);
    let l =
        import_lines(u, &base, &usd, "05/12/2026;USD CHARGE ONE;U1;100.00;\n06/12/2026;USD CHARGE TWO;U2;100.00;\n")
            .await;
    u.post(&format!("{bank}/transactions/{}/categorise", l["U1"]), json!({ "account": "7100" })).await;
    assert_eq!(support::tb(u, &base, "2026-12-31").await.get("7100"), dec("367.25"));
    u.put(&format!("{accounts}/{usd}"), json!({ "name": "Dollar", "currency": "USD", "exchange_rate": "3.70" })).await;
    assert_eq!(support::tb(u, &base, "2026-12-31").await.get("7100"), dec("367.25"), "posted at the rate of its day");
    u.post(&format!("{bank}/transactions/{}/categorise", l["U2"]), json!({ "account": "7100" })).await;
    assert_eq!(support::tb(u, &base, "2026-12-31").await.get("7100"), dec("737.25"));
}

/// One tool over MCP with an API token: (whether it failed, its text).
async fn mcp(app: &axum::Router, token: &str, tool: &str, args: Value) -> (bool, String) {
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
    let v: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
    let text = v["result"]["content"][0]["text"].as_str().or(v["error"]["message"].as_str()).unwrap_or_default();
    (v["result"]["isError"] != false, text.to_string())
}

/// An automatic expense rule naming a supplier's record books its purchases with the supplier's TRN (their input VAT
/// is recoverable); a rule naming no such record is refused. Money in split across accounts posts each share. The
/// assistant's bank tools over MCP suggest, match and categorise with a write token, never with a read one.
#[tokio::test]
async fn bank_rules_with_a_supplier_and_the_assistants_bank_tools() {
    let Some((mut co, acc, _, inv)) = falcon_co("Falcon Tools LLC").await else { return };
    let base = co.base.clone();
    let bank = format!("{base}/bank");
    let u = &mut co.owner;
    let supplier = json!({ "name": "Echo Supplies LLC", "trn": "100333444555003",
                           "address": { "street": "Al Quoz", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let supplier = support::id(&u.post(&format!("{base}/suppliers"), supplier).await);
    let rule = |id: &str| {
        json!({ "contains": "ECHO", "direction": "out", "supplier_id": id, "category": "office", "treatment": "standard",
                "auto": true })
    };
    let err = u
        .fails(
            StatusCode::UNPROCESSABLE_ENTITY,
            "POST",
            &format!("{bank}/rules"),
            Some(rule("00000000-0000-7000-8000-000000000001")),
        )
        .await;
    assert_eq!(err["fields"]["supplier_id"], "not_found");
    let r = u.post(&format!("{bank}/rules"), rule(&supplier)).await;
    assert_eq!(r["supplier"], "Echo Supplies LLC", "the record names the rule's expenses: {r}");
    let lines = import_lines(
        u,
        &base,
        &acc,
        "05/12/2026;ECHO SUPPLIES PAPER;E1;105.00;\n06/12/2026;TT IN FOXTROT;F1;;1,050.00\n07/12/2026;REFUND GOLF;G1;;300.00\n08/12/2026;CHARGES HOTEL;H1;40.00;\n",
    )
    .await;
    let made = u.get(&format!("{base}/expenses")).await;
    let made = made["items"].as_array().or(made.as_array()).unwrap().clone();
    let echo = made.iter().find(|e| e["supplier_name"] == "Echo Supplies LLC").unwrap_or_else(|| panic!("{made:?}"));
    assert_eq!(
        (echo["supplier_trn"].as_str(), echo["vat_amount"].as_str(), echo["net_amount"].as_str()),
        (Some("100333444555003"), Some("5.00"), Some("100.00")),
        "{echo}"
    );
    // Money back split: 200 of income out of scope, 100 back on an expense.
    let split = json!({ "lines": [{ "account": "4000", "amount": "200", "vat": "out_of_scope" }, { "account": "6100", "amount": "100" }] });
    u.post(&format!("{bank}/transactions/{}/categorise", lines["G1"]), split).await;
    let tb = support::tb(u, &base, "2026-12-31").await;
    assert_eq!((tb.get("1300"), tb.get("4000"), tb.get("6100")), (dec("5"), dec("-1200"), dec("-100")), "{:?}", tb.bal);

    u.put(&format!("{base}/ai/enabled"), json!({ "enabled": true, "consent": true })).await;
    let token = |scope: &str| json!({ "name": format!("Assistant {scope}"), "scope": scope, "expires_days": 30 });
    let write = u.post(&format!("{base}/tokens"), token("write")).await["token"].as_str().unwrap().to_string();
    let read = u.post(&format!("{base}/tokens"), token("read")).await["token"].as_str().unwrap().to_string();
    let f1 = &lines["F1"];
    let (failed, text) = mcp(&co.app, &read, "suggest_bank_matches", json!({ "transaction_id": f1 })).await;
    assert!(!failed && text.contains(&inv), "the invoice of the amount is suggested: {text}");
    let reconcile = json!({ "transaction_id": f1, "links": [{ "kind": "invoice", "id": inv }] });
    let (failed, _) = mcp(&co.app, &read, "reconcile_bank_transaction", reconcile.clone()).await;
    assert!(failed, "a read token matches nothing");
    let (failed, text) = mcp(&co.app, &write, "reconcile_bank_transaction", reconcile).await;
    assert!(!failed, "{text}");
    let (failed, text) = mcp(
        &co.app,
        &write,
        "categorise_bank_transaction",
        json!({ "transaction_id": lines["H1"], "account": "1300" }),
    )
    .await;
    assert!(failed, "input VAT only through purchases: {text}");
    let (failed, text) = mcp(
        &co.app,
        &write,
        "categorise_bank_transaction",
        json!({ "transaction_id": lines["H1"], "account": "7100" }),
    )
    .await;
    assert!(!failed, "{text}");
    let u = &mut co.owner;
    assert_eq!(u.get(&format!("{base}/invoices/{inv}")).await["totals"]["due"], "0.00");
    let tb = support::tb(u, &base, "2026-12-31").await;
    assert_eq!((tb.get("1100"), tb.get("7100")), (dec("0"), dec("40")));
}

/// A match and its undo write the documents and then the line: a return filed (the company row taken `FOR UPDATE`,
/// `filed_seq` moved) while the invoice's payment is being written waits for the line, never lands between them. Before,
/// the line's own write was refused (`period_locked`): the payment recorded with the line left as it was, or the payment
/// taken off with the line left matched.
#[tokio::test]
async fn a_return_filed_during_a_match_or_its_undo_waits_for_the_line() {
    let Some((db, mut ceo, base, customer, acc)) = bank_fixture("pinned").await else { return };
    let lines = statement(&mut ceo, &base, &acc, "05/12/2026;Transfer;T;;1,050.00\n").await;
    let line = lines["T"]["id"].as_str().unwrap().to_string();
    let inv = issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string();
    let cid = base.rsplit('/').next().unwrap().to_string();
    let path = format!("{base}/bank/transactions/{line}");
    let to_invoice = json!({ "links": [{ "kind": "invoice", "id": inv }] });
    for (step, url, body, status, due) in [
        ("match", format!("{path}/match"), Some(to_invoice), "matched", "0.00"),
        ("undo", format!("{path}/reset"), None, "unmatched", "1050.00"),
    ] {
        // The invoice's write is held; a filing asks for the company row meanwhile, and is let go once it waits.
        let mut gate = db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *gate).await.unwrap();
        sqlx::query("SELECT 1 FROM invoices WHERE id = $1::uuid FOR UPDATE")
            .bind(&inv)
            .execute(&mut *gate)
            .await
            .unwrap();
        let mut tab = ceo.clone();
        let writing = tokio::spawn(async move { tab.call("POST", &url, body).await });
        common::wait_behind(&db, holder, 1).await;
        let mut filing = db.begin().await.unwrap();
        let filer: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *filing).await.unwrap();
        let company = cid.clone();
        let filed = tokio::spawn(async move {
            sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR UPDATE")
                .bind(&company)
                .execute(&mut *filing)
                .await
                .unwrap();
            sqlx::query("UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = $1::uuid")
                .bind(&company)
                .execute(&mut *filing)
                .await
                .unwrap();
            filing.commit().await.unwrap();
        });
        for tries in 0.. {
            let waits: bool = sqlx::query_scalar(
                "SELECT coalesce(bool_or(wait_event_type = 'Lock'), false) FROM pg_stat_activity WHERE pid = $1",
            )
            .bind(filer)
            .fetch_one(&db)
            .await
            .unwrap();
            assert!(tries < 500, "{step}: the filing never waited");
            if waits {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        gate.commit().await.unwrap();
        let (s, b) = writing.await.unwrap();
        filed.await.unwrap();
        assert_eq!(s, StatusCode::OK, "{step}: {b}");
        let list = ceo.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
        let l = list["items"].as_array().unwrap().iter().find(|l| l["id"] == line.as_str()).unwrap().clone();
        let left = ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await["totals"]["due"].clone();
        assert_eq!(
            (l["status"].as_str(), left.as_str()),
            (Some(status), Some(due)),
            "{step}: the line and the invoice agree"
        );
    }
}

#[tokio::test]
async fn a_bank_exclusion_cannot_extend_the_tax_group_window() {
    let Some((_db, mut b, base, _, acc)) = bank_fixture("groupwindow").await else { return };
    b.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({"voluntary_from":"2026-07-01"}))).await;
    let lines = statement(&mut b, &base, &acc, "31/12/2026;Export;OLD;;200.00\n01/01/2029;Export;NEW;;200.00\n").await;
    for key in ["OLD", "NEW"] {
        let path = format!("{base}/bank/transactions/{}/categorise", lines[key]["id"].as_str().unwrap());
        let (status, err) =
            b.call("POST", &path, Some(json!({"account":"4100","vat":"zero","einvoice_reason":"tax_group"}))).await;
        assert_eq!(
            (status, err["fields"]["einvoice_reason"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
        );
    }
}

#[tokio::test]
async fn registration_counts_net_zero_rated_bank_supplies_only() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let (mut b, base, _, acc) = falcon(&app, "bankturnover").await;
    let day = fiscenvo::filings::today().replace_day(1).unwrap().previous_day().unwrap();
    let date = format!("{:02}/{:02}/{}", day.day(), day.month() as u8, day.year());
    let csv = format!(
        "{date};Export;E1;;390000.01\n{date};Refund;E2;15000.00;\n{date};Interest;E3;;500.00\n{date};Other;E4;;100.00\n"
    );
    let tx = statement(&mut b, &base, &acc, &csv).await;
    for (r, vat) in [("E1", "zero"), ("E2", "zero"), ("E3", "exempt"), ("E4", "out_of_scope")] {
        let path = format!("{base}/bank/transactions/{}/categorise", tx[r]["id"].as_str().unwrap());
        b.ok(
            "POST",
            &path,
            Some(json!({"account":"4100","vat":vat,"einvoice_reason":(vat=="zero").then_some("consumer")})),
        )
        .await;
    }
    let f = b.ok("GET", &format!("{base}/filings"), None).await;
    assert_eq!(f["registration"]["supplies"], "375000.01");
}

/// The same movements as CSV and then as OFX: the bank's CSV has no reference, the OFX line only its id, so it is the
/// line already imported. Two identical coffees stay two.
#[tokio::test]
async fn an_ofx_of_imported_csv_lines_adds_nothing() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("csv-then-ofx").await else { return };
    let path = format!("{base}/bank/accounts/{acc}/import");
    let csv = "Date,Description,Amount\n10/12/2026,COFFEE,-15.00\n10/12/2026,COFFEE,-15.00\n11/12/2026,RENT,-900.00\n";
    let r = b.ok("POST", &path, Some(json!({ "content": csv }))).await;
    assert_eq!(r["imported"], 3);
    let line = |day: &str, amount: &str, id: &str, name: &str| {
        format!("<STMTTRN><DTPOSTED>{day}<TRNAMT>{amount}<FITID>{id}<NAME>{name}</STMTTRN>")
    };
    let ofx = |lines: &[String]| format!("<OFX><STMTRS><CURDEF>AED{}</STMTRS></OFX>", lines.concat());
    let same = [
        line("20261210", "-15.00", "F1", "COFFEE"),
        line("20261210", "-15.00", "F2", "COFFEE"),
        line("20261211", "-900.00", "F3", "RENT"),
    ];
    let r = b.ok("POST", &path, Some(json!({ "content": ofx(&same) }))).await;
    assert_eq!((r["imported"].as_u64(), r["duplicates"].as_u64()), (Some(0), Some(3)), "{r}");
    // A third coffee is a new movement.
    let more = [same.as_slice(), &[line("20261210", "-15.00", "F4", "COFFEE")]].concat();
    let r = b.ok("POST", &path, Some(json!({ "content": ofx(&more) }))).await;
    assert_eq!((r["imported"].as_u64(), r["duplicates"].as_u64()), (Some(1), Some(3)), "{r}");
}

/// A file that proves its own date order and decimal sign is read by them, whatever the account's first file left open;
/// a PDF is no statement.
#[tokio::test]
async fn a_statement_is_read_by_its_own_notation() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("notation").await else { return };
    let path = format!("{base}/bank/accounts/{acc}");
    let first = "Date;Description;Amount\n02/12/2026;FEE;-25.00\n";
    b.ok("POST", &format!("{path}/import"), Some(json!({ "content": first }))).await;
    let read = async |b: &mut Browser, content: &str| {
        let p = b.ok("POST", &format!("{path}/preview"), Some(json!({ "content": content }))).await;
        assert_eq!(p["errors"], json!([]), "{p}");
        let lines = p["lines"].as_array().unwrap().iter();
        lines
            .map(|l| format!("{} {:.2}", l["date"].as_str().unwrap(), dec(l["amount"].as_str().unwrap())))
            .collect::<Vec<_>>()
    };
    let american = "Date;Description;Amount\n12/02/2026;RENT;-900.00\n12/23/2026;SALE;50.00\n";
    assert_eq!(read(&mut b, american).await, ["2026-12-02 -900.00", "2026-12-23 50.00"]);
    let german = "Date;Description;Amount\n03/12/2026;SALE;1.234,50\n04/12/2026;FEE;-15,00\n";
    assert_eq!(read(&mut b, german).await, ["2026-12-03 1234.50", "2026-12-04 -15.00"]);
    let (status, err) =
        b.call("POST", &format!("{path}/preview"), Some(json!({ "content": "%PDF-1.4\n1 0 obj" }))).await;
    assert_eq!(
        (status, err["fields"]["content"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_a_statement"))
    );
}

/// The invoices' payments and what is due on each, and the line's status.
async fn matched_state(b: &mut Browser, base: &str, line: &str, invoices: &[String]) -> (String, Vec<(usize, String)>) {
    let list = b.ok("GET", &format!("{base}/bank/transactions?limit=500"), None).await;
    let found = list["items"].as_array().unwrap().iter().find(|t| t["id"] == line).unwrap().clone();
    let mut paid = Vec::new();
    for id in invoices {
        let i = b.ok("GET", &format!("{base}/invoices/{id}"), None).await;
        let due = i["totals"]["due"].as_str().unwrap().to_string();
        paid.push((i["payments"].as_array().unwrap().len(), due));
    }
    (found["status"].as_str().unwrap().to_string(), paid)
}

/// One line of 3,150.00 for three invoices of 1,050.00: the server stops while the match, then its undo, writes the
/// third one. Nothing of either is left, and asked again each is whole.
#[tokio::test]
async fn a_match_or_undo_cut_off_in_the_middle_leaves_nothing_behind() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let name = format!("cut-{}", fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>()));
    let app = app(AppState::new(common::named_pool(&url, &name).await, test_config(url.clone())));
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let (mut ceo, base, customer, acc) = falcon(&app, "cut").await;
    let mut inv = Vec::new();
    for _ in 0..3 {
        inv.push(issue(&mut ceo, &base, &customer).await["id"].as_str().unwrap().to_string());
    }
    inv.sort();
    let lines = statement(&mut ceo, &base, &acc, "05/12/2026;Transfer;T;;3150.00\n").await;
    let line = lines["T"]["id"].as_str().unwrap().to_string();
    let path = format!("{base}/bank/transactions/{line}");
    let links: Vec<Value> = inv.iter().map(|i| json!({ "kind": "invoice", "id": i, "amount": "1050" })).collect();
    let open = ("unmatched".to_string(), vec![(0, "1050.00".to_string()); 3]);
    let paid = ("matched".to_string(), vec![(1, "0.00".to_string()); 3]);
    for (url, body, before, after, books) in [
        (format!("{path}/match"), Some(json!({ "links": links })), &open, &paid, "3150"),
        (format!("{path}/reset"), None, &paid, &open, "0"),
    ] {
        let mut gate = db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM invoices WHERE id = $1::uuid FOR UPDATE")
            .bind(&inv[2])
            .execute(&mut *gate)
            .await
            .unwrap();
        let (mut tab, to, sent) = (ceo.clone(), url.clone(), body.clone());
        let writing = tokio::spawn(async move { tab.call("POST", &to, sent).await });
        common::kill_blocked(&db, &name).await;
        let (status, answer) = writing.await.unwrap();
        gate.rollback().await.unwrap();
        assert!(status.is_server_error(), "{status}: {answer}");
        assert_eq!(matched_state(&mut ceo, &base, &line, &inv).await, *before, "{url}");
        ceo.ok("POST", &url, body).await;
        assert_eq!(matched_state(&mut ceo, &base, &line, &inv).await, *after, "{url}");
        assert_eq!(balance(&mut ceo, &base, "2026-12-05", "1010").await, dec(books));
    }
}

/// What versions that wrote the payments one by one left when they were cut off: a line matched to three invoices of
/// 1,050.00 with two payments, and one whose undo had taken its payment off already. The next visit puts both back to
/// unmatched without payments, once, but not while its day is in closed books.
#[tokio::test]
async fn a_half_matched_line_is_undone_by_the_next_visit() {
    let Some((mut co, acc, customer, first)) = falcon_co("Falcon Half LLC").await else { return };
    let (db, base, key) = (co.db.clone(), co.base.clone(), co.recovery_key.clone());
    let b = &mut co.owner.b;
    let mut inv = vec![first];
    for _ in 0..3 {
        inv.push(issue(b, &base, &json!({ "id": customer })).await["id"].as_str().unwrap().to_string());
    }
    let csv = "05/12/2026;Transfer;T;;3150.00\n06/12/2026;Transfer;U;;1050.00\n";
    let lines = statement(b, &base, &acc, csv).await;
    let id = |r: &str| lines[r]["id"].as_str().unwrap().to_string();
    let (many, one) = (id("T"), id("U"));
    let link = |i: &String| json!({ "kind": "invoice", "id": i, "amount": "1050" });
    let links: Vec<Value> = inv[..3].iter().map(link).collect();
    b.ok("POST", &format!("{base}/bank/transactions/{many}/match"), Some(json!({ "links": links }))).await;
    b.ok("POST", &format!("{base}/bank/transactions/{one}/match"), Some(json!({ "links": [link(&inv[3])] }))).await;
    common::edit_sealed(&db, &base, &key, "bank_transactions", &many, |t| {
        t["links"].as_array_mut().unwrap().iter_mut().for_each(|l| l["payment_id"] = Value::Null);
    })
    .await;
    for i in [&inv[2], &inv[3]] {
        common::edit_sealed(&db, &base, &key, "invoices", i, |d| d["payments"] = json!([])).await;
    }
    let half =
        |due: [&str; 3]| ("matched".to_string(), due.map(|d| (usize::from(d == "0.00"), d.to_string())).to_vec());
    let left = half(["0.00", "0.00", "1050.00"]);
    assert_eq!(matched_state(b, &base, &many, &inv[..3]).await, left);

    let settings = format!("{base}/ledger/settings");
    b.ok("PUT", &settings, Some(json!({ "books_closed_until": "2026-12-05" }))).await;
    let run = format!("{base}/automation/run");
    // The line of the 6th, after the closed books, is undone; that of the 5th is not touched.
    assert_eq!(b.ok("POST", &run, None).await["repaired"]["bank"]["undone"], 1);
    assert_eq!(matched_state(b, &base, &many, &inv[..3]).await, left);
    b.ok("PUT", &settings, Some(json!({ "books_closed_until": null, "reason": "To correct a line" }))).await;
    assert_eq!(b.ok("POST", &run, None).await["repaired"]["bank"]["undone"], 1);
    let open = ("unmatched".to_string(), vec![(0, "1050.00".to_string()); 3]);
    assert_eq!(matched_state(b, &base, &many, &inv[..3]).await, open);
    assert_eq!(b.ok("POST", &run, None).await["repaired"]["bank"]["undone"], 0, "once");
}

/// A salary line and its run of 7,500.00: cut off in the middle nothing is written; a run left naming a line that does
/// not know it is completed by the same match, freed by the line's undo, and matched by the next visit.
#[tokio::test]
async fn a_pay_run_and_its_bank_line_never_part() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let name = format!("run-{}", fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>()));
    let app = app(AppState::new(common::named_pool(&url, &name).await, test_config(url.clone())));
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("{name}@falcon.ae"), "correct horse battery staple").await;
    let profile = support::profile("Falcon Wages LLC", "شركة الصقر", "100123456700003");
    let made = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let key = made["recovery_key"].as_str().unwrap().to_string();
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let p = |t: &str| format!("{base}/{t}");
    b.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let ravi = json!({ "name": "Ravi Kumar", "person_id": "10000011", "nationality": "IN", "joining_date": "2024-01-01",
                       "routing_code": "302620101", "iban": "AE070331234567890123456", "basic": "5000", "housing": "2000",
                       "transport": "500", "other_allowances": "0" });
    b.ok("POST", &p("employees"), Some(ravi)).await;
    let run =
        b.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await["id"].as_str().unwrap().to_string();
    let run_path = p(&format!("payroll/runs/{run}"));
    b.approve_payroll(&run_path).await;
    let acc = b.ok("POST", &p("bank/accounts"), Some(json!({ "name": "Salaries" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let lines = statement(&mut b, &base, &acc, "28/11/2026;WPS SALARY;W;7500.00;\n").await;
    let line = lines["W"]["id"].as_str().unwrap().to_string();
    let path = p(&format!("bank/transactions/{line}"));
    let pay = json!({ "links": [{ "kind": "payroll_run", "id": run }] });
    // Status of the run and the line, and what the bank and salaries payable hold.
    let state = async |b: &mut Browser| {
        let r = b.ok("GET", &run_path, None).await["status"].as_str().unwrap().to_string();
        let l = b.ok("GET", &p("bank/transactions"), None).await["items"][0]["status"].as_str().unwrap().to_string();
        (r, l, balance(b, &base, "2026-12-31", "1010").await, balance(b, &base, "2026-12-31", "2200").await)
    };
    let owed = ("approved".to_string(), "unmatched".to_string(), dec("0"), dec("-7500"));
    let paid = ("paid".to_string(), "matched".to_string(), dec("-7500"), dec("0"));

    let mut gate = db.begin().await.unwrap();
    let hold = "SELECT 1 FROM bank_transactions WHERE id = $1::uuid FOR UPDATE";
    sqlx::query(hold).bind(&line).execute(&mut *gate).await.unwrap();
    let (mut tab, to, body) = (b.clone(), format!("{path}/match"), pay.clone());
    let writing = tokio::spawn(async move { tab.call("POST", &to, Some(body)).await });
    common::kill_blocked(&db, &name).await;
    assert!(writing.await.unwrap().0.is_server_error());
    gate.rollback().await.unwrap();
    assert_eq!(state(&mut b).await, owed);
    b.ok("POST", &format!("{path}/match"), Some(pay.clone())).await;
    assert_eq!(state(&mut b).await, paid);

    // The run saved, its line not: as a version that wrote them one after the other left it.
    let part = async |b: &mut Browser| {
        common::edit_sealed(&db, &base, &key, "bank_transactions", &line, |t| t["links"] = json!([])).await;
        let status = "UPDATE bank_transactions SET status = 'unmatched' WHERE id = $1::uuid";
        sqlx::query(status).bind(&line).execute(&db).await.unwrap();
        assert_eq!(state(b).await, ("paid".to_string(), "unmatched".to_string(), dec("-7500"), dec("0")));
    };
    part(&mut b).await;
    b.ok("POST", &format!("{path}/match"), Some(pay.clone())).await;
    assert_eq!(state(&mut b).await, paid, "matched again: paid once");
    part(&mut b).await;
    b.ok("POST", &format!("{path}/reset"), None).await;
    assert_eq!(state(&mut b).await, owed, "the undo frees the run");
    b.ok("POST", &format!("{path}/match"), Some(pay)).await;
    part(&mut b).await;
    let visit = p("automation/run");
    assert_eq!(b.ok("POST", &visit, None).await["repaired"]["bank"]["completed"], 1);
    assert_eq!(state(&mut b).await, paid);
    assert_eq!(b.ok("POST", &visit, None).await["repaired"]["bank"]["completed"], 0, "once");
}

/// What a cash float receives and pays is cash, as when it is typed: a dealer's cash sale of AED 55,000 or more needs the
/// customer's identification, and the payment of a bill is a payment in cash. A cheque never clears into a float.
#[tokio::test]
async fn a_float_receives_and_pays_in_cash() {
    let Some((_, mut b, base, customer, _)) = bank_fixture("float-cash").await else { return };
    b.ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "dpms", "enabled_on": "2026-12-01" }))).await;
    let float = b.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Till", "kind": "cash" }))).await;
    let entries = format!("{base}/bank/accounts/{}/entries", float["id"].as_str().unwrap());
    let entry = async |b: &mut Browser, amount: &str| {
        let e = json!({ "date": "2026-12-05", "amount": amount, "description": "Cash" });
        let e = b.ok("POST", &entries, Some(e)).await;
        format!("{base}/bank/transactions/{}/match", e["id"].as_str().unwrap())
    };
    let gold = sale(&mut b, &base, &customer, "2026-12-01", "60000").await; // 63,000 with VAT
    let small = sale(&mut b, &base, &customer, "2026-12-01", "1000").await;
    let link = |id: &Value, kind: &str| Some(json!({ "links": [{ "kind": kind, "id": id }] }));
    let line = entry(&mut b, "63000").await;
    let (status, err) = b.call("POST", &line, link(&gold["id"], "invoice")).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cdd_required")), "{err}");
    let line = entry(&mut b, "1050").await;
    b.ok("POST", &line, link(&small["id"], "invoice")).await;
    let paid = b.ok("GET", &format!("{base}/invoices/{}", small["id"].as_str().unwrap()), None).await;
    let how = |p: &Value| (p["method"].clone(), p["account"].clone());
    assert_eq!(how(&paid["payments"][0]), (json!("10"), json!("1001")));

    let bill = json!({ "date": "2026-12-02", "supplier_name": "Scrap Souk", "description": "Scrap", "category": "cost_of_sales",
                       "currency": "AED", "net_amount": "300", "vat_amount": "0", "treatment": "out_of_scope",
                       "due_date": "2026-12-20" });
    let bill = b.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let line = entry(&mut b, "-300").await;
    b.ok("POST", &line, link(&bill["id"], "expense")).await;
    let paid = b.ok("GET", &format!("{base}/expenses/{}", bill["id"].as_str().unwrap()), None).await;
    assert_eq!(how(&paid["payments"][0]), (json!("cash"), json!("1001")));

    let cheque = json!({ "direction": "in", "number": "000101", "bank": "ADCB", "contact_id": customer["id"], "amount": "500",
                         "date": "2026-12-01", "cheque_date": "2026-12-03", "links": [{ "id": gold["id"] }] });
    let cheque = b.ok("POST", &format!("{base}/cheques"), Some(cheque)).await;
    let line = entry(&mut b, "500").await;
    let (_, err) = b.call("POST", &line, link(&cheque["id"], "cheque")).await;
    assert_eq!(err["fields"]["links"], "payment_not_matchable", "{err}");
}

/// Files of several accounts import nothing, and the refusal names the accounts.
#[tokio::test]
async fn a_file_of_several_accounts_imports_nothing() {
    let Some((_, mut b, base, _, acc)) = bank_fixture("mixed-files").await else { return };
    let path = format!("{base}/bank/accounts/{acc}");
    let block = |name: &str, amount: &str| {
        format!("!Account\nN{name}\nTBank\n^\n!Type:Bank\nD20/12/2026\nT{amount}\nPShop\n^\n")
    };
    let qif = block("Main", "100") + &block("Reserve", "-40");
    let csv = "Date,Account Number,Description,Amount\n20/12/2026,1001,Sale,100\n20/12/2026,1002,Fee,-40\n";
    for (text, names) in [(qif.as_str(), "Main, Reserve"), (csv, "1001, 1002")] {
        for op in ["preview", "import"] {
            let (s, err) = b.call("POST", &format!("{path}/{op}"), Some(json!({ "content": text }))).await;
            assert_eq!(
                (s, err["fields"]["content"].as_str(), err["mixed"].as_str()),
                (StatusCode::UNPROCESSABLE_ENTITY, Some("mixed_statement"), Some(names)),
                "{err}"
            );
        }
    }
    assert_eq!(b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await["total"], 0);
    let r = b.ok("POST", &format!("{path}/import"), Some(json!({ "content": block("Main", "100") }))).await;
    assert_eq!(r["imported"], 1);
}

/// Opening 1,000 and a line of -100 the bank replaces with -90: 910, however often the file comes. A deletion takes the
/// line out, also from the original file imported again. A reconciled line, or one the account never had, refuses the file.
#[tokio::test]
async fn ofx_corrections_change_the_line_they_name() {
    let Some((_, mut b, base, _, _)) = bank_fixture("ofx-corrections").await else { return };
    let acc = json!({ "name": "Corrected", "opening_balance": "1000" });
    let acc = b.ok("POST", &format!("{base}/bank/accounts"), Some(acc)).await["id"].as_str().unwrap().to_string();
    let path = format!("{base}/bank/accounts/{acc}/import");
    let line = |id: &str, amount: &str, more: &str| {
        format!("<STMTTRN><DTPOSTED>20261205<TRNAMT>{amount}<FITID>{id}{more}<NAME>Shop {id}</STMTTRN>")
    };
    let fix = |of: &str, action: &str| format!("<CORRECTFITID>{of}<CORRECTACTION>{action}");
    let file =
        |lines: &[String]| json!({ "content": format!("<OFX><STMTRS><CURDEF>AED{}</STMTRS></OFX>", lines.concat()) });
    let books = async |b: &mut Browser| {
        let rows = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
        let all = rows["items"].as_array().unwrap().iter().map(|t| dec(t["amount"].as_str().unwrap()));
        (rows["total"].as_u64().unwrap(), dec("1000") + all.sum::<rust_decimal::Decimal>())
    };
    let original = file(&[line("A", "-100", "")]);
    b.ok("POST", &path, Some(original.clone())).await;
    let replaced = file(&[line("B", "-90", &fix("A", "REPLACE"))]);
    let p = b.ok("POST", &path.replace("/import", "/preview"), Some(replaced.clone())).await;
    assert_eq!((p["new"].as_u64(), p["corrections"].as_u64()), (Some(0), Some(1)), "{p}");
    assert_eq!(p["lines"][0]["correction"], "replace");
    for corrected in [1, 0] {
        let r = b.ok("POST", &path, Some(replaced.clone())).await;
        assert_eq!((r["imported"].as_u64(), r["corrected"].as_u64()), (Some(0), Some(corrected)), "{r}");
        assert_eq!(books(&mut b).await, (1, dec("910")));
    }
    // The replacement sent again as an ordinary line, and the original file, add nothing.
    for again in [file(&[line("B", "-90", "")]), original.clone()] {
        assert_eq!(b.ok("POST", &path, Some(again)).await["imported"], 0);
    }
    // Both in one file, then a deletion of the replacement.
    let both = file(&[line("C", "-50", ""), line("D", "-45", &fix("C", "REPLACE"))]);
    let r = b.ok("POST", &path, Some(both.clone())).await;
    assert_eq!((r["imported"].as_u64(), r["corrected"].as_u64()), (Some(1), Some(1)));
    assert_eq!(books(&mut b).await, (2, dec("865")));
    let deleted = file(&[line("E", "-45", &fix("D", "DELETE"))]);
    for file in [&deleted, &deleted, &both, &original] {
        b.ok("POST", &path, Some(file.clone())).await;
        assert_eq!(books(&mut b).await, (1, dec("910")), "{file}");
    }
    // Reconciled: the file is refused whole, with the line.
    let rows = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
    let kept = format!("{base}/bank/transactions/{}", rows["items"][0]["id"].as_str().unwrap());
    b.ok("POST", &format!("{kept}/categorise"), Some(json!({ "account": "7100" }))).await;
    let late = file(&[line("G", "-7", ""), line("F", "-80", &fix("B", "REPLACE"))]);
    let (status, err) = b.call("POST", &path, Some(late.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("correction_reconciled")));
    assert!(err["message"].as_str().unwrap().contains("2026-12-05 -90"), "{err}");
    assert_eq!(books(&mut b).await, (1, dec("910")));
    b.ok("POST", &format!("{kept}/reset"), None).await;
    b.ok("POST", &path, Some(late)).await;
    assert_eq!(books(&mut b).await, (2, dec("913")));
    let stray = file(&[line("H", "-1", &fix("NEVER", "REPLACE"))]);
    let (status, err) = b.call("POST", &path, Some(stray)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("correction_unknown")), "{err}");
}

/// A receipt recorded as a transfer and then matched to what a float took is cash, as the same money matched to the invoice:
/// AED 63,000 from an individual nobody identified is refused, and 1,050 is a cash movement of the float's day until the
/// match is undone.
#[tokio::test]
async fn a_receipt_moved_into_a_float_is_cash() {
    let Some((db, mut b, base, _, _)) = bank_fixture("float-moved").await else { return };
    b.ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "dpms", "enabled_on": "2026-12-01" }))).await;
    let float = b.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Till", "kind": "cash" }))).await;
    let entries = format!("{base}/bank/accounts/{}/entries", float["id"].as_str().unwrap());
    let buyer = json!({ "kind": "individual", "name": "Huda",
                        "address": { "street": "1", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = b.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    // The match of a transfer of 3 December to the float's line of the 5th.
    let moved = async |b: &mut Browser, net: &str, amount: &str| {
        let inv = sale(b, &base, &buyer, "2026-12-01", net).await;
        let url = format!("{base}/invoices/{}", inv["id"].as_str().unwrap());
        let paid = json!({ "date": "2026-12-03", "amount": amount, "method": "30" });
        let paid = b.ok("POST", &format!("{url}/payments"), Some(paid)).await["payments"][0].clone();
        let line = json!({ "date": "2026-12-05", "amount": amount, "description": "Cash" });
        let line = b.ok("POST", &entries, Some(line)).await;
        let line = format!("{base}/bank/transactions/{}", line["id"].as_str().unwrap());
        let link = json!({ "links": [{ "kind": "payment", "id": inv["id"], "payment_id": paid["id"] }] });
        let result = b.call("POST", &format!("{line}/match"), Some(link)).await;
        (url, line, paid["id"].as_str().unwrap().to_string(), result)
    };
    let how = async |b: &mut Browser, url: &str| {
        let p = b.ok("GET", url, None).await["payments"][0].clone();
        ["method", "account", "date"].map(|k| p[k].as_str().unwrap_or_default().to_string())
    };
    let seen = async |id: &str| -> Vec<(String, String)> {
        let events = "SELECT method, occurred_on::text FROM aml_events WHERE source_id = $1::uuid";
        sqlx::query_as(events).bind(id).fetch_all(&db).await.unwrap()
    };
    let (url, _, _, (status, err)) = moved(&mut b, "60000", "63000").await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cdd_required")), "{err}");
    assert_eq!(how(&mut b, &url).await, ["30", "", "2026-12-03"]);

    let (url, line, id, (status, err)) = moved(&mut b, "1000", "1050").await;
    assert_eq!(status, StatusCode::OK, "{err}");
    assert_eq!(how(&mut b, &url).await, ["10", "1001", "2026-12-05"]);
    assert_eq!(seen(&id).await, [("cash".to_string(), "2026-12-05".to_string())]);
    b.ok("POST", &format!("{line}/reset"), None).await;
    assert_eq!(how(&mut b, &url).await, ["30", "", "2026-12-03"]);
    assert!(seen(&id).await.is_empty(), "a transfer from an individual does not count");
    // Entered into the float by hand, it is cash too.
    let more = sale(&mut b, &base, &buyer, "2026-12-01", "1000").await;
    let payments = format!("{base}/invoices/{}/payments", more["id"].as_str().unwrap());
    let typed = json!({ "date": "2026-12-05", "amount": "1050", "method": "30", "account": "1001" });
    let typed = b.ok("POST", &payments, Some(typed)).await["payments"][0].clone();
    assert_eq!(typed["method"], "10");
    assert_eq!(seen(typed["id"].as_str().unwrap()).await.len(), 1);
}

/// What a float pays a supplier is cash for the limit of its input tax and for the dealer's records alike, on the day it
/// was paid: a bill of 120,000 + 6,000 paid from it without a word on how, and a purchase dated before the profile was
/// turned on that the float paid after.
#[tokio::test]
async fn what_a_float_pays_is_recorded_as_cash_on_its_day() {
    let Some((_, mut b, base, _, _)) = bank_fixture("float-pays").await else { return };
    b.ok("PUT", &format!("{base}/aml/settings"), Some(json!({ "profile": "dpms", "enabled_on": "2026-12-15" }))).await;
    let float = b.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Till", "kind": "cash" }))).await;
    let cases = async |b: &mut Browser| b.ok("GET", &format!("{base}/aml/cases"), None).await.as_array().unwrap().len();
    let entry = json!({ "date": "2026-12-20", "amount": "-55000", "description": "Scrap gold" });
    let entries = format!("{base}/bank/accounts/{}/entries", float["id"].as_str().unwrap());
    let line = b.ok("POST", &entries, Some(entry)).await["id"].as_str().unwrap().to_string();
    let bought = json!({ "date": "2026-12-10", "supplier_name": "Scrap Souk", "description": "Scrap gold", "category": "cost_of_sales",
                         "currency": "AED", "net_amount": "55000", "vat_amount": "0", "treatment": "out_of_scope" });
    b.ok("POST", &format!("{base}/bank/transactions/{line}/expense"), Some(bought)).await;
    assert_eq!(cases(&mut b).await, 1);

    let bill = json!({ "date": "2027-01-10", "due_date": "2027-02-10", "supplier_name": "Gold Refinery", "description": "Bars",
                       "supplier_trn": "100222333444003", "document_number": "GR-1", "category": "cost_of_sales", "currency": "AED",
                       "net_amount": "120000", "vat_amount": "6000", "treatment": "standard" });
    let bill = b.ok("POST", &format!("{base}/expenses"), Some(bill)).await["id"].as_str().unwrap().to_string();
    let paid = json!({ "date": "2027-01-20", "amount": "126000", "account": "1001" });
    let paid = b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(paid)).await;
    let taken = &paid["input_vat_changes"][0];
    assert_eq!(
        [&paid["payments"][0]["method"], &taken["reason"], &taken["date"], &taken["box9"]],
        [&json!("cash"), &json!("cash"), &json!("2027-01-20"), &json!("-6000.00")],
        "{paid}"
    );
    assert_eq!(cases(&mut b).await, 2);
}

/// Opening 1,000. A line of -100 from a CSV file takes id A from the bank's OFX file, which the preview says. The same amount
/// under id B in a file of its own is a second movement: 800. Deleting B leaves A (900), which -95 then replaces: 905.
/// Two coffees of 15 from a CSV file take their ids from two files, one each; a third is new.
#[tokio::test]
async fn a_line_with_an_id_is_known_by_it_alone() {
    let Some((_, mut b, base, _, _)) = bank_fixture("ofx-second").await else { return };
    let line = |id: &str, amount: &str, more: &str| {
        let line = format!("<STMTTRN><DTPOSTED>20261205<TRNAMT>{amount}<FITID>{id}{more}<NAME>Shop</STMTTRN>");
        format!("<OFX><STMTRS><CURDEF>AED{line}</STMTRS></OFX>")
    };
    let fix = |of: &str, action: &str| format!("<CORRECTFITID>{of}<CORRECTACTION>{action}");
    let shop = "Date,Description,Amount\n05/12/2026,Shop,-100\n";
    let coffees = "Date,Description,Amount\n05/12/2026,Shop,-15\n05/12/2026,Shop,-15\n";
    // The file, then what it says it brings (new lines, ids, corrections), and the balance after it.
    let steps = [
        vec![
            (shop.to_string(), [1, 0, 0], "900"),
            (line("A", "-100", ""), [0, 1, 0], "900"),
            (line("A", "-100", ""), [0, 0, 0], "900"),
            (line("B", "-100", ""), [1, 0, 0], "800"),
            (line("C", "-100", &fix("B", "DELETE")), [0, 0, 1], "900"),
            (line("D", "-95", &fix("A", "REPLACE")), [0, 0, 1], "905"),
            (shop.to_string(), [0, 0, 0], "905"),
        ],
        vec![
            (coffees.to_string(), [2, 0, 0], "970"),
            (line("A", "-15", ""), [0, 1, 0], "970"),
            (line("B", "-15", ""), [0, 1, 0], "970"),
            (line("C", "-15", ""), [1, 0, 0], "955"),
        ],
    ];
    for (n, files) in steps.into_iter().enumerate() {
        let acc = json!({ "name": format!("Second {n}"), "opening_balance": "1000" });
        let acc = b.ok("POST", &format!("{base}/bank/accounts"), Some(acc)).await["id"].as_str().unwrap().to_string();
        let path = format!("{base}/bank/accounts/{acc}");
        for (step, (content, brings, balance)) in files.into_iter().enumerate() {
            let file = json!({ "content": content });
            let p = b.ok("POST", &format!("{path}/preview"), Some(file.clone())).await;
            assert_eq!([&p["new"], &p["identified"], &p["corrections"]], brings.each_ref(), "{n}.{step}: {p}");
            let r = b.ok("POST", &format!("{path}/import"), Some(file)).await;
            assert_eq!([&r["imported"], &r["identified"], &r["corrected"]], brings.each_ref(), "{n}.{step}: {r}");
            let rows = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
            let all = rows["items"].as_array().unwrap().iter().map(|t| dec(t["amount"].as_str().unwrap()));
            assert_eq!(dec("1000") + all.sum::<rust_decimal::Decimal>(), dec(balance), "{n}.{step}: {rows}");
        }
    }
}

/// Lines of -100 and -40 imported from a CSV file, then the bank's OFX file of the same days, which adds nothing. Later files
/// delete the first by its id and replace the second with -45: 1,000 - 45 = 955.
#[tokio::test]
async fn a_correction_finds_a_line_first_imported_without_an_id() {
    let Some((_, mut b, base, _, _)) = bank_fixture("csv-then-ofx").await else { return };
    let acc = json!({ "name": "Mixed", "opening_balance": "1000" });
    let acc = b.ok("POST", &format!("{base}/bank/accounts"), Some(acc)).await["id"].as_str().unwrap().to_string();
    let import = async |b: &mut Browser, content: &str| {
        let path = format!("{base}/bank/accounts/{acc}/import");
        let r = b.ok("POST", &path, Some(json!({ "content": content }))).await;
        let rows = b.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
        let all = rows["items"].as_array().unwrap().iter().map(|t| dec(t["amount"].as_str().unwrap()));
        (r["imported"].as_u64().unwrap(), dec("1000") + all.sum::<rust_decimal::Decimal>())
    };
    let line = |id: &str, amount: &str, name: &str, more: &str| {
        format!("<STMTTRN><DTPOSTED>20261205<TRNAMT>{amount}<FITID>{id}{more}<NAME>{name}</STMTTRN>")
    };
    let file = |lines: String| format!("<OFX><STMTRS><CURDEF>AED{lines}</STMTRS></OFX>");
    let fix = |of: &str, action: &str| format!("<CORRECTFITID>{of}<CORRECTACTION>{action}");
    let csv = "Date,Description,Amount\n05/12/2026,Shop,-100\n05/12/2026,Cafe,-40\n";
    assert_eq!(import(&mut b, csv).await, (2, dec("860")));
    let ofx = file(line("A", "-100", "Shop", "") + &line("C", "-40", "Cafe", ""));
    for _ in 0..2 {
        assert_eq!(import(&mut b, &ofx).await, (0, dec("860")));
    }
    let deleted = file(line("B", "-100", "Shop", &fix("A", "DELETE")));
    assert_eq!(import(&mut b, &deleted).await, (0, dec("960")));
    let replaced = file(line("D", "-45", "Cafe", &fix("C", "REPLACE")));
    assert_eq!(import(&mut b, &replaced).await, (0, dec("955")));
    for again in [csv, &ofx, &deleted, &replaced] {
        assert_eq!(import(&mut b, again).await, (0, dec("955")), "{again}");
    }
}

/// A rule books a fee of 10.00 and the rest elsewhere. A line of 8.00 leaves -2.00 for the rest: tried or run, it is
/// refused by name. Each line tried is in the currency of its account.
#[tokio::test]
async fn a_rule_names_the_lines_its_split_does_not_fit() {
    let Some((_db, mut b, base, _customer, acc)) = bank_fixture("split-fee").await else { return };
    let bank = format!("{base}/bank");
    let usd = json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.6725" });
    let usd = b.ok("POST", &format!("{bank}/accounts"), Some(usd)).await["id"].as_str().unwrap().to_string();
    let today = fiscenvo::invoices::today().to_string();
    let mut lines = Vec::new();
    for (account, amount) in [(&acc, "-8"), (&acc, "-100"), (&usd, "-100")] {
        let line = json!({ "date": today, "amount": amount, "description": "Transfer fee" });
        let made = b.ok("POST", &format!("{bank}/accounts/{account}/entries"), Some(line)).await;
        lines.push(made["id"].as_str().unwrap().to_string());
    }
    let rule = json!({ "contains": "transfer fee", "direction": "out", "auto": true,
                       "splits": [{ "account": "7100", "amount": "10" }, { "account": "6900" }] });
    let tried = b.ok("POST", &format!("{bank}/rules/test"), Some(rule.clone())).await;
    assert_eq!(tried["matched"], 3);
    let row = |id: &str| tried["lines"].as_array().unwrap().iter().find(|l| l["id"] == id).unwrap();
    let small = row(&lines[0]);
    assert_eq!((&small["refused"], &small["would"]), (&json!("allocations_must_equal_amount"), &Value::Null));
    for (id, currency) in [(&lines[1], "AED"), (&lines[2], "USD")] {
        assert_eq!((&row(id)["currency"], &row(id)["refused"]), (&json!(currency), &Value::Null));
        assert_eq!(dec(row(id)["amount"].as_str().unwrap()), dec("-100"));
        assert_eq!(dec(row(id)["would"]["parts"][1]["amount"].as_str().unwrap()), dec("90"));
    }
    b.ok("POST", &format!("{bank}/rules"), Some(rule)).await;
    let ran = b.ok("POST", &format!("{bank}/rules/apply"), None).await;
    assert_eq!(ran["rules"], 2, "{ran}");
    assert_eq!(ran["refused"].as_array().unwrap().len(), 1);
    assert_eq!(
        (&ran["refused"][0]["transaction_id"], &ran["refused"][0]["error"]),
        (&json!(lines[0]), &json!("allocations_must_equal_amount"))
    );

    // A purchase is money out: a refund that fits its rule is named too.
    let refund = json!({ "date": today, "amount": "25", "description": "DEWA refund" });
    let refund = b.ok("POST", &format!("{bank}/accounts/{acc}/entries"), Some(refund)).await["id"].clone();
    let dewa = json!({ "contains": "dewa", "direction": "any", "supplier": "DEWA", "category": "utilities", "treatment": "standard" });
    let tried = b.ok("POST", &format!("{bank}/rules/test"), Some(dewa)).await;
    assert_eq!(
        (&tried["lines"][0]["id"], &tried["lines"][0]["refused"], &tried["lines"][0]["would"]),
        (&refund, &json!("expense_rules_are_money_out"), &Value::Null)
    );
}

/// A bill of 4,200 paid by hand on 30 November, 1,000 of another in part and money back of 300 on a supplier's credit note:
/// each is offered to the line the bank books it on, which stands for it (the bill is paid once), moves it to its own day
/// and gives it back as it was. A payment a line stands for is not deleted; one line can be two of them.
#[tokio::test]
async fn a_payment_typed_on_a_bill_is_reconciled_with_its_line() {
    let Some((mut co, acc, ..)) = falcon_co("Falcon Paid By Hand LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let typed = async |u: &mut support::User, number: &str, net: &str, paid: &str, on: &str, back: bool| {
        let bill = json!({ "date": "2026-11-10", "due_date": "2026-12-10", "supplier_name": "Gulf Steel", "category": "other",
                "description": "Steel",
            "document_number": number, "net_amount": net, "vat_amount": "0", "treatment": "zero", "credit_note": back });
        let id = support::id(&u.post(&format!("{base}/expenses"), bill).await);
        let body = json!({ "date": on, "amount": paid, "method": "bank_transfer" });
        let e = u.post(&format!("{base}/expenses/{id}/payments"), body).await;
        (id, e["payments"][0]["id"].as_str().unwrap().to_string())
    };
    let whole = typed(u, "S-900", "4200", "4200", "2026-11-30", false).await;
    let part = typed(u, "S-901", "2500", "1000", "2026-12-02", false).await;
    let refund = typed(u, "CN-90", "300", "300", "2026-11-30", true).await;
    let lines = import_lines(
        u,
        &base,
        &acc,
        "01/12/2026;TT GULF STEEL S-900;A1;4200.00;\n03/12/2026;GULF STEEL REFUND CN-90;A2;;300.00\n\
         04/12/2026;TT SUPPLIERS;A3;5200.00;\n",
    )
    .await;
    let tx = |r: &str| format!("{base}/bank/transactions/{}", lines[r]);
    let payment = async |u: &mut support::User, (bill, pid): &(String, String)| {
        let e = u.get(&format!("{base}/expenses/{bill}")).await;
        e["payments"].as_array().unwrap().iter().find(|p| p["id"] == json!(pid)).cloned().unwrap()
    };

    let offered = u.get(&format!("{}/suggestions", tx("A1"))).await;
    assert_eq!((&offered[0]["kind"], &offered[0]["id"]), (&json!("payment"), &json!(whole.0)), "{offered}");
    assert_eq!((&offered[0]["payment_id"], &offered[0]["confidence"]), (&json!(whole.1), &json!("high")));
    let found = u.get(&format!("{}/candidates?q=S-900&kind=payment", tx("A1"))).await;
    assert_eq!(found[0]["payment_id"], json!(whole.1), "{found}");
    let link = |(bill, pid): &(String, String)| json!({ "kind": "payment", "id": bill, "payment_id": pid });
    let got = u.post(&format!("{}/match", tx("A1")), json!({ "links": [link(&whole)] })).await;
    assert_eq!((&got["status"], &got["links"][0]["kind"]), (&json!("matched"), &json!("expense")));
    let p = payment(u, &whole).await;
    assert_eq!((&p["date"], &p["account"], &p["by"]), (&json!("2026-12-01"), &json!("1010"), &json!(lines["A1"])));
    assert_eq!(payment(u, &refund).await["by"], json!(lines["A2"]), "money back is matched as its line comes in");
    assert_eq!(payment(u, &refund).await["date"], "2026-12-03");
    // Paid once, on the line's day.
    assert_eq!(balance(&mut u.b, &base, "2026-11-30", "1010").await, dec("0"));
    assert_eq!(balance(&mut u.b, &base, "2026-12-03", "1010").await, dec("-4900"), "4,200 and 1,000 out, 300 back");
    let again = json!({ "links": [link(&whole)] });
    let err = u.fails(StatusCode::CONFLICT, "POST", &format!("{}/match", tx("A3")), Some(again)).await;
    assert_eq!(err["error"], "already_reconciled");
    let delete = format!("{base}/expenses/{}/payments/{}", whole.0, whole.1);
    assert_eq!(u.fails(StatusCode::CONFLICT, "DELETE", &delete, None).await["error"], "payment_linked");

    // Undone, it is as it was typed; then one line is both payments, the exact sum of them.
    u.post(&format!("{}/reset", tx("A1")), json!({})).await;
    let p = payment(u, &whole).await;
    assert_eq!((&p["date"], &p["account"], &p["by"]), (&json!("2026-11-30"), &Value::Null, &Value::Null));
    let both = json!({ "links": [link(&whole), link(&part)] });
    assert_eq!(u.post(&format!("{}/match", tx("A3")), both).await["status"], "matched");
    assert_eq!(payment(u, &part).await["date"], "2026-12-04");
    let e = u.get(&format!("{base}/expenses/{}", part.0)).await;
    assert_eq!(support::d(&e["open_balance"]), dec("1500"), "{e}");
    u.post(&format!("{}/ignore", tx("A1")), json!({ "ignored": true })).await;
    let at = format!("{base}/bank/accounts/{acc}/reconciliation?date=2026-12-31&statement_balance=-9100");
    let s = u.get(&at).await;
    assert_eq!((support::d(&s["difference"]), s["outstanding"].as_array().unwrap().len()), (dec("0"), 0), "{s}");
}

/// A receipt and a bill paid by hand on 30 November, the last day of closed books, are booked by the bank on 1 December:
/// the lines stand for them where they are, November's entries stay, and December's statement lists nothing.
#[tokio::test]
async fn a_payment_of_a_closed_month_stays_there_when_its_line_comes() {
    let Some((mut co, acc, _, _)) = falcon_co("Falcon Month End LLC").await else { return };
    let base = co.base.clone();
    let customer = support::id(&co.owner.get(&format!("{base}/customers")).await[0]);
    let u = &mut co.owner;
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-11-05", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "10000", "tax_category": "S" }] });
    let inv = support::id(&u.post(&format!("{base}/invoices"), sale).await);
    u.b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let paid = json!({ "date": "2026-11-30", "amount": "10500", "method": "30", "account": "1010" });
    let receipt = u.post(&format!("{base}/invoices/{inv}/payments"), paid).await["payments"][0]["id"].clone();
    let bill = json!({ "date": "2026-11-10", "due_date": "2026-12-10", "supplier_name": "Gulf Steel", "category": "other",
                "description": "Steel",
        "net_amount": "2000", "vat_amount": "0", "treatment": "zero" });
    let bill = support::id(&u.post(&format!("{base}/expenses"), bill).await);
    let paid = json!({ "date": "2026-11-30", "amount": "2000", "method": "bank_transfer", "account": "1010" });
    let payment = u.post(&format!("{base}/expenses/{bill}/payments"), paid).await["payments"][0]["id"].clone();
    u.put(&format!("{base}/ledger/settings"), json!({ "books_closed_until": "2026-11-30" })).await;
    let lines =
        import_lines(u, &base, &acc, "01/12/2026;TT OASIS;C1;;10500.00\n01/12/2026;TT GULF STEEL;C2;2000.00;\n").await;
    let pair = async |u: &mut support::User| {
        for (line, id, pid) in [("C1", &inv, &receipt), ("C2", &bill, &payment)] {
            let link = json!({ "links": [{ "kind": "payment", "id": id, "payment_id": pid }] });
            let got = u.post(&format!("{base}/bank/transactions/{}/match", lines[line]), link).await;
            assert_eq!(got["status"], "matched", "{line}: {got}");
        }
    };
    // The money counts once: before the lines are matched, matched and undone. As at the month's end the bank had neither yet.
    let once = async |u: &mut support::User, state: &str| {
        let rows = u.get(&format!("{base}/bank/balances")).await;
        assert_eq!(support::d(&rows["accounts"][0]["balance"]), dec("8500"), "{state}: {rows}");
        for (day, bank) in [("2026-11-30", "0"), ("2026-12-31", "8500")] {
            let at = format!("{base}/bank/accounts/{acc}/reconciliation?date={day}&statement_balance={bank}");
            let s = u.get(&at).await;
            assert_eq!(support::d(&s["difference"]), dec("0"), "{state}, {day}: {s}");
        }
    };
    once(u, "to reconcile").await;
    pair(u).await;
    once(u, "matched").await;
    let kept = u.get(&format!("{base}/invoices/{inv}")).await["payments"][0].clone();
    assert_eq!((&kept["date"], &kept["account"]), (&json!("2026-11-30"), &json!("1010")));
    assert_eq!(balance(&mut u.b, &base, "2026-11-30", "1010").await, dec("8500"));
    assert_eq!(balance(&mut u.b, &base, "2026-12-31", "1010").await, dec("8500"), "booked once");
    // As at the month's end the bank had neither yet; a month later nothing is open.
    for (day, bank, open) in [("2026-11-30", "0", 2), ("2026-12-31", "8500", 0)] {
        let at = format!("{base}/bank/accounts/{acc}/reconciliation?date={day}&statement_balance={bank}");
        let s = u.get(&at).await;
        let got = (support::d(&s["difference"]), s["outstanding"].as_array().unwrap().len());
        assert_eq!(got, (dec("0"), open), "{day}: {s}");
    }
    // Undone, both are typed payments again, still in November.
    for line in ["C1", "C2"] {
        let got = u.post(&format!("{base}/bank/transactions/{}/reset", lines[line]), json!({})).await;
        assert_eq!(got["status"], "unmatched");
    }
    let e = u.get(&format!("{base}/expenses/{bill}")).await;
    assert_eq!((&e["payments"][0]["date"], &e["payments"][0]["by"]), (&json!("2026-11-30"), &Value::Null));
    once(u, "undone").await;
    pair(u).await;
    once(u, "matched again").await;
}

/// A purchase of 2,000 paid from the bank on 30 November, in closed books, and a bill of 3,000: the first statement shows one
/// debit of 5,000 on 1 December. The purchase stays on its day, and the bank paid 5,000, not 7,000.
#[tokio::test]
async fn a_purchase_paid_at_once_in_a_closed_month_counts_once() {
    let Some((mut co, acc, ..)) = falcon_co("Falcon One Debit LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let bought = |number: &str, net: &str, more: Value| {
        let mut b = json!({ "date": "2026-11-30", "supplier_name": "Gulf Steel", "description": "Steel", "category": "other",
            "document_number": number, "net_amount": net, "vat_amount": "0", "treatment": "zero", "currency": "AED" });
        b.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        b
    };
    let paid = json!({ "payment_method": "bank_transfer" });
    let paid = support::id(&u.post(&format!("{base}/expenses"), bought("P-1", "2000", paid)).await);
    let owed = json!({ "due_date": "2026-12-30" });
    let owed = support::id(&u.post(&format!("{base}/expenses"), bought("P-2", "3000", owed)).await);
    u.put(&format!("{base}/ledger/settings"), json!({ "books_closed_until": "2026-11-30" })).await;
    let line = &import_lines(u, &base, &acc, "01/12/2026;TT SUPPLIERS;E1;5000.00;\n").await["E1"];
    let links =
        json!({ "links": [{ "kind": "expense", "id": paid }, { "kind": "expense", "id": owed, "amount": "3000" }] });
    assert_eq!(u.post(&format!("{base}/bank/transactions/{line}/match"), links).await["status"], "matched");
    let rows = u.get(&format!("{base}/bank/balances")).await;
    assert_eq!(support::d(&rows["accounts"][0]["balance"]), dec("-5000"), "{rows}");
    for (day, bank, open) in [("2026-11-30", "0", 1), ("2026-12-31", "-5000", 0)] {
        let at = format!("{base}/bank/accounts/{acc}/reconciliation?date={day}&statement_balance={bank}");
        let s = u.get(&at).await;
        let got = (support::d(&s["difference"]), s["outstanding"].as_array().unwrap().len());
        assert_eq!(got, (dec("0"), open), "{day}: {s}");
    }
}

/// The first statement of accounts the books knew before. What a later line clears is open at the end of November beside
/// money typed earlier in the year; an entry by hand is not the payment of the same amount after it; a dollar account counts a
/// payment once as one in dirhams does; running balances say what the bank held before them, while they add up; a line the
/// bank moves before the opening day is not booked.
#[tokio::test]
async fn a_first_statement_is_told_from_what_the_books_hold() {
    let Some((mut co, acc, customer, _)) = falcon_co("Falcon First Statement LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let open = async |u: &mut support::User, account: Value| {
        let a = u.post(&format!("{base}/bank/accounts"), account).await;
        (support::id(&a), a["ledger_code"].clone())
    };
    let held = async |u: &mut support::User, id: &str| {
        let all = u.get(&format!("{base}/bank/balances")).await;
        support::d(&all["accounts"].as_array().unwrap().iter().find(|a| a["id"] == json!(id)).unwrap()["balance"])
    };
    let steel = |more: Value| {
        let mut b = json!({ "date": "2026-11-30", "supplier_name": "Gulf Steel", "description": "Steel", "category": "other",
            "document_number": "P-1", "net_amount": "2000", "vat_amount": "0", "treatment": "zero", "currency": "AED" });
        b.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        b
    };
    let opened = json!({ "name": "Current", "opening_balance": "50000", "opening_date": "2026-01-01" });
    u.put(&format!("{base}/bank/accounts/{acc}"), opened).await;
    for (date, memo, amount, against) in
        [("2026-01-01", "Opening balances", "50000", "3000"), ("2026-03-15", "Received", "21000", "4100")]
    {
        let lines = json!([{ "account": "1010", "debit": amount }, { "account": against, "credit": amount }]);
        u.post(&format!("{base}/ledger/journals"), json!({ "date": date, "memo": memo, "lines": lines })).await;
    }
    let bought = u.post(&format!("{base}/expenses"), steel(json!({ "payment_method": "bank_transfer" }))).await;
    let line = &import_lines(u, &base, &acc, "01/12/2026;TT GULF STEEL P-1;E1;2000.00;\n").await["E1"];
    if u.get(&format!("{base}/bank/transactions?line={line}")).await["items"][0]["status"] != "matched" {
        let link = json!({ "links": [{ "kind": "expense", "id": bought["id"] }] });
        u.post(&format!("{base}/bank/transactions/{line}/match"), link).await;
    }
    for (day, bank, open) in [("2026-11-30", "71000", 1), ("2026-12-31", "69000", 0)] {
        let at = format!("{base}/bank/accounts/{acc}/reconciliation?date={day}&statement_balance={bank}");
        let s = u.get(&at).await;
        let got = (support::d(&s["difference"]), s["outstanding"].as_array().unwrap().len());
        assert_eq!(got, (dec("0"), open), "{day}: {s}");
    }

    let (second, _) = open(u, json!({ "name": "Second" })).await;
    let parking = json!({ "date": "2026-11-30", "amount": "-200", "description": "Parking", "account": "7100" });
    u.post(&format!("{base}/bank/accounts/{second}/entries"), parking).await;
    import_lines(u, &base, &second, "01/12/2026;FUEL;G1;200.00;\n").await;
    assert_eq!(held(u, &second).await, dec("-400"), "the parking and the fuel");

    // With an opening journal of another amount or none, and when the first day ends where it began.
    let day = "01/12/2026;TT OASIS;K1;;10500.00;15500.00\n02/12/2026;FEE;K2;500.00;;15000.00\n";
    let back = "01/12/2026;SHOP;K1;200.00;;4800.00\n01/12/2026;REVERSAL;K2;;200.00;5000.00\n02/12/2026;FEE;K4;50.00;;4950.00\n";
    for (name, opening, lines, holds, then) in [
        ("Stated", None, day, "15000", "10100"),
        ("Opened", Some("1000"), day, "15000", "11100"),
        ("Back", None, back, "4950", "50"),
    ] {
        let (id, code) = open(
            u,
            json!({ "name": name, "opening_balance": opening.unwrap_or("0"),
                                         "opening_date": opening.map(|_| "2026-01-01") }),
        )
        .await;
        if let Some(amount) = opening {
            let lines = json!([{ "account": code, "debit": amount }, { "account": "3000", "credit": amount }]);
            let journal = json!({ "date": "2026-01-01", "memo": "Opening balances", "lines": lines });
            u.post(&format!("{base}/ledger/journals"), journal).await;
        }
        for (lines, holds) in [(lines, holds), ("05/12/2026;LATER;K3;;100.00;99000.00\n", then)] {
            let file = json!({ "content": format!("Date;Description;Reference;Debit;Credit;Balance\n{lines}") });
            u.post(&format!("{base}/bank/accounts/{id}/import"), file).await;
            assert_eq!(held(u, &id).await, dec(holds), "{name}");
        }
    }

    // Two instalments of one invoice: one entered by hand on the account, the other typed on the invoice and on the statement.
    let (parts, code) = open(u, json!({ "name": "Instalments" })).await;
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-11-02", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "10000", "tax_category": "S" }] });
    let sale = support::id(&u.post(&format!("{base}/invoices"), sale).await);
    u.b.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    let first = json!({ "date": "2026-11-10", "amount": "5250", "description": "First half" });
    let first = support::id(&u.post(&format!("{base}/bank/accounts/{parts}/entries"), first).await);
    let link = json!({ "links": [{ "kind": "invoice", "id": sale, "amount": "5250" }] });
    u.post(&format!("{base}/bank/transactions/{first}/match"), link).await;
    let second = json!({ "date": "2026-11-30", "amount": "5250", "method": "30", "account": code });
    u.post(&format!("{base}/invoices/{sale}/payments"), second).await;
    let line = &import_lines(u, &base, &parts, "01/12/2026;TT SECOND HALF;N1;;5250.00\n").await["N1"];
    assert_eq!(held(u, &parts).await, dec("10500"));
    if u.get(&format!("{base}/bank/transactions?line={line}")).await["items"][0]["status"] == "matched" {
        u.post(&format!("{base}/bank/transactions/{line}/reset"), json!({})).await;
        assert_eq!(held(u, &parts).await, dec("10500"), "undone");
    }

    let (late, _) = open(u, json!({ "name": "Late", "opening_balance": "1000", "opening_date": "2026-12-05" })).await;
    let ofx = |day: &str, id: &str, more: &str| {
        let line = format!("<STMTTRN><DTPOSTED>{day}<TRNAMT>-100<FITID>{id}{more}<NAME>Shop</STMTTRN>");
        json!({ "content": format!("<OFX><STMTRS><CURDEF>AED{line}</STMTRS></OFX>") })
    };
    u.post(&format!("{base}/bank/accounts/{late}/import"), ofx("20261206", "A", "")).await;
    let moved = ofx("20261203", "B", "<CORRECTFITID>A<CORRECTACTION>REPLACE");
    u.post(&format!("{base}/bank/accounts/{late}/import"), moved).await;
    let line = u.get(&format!("{base}/bank/transactions?account_id={late}")).await["items"][0].clone();
    assert_eq!((&line["date"], &line["status"]), (&json!("2026-12-03"), &json!("unmatched")));
    let path = format!("{base}/bank/transactions/{}/categorise", line["id"].as_str().unwrap());
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(json!({ "account": "7100" }))).await;
    assert_eq!(err["fields"]["date"], "before_opening");

    let (dollars, code) = open(u, json!({ "name": "Dollars", "currency": "USD", "exchange_rate": "3.6725" })).await;
    let owed = json!({ "currency": "USD", "exchange_rate": "3.6725", "net_amount": "1000", "document_number": "P-2",
                       "due_date": "2026-12-30" });
    let owed = support::id(&u.post(&format!("{base}/expenses"), steel(owed)).await);
    let paid = json!({ "date": "2026-11-30", "amount": "1000", "method": "bank_transfer", "account": code });
    u.post(&format!("{base}/expenses/{owed}/payments"), paid).await;
    u.put(&format!("{base}/ledger/settings"), json!({ "books_closed_until": "2026-11-30" })).await;
    let line = &import_lines(u, &base, &dollars, "01/12/2026;TT GULF STEEL P-2;H1;1000.00;\n").await["H1"];
    assert_eq!(held(u, &dollars).await, dec("-1000"));
    if u.get(&format!("{base}/bank/transactions?line={line}")).await["items"][0]["status"] == "matched" {
        u.post(&format!("{base}/bank/transactions/{line}/reset"), json!({})).await;
        assert_eq!(held(u, &dollars).await, dec("-1000"), "undone");
    }
}

/// Money sent from one own account to another is on both statements. The first side is reconciled and its month closed or
/// its statement signed off before the second arrives: pairing them changes no entry, so it is taken, and undone, all the
/// same. A second side that would move the entry is not.
#[tokio::test]
async fn the_second_side_of_a_transfer_pairs_after_the_first_is_closed() {
    let Some((mut co, enbd, ..)) = falcon_co("Falcon Two Banks LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let adcb = support::id(&u.post(&format!("{base}/bank/accounts"), json!({ "name": "ADCB" })).await);
    let card = support::id(&u.post(&format!("{base}/bank/accounts"), json!({ "name": "Visa", "kind": "card" })).await);
    let out = "10/11/2026;TO ADCB;T1;20000.00;\n12/11/2026;CARD PAYMENT;T2;700.00;\n30/11/2026;TO ADCB;T3;500.00;\n";
    let first = import_lines(u, &base, &enbd, out).await;
    let codes = u.get(&format!("{base}/bank/accounts")).await;
    let code = |id: &str| {
        let all = codes["accounts"].as_array().unwrap();
        all.iter().find(|a| a["id"] == json!(id)).unwrap()["ledger_code"].as_str().unwrap().to_string()
    };
    let to = async |u: &mut support::User, line: &str, code: &str| {
        u.b.call("POST", &format!("{base}/bank/transactions/{line}/categorise"), Some(json!({ "account": code }))).await
    };
    for (line, other) in [("T1", &adcb), ("T2", &card), ("T3", &adcb)] {
        assert_eq!(to(u, &first[line], &code(other)).await.0, StatusCode::OK);
    }
    let sign = json!({ "date": "2026-11-30", "statement_balance": "-21200" });
    u.post(&format!("{base}/bank/accounts/{enbd}/reconciliations"), sign).await;
    u.put(&format!("{base}/ledger/settings"), json!({ "books_closed_until": "2026-11-30" })).await;
    let entries = async |u: &mut support::User| {
        let all = u.get(&format!("{base}/ledger/postings?from=2026-11-01&to=2026-12-31")).await;
        let lines = all.as_array().unwrap().iter().map(|p| json!([p["date"], p["lines"]]).to_string());
        let mut lines: Vec<String> = lines.map(|l| l.replace("\"bank_line\"", "")).collect();
        lines.sort();
        (lines, all)
    };
    let (_, before) = entries(u).await;
    let second = import_lines(u, &base, &adcb, "02/12/2026;FROM ENBD;U3;;500.00\n").await;
    let got = to(u, &second["U3"], "1010").await;
    assert_eq!(got.0, StatusCode::OK, "left on 30 November, closed, and arrived on 2 December: {}", got.1);
    let sums = |all: &Value| {
        let mut out = std::collections::BTreeMap::new();
        for p in all.as_array().unwrap() {
            for l in p["lines"].as_array().unwrap() {
                let key = (p["date"].to_string(), l["account"].to_string());
                *out.entry(key).or_insert(dec("0")) += support::d(&l["debit"]) - support::d(&l["credit"]);
            }
        }
        out
    };
    let (_, after) = entries(u).await;
    assert_eq!(sums(&before), sums(&after), "the transfer is booked once, on the day it left");
    let rows = u.get(&format!("{base}/bank/balances")).await;
    let row = rows["accounts"].as_array().unwrap().iter().find(|a| a["id"] == json!(adcb)).unwrap();
    assert_eq!(support::d(&row["balance"]), dec("20500"), "the 20,000 still on its way and the 500 that came: {rows}");
    let undone = u.post(&format!("{base}/bank/transactions/{}/reset", second["U3"]), json!({})).await;
    assert_eq!(undone["status"], "unmatched");
    // The books open again, the first account's statement still signed off: the lines of the same day pair too.
    u.put(&format!("{base}/ledger/settings"), json!({ "books_closed_until": null, "reason": "One more bank" })).await;
    let on_day = import_lines(u, &base, &adcb, "10/11/2026;FROM ENBD;U1;;20000.00\n").await;
    let paid = import_lines(u, &base, &card, "12/11/2026;PAYMENT RECEIVED;U2;;700.00\n").await;
    for line in [&on_day["U1"], &paid["U2"]] {
        let got = to(u, line, "1010").await;
        assert_eq!(got.0, StatusCode::OK, "{}", got.1);
    }
    let (_, after) = entries(u).await;
    assert_eq!(sums(&before), sums(&after));
    // Money that arrived first on a signed-off statement and leaves on another day would move its entry.
    let sign = json!({ "date": "2026-12-02", "statement_balance": "20000" });
    u.post(&format!("{base}/bank/transactions/{}/ignore", second["U3"]), json!({ "ignored": true })).await;
    let err = u.b.call("POST", &format!("{base}/bank/accounts/{adcb}/reconciliations"), Some(sign)).await;
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY, "the ignored 500 is a difference: {}", err.1);
}

/// 50,000 on 1 January, a receipt of 21,000 typed in March, and in July the first statement, which starts at 71,000: the
/// account holds what the statement says, 70,000, not 49,000, and its reconciliation ties. A statement without balances
/// counts the books before it; one that starts from the opening balance counts only its lines.
#[tokio::test]
async fn the_balance_keeps_what_was_booked_before_the_first_statement() {
    let Some((mut co, ..)) = falcon_co("Falcon Late Import LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let header = "Date;Description;Reference;Debit;Credit;Balance\n";
    for (name, content, held, signed) in [
        ("With balances", format!("{header}05/07/2026;MONTHLY FEE;F1;1000.00;;70000.00\n"), "70000", true),
        (
            "Without",
            "Date;Description;Reference;Debit;Credit\n05/07/2026;MONTHLY FEE;F2;1000.00;\n".into(),
            "70000",
            true,
        ),
        ("From the opening", format!("{header}05/07/2026;MONTHLY FEE;F3;1000.00;;49000.00\n"), "49000", false),
    ] {
        let a = json!({ "name": name, "opening_balance": "50000", "opening_date": "2026-01-01" });
        let a = u.post(&format!("{base}/bank/accounts"), a).await;
        let (id, code) = (support::id(&a), a["ledger_code"].as_str().unwrap().to_string());
        let entry = |date: &str, amount: &str, against: &str| {
            json!({ "date": date, "memo": if against == "3000" { "Opening balances" } else { "Received" },
                    "lines": [{ "account": code, "debit": amount, "credit": "0" },
                              { "account": against, "debit": "0", "credit": amount }] })
        };
        u.post(&format!("{base}/ledger/journals"), entry("2026-01-01", "50000", "3000")).await;
        u.post(&format!("{base}/ledger/journals"), entry("2026-03-15", "21000", "4100")).await;
        let row = async |u: &mut support::User| {
            let all = u.get(&format!("{base}/bank/balances")).await;
            let page = u.get(&format!("{base}/bank/accounts")).await;
            [&all["accounts"], &page["accounts"]].map(|rows| {
                support::d(&rows.as_array().unwrap().iter().find(|a| a["id"] == json!(id)).unwrap()["balance"])
            })
        };
        assert_eq!(row(u).await, [dec("71000"); 2], "{name}: nothing imported");
        u.post(&format!("{base}/bank/accounts/{id}/import"), json!({ "content": content })).await;
        assert_eq!(row(u).await, [dec(held); 2], "{name}");
        let lines = u.get(&format!("{base}/bank/transactions?account_id={id}")).await;
        let fee = lines["items"][0]["id"].as_str().unwrap().to_string();
        u.post(&format!("{base}/bank/transactions/{fee}/categorise"), json!({ "account": "7100" })).await;
        let at = format!("{base}/bank/accounts/{id}/reconciliation?date=2026-07-31&statement_balance={held}");
        let s = u.get(&at).await;
        assert_eq!(support::d(&s["difference"]), dec("0"), "{name}: {s}");
        let open = s["outstanding"].as_array().unwrap().len();
        let from = s["start"].as_str().unwrap();
        assert_eq!((open, from), if signed { (0, "2026-07-05") } else { (1, "2026-01-01") }, "{name}");
    }
}

/// Lines dated before the opening day are in the opening balance: the file says so, they come in ignored, automation leaves
/// the invoice they name alone, and they block no close. An earlier opening day makes them lines to reconcile.
#[tokio::test]
async fn lines_before_the_opening_day_are_part_of_the_opening_balance() {
    let Some((mut co, ..)) = falcon_co("Falcon Overlap LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let a = json!({ "name": "Opened", "opening_balance": "10000", "opening_date": "2026-12-05" });
    let a = u.post(&format!("{base}/bank/accounts"), a).await;
    let id = support::id(&a);
    let content = "Date;Description;Reference;Debit;Credit\n03/12/2026;TT OASIS RETAIL INV-00001;B1;;1050.00\n\
                   06/12/2026;FEE;B2;10.00;\n";
    let seen = u.post(&format!("{base}/bank/accounts/{id}/preview"), json!({ "content": content })).await;
    assert_eq!(seen["warnings"], json!(["before_opening"]), "{seen}");
    let got = u.post(&format!("{base}/bank/accounts/{id}/import"), json!({ "content": content })).await;
    assert_eq!((&got["imported"], &got["automation"]["invoices"]), (&json!(2), &json!(0)), "{got}");
    let status = async |u: &mut support::User| {
        let all = u.get(&format!("{base}/bank/transactions?account_id={id}")).await;
        let by = lines_by_ref(&all);
        [by["B1"]["status"].as_str().unwrap().to_string(), by["B2"]["status"].as_str().unwrap().to_string()]
    };
    assert_eq!(status(u).await, ["ignored", "unmatched"]);
    let close = u.get(&format!("{base}/close/2026-12-31")).await;
    let open = close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "bank_unreconciled").unwrap();
    assert_eq!(open["count"], 1, "the fee alone: {close}");
    let b1 = u.get(&format!("{base}/bank/transactions?account_id={id}")).await;
    let b1 = format!("{base}/bank/transactions/{}", lines_by_ref(&b1)["B1"]["id"].as_str().unwrap());
    u.post(&format!("{b1}/reset"), json!({})).await;
    u.post(&format!("{b1}/ignore"), json!({ "ignored": false })).await;
    assert_eq!(status(u).await, ["ignored", "unmatched"], "the opening balance holds it");
    let early = json!({ "date": "2026-12-04", "amount": "-100", "description": "Fee", "account": "7100" });
    let entries = format!("{base}/bank/accounts/{id}/entries");
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &entries, Some(early)).await;
    assert_eq!(err["fields"]["date"], "before_opening");
    let mut edit = json!({ "name": "Opened", "opening_balance": "8950", "opening_date": "2026-12-01" });
    edit["updated_at"] = u.get(&format!("{base}/bank/accounts")).await["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == json!(id))
        .unwrap()["updated_at"]
        .clone();
    let saved = u.put(&format!("{base}/bank/accounts/{id}"), edit.clone()).await;
    assert_eq!(
        (status(u).await, support::d(&saved["balance"])),
        (["unmatched".into(), "unmatched".into()], dec("9990"))
    );
    (edit["opening_date"], edit["updated_at"]) = (json!("2026-12-05"), saved["updated_at"].clone());
    u.put(&format!("{base}/bank/accounts/{id}"), edit).await;
    assert_eq!(status(u).await, ["ignored", "unmatched"]);
}

/// The return of July to September is filed on 20 October, then its last statement comes: a receipt, a payment of a bill, a
/// bank charge and a depreciation journal of the quarter are booked on their days and leave the return as filed. What a VAT
/// return reads is refused: exempt income and a purchase with VAT. Closed books refuse all.
#[tokio::test]
async fn money_of_a_filed_quarter_is_still_reconciled() {
    let Some((mut co, acc, customer, _)) = falcon_co("Falcon Filed Early LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    u.put(&format!("{base}/tax-settings"), calendar).await;
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-09-10", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "10000", "tax_category": "S" }] });
    let inv = support::id(&u.post(&format!("{base}/invoices"), sale).await);
    u.b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let bill = |net: &str, vat: &str| {
        json!({ "date": "2026-09-12", "due_date": "2026-10-12", "supplier_name": "Gulf Steel", "category": "other",
                "description": "Steel",
                "document_number": format!("S-{net}"), "supplier_trn": "100999888700003", "net_amount": net, "vat_amount": vat,
                "treatment": "standard" })
    };
    let owed = support::id(&u.post(&format!("{base}/expenses"), bill("2000", "100")).await);
    let filed = support::file_vat(u, &base, "2026-07-01", "VAT-Q3", "2026-10-20").await;
    let boxes = filed["vat"]["boxes"].clone();
    let lines = import_lines(
        u,
        &base,
        &acc,
        "28/09/2026;TT OASIS;Q1;;10500.00\n29/09/2026;TT GULF STEEL;Q2;2100.00;\n30/09/2026;CHARGES;Q3;25.00;\n\
         30/09/2026;OTHER;Q4;;40.00\n",
    )
    .await;
    let tx = |r: &str| format!("{base}/bank/transactions/{}", lines[r]);
    let invoice = json!({ "links": [{ "kind": "invoice", "id": inv }] });
    assert_eq!(u.post(&format!("{}/match", tx("Q1")), invoice).await["status"], "matched");
    let paid = json!({ "links": [{ "kind": "expense", "id": owed }] });
    assert_eq!(u.post(&format!("{}/match", tx("Q2")), paid).await["status"], "matched");
    let charge = json!({ "account": "7100" });
    assert_eq!(u.post(&format!("{}/categorise", tx("Q3")), charge).await["status"], "categorised");
    let interest = |vat: &str| json!({ "account": "4100", "vat": vat });
    let zero =
        u.fails(StatusCode::CONFLICT, "POST", &format!("{}/categorise", tx("Q4")), Some(interest("exempt"))).await;
    assert_eq!(zero["error"], "period_locked");
    u.post(&format!("{}/categorise", tx("Q4")), interest("out_of_scope")).await;
    let journal = |debit: &str| {
        json!({ "date": "2026-09-30", "memo": "Year end", "lines": [{ "account": debit, "debit": "100", "credit": "0" },
                                                                       { "account": "6400", "debit": "0", "credit": "100" }] })
    };
    u.post(&format!("{base}/ledger/journals"), journal("7200")).await;
    let late = u.fails(StatusCode::CONFLICT, "POST", &format!("{base}/expenses"), Some(bill("300", "15"))).await;
    assert_eq!(late["error"], "period_locked");
    let now = u.get(&format!("{base}/filings/vat/2026-07-01")).await;
    assert_eq!((&now["vat"]["boxes"], &now["changed_since_approval"]), (&boxes, &json!(false)), "{now}");
    assert_eq!(
        balance(&mut u.b, &base, "2026-09-30", "1010").await,
        dec("8415"),
        "as the statement: 10,500 - 2,100 - 25 + 40"
    );
    u.put(&format!("{base}/ledger/settings"), json!({ "books_closed_until": "2026-09-30" })).await;
    let shut = u.fails(StatusCode::CONFLICT, "POST", &format!("{}/reset", tx("Q3")), Some(json!({}))).await;
    assert_eq!(shut["error"], "period_locked");
}

/// A bill of USD 1,000 at 3.6725 paid from the dirham account: the bank took 3,680.00. The bill is offered by its number and
/// supplier, the line pays the amount named in dollars, and 7.50 is the exchange difference. A payment typed on such a bill
/// is the line when it was worth exactly that.
#[tokio::test]
async fn a_dirham_line_pays_a_bill_in_dollars() {
    let Some((mut co, acc, customer, _)) = falcon_co("Falcon Dollar Bills LLC").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let bill = |number: &str| {
        json!({ "date": "2026-12-01", "due_date": "2026-12-31", "supplier_name": "Cloudware Inc", "category": "software",
                "description": "Licences",                 "document_number": number, "net_amount": "1000", "vat_amount": "0", "treatment": "out_of_scope",
                "currency": "USD", "exchange_rate": "3.6725" })
    };
    let first = support::id(&u.post(&format!("{base}/expenses"), bill("CW-900")).await);
    let second = support::id(&u.post(&format!("{base}/expenses"), bill("CW-901")).await);
    let typed = json!({ "date": "2026-12-04", "amount": "1000", "method": "bank_transfer", "rate": "3.6725" });
    let e = u.post(&format!("{base}/expenses/{second}/payments"), typed).await;
    let pid = e["payments"][0]["id"].clone();
    let csv = "05/12/2026;TRF CLOUDWARE INC CW-900;D1;3680.00;\n06/12/2026;TRF CLOUDWARE INC CW-901;D2;3672.50;\n";
    let lines = import_lines(u, &base, &acc, csv).await;
    let tx = |r: &str| format!("{base}/bank/transactions/{}", lines[r]);
    let offered = u.get(&format!("{}/suggestions", tx("D1"))).await;
    let of = |k: &str| offered[0][k].clone();
    assert_eq!(
        (of("id"), of("currency"), support::d(&of("amount"))),
        (json!(first), json!("USD"), dec("1000")),
        "{offered}"
    );
    let link = json!({ "links": [{ "kind": "expense", "id": first }] });
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &format!("{}/match", tx("D1")), Some(link)).await;
    assert_eq!(err["fields"]["links"], "amount_required");
    let link = json!({ "links": [{ "kind": "expense", "id": first, "amount": "1000" }] });
    assert_eq!(u.post(&format!("{}/match", tx("D1")), link).await["status"], "matched");
    let e = u.get(&format!("{base}/expenses/{first}")).await;
    assert_eq!((support::d(&e["open_balance"]), support::d(&e["payments"][0]["rate"])), (dec("0"), dec("3.68")), "{e}");
    assert_eq!(balance(&mut u.b, &base, "2026-12-05", "7300").await, dec("7.50"));
    assert_eq!(balance(&mut u.b, &base, "2026-12-05", "1010").await, dec("-7352.50") + dec("0"), "with the typed one");
    // The payment typed at 3.6725 is offered for the dirhams it was worth.
    let offered = u.get(&format!("{}/suggestions", tx("D2"))).await;
    assert_eq!((&offered[0]["kind"], &offered[0]["payment_id"]), (&json!("payment"), &pid), "{offered}");
    let link = json!({ "links": [{ "kind": "payment", "id": second, "payment_id": pid }] });
    assert_eq!(u.post(&format!("{}/match", tx("D2")), link).await["status"], "matched");
    assert_eq!(balance(&mut u.b, &base, "2026-12-05", "1010").await, dec("-3680"), "moved to its line's day");
    assert_eq!(balance(&mut u.b, &base, "2026-12-31", "1010").await, dec("-7352.50"));

    // So is a receipt typed on an invoice in dollars: 1,050 at 3.6725 is a line of 3,856.13.
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "USD",
        "exchange_rate": "3.6725", "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work",
        "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let inv = support::id(&u.post(&format!("{base}/invoices"), sale).await);
    u.b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let typed = json!({ "date": "2026-12-04", "amount": "1050", "method": "30", "account": "1010", "rate": "3.6725" });
    let pid = u.post(&format!("{base}/invoices/{inv}/payments"), typed).await["payments"][0]["id"].clone();
    let line = &import_lines(u, &base, &acc, "07/12/2026;TRF 88231;D3;;3856.13\n").await["D3"];
    let offered = u.get(&format!("{base}/bank/transactions/{line}/suggestions")).await;
    assert_eq!((&offered[0]["kind"], &offered[0]["payment_id"]), (&json!("payment"), &pid), "{offered}");
    let link = json!({ "links": [{ "kind": "payment", "id": inv, "payment_id": pid }] });
    assert_eq!(u.post(&format!("{base}/bank/transactions/{line}/match"), link).await["status"], "matched");
    let s = u.get(&format!("{base}/invoices/{inv}")).await;
    assert_eq!((&s["payments"][0]["date"], &s["payment_status"]), (&json!("2026-12-07"), &json!("paid")), "{s}");
    assert_eq!(balance(&mut u.b, &base, "2026-12-31", "1010").await, dec("-3496.37"));
}
