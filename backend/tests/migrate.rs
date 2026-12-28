//! Moving from another app (docs/MIGRATION.md): Xero, Zoho Books and QuickBooks through fake APIs that
//! answer like the real ones, and Tally through an XML export. Checks the opening trial balance, open
//! documents and their due amounts, the archive, VAT and the books staying clean, idempotent re-runs,
//! roles and token clean-up.
mod common;

use axum::http::{StatusCode, Uri};
use common::{Browser, test_config};
use fiscenvo::{AppState, app, migrate};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'?'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The three providers, answering like their APIs do (only what the move reads).
async fn fake(uri: Uri) -> axum::Json<Value> {
    let path = uri.path().to_string();
    let query = decode(uri.query().unwrap_or_default());
    let page_one = !query.contains("page=2");
    let v = match path.as_str() {
        // OAuth
        "/xero-token" | "/qbo-token" => json!({ "access_token": "at", "refresh_token": "rt", "expires_in": 1800 }),
        "/zoho-accounts/oauth/v2/token" => {
            json!({ "access_token": "at", "refresh_token": "rt", "api_domain": "https://www.zohoapis.com" })
        }
        "/xero-connections" => json!([{ "tenantId": "tenant-1", "tenantName": "Falcon" }]),
        // Xero
        "/xero-api/Organisation" => json!({ "Organisations": [{ "Name": "Falcon (Xero)" }] }),
        "/xero-api/Accounts" => json!({ "Accounts": [
            { "AccountID": "a-bank", "Code": "090", "Name": "Business Bank Account", "Class": "ASSET", "Type": "BANK" },
            { "AccountID": "a-ar", "Code": "610", "Name": "Accounts Receivable", "Class": "ASSET", "Type": "CURRENT", "SystemAccount": "DEBTORS" },
            { "AccountID": "a-ap", "Code": "800", "Name": "Accounts Payable", "Class": "LIABILITY", "Type": "CURRLIAB", "SystemAccount": "CREDITORS" },
            { "AccountID": "a-vat", "Code": "820", "Name": "VAT", "Class": "LIABILITY", "Type": "CURRLIAB" },
            { "AccountID": "a-eq", "Code": "881", "Name": "Owner Funds Introduced", "Class": "EQUITY", "Type": "EQUITY" },
            { "AccountID": "a-sales", "Code": "200", "Name": "Sales", "Class": "REVENUE", "Type": "REVENUE" },
            { "AccountID": "a-dep", "Code": "720", "Name": "Security Deposit", "Class": "ASSET", "Type": "NONCURRENT" },
            { "AccountID": "a-rent", "Code": "469", "Name": "Office Rent", "Class": "EXPENSE", "Type": "OVERHEADS" }
        ]}),
        "/xero-api/Reports/TrialBalance" if query.contains("2026-06-29") => json!({}),
        "/xero-api/Reports/TrialBalance" => {
            let row = |id: &str, dr: &str, cr: &str| {
                json!({ "RowType": "Row", "Cells": [
                { "Value": id, "Attributes": [{ "Id": "account", "Value": id }] }, { "Value": "" }, { "Value": "" }, { "Value": dr }, { "Value": cr }] })
            };
            json!({ "Reports": [{ "Rows": [{ "RowType": "Section", "Rows": [
                row("a-bank", "50000.00", ""), row("a-ar", "3150.00", ""), row("a-ap", "", "1050.00"), row("a-vat", "", "1000.00"),
                row("a-eq", "", "20000.00"), row("a-sales", "", "40000.00"), row("a-dep", "2900.00", ""), row("a-rent", "6000.00", "")
            ]}]}]})
        }
        "/xero-api/Contacts" if page_one => json!({ "Contacts": [
            { "ContactID": "c-oasis", "Name": "Oasis Retail LLC", "EmailAddress": "ap@oasis.example", "TaxNumber": "100765432100003",
              "IsCustomer": true, "Addresses": [{ "AddressLine1": "Khalifa St", "City": "Abu Dhabi", "Country": "United Arab Emirates" }] },
            { "ContactID": "c-gulf", "Name": "Gulf Supplies LLC", "IsSupplier": true }
        ]}),
        "/xero-api/Items" => {
            json!({ "Items": [{ "ItemID": "i-1", "Code": "CONS", "Name": "Consulting hour", "SalesDetails": { "UnitPrice": 500 } }] })
        }
        "/xero-api/Invoices" if page_one => {
            let line = json!([{ "Description": "Consulting", "Quantity": 4, "UnitAmount": 500, "LineAmount": 2000, "TaxAmount": 100, "TaxType": "OUTPUT" }]);
            let inv = |id: &str, n: &str, date: &str, total: i64, due: i64, status: &str, kind: &str, contact: &str| {
                json!({
                "InvoiceID": id, "InvoiceNumber": n, "Type": kind, "Contact": { "ContactID": contact, "Name": "x" },
                "DateString": format!("{date}T00:00:00"), "DueDateString": "2026-07-31T00:00:00", "CurrencyCode": "AED",
                "Total": total, "TotalTax": total / 21, "AmountDue": due, "Status": status, "LineAmountTypes": "Exclusive",
                "LineItems": if total == 2100 { line.clone() } else { json!([]) } })
            };
            // 525 due today; 525 of it was paid after the cut-over, so 1050 was due at it.
            let mut x2 = inv("x2", "INV-0002", "2026-05-15", 2100, 525, "AUTHORISED", "ACCREC", "c-oasis");
            let mut x1 = inv("x1", "INV-0001", "2026-03-10", 2100, 2100, "AUTHORISED", "ACCREC", "c-oasis");
            x1["LineItems"] = json!([
                {"Description":"Design", "Quantity":1, "LineAmount":2200, "TaxAmount":0, "TaxType":"ZERO"},
                {"Description":"Discount", "Quantity":1, "LineAmount":-100, "TaxAmount":0, "TaxType":"ZERO"}
            ]);
            x1["TotalTax"] = json!(0);
            x2["Payments"] = json!([{ "DateString": "2026-05-20T00:00:00", "Amount": 1050 },
                                    { "Date": "/Date(1783641600000+0000)/", "Amount": 525 }]);
            let mut bill = inv("b1", "B-77", "2026-06-01", 1050, 1050, "AUTHORISED", "ACCPAY", "c-gulf");
            let due = fiscenvo::invoices::today() + time::Duration::days(21);
            bill["DueDateString"] = json!(format!("{due}T00:00:00"));
            json!({ "Invoices": [
                x1,
                x2,
                inv("x3", "INV-0003", "2026-02-01", 525, 0, "PAID", "ACCREC", "c-oasis"),
                inv("x4", "INV-0004", "2026-07-05", 2100, 2100, "AUTHORISED", "ACCREC", "c-oasis"),
                inv("x5", "INV-0005", "2026-06-02", 1000, 1000, "SUBMITTED", "ACCREC", "c-oasis"),
                inv("x6", "INV-0006", "2026-06-02", 1000, 1000, "UNKNOWN", "ACCPAY", "c-gulf"),
                bill
            ]})
        }
        "/xero-api/Contacts" | "/xero-api/Invoices" => json!({ "Contacts": [], "Invoices": [] }),
        "/xero-api/CreditNotes" => json!({ "CreditNotes": [] }),
        // Zoho Books
        "/zoho-api/books/v3/organizations" => {
            json!({ "organizations": [{ "organization_id": "z1", "name": "Falcon (Zoho)", "is_default_org": true }] })
        }
        "/zoho-api/books/v3/chartofaccounts" => json!({ "chartofaccounts": [
            { "account_id": "z-ar", "account_name": "Accounts Receivable", "account_type": "accounts_receivable" },
            { "account_id": "z-bank", "account_name": "Main current account", "account_type": "bank" },
            { "account_id": "z-sales", "account_name": "Sales", "account_type": "income" },
            { "account_id": "z-eq", "account_name": "Owner's Equity", "account_type": "equity" }
        ], "page_context": { "has_more_page": false } }),
        "/zoho-api/books/v3/reports/trialbalance" => json!({ "trialbalance": [{ "account_transactions": [
            { "account_id": "z-bank", "debit": 9475, "credit": 0 }, { "account_id": "z-ar", "debit": 525, "credit": 0 },
            { "account_id": "z-eq", "debit": 0, "credit": 9000 }, { "account_id": "z-sales", "debit": 0, "credit": 1000 }
        ]}]}),
        "/zoho-api/books/v3/contacts" => {
            json!({ "contacts": [{ "contact_id": "zc1", "contact_name": "Falcon Client", "contact_type": "customer" }], "page_context": {} })
        }
        "/zoho-api/books/v3/items" => json!({ "items": [], "page_context": {} }),
        "/zoho-api/books/v3/invoices" => {
            json!({ "invoices": [{ "invoice_id": "zi1", "invoice_number": "INV-000101", "date": "2026-05-01",
            "customer_id": "zc1", "customer_name": "Falcon Client", "currency_code": "AED", "total": 1050, "balance": 525, "status": "partially_paid" }], "page_context": {} })
        }
        "/zoho-api/books/v3/invoices/zi1" => json!({ "invoice": { "line_items": [
            { "name": "Design", "description": "Logo design", "quantity": 1, "rate": 1000, "tax_percentage": 5, "tax_name": "VAT" }] } }),
        "/zoho-api/books/v3/creditnotes" => json!({ "creditnotes": [], "page_context": {} }),
        "/zoho-api/books/v3/bills" => json!({ "bills": [], "page_context": {} }),
        "/zoho-api/books/v3/vendorcredits" => json!({ "vendor_credits": [], "page_context": {} }),
        // QuickBooks Online
        "/qbo-api/v3/company/123/companyinfo/123" => json!({ "CompanyInfo": { "CompanyName": "Falcon (QBO)" } }),
        "/qbo-api/v3/company/123/reports/TrialBalance" => json!({ "Rows": { "Row": [
            { "ColData": [{ "value": "Bank", "id": "q-bank" }, { "value": "1000.00" }, { "value": "" }] },
            { "ColData": [{ "value": "AR", "id": "q-ar" }, { "value": "105.00" }, { "value": "" }] },
            { "ColData": [{ "value": "Equity", "id": "q-eq" }, { "value": "" }, { "value": "1000.00" }] },
            { "ColData": [{ "value": "Income", "id": "q-inc" }, { "value": "" }, { "value": "100.00" }] },
            { "ColData": [{ "value": "VAT", "id": "q-vat" }, { "value": "" }, { "value": "5.00" }] }
        ]}}),
        "/qbo-api/v3/company/123/query" => {
            let entity =
                query.split("FROM ").nth(1).and_then(|s| s.split_whitespace().next()).unwrap_or_default().to_string();
            let rows = match entity.as_str() {
                "Account" => json!([
                    { "Id": "q-bank", "Name": "Checking", "Classification": "Asset", "AccountType": "Bank" },
                    { "Id": "q-ar", "Name": "Accounts Receivable (A/R)", "Classification": "Asset", "AccountType": "Accounts Receivable" },
                    { "Id": "q-eq", "Name": "Opening Balance Equity", "Classification": "Equity", "AccountType": "Equity" },
                    { "Id": "q-inc", "Name": "Services", "Classification": "Revenue", "AccountType": "Income" },
                    { "Id": "q-vat", "Name": "VAT Payable", "Classification": "Liability", "AccountType": "Other Current Liability" }
                ]),
                "Customer" => {
                    json!([{ "Id": "7", "DisplayName": "Amy's Bird Sanctuary", "CompanyName": "Amy's Bird Sanctuary LLC" }])
                }
                "Invoice" => {
                    json!([{ "Id": "130", "DocNumber": "1001", "TxnDate": "2026-04-20", "DueDate": "2026-05-20",
                    "CustomerRef": { "value": "7", "name": "Amy's Bird Sanctuary" }, "CurrencyRef": { "value": "AED" },
                    "TotalAmt": 105, "Balance": 55, "TxnTaxDetail": { "TotalTax": 5 }, "GlobalTaxCalculation": "TaxExcluded",
                    "Line": [{ "Amount": 100, "Description": "Gardening", "DetailType": "SalesItemLineDetail",
                               "SalesItemLineDetail": { "Qty": 1, "UnitPrice": 100, "TaxCodeRef": { "value": "TAX" } } },
                             { "Amount": 100, "DetailType": "SubTotalLineDetail", "SubTotalLineDetail": {} }] }])
                }
                "Payment" => json!([{ "Id": "p1", "TxnDate": "2026-07-03", "TotalAmt": 50,
                    "Line": [{ "Amount": 50, "LinkedTxn": [{ "TxnId": "130", "TxnType": "Invoice" }] }] }]),
                _ => json!([]),
            };
            json!({ "QueryResponse": { entity: rows } })
        }
        _ => json!({}),
    };
    axum::Json(v)
}

const TALLY: &str = r#"<ENVELOPE><BODY><IMPORTDATA><REQUESTDATA>
<TALLYMESSAGE><LEDGER NAME="Gulf Trust Bank"><PARENT>Bank Accounts</PARENT><OPENINGBALANCE>-10000.00</OPENINGBALANCE></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><LEDGER NAME="Capital"><PARENT>Capital Account</PARENT><OPENINGBALANCE>10000.00</OPENINGBALANCE></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><LEDGER NAME="Desert Rose Trading"><PARENT>Sundry Debtors</PARENT><EMAIL>ap@rose.example</EMAIL></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><LEDGER NAME="Sales"><PARENT>Sales Accounts</PARENT></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><LEDGER NAME="Output VAT 5%"><PARENT>Duties &amp; Taxes</PARENT></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><STOCKITEM NAME="Widget"><BASEUNITS>Nos</BASEUNITS><OPENINGRATE>100.00/Nos</OPENINGRATE></STOCKITEM></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Sales"><DATE>20260310</DATE><VOUCHERNUMBER>S-1</VOUCHERNUMBER><PARTYLEDGERNAME>Desert Rose Trading</PARTYLEDGERNAME>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Desert Rose Trading</LEDGERNAME><AMOUNT>-1050.00</AMOUNT><BILLALLOCATIONS.LIST><NAME>S-1</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>-1050.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>1000.00</AMOUNT></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Output VAT 5%</LEDGERNAME><AMOUNT>50.00</AMOUNT></ALLLEDGERENTRIES.LIST>
</VOUCHER></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Sales"><DATE>20260315</DATE><VOUCHERNUMBER>S-2</VOUCHERNUMBER><PARTYLEDGERNAME>Desert Rose Trading</PARTYLEDGERNAME>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Desert Rose Trading</LEDGERNAME><AMOUNT>-2100.00</AMOUNT><BILLALLOCATIONS.LIST><NAME>S-2</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>-2100.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>2000.00</AMOUNT></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Output VAT 5%</LEDGERNAME><AMOUNT>100.00</AMOUNT></ALLLEDGERENTRIES.LIST>
</VOUCHER></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Receipt"><DATE>20260320</DATE><VOUCHERNUMBER>R-1</VOUCHERNUMBER><PARTYLEDGERNAME>Desert Rose Trading</PARTYLEDGERNAME>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Desert Rose Trading</LEDGERNAME><AMOUNT>2100.00</AMOUNT><BILLALLOCATIONS.LIST><NAME>S-2</NAME><BILLTYPE>Agst Ref</BILLTYPE><AMOUNT>2100.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Gulf Trust Bank</LEDGERNAME><AMOUNT>-2100.00</AMOUNT></ALLLEDGERENTRIES.LIST>
</VOUCHER></TALLYMESSAGE>
</REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>"#;

async fn company(ceo: &mut Browser, name: &str) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Starts a move, signs in at the fake provider and waits until the data is read.
async fn connect(ceo: &mut Browser, base: &str, source: &str, extra: Value) -> (String, Value) {
    let (id, s) = fetch_move(ceo, base, source, extra).await;
    assert_eq!(s["status"], "ready", "{s}");
    (id, s)
}

async fn fetch_move(ceo: &mut Browser, base: &str, source: &str, extra: Value) -> (String, Value) {
    let mut body = json!({ "source": source, "cutover": "2026-06-30" });
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let started = ceo.ok("POST", &format!("{base}/migrate"), Some(body)).await;
    let id = started["id"].as_str().unwrap().to_string();
    let url = started["authorize_url"].as_str().unwrap();
    let state = decode(url.split("state=").nth(1).unwrap().split('&').next().unwrap());
    let mut cb = json!({ "state": state, "code": "code-1" });
    if source == "qbo" {
        cb["realm_id"] = json!("123");
    }
    ceo.ok("POST", &format!("{base}/migrate/{id}/callback"), Some(cb)).await;
    for _ in 0..100 {
        let s = ceo.ok("GET", &format!("{base}/migrate/{id}"), None).await;
        if s["status"] != "fetching" {
            return (id, s);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the fetch did not finish");
}

fn tb_row(tb: &Value, code: &str) -> (Decimal, Decimal) {
    let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
    let num = |v: &Value| v.as_str().map_or(Decimal::ZERO, |s| s.parse().unwrap());
    row.map_or((Decimal::ZERO, Decimal::ZERO), |r| (num(&r["debit"]), num(&r["credit"])))
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

#[tokio::test]
async fn zoho_reads_every_page_or_fails() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let incomplete = Arc::new(AtomicBool::new(false));
    let flag = incomplete.clone();
    let router = axum::Router::new().fallback(move |uri: Uri| {
        let more = flag.load(Ordering::Relaxed);
        async move {
            if more && uri.path() == "/zoho-api/books/v3/contacts" {
                return axum::Json(json!({"contacts":[{"contact_id":"z1"}],"page_context":{"has_more_page":true}}));
            }
            if uri.path() == "/zoho-api/books/v3/invoices"
                && uri.query().unwrap_or_default().split('&').any(|kv| kv == "page=1")
            {
                return axum::Json(json!({"invoices":[{"invoice_id":"zi0","invoice_number":"INV-000100","date":"2026-03-01",
                    "customer_id":"zc1","total":100,"balance":0,"status":"paid"}],"page_context":[{"has_more_page":true}]}));
            }
            fake(uri).await
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.migrate.zoho = Some(migrate::OAuthApp { client_id: "client".into(), client_secret: "secret".into() });
    cfg.migrate.test_base = Some(fake_url);
    let app = app(AppState::new(db, cfg));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("zoho-pages-{}@falcon.ae", uuid::Uuid::new_v4()), PW).await;
    let base = format!("/api/companies/{}", company(&mut ceo, "Falcon Zoho LLC").await);
    let options = json!({"zoho_dc":"eu","cutover":fiscenvo::invoices::today().to_string()});
    let (_, ready) = connect(&mut ceo, &base, "zoho", options.clone()).await;
    assert_eq!(ready["report"]["counts"]["archived"], 1);
    incomplete.store(true, Ordering::Relaxed);
    let (unfinished, failed) = fetch_move(&mut ceo, &base, "zoho", options).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(ready["report"]["counts"]["invoices"]["count"], 1, "the open invoice is on page two");
    assert!(failed["report"].is_null());
    assert_eq!(
        ceo.call("POST", &format!("{base}/migrate/{unfinished}/import"), Some(json!({}))).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn moving_from_other_apps() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, axum::Router::new().fallback(fake)).await.unwrap() });
    let mut cfg = test_config(url);
    let app_cfg = || Some(migrate::OAuthApp { client_id: "client".into(), client_secret: "secret".into() });
    cfg.migrate =
        migrate::MigrateConfig { zoho: app_cfg(), qbo: app_cfg(), xero: app_cfg(), test_base: Some(fake_url) };
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("move-{run}@falcon.ae"), PW).await;

    // ---- Xero: the full check ---------------------------------------------------------------------
    let cid = company(&mut ceo, "Falcon Trading LLC").await;
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    // Owners and admins only.
    let token = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("acc-{run}@falcon.ae"), "role": "accountant" })),
        )
        .await;
    let mut acct = Browser::new(&app);
    acct.register("Omar", &format!("acc-{run}@falcon.ae"), PW).await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": token["token"] }))).await;
    let (status, _) =
        acct.call("POST", &format!("{base}/migrate"), Some(json!({ "source": "xero", "cutover": "2026-06-30" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // ---- The company's own OAuth app, set in the panel, replaces the operator's ---------------------------
    let apps = format!("{base}/migrate/apps");
    let own = json!({ "client_id": "own-xero-client", "client_secret": "own-xero-secret" });
    assert_eq!(acct.call("GET", &apps, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(acct.call("PUT", &format!("{apps}/xero"), Some(own.clone())).await.0, StatusCode::FORBIDDEN);
    let listed = ceo.ok("GET", &apps, None).await;
    assert_eq!(
        (listed["apps"]["xero"]["own"].as_bool(), listed["apps"]["xero"]["instance"].as_bool()),
        (Some(false), Some(true))
    );
    assert!(listed["redirect_uri"].as_str().unwrap().ends_with("/migrate/callback"));
    let saved = ceo.ok("PUT", &format!("{apps}/xero"), Some(own)).await;
    assert_eq!(saved["apps"]["xero"]["client_id"], "own-xero-client");
    assert!(!saved.to_string().contains("own-xero-secret"), "the secret is never returned");
    let (status, err) = ceo.call("PUT", &format!("{apps}/xero"), Some(json!({ "client_id": "another" }))).await;
    assert_eq!((status, err["fields"]["client_secret"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    ceo.ok("PUT", &format!("{apps}/xero"), Some(json!({ "client_id": "own-xero-client" }))).await; // secret kept
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(ceo.ok("GET", &apps, None).await["apps"]["xero"]["own"], true, "re-sealed by key rotation");
    let authorize = async |b: &mut Browser| {
        let started =
            b.ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "xero", "cutover": "2026-06-30" }))).await;
        started["authorize_url"].as_str().unwrap().to_string()
    };
    assert!(authorize(&mut ceo).await.contains("client_id=own-xero-client"));
    assert_eq!(ceo.call("DELETE", &format!("{apps}/xero"), None).await.0, StatusCode::NO_CONTENT);
    assert!(authorize(&mut ceo).await.contains("client_id=client&"), "the operator's app again");
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action IN ('migration.app_saved', 'migration.app_removed') \
         AND details::text NOT LIKE '%secret%'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, 3);
    // A forged state is refused.
    let started =
        ceo.ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "xero", "cutover": "2026-06-30" }))).await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/migrate/{}/callback", started["id"].as_str().unwrap()),
            Some(json!({ "state": "forged", "code": "x" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("invalid_state")));
    // Consent refused at the provider: the move fails, is audited, and the state cannot be replayed.
    let started =
        ceo.ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "xero", "cutover": "2026-06-30" }))).await;
    let (mid, url) = (started["id"].as_str().unwrap(), started["authorize_url"].as_str().unwrap());
    let state = decode(url.split("state=").nth(1).unwrap().split('&').next().unwrap());
    let cb = json!({ "state": state, "error": "access_denied" });
    let (status, err) = ceo.call("POST", &format!("{base}/migrate/{mid}/callback"), Some(cb.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("access_denied")));
    let s = ceo.ok("GET", &format!("{base}/migrate/{mid}"), None).await;
    assert_eq!((s["status"].as_str(), s["connected"].as_bool()), (Some("failed"), Some(false)));
    let (status, _) = ceo.call("POST", &format!("{base}/migrate/{mid}/callback"), Some(cb)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let failed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = 'migration.failed' AND details->>'source' = 'xero'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(failed, 1);

    // The same sign-in coming back twice at once (a reload): one goes on, the move is not failed.
    let started =
        ceo.ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "xero", "cutover": "2026-06-30" }))).await;
    let (twice, url) = (started["id"].as_str().unwrap(), started["authorize_url"].as_str().unwrap());
    let state = decode(url.split("state=").nth(1).unwrap().split('&').next().unwrap());
    let cb = json!({ "state": state, "code": "code-1" });
    let back = format!("{base}/migrate/{twice}/callback");
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &back, Some(cb.clone())), tab.call("POST", &back, Some(cb)));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    assert_ne!(ceo.ok("GET", &format!("{base}/migrate/{twice}"), None).await["status"], "failed");

    let (id, ready) = connect(&mut ceo, &base, "xero", json!({})).await;
    let report = &ready["report"];
    let counts = &report["counts"];
    assert_eq!(report["organisation"], "Falcon (Xero)");
    assert_eq!(counts["skipped"], 2, "only posted statuses can enter the books");
    assert_eq!(
        (
            counts["invoices"]["count"].as_u64(),
            counts["bills"]["count"].as_u64(),
            counts["archived"].as_u64(),
            counts["after_cutover"].as_u64()
        ),
        (Some(2), Some(1), Some(1), Some(1)),
        "{report}"
    );
    assert_eq!(
        (counts["customers_new"].as_u64(), counts["items_new"].as_u64(), counts["accounts_new"].as_u64()),
        (Some(1), Some(1), Some(1))
    );
    let suggested =
        |id: &str| report["accounts"].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap()["suggested"].clone();
    assert_eq!(
        (suggested("a-ar"), suggested("a-vat"), suggested("a-rent"), suggested("a-dep")),
        (json!("1100"), json!("2100"), json!("6100"), json!("new"))
    );
    assert!(report["problems"].as_array().unwrap().is_empty(), "receivables and payables reconcile: {report}");
    // A dry run writes nothing.
    let dry = ceo
        .ok(
            "POST",
            &format!("{base}/migrate/{id}/import"),
            Some(json!({ "dry_run": true, "accounts": { "a-eq": "3000" } })),
        )
        .await;
    assert_eq!(
        dry["report"]["accounts"].as_array().unwrap().iter().find(|a| a["id"] == "a-eq").unwrap()["target"],
        "3000"
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len(), 0);
    // A changed mapping that breaks the source total neither stops the move nor makes up a prior payment: the invoice comes
    // over by its total, and is listed.
    let bad_tax = ceo
        .ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({"dry_run":true, "taxes":{"ZERO":"S"}})))
        .await;
    let moved = ceo
        .ok(
            "POST",
            &format!("{base}/migrate/{id}/import"),
            Some(json!({ "dry_run": true, "accounts": { "a-ar": "1010" } })),
        )
        .await;
    assert!(
        moved["report"]["problems"].as_array().unwrap().iter().any(|p| p["code"] == "control_account")
            && !moved["report"]["blocking"].as_array().unwrap().is_empty(),
        "receivables stay on 1100: {}",
        moved["report"]
    );
    // Receivables moved to a new account would be missed by the payments that clear 1100 too.
    let moved = ceo
        .ok(
            "POST",
            &format!("{base}/migrate/{id}/import"),
            Some(json!({ "dry_run": true, "accounts": { "a-ar": "new" } })),
        )
        .await;
    assert!(
        moved["report"]["problems"].as_array().unwrap().iter().any(|p| p["code"] == "control_account"),
        "{}",
        moved["report"]
    );
    // The opening journal is dated at the cut-over: not into closed books.
    let close = |until: Option<&str>| {
        sqlx::query("UPDATE companies SET books_closed_until = $2::date WHERE id = $1::uuid")
            .bind(cid.clone())
            .bind(until.map(str::to_string))
    };
    close(Some("2026-06-30")).execute(&db).await.unwrap();
    let (status, err) =
        ceo.call("POST", &format!("{base}/migrate/{id}/import"), Some(json!({ "accounts": { "a-eq": "3000" } }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    // The refused import released its lease before answering (B166): the import right after is not `busy`.
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM job_leases WHERE key = $1")
        .bind(format!("migrate:{cid}"))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(held, 0, "the refused import left its lease behind");
    close(None).execute(&db).await.unwrap();
    // Two imports at once: one lands, the other is refused.
    let path = format!("{base}/migrate/{id}/import");
    let body = json!({ "accounts": { "a-eq": "3000" } });
    let mut other = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &path, Some(body.clone())), other.call("POST", &path, Some(body)));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    let done = if a.0 == StatusCode::OK { a.1 } else { b.1 };
    assert_eq!(done["result"]["invoices"]["count"], 2);

    // The opening trial balance equals the source's.
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-06-30"), None).await;
    assert_eq!(tb_row(&tb, "1010"), (d("50000"), Decimal::ZERO), "{tb}");
    assert_eq!(tb_row(&tb, "1100"), (d("3150"), Decimal::ZERO));
    assert_eq!(tb_row(&tb, "2000"), (Decimal::ZERO, d("1050")));
    assert_eq!(tb_row(&tb, "2100"), (Decimal::ZERO, d("1000")));
    assert_eq!(tb_row(&tb, "3000"), (Decimal::ZERO, d("20000")));
    assert_eq!(tb_row(&tb, "4000"), (Decimal::ZERO, d("40000")));
    assert_eq!(tb_row(&tb, "6100"), (d("6000"), Decimal::ZERO));
    assert_eq!(tb["total_debit"], tb["total_credit"]);
    let deposit = tb["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "Security Deposit")
        .expect("a new account keeps the source's name");
    assert_eq!(deposit["debit"], "2900.00");

    // Open documents keep their numbers and exactly what is still due.
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    let inv = |n: &str| list.as_array().unwrap().iter().find(|i| i["number"] == n).cloned().unwrap_or_default();
    assert_eq!(
        (inv("INV-0001")["due"].as_str(), inv("INV-0002")["due"].as_str()),
        (Some("2100.00"), Some("1050.00")),
        "{list}"
    );
    assert_eq!(inv("INV-0003"), Value::Null, "settled documents go to the archive");
    assert_eq!(inv("INV-0004"), Value::Null, "nothing after the cut-over");
    assert_eq!(inv("INV-0005"), Value::Null, "awaiting approval");
    let second = inv("INV-0002")["id"].as_str().unwrap().to_string();
    let first = ceo.ok("GET", &format!("{base}/invoices/{}", inv("INV-0001")["id"].as_str().unwrap()), None).await;
    assert!(first["payments"].as_array().unwrap().is_empty(), "the imported discount must leave the sale unpaid");
    assert_eq!(first["totals"]["tax_inclusive"], "2100.00");
    let report = &bad_tax["report"];
    assert_eq!(report["blocking"], json!([]), "{report}");
    let listed = report["problems"].as_array().unwrap().iter().find(|p| p["code"] == "document_by_total").unwrap();
    assert_eq!((&listed["count"], &listed["numbers"]), (&json!(1), &json!(["INV-0001"])));
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{second}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("imported")));
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{second}/payments"),
            Some(json!({ "date": "2026-06-30", "amount": "100", "method": "30" })),
        )
        .await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("before_cutover")));
    let opening = ceo.ok("GET", &format!("{base}/invoices/{second}"), None).await["payments"][0]["id"].clone();
    let (status, err) =
        ceo.call("DELETE", &format!("{base}/invoices/{second}/payments/{}", opening.as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("opening_settlement")));
    // A payment after the cut-over posts; nothing else from the imported documents does.
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{second}/payments"),
        Some(json!({ "date": "2026-07-10", "amount": "1050", "method": "30" })),
    )
    .await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-07-31"), None).await;
    assert_eq!((tb_row(&tb, "1100"), tb_row(&tb, "1010")), ((d("2100"), Decimal::ZERO), (d("51050"), Decimal::ZERO)));
    assert_eq!(tb_row(&tb, "4000"), (Decimal::ZERO, d("40000")), "no second revenue from imported invoices");
    // The open bill is an unpaid expense outside VAT; the archive holds the settled invoice.
    let expenses = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let bill = expenses.as_array().unwrap().iter().find(|e| e["document_number"] == "B-77").expect("open bill");
    assert_eq!(
        (bill["net_amount"].as_str(), bill["vat_amount"].as_str(), bill["open_balance"].as_str()),
        (Some("1000.00"), Some("50.00"), Some("1050.00")),
        "Xero's TotalTax of 50 stays on the one amount"
    );
    assert_eq!(bill["imported_cutover"], "2026-06-30");
    let bill_id = bill["id"].as_str().unwrap().to_string();
    let due = (fiscenvo::invoices::today() + time::Duration::days(21)).to_string();
    assert_eq!(bill["due_date"], due);
    let forecast = ceo.ok("GET", &format!("{base}/ledger/reports/cash-forecast?months=3"), None).await;
    let payable = forecast["flows"].as_array().unwrap().iter().find(|f| f["id"] == bill_id).unwrap();
    assert_eq!((payable["source"].as_str(), payable["date"].as_str()), (Some("payable"), Some(due.as_str())));
    // Its payments are recorded after the cut-over only (the opening balance holds what was paid before).
    let early = json!({ "date": "2026-06-30", "amount": "1050" });
    let (status, err) = ceo.call("POST", &format!("{base}/expenses/{bill_id}/payments"), Some(early)).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("before_cutover")));
    let bank = format!("{base}/bank");
    let account = ceo.ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Current" }))).await;
    let statement = "Transaction Date;Description;Ref No.;Debit;Credit\n15/07/2026;OUTWARD TRANSFER;M1;1,050.00;\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", account["id"].as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "statement" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions"), None).await;
    let line = lines["items"][0]["id"].as_str().unwrap().to_string();
    ceo.ok(
        "POST",
        &format!("{bank}/transactions/{line}/match"),
        Some(json!({ "links": [{ "kind": "expense", "id": bill_id }] })),
    )
    .await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-07-31"), None).await;
    assert_eq!(tb_row(&tb, "2000"), (Decimal::ZERO, Decimal::ZERO), "the match paid the bill: {tb}");
    ceo.ok("POST", &format!("{bank}/transactions/{line}/reset"), None).await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-07-31"), None).await;
    assert_eq!(tb_row(&tb, "2000"), (Decimal::ZERO, d("1050")), "undoing the match unpays it");
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let box8 = vat["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "8").unwrap().clone();
    assert_eq!(box8["vat"], "0.00", "imported documents were reported by the previous app: {box8}");
    let archive = ceo.ok("GET", &format!("{base}/archive?q=inv-0003"), None).await;
    assert_eq!((archive[0]["number"].as_str(), archive[0]["source"].as_str()), (Some("INV-0003"), Some("xero")));

    let backup = ceo.ok("POST", &format!("{base}/export"), Some(json!({ "password": PW }))).await;
    let restored_into = company(&mut ceo, "Falcon Restored LLC").await;
    let restored = ceo
        .ok("POST", &format!("/api/companies/{restored_into}/import/backup"), Some(json!({ "backup": backup })))
        .await;
    assert_eq!(restored["created"]["invoices"], 0, "{restored}");
    assert_eq!(restored["created"]["expenses"], 0, "{restored}");
    let refused = restored["errors"].as_array().unwrap().iter();
    let refused = refused.filter(|e| e["fields"]["imported_cutover"] == "not_restorable").count();
    assert_eq!(refused, 3, "two invoices and the bill: {restored}");

    // Tokens are gone once done; a second run brings nothing twice.
    let s = ceo.ok("GET", &format!("{base}/migrate/{id}"), None).await;
    assert_eq!((s["status"].as_str(), s["connected"].as_bool()), (Some("done"), Some(false)));
    let (id2, again) = connect(&mut ceo, &base, "xero", json!({})).await;
    let c = &again["report"]["counts"];
    assert_eq!(
        (
            c["invoices"]["count"].as_u64(),
            c["customers_new"].as_u64(),
            c["journal_lines"].as_u64(),
            c["archived"].as_u64()
        ),
        (Some(0), Some(0), Some(0), Some(0)),
        "{c}"
    );
    assert!(c["already_imported"].as_u64().unwrap() >= 5);
    // The checks still compare the whole source: no false mismatch on a second pass.
    assert_eq!(again["report"]["problems"], json!([]), "{}", again["report"]);
    ceo.ok("POST", &format!("{base}/migrate/{id2}/import"), Some(json!({}))).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await.as_array().unwrap().len(), 2);
    assert_eq!(
        ceo.ok("GET", &format!("{base}/ledger/journals"), None).await.as_array().unwrap().len(),
        1,
        "one opening journal"
    );

    let cid = company(&mut ceo, "Falcon Blank LLC").await;
    let base = format!("/api/companies/{cid}");
    let (id, _) = connect(&mut ceo, &base, "xero", json!({ "cutover": "2026-06-29" })).await;
    let (status, err) = ceo.call("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cannot_import")), "{err}");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len(), 0);

    // ---- Zoho Books (today's balances only, so the cut-over is today) -------------------------------
    let cid = company(&mut ceo, "Falcon Zoho LLC").await;
    let base = format!("/api/companies/{cid}");
    let (status, err) =
        ceo.call("POST", &format!("{base}/migrate"), Some(json!({ "source": "zoho", "cutover": "2026-06-30" }))).await;
    assert_eq!((status, err["fields"]["cutover"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("must_be_today")));
    let today = fiscenvo::invoices::today().to_string();
    let (id, ready) = connect(&mut ceo, &base, "zoho", json!({ "zoho_dc": "eu", "cutover": today })).await;
    assert_eq!(ready["report"]["counts"]["invoices"]["count"], 1, "{}", ready["report"]);
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    assert_eq!(
        (list[0]["number"].as_str(), list[0]["total"].as_str(), list[0]["due"].as_str()),
        (Some("INV-000101"), Some("1050.00"), Some("525.00"))
    );
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={today}"), None).await;
    assert_eq!((tb_row(&tb, "1010"), tb_row(&tb, "1100")), ((d("9475"), Decimal::ZERO), (d("525"), Decimal::ZERO)));

    // ---- QuickBooks Online --------------------------------------------------------------------------
    let cid = company(&mut ceo, "Falcon QBO LLC").await;
    let base = format!("/api/companies/{cid}");
    let (id, ready) = connect(&mut ceo, &base, "qbo", json!({ "sandbox": true })).await;
    assert_eq!(ready["report"]["organisation"], "Falcon (QBO)");
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    assert_eq!((list[0]["number"].as_str(), list[0]["due"].as_str()), (Some("1001"), Some("105.00")), "{list}");
    let customers = ceo.ok("GET", &format!("{base}/customers"), None).await;
    assert_eq!(customers[0]["name"], "Amy's Bird Sanctuary LLC");

    // ---- Tally (XML upload) -------------------------------------------------------------------------
    let cid = company(&mut ceo, "Falcon Tally LLC").await;
    let base = format!("/api/companies/{cid}");
    let started =
        ceo.ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "tally", "cutover": "2026-06-30" }))).await;
    assert!(started["authorize_url"].is_null());
    let id = started["id"].as_str().unwrap();
    let (status, err) =
        ceo.call("POST", &format!("{base}/migrate/{id}/tally"), Some(json!({ "xml": "not xml" }))).await;
    assert_eq!((status, err["fields"]["xml"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let ready = ceo.ok("POST", &format!("{base}/migrate/{id}/tally"), Some(json!({ "xml": TALLY }))).await;
    let counts = &ready["report"]["counts"];
    assert_eq!(
        (counts["invoices"]["count"].as_u64(), counts["archived"].as_u64(), counts["items_new"].as_u64()),
        (Some(1), Some(1), Some(1)),
        "{}",
        ready["report"]
    );
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-06-30"), None).await;
    assert_eq!(
        (tb_row(&tb, "1010"), tb_row(&tb, "1100"), tb_row(&tb, "3000"), tb_row(&tb, "4000"), tb_row(&tb, "2100")),
        (
            (d("12100"), Decimal::ZERO),
            (d("1050"), Decimal::ZERO),
            (Decimal::ZERO, d("10000")),
            (Decimal::ZERO, d("3000")),
            (Decimal::ZERO, d("150"))
        ),
        "{tb}"
    );
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    assert_eq!((list[0]["number"].as_str(), list[0]["due"].as_str()), (Some("S-1"), Some("1050.00")));

    // ---- A balanced trial balance of exactly 100 lines -----------------------------------------------
    let cid = company(&mut ceo, "Falcon Hundred LLC").await;
    let base = format!("/api/companies/{cid}");
    let mut xml = String::from("<ENVELOPE><BODY><IMPORTDATA><REQUESTDATA>");
    let mut accounts = serde_json::Map::new();
    for i in 0..50 {
        for (name, parent, balance) in
            [(format!("Cash {i}"), "Bank Accounts", "-100.00"), (format!("Partner {i}"), "Capital Account", "100.00")]
        {
            xml += &format!(
                "<TALLYMESSAGE><LEDGER NAME=\"{name}\"><PARENT>{parent}</PARENT><OPENINGBALANCE>{balance}</OPENINGBALANCE></LEDGER></TALLYMESSAGE>"
            );
            accounts.insert(name, json!("new"));
        }
    }
    xml += "</REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>";
    let started =
        ceo.ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "tally", "cutover": "2026-06-30" }))).await;
    let id = started["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/migrate/{id}/tally"), Some(json!({ "xml": xml }))).await;
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({ "accounts": accounts }))).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/ledger/journals"), None).await.as_array().unwrap().len(), 2);
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-06-30"), None).await;
    assert_eq!((tb["total_debit"].as_str(), tb["total_credit"].as_str()), (Some("5000.00"), Some("5000.00")), "{tb}");

    // The opening alone fixes the day, even without any imported invoices or bills.
    let rows = json!([{"number":"X", "date":"2026-06-01", "contact":"Oasis", "open":"1000"}]);
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/opening-items/preview"),
            Some(json!({"cutover":"2026-07-01","kind":"invoices","vat":"none","rows":rows})),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cutover_fixed")), "{err}");
    // A different connector must not add another trial balance on that day either.
    let (other, preview) = connect(&mut ceo, &base, "xero", json!({})).await;
    assert!(!preview["report"]["blocking"].as_array().unwrap().is_empty());
    assert_eq!(
        ceo.call("POST", &format!("{base}/migrate/{other}/import"), Some(json!({}))).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/ledger/journals"), None).await.as_array().unwrap().len(), 2);
}

/// A company with this source app's data, read from `fake` changed by `answer` (a path and its query → another answer).
async fn moving(source: &str, answer: fn(&str, &str) -> Option<Value>) -> Option<(Browser, String, String, Value)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return None };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_url = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(move |uri: Uri| async move {
        match answer(uri.path(), &decode(uri.query().unwrap_or_default())) {
            Some(v) => axum::Json(v),
            None => fake(uri).await,
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg = test_config(url);
    let own = || Some(migrate::OAuthApp { client_id: "client".into(), client_secret: "secret".into() });
    cfg.migrate = migrate::MigrateConfig { zoho: own(), qbo: own(), xero: own(), test_base: Some(fake_url) };
    let app = app(AppState::new(db, cfg));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("lines-{}@falcon.ae", uuid::Uuid::new_v4()), PW).await;
    let base = format!("/api/companies/{}", company(&mut ceo, "Falcon Lines LLC").await);
    let options = match source {
        "zoho" => json!({ "zoho_dc": "eu", "cutover": fiscenvo::invoices::today().to_string() }),
        "tally" => {
            let started = json!({ "source": "tally", "cutover": "2026-06-30" });
            let started = ceo.ok("POST", &format!("{base}/migrate"), Some(started)).await;
            return Some((ceo, base, started["id"].as_str().unwrap().to_string(), Value::Null));
        }
        _ => json!({ "sandbox": true }),
    };
    let (id, ready) = connect(&mut ceo, &base, source, options).await;
    Some((ceo, base, id, ready["report"].clone()))
}

/// The total, the VAT and the lines (category, net) of an imported invoice.
async fn brought_over(b: &mut Browser, base: &str, number: &str) -> (String, String, Vec<(String, Decimal)>) {
    let list = b.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    let id = list.as_array().unwrap().iter().find(|i| i["number"] == number).expect(number)["id"].clone();
    let inv = b.ok("GET", &format!("{base}/invoices/{}", id.as_str().unwrap()), None).await;
    let t = |k: &str| inv["totals"][k].as_str().unwrap().to_string();
    let num = |v: &Value| v.as_str().unwrap().parse::<Decimal>().unwrap();
    let line = |l: &Value| {
        (l["tax_category"].as_str().unwrap().to_string(), (num(&l["quantity"]) * num(&l["unit_price"])).round_dp(2))
    };
    assert_eq!(inv["totals"]["due"], inv["totals"]["tax_inclusive"], "nothing was paid on {number}");
    (t("tax_inclusive"), t("tax_total"), inv["lines"].as_array().unwrap().iter().map(line).collect())
}

/// Ordinary invoices of a UAE company in Tally: rounded down by 0.29, less a discount, with government fees that bear no VAT,
/// with VAT rounded item by item (0.51 on each 10.10: 1.02 where 5% of 20.20 is 1.01) and at a price with many decimals.
/// Each comes over with its total. Accounts only named "receivable" or "payable" stay what they are.
#[tokio::test]
async fn an_invoices_roundings_discounts_and_fees_never_stop_a_move() {
    let Some((mut ceo, base, id, _)) = moving("tally", |_, _| None).await else { return };
    let ledger = |name: &str, group: &str, opening: &str| {
        format!("<LEDGER NAME=\"{name}\"><PARENT>{group}</PARENT><OPENINGBALANCE>{opening}</OPENINGBALANCE></LEDGER>")
    };
    let entry = |name: &str, amount: &str, bill: &str| {
        format!(
            "<ALLLEDGERENTRIES.LIST><LEDGERNAME>{name}</LEDGERNAME><AMOUNT>{amount}</AMOUNT>{bill}</ALLLEDGERENTRIES.LIST>"
        )
    };
    let sale = |number: &str, total: &str, entries: &[(&str, &str)], goods: &[(&str, &str, &str)]| {
        let bill = format!(
            "<BILLALLOCATIONS.LIST><NAME>{number}</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>-{total}</AMOUNT></BILLALLOCATIONS.LIST>"
        );
        let party = entry("Oasis", &format!("-{total}"), &bill);
        let entries: String = entries.iter().map(|(name, amount)| entry(name, amount, "")).collect();
        let goods: String = goods.iter().map(|(name, quantity, amount)| format!(
            "<ALLINVENTORYENTRIES.LIST><STOCKITEMNAME>{name}</STOCKITEMNAME><ACTUALQTY>{quantity} Nos</ACTUALQTY><AMOUNT>{amount}</AMOUNT></ALLINVENTORYENTRIES.LIST>"
        )).collect();
        format!(
            "<VOUCHER VCHTYPE=\"Sales\"><DATE>20260610</DATE><VOUCHERNUMBER>{number}</VOUCHERNUMBER><PARTYLEDGERNAME>Oasis</PARTYLEDGERNAME>{party}{entries}{goods}</VOUCHER>"
        )
    };
    let xml = [
        ledger("Bank", "Bank Accounts", "-10000.00"),
        ledger("Capital", "Capital Account", "10000.00"),
        ledger("VAT Receivable", "Current Assets", "-5000.00"),
        ledger("Retention receivable", "Current Assets", "-35000.00"),
        ledger("Loan payable to director", "Current Liabilities", "40000.00"),
        ledger("Oasis", "Sundry Debtors", "0"),
        ledger("Sales", "Sales Accounts", "0"),
        ledger("Government fees", "Indirect Incomes", "0"),
        ledger("Discount allowed", "Indirect Expenses", "0"),
        ledger("Round off", "Indirect Expenses", "0"),
        ledger("Output VAT 5%", "Duties &amp; Taxes", "0"),
        sale("B1", "1296.00", &[("Sales", "1234.56"), ("Output VAT 5%", "61.73"), ("Round off", "-0.29")], &[]),
        sale("C1", "945.00", &[("Sales", "1000.00"), ("Discount allowed", "-100.00"), ("Output VAT 5%", "45.00")], &[]),
        sale("D1", "1550.00", &[("Sales", "1000.00"), ("Government fees", "500.00"), ("Output VAT 5%", "50.00")], &[]),
        sale(
            "E1",
            "21.22",
            &[("Sales", "20.20"), ("Output VAT 5%", "1.02")],
            &[("Pen", "1", "10.10"), ("Pad", "1", "10.10")],
        ),
        sale("F1", "1050.00", &[("Sales", "1000.00"), ("Output VAT 5%", "50.00")], &[("Screw", "1200", "1000.00")]),
    ];
    let xml = format!("<ENVELOPE>{}</ENVELOPE>", xml.concat());
    let ready = ceo.ok("POST", &format!("{base}/migrate/{id}/tally"), Some(json!({ "xml": xml }))).await;
    let report = &ready["report"];
    assert_eq!(report["blocking"], json!([]), "{report}");
    let suggested = |name: &str| {
        let rows = report["accounts"].as_array().unwrap();
        rows.iter().find(|a| a["name"] == name).unwrap()["suggested"].as_str().unwrap().to_string()
    };
    assert_eq!(
        ["VAT Receivable", "Retention receivable", "Loan payable to director", "Sundry Debtors"].map(suggested),
        ["1300", "1105", "new", "1100"]
    );
    let problems = json!([{ "code": "document_by_total", "count": 1, "numbers": ["E1 (VAT 1.02 / 1.01)"] }]);
    assert_eq!(report["problems"], problems, "only the VAT rounded item by item is looked at");
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let s = |net: &str| ("S".to_string(), d(net));
    let o = |net: &str| ("O".to_string(), d(net));
    for (number, total, vat, lines) in [
        ("B1", "1296.00", "61.73", vec![s("1234.56"), o("-0.29")]),
        ("C1", "945.00", "45.00", vec![s("1000"), s("-100")]),
        ("D1", "1550.00", "50.00", vec![s("1000"), o("500")]),
        // The VAT of a tax category is 5% of its net: a fil of the 1.02 stays in the total.
        ("E1", "21.22", "1.01", vec![s("20.21")]),
        ("F1", "1050.00", "50.00", vec![s("1000")]),
    ] {
        let got = brought_over(&mut ceo, &base, number).await;
        assert_eq!(got, (total.to_string(), vat.to_string(), lines), "{number}");
    }
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-06-30"), None).await;
    // 1,296 + 945 + 1,550 + 21.22 + 1,050 owed by customers, and nothing else among it.
    assert_eq!(tb_row(&tb, "1100"), (d("4862.22"), Decimal::ZERO), "{tb}");
    assert_eq!((tb_row(&tb, "1300"), tb_row(&tb, "1105")), ((d("5000"), Decimal::ZERO), (d("35000"), Decimal::ZERO)));
    assert_eq!(tb_row(&tb, "2000"), (Decimal::ZERO, Decimal::ZERO));
    let loan = tb["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Loan payable to director").unwrap();
    assert_eq!(loan["credit"], "40000.00");
}

/// Zoho: 10% off the line of 1,000, and 100 off a whole invoice of 1,000 with 50 of shipping and an adjustment of -0.50. An
/// invoice open for more than its total is the one thing that stops the move.
#[tokio::test]
async fn zohos_discounts_shipping_and_adjustments_are_read() {
    fn answer(path: &str, _: &str) -> Option<Value> {
        let row = |id: &str, total: &str, balance: &str| {
            json!({ "invoice_id": id, "invoice_number": id, "date": "2026-05-01", "customer_id": "zc1", "customer_name": "Falcon Client",
                    "currency_code": "AED", "total": total, "balance": balance, "status": "sent" })
        };
        let line = |discount: &str, net: &str| {
            json!([{ "name": "Design", "quantity": 1, "rate": 1000, "discount": discount, "item_total": net, "tax_percentage": 5,
                     "tax_name": "VAT" }])
        };
        Some(match path.strip_prefix("/zoho-api/books/v3/invoices")? {
            "" => {
                json!({ "invoices": [row("z1", "945", "945"), row("z2", "997", "997"), row("z3", "100", "105")], "page_context": {} })
            }
            "/z1" => {
                json!({ "invoice": { "discount_type": "item_level", "discount": 100, "tax_total": 45, "line_items": line("10%", "900") } })
            }
            "/z2" => {
                json!({ "invoice": { "discount_type": "entity_level", "discount": 100, "is_discount_before_tax": true, "tax_total": 47.5,
                "shipping_charge": 50, "shipping_charge_tax_percentage": 5, "shipping_charge_tax_name": "VAT", "adjustment": -0.5,
                "line_items": line("", "1000") } })
            }
            _ => json!({ "invoice": { "line_items": [] } }),
        })
    }
    let Some((mut ceo, base, id, report)) = moving("zoho", answer).await else { return };
    let blocking = report["blocking"].as_array().unwrap();
    assert!(blocking.len() == 1 && blocking[0].as_str().unwrap().contains("z3"), "{report}");
    assert_eq!(ceo.call("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await.0, StatusCode::CONFLICT);

    fn mended(path: &str, query: &str) -> Option<Value> {
        let mut v = answer(path, query)?;
        if let Some(list) = v["invoices"].as_array_mut() {
            list.pop();
        }
        Some(v)
    }
    let Some((mut ceo, base, id, report)) = moving("zoho", mended).await else { return };
    let listed = report["problems"].as_array().unwrap().iter().any(|p| p["code"] == "document_by_total");
    assert!(!listed, "the lines give both totals: {report}");
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let s = |net: &str| ("S".to_string(), d(net));
    let got = brought_over(&mut ceo, &base, "z1").await;
    assert_eq!(got, ("945.00".into(), "45.00".into(), vec![s("900")]));
    // 5% of 1,000 - 100 + 50 is 47.50.
    let got = brought_over(&mut ceo, &base, "z2").await;
    assert_eq!(got, ("997.00".into(), "47.50".into(), vec![s("1000"), s("-100"), s("50"), ("O".into(), d("-0.5"))]));
}

/// Xero, 20 lines of 1,000.10 with 50.01 of VAT each (50.005): 21,002.20 with 1,000.20, where 5% of 20,002 is 1,000.10. No
/// net of ours gives 1,000.20 in that total, so the invoice takes the nearest, 1,000.10, and is listed with both. A bill
/// keeps the VAT its supplier charged.
#[tokio::test]
async fn vat_rounded_on_many_lines_is_not_lost() {
    fn answer(path: &str, query: &str) -> Option<Value> {
        if path != "/xero-api/Invoices" || !query.split('&').any(|kv| kv == "page=1") {
            return None;
        }
        let line = json!({ "Description": "Work", "Quantity": 1, "UnitAmount": 1000.10, "LineAmount": 1000.10, "TaxAmount": 50.01, "TaxType": "OUTPUT" });
        let doc = |id: &str, kind: &str, contact: &str| {
            json!({ "InvoiceID": id, "InvoiceNumber": id, "Type": kind, "Contact": { "ContactID": contact, "Name": "x" },
                "DateString": "2026-06-10T00:00:00", "DueDateString": "2026-07-31T00:00:00", "CurrencyCode": "AED",
                "Total": 21002.20, "TotalTax": 1000.20, "AmountDue": 21002.20, "Status": "AUTHORISED",
                "LineAmountTypes": "Exclusive", "LineItems": vec![line.clone(); 20] })
        };
        Some(json!({ "Invoices": [doc("T20", "ACCREC", "c-oasis"), doc("B20", "ACCPAY", "c-gulf")] }))
    }
    let Some((mut ceo, base, id, report)) = moving("xero", answer).await else { return };
    let listed = report["problems"].as_array().unwrap().iter().find(|p| p["code"] == "document_by_total");
    let numbers = listed.map(|p| &p["numbers"]);
    assert_eq!(numbers, Some(&json!(["T20 (VAT 1000.20 / 1000.10)"])), "{report}");
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({ "accounts": { "a-eq": "3000" } }))).await;
    let got = brought_over(&mut ceo, &base, "T20").await;
    // 20,002.09 + 1,000.10 + 0.01
    let lines = vec![("S".to_string(), d("20002.09")), ("O".to_string(), d("0.01"))];
    assert_eq!(got, ("21002.20".into(), "1000.10".into(), lines));
    let bills = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let bill = bills.as_array().unwrap().iter().find(|e| e["document_number"] == "B20").expect("open bill");
    let figures = [&bill["net_amount"], &bill["vat_amount"], &bill["open_balance"]].map(|v| v.as_str().unwrap());
    assert_eq!(figures, ["20002.00", "1000.20", "21002.20"]);
}

/// Zoho states no VAT for the invoice, but its line of 1,000 at 5% gives the total of 1,050. With the label mapped to zero
/// rated the invoice comes over by its total and keeps the 50; 525 is still due, with 25 of it.
#[tokio::test]
async fn the_vat_of_the_lines_stands_in_for_one_the_source_leaves_out() {
    let Some((mut ceo, base, id, _)) = moving("zoho", |_, _| None).await else { return };
    let import = format!("{base}/migrate/{id}/import");
    let taxes = json!({ "VAT": "Z" });
    let done = ceo.ok("POST", &import, Some(json!({ "dry_run": true, "taxes": taxes }))).await;
    let listed = done["report"]["problems"].as_array().unwrap().iter().find(|p| p["code"] == "document_by_total");
    assert_eq!(listed.map(|p| &p["numbers"]), Some(&json!(["INV-000101"])), "{done}");
    ceo.ok("POST", &import, Some(json!({ "taxes": taxes }))).await;
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", list[0]["id"].as_str().unwrap()), None).await;
    let totals = ["tax_inclusive", "tax_total", "due"].map(|k| inv["totals"][k].as_str().unwrap());
    assert_eq!(totals, ["1050.00", "50.00", "525.00"], "{inv}");
}

/// The same invoice at a price with VAT: its line of 1,050 is the total and holds 50, of which 25 is in the 525 due.
#[tokio::test]
async fn a_price_with_vat_holds_it_when_the_source_does_not_say_how_much() {
    fn answer(path: &str, _: &str) -> Option<Value> {
        (path == "/zoho-api/books/v3/invoices/zi1").then(|| {
            json!({ "invoice": { "is_inclusive_tax": true, "line_items": [
                { "name": "Design", "quantity": 1, "rate": 1050, "item_total": 1050, "tax_percentage": 5, "tax_name": "VAT" }] } })
        })
    }
    let Some((mut ceo, base, id, _)) = moving("zoho", answer).await else { return };
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", list[0]["id"].as_str().unwrap()), None).await;
    let totals = ["tax_exclusive", "tax_total", "due"].map(|k| inv["totals"][k].as_str().unwrap());
    assert_eq!(totals, ["1000.00", "50.00", "525.00"], "{inv}");
}

/// QuickBooks: a discount line is deducted, and each line has the rate of its own tax code.
#[tokio::test]
async fn quickbooks_discounts_and_tax_codes_are_read() {
    fn answer(path: &str, query: &str) -> Option<Value> {
        if path != "/qbo-api/v3/company/123/query" {
            return None;
        }
        let sold = |amount: i64, code: &str| {
            json!({ "Amount": amount, "Description": "Work", "DetailType": "SalesItemLineDetail",
                    "SalesItemLineDetail": { "Qty": 1, "TaxCodeRef": { "value": code } } })
        };
        let off = json!({ "Amount": 100, "DetailType": "DiscountLineDetail", "DiscountLineDetail": { "PercentBased": false } });
        let invoice = |id: &str, total: i64, tax: i64, lines: Value| {
            json!({ "Id": id, "DocNumber": id, "TxnDate": "2026-04-20", "CustomerRef": { "value": "7", "name": "Amy" },
                    "CurrencyRef": { "value": "AED" }, "TotalAmt": total, "Balance": total, "TxnTaxDetail": { "TotalTax": tax },
                    "GlobalTaxCalculation": "TaxExcluded", "Line": lines })
        };
        let code = |id: &str, name: &str, rate: &str| json!({ "Id": id, "Name": name, "SalesTaxRateList": { "TaxRateDetail": [{ "TaxRateRef": { "value": rate } }] } });
        let (entity, rows) = match query.split("FROM ").nth(1)?.split_whitespace().next()? {
            "TaxRate" => ("TaxRate", json!([{ "Id": "1", "RateValue": 5 }, { "Id": "2", "RateValue": 0 }])),
            "TaxCode" => ("TaxCode", json!([code("20", "5% Standard", "1"), code("21", "Zero rated", "2")])),
            "Invoice" => (
                "Invoice",
                json!([
                    invoice("q1", 945, 45, json!([sold(1000, "20"), off])),
                    invoice("q2", 1550, 50, json!([sold(1000, "20"), sold(500, "21")])),
                    // Its codes are not in the lists: 50 is 5% of 1,000 alone.
                    invoice("q3", 1550, 50, json!([sold(1000, "98"), sold(500, "99")]))
                ]),
            ),
            _ => return None,
        };
        Some(json!({ "QueryResponse": { entity: rows } }))
    }
    let Some((mut ceo, base, id, report)) = moving("qbo", answer).await else { return };
    assert_eq!(report["blocking"], json!([]), "{report}");
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let s = |net: &str| ("S".to_string(), d(net));
    let got = brought_over(&mut ceo, &base, "q1").await;
    assert_eq!(got, ("945.00".into(), "45.00".into(), vec![s("1000"), s("-100")]));
    let got = brought_over(&mut ceo, &base, "q2").await;
    assert_eq!(got, ("1550.00".into(), "50.00".into(), vec![s("1000"), ("Z".into(), d("500"))]));
    let got = brought_over(&mut ceo, &base, "q3").await;
    assert_eq!(got, ("1550.00".into(), "50.00".into(), vec![s("1000"), ("O".into(), d("500"))]));
}

/// Two members of a VAT group with one TRN, here with a TIN each: 100 of Oasis's and 200 of Palm's stay apart in a move. A
/// party that is neither stops it until a person says which it is.
#[tokio::test]
async fn a_move_keeps_the_members_of_a_vat_group_apart() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("members-{run}@migrate.ae"), PW).await;
    let base = format!("/api/companies/{}", company(&mut ceo, "Falcon Members LLC").await);
    let mut ids = Vec::new();
    for (name, tin) in [("Oasis", "1111111111"), ("Palm", "1222222222")] {
        let member = json!({ "kind": "business", "name": name, "legal_name": format!("{name} LLC"),
            "trn": "100765432100003", "tin": tin,
            "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
        ids.push(ceo.ok("POST", &format!("{base}/customers"), Some(member)).await["id"].clone());
    }
    let party = |name: &str, number: &str, amount: &str| {
        format!(
            r#"<TALLYMESSAGE><LEDGER NAME="{name}"><PARENT>Sundry Debtors</PARENT><VATTINNUMBER>100765432100003</VATTINNUMBER></LEDGER></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Sales"><DATE>20260310</DATE><VOUCHERNUMBER>{number}</VOUCHERNUMBER><PARTYLEDGERNAME>{name}</PARTYLEDGERNAME>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>{name}</LEDGERNAME><AMOUNT>-{amount}</AMOUNT><BILLALLOCATIONS.LIST><NAME>{number}</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>-{amount}</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>{amount}</AMOUNT></ALLLEDGERENTRIES.LIST></VOUCHER></TALLYMESSAGE>"#
        )
    };
    let export = |second: &str| {
        format!(
            r#"<ENVELOPE><BODY><IMPORTDATA><REQUESTDATA><TALLYMESSAGE><LEDGER NAME="Sales"><PARENT>Sales Accounts</PARENT></LEDGER></TALLYMESSAGE>{}{}</REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>"#,
            party("Oasis", "T-1", "100.00"),
            party(second, "T-2", "200.00")
        )
    };
    let body = json!({ "source": "tally", "cutover": "2026-06-30" });
    let id = ceo.ok("POST", &format!("{base}/migrate"), Some(body)).await["id"].as_str().unwrap().to_string();
    let read = format!("{base}/migrate/{id}/tally");
    let unknown = ceo.ok("POST", &read, Some(json!({ "xml": export("Dana") }))).await;
    let blocking = unknown["report"]["blocking"].to_string();
    assert!(blocking.contains("Several customers here fit Dana"), "{unknown}");
    ceo.ok("POST", &read, Some(json!({ "xml": export("Palm") }))).await;
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let list = ceo.ok("GET", &format!("{base}/invoices?kind=invoice"), None).await;
    for (number, customer, due) in [("T-1", &ids[0], "100.00"), ("T-2", &ids[1], "200.00")] {
        let inv = list.as_array().unwrap().iter().find(|i| i["number"] == number).unwrap();
        assert_eq!((&inv["customer_id"], inv["due"].as_str()), (customer, Some(due)), "{number}");
    }
}

/// Moves from Tally on 31 August 2026 with quarters from January: in July the old app sold 100,000 + 5,000 VAT, paid,
/// and bought 4,000 + 200; here 2,000 + 100 follow in September. The one return of July to September asks for the old
/// app's figures, and declares 5,100 of output VAT less 200.
#[tokio::test]
async fn the_return_of_the_quarter_of_a_move_takes_the_previous_apps_figures() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db.clone(), test_config(url))));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("quarter-{run}@migrate.ae"), PW).await;
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let july = TALLY.replace(
        "</REQUESTDATA>",
        r#"<TALLYMESSAGE><VOUCHER VCHTYPE="Sales"><DATE>20260710</DATE><VOUCHERNUMBER>S-4</VOUCHERNUMBER><PARTYLEDGERNAME>Desert Rose Trading</PARTYLEDGERNAME>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Desert Rose Trading</LEDGERNAME><AMOUNT>-105000.00</AMOUNT><BILLALLOCATIONS.LIST><NAME>S-4</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>-105000.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>100000.00</AMOUNT></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Output VAT 5%</LEDGERNAME><AMOUNT>5000.00</AMOUNT></ALLLEDGERENTRIES.LIST>
</VOUCHER></TALLYMESSAGE>
<TALLYMESSAGE><VOUCHER VCHTYPE="Receipt"><DATE>20260720</DATE><VOUCHERNUMBER>R-2</VOUCHERNUMBER><PARTYLEDGERNAME>Desert Rose Trading</PARTYLEDGERNAME>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Desert Rose Trading</LEDGERNAME><AMOUNT>105000.00</AMOUNT><BILLALLOCATIONS.LIST><NAME>S-4</NAME><BILLTYPE>Agst Ref</BILLTYPE><AMOUNT>105000.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Gulf Trust Bank</LEDGERNAME><AMOUNT>-105000.00</AMOUNT></ALLLEDGERENTRIES.LIST>
</VOUCHER></TALLYMESSAGE></REQUESTDATA>"#,
    );
    let moved = async |ceo: &mut Browser, name: &str, cutover: &str, xml: &str| {
        let cid = company(ceo, name).await;
        let base = format!("/api/companies/{cid}");
        ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar.clone())).await;
        let body = json!({ "source": "tally", "cutover": cutover });
        let id = ceo.ok("POST", &format!("{base}/migrate"), Some(body)).await["id"].as_str().unwrap().to_string();
        ceo.ok("POST", &format!("{base}/migrate/{id}/tally"), Some(json!({ "xml": xml }))).await;
        ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
        (cid, base)
    };
    let boxed = |r: &Value, id: &str| {
        let row = r["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == id).unwrap().clone();
        [&row["amount"], &row["vat"]].map(|v| v.as_str().unwrap_or_default().to_string())
    };
    let severity = |r: &Value, code: &str| {
        let found = r["checks"].as_array().unwrap().iter().find(|c| c["code"] == code);
        found.map(|c| c["severity"].as_str().unwrap().to_string())
    };
    let (cid, base) = moved(&mut ceo, "Falcon Quarter LLC", "2026-08-31", &july).await;
    let buyer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                        "address": { "street": "SZR 2", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let buyer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await["id"].clone();
    let sale = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-09-10", "currency": "AED", "payment_means": "10",
        "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62",
        "unit_price": "2000", "tax_category": "S" }] });
    let sale = ceo.ok("POST", &format!("{base}/invoices"), Some(sale)).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;

    let q3 = format!("{base}/filings/vat/2026-07-01");
    let r = ceo.ok("GET", &q3, None).await;
    assert_eq!(boxed(&r, "1b"), ["2000.00", "100.00"]);
    assert_eq!(severity(&r, "previous_app_figures_missing").as_deref(), Some("error"), "{}", r["checks"]);
    assert_eq!(r["previous_app_days"], json!([{ "company": cid, "from": "2026-07-01", "to": "2026-08-31" }]));
    // The opening entry: 5,000 of this quarter and the 150 of March, in a column of their own. Not timing.
    let out = r["vat_accounts"]["output"].clone();
    assert_eq!(
        ["books", "return", "timing", "previous_app", "opening", "unexplained"].map(|k| &out[k]),
        ["100.00", "100.00", "0.00", "0.00", "5150.00", "0.00"],
        "{out}"
    );
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q3}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (status, err) = ceo.call("POST", &format!("{q3}/approve"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("previous_app_required")), "{err}");
    let enter = |company: &str, boxes: Value| json!({ "adjustments": {}, "previous_app": { company: boxes } });
    let other = uuid::Uuid::now_v7().to_string();
    for (company, boxes, field, code) in [
        (cid.as_str(), json!({ "2": { "amount": "-10", "vat": "0" } }), "2", "invalid"),
        (cid.as_str(), json!({ "4": { "amount": "10", "vat": "1" } }), "4.vat", "out_of_range"),
        (cid.as_str(), json!({ "1b": { "amount": "10", "vat": "0.001" } }), "1b.vat", "invalid_decimal"),
        (other.as_str(), json!({}), "", "invalid"),
    ] {
        let (status, err) = ceo.call("PUT", &q3, Some(enter(company, boxes))).await;
        let field = format!("previous_app.{company}.{field}");
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        assert_eq!(err["fields"][field.trim_end_matches('.')], code, "{err}");
    }
    // Confirmed as none, the check is answered; then the figures of its VAT report.
    let r = ceo.ok("PUT", &q3, Some(enter(&cid, json!({})))).await;
    assert_eq!((severity(&r, "previous_app_figures_missing"), boxed(&r, "1b")[0].as_str()), (None, "2000.00"));
    let figures = json!({ "1b": { "amount": "100000", "vat": "5000" }, "9": { "amount": "4000", "vat": "200" } });
    let r = ceo.ok("PUT", &q3, Some(enter(&cid, figures))).await;
    assert_eq!(boxed(&r, "1b"), ["102000.00", "5100.00"]);
    assert_eq!(boxed(&r, "9"), ["4000.00", "200.00"]);
    assert_eq!(r["vat"]["payable"], "4900.00");
    let (out, inp) = (&r["vat_accounts"]["output"], &r["vat_accounts"]["input"]);
    assert_eq!(
        ["books", "return", "timing", "previous_app", "opening", "unexplained"].map(|k| &out[k]),
        ["100.00", "5100.00", "0.00", "5000.00", "5150.00", "0.00"],
        "the 150 brought over beyond the figures are March's, filed from the old app: {out}"
    );
    assert_eq!([&inp["books"], &inp["return"], &inp["previous_app"]], ["0.00", "200.00", "200.00"], "{inp}");
    // Saved without them, they stay.
    let r = ceo.ok("PUT", &q3, Some(json!({ "adjustments": {}, "notes": "Checked" }))).await;
    assert_eq!(boxed(&r, "1b"), ["102000.00", "5100.00"]);
    // Named in the files, and in the audit file's summary only: no row of the file is made up for them.
    let csv = ceo.ok("GET", &format!("{q3}/export?format=csv"), None).await;
    let csv = csv.as_str().unwrap();
    let row = "\"previous_1b\",\"Included in box 1b, from the previous app, 2026-07-01 to 2026-08-31: Standard rated supplies in Dubai\",\"100000.00\",\"5000.00\"";
    assert!(csv.contains(row), "{csv}");
    let faf = ceo.ok("GET", &format!("{base}/faf?from=2026-07-01&to=2026-09-30"), None).await;
    let s = &faf["summary"];
    assert_eq!(
        (&s["ok"], &s["supplies"]["reported_vat"], &s["supplies"]["return_vat"]),
        (&json!(true), &json!("100.00"), &json!("5100.00")),
        "{s}"
    );
    assert_eq!([&s["previous_app"]["supplies_vat"], &s["previous_app"]["recoverable_vat"]], ["5000.00", "200.00"]);
    assert!(s["warnings"].as_array().unwrap().contains(&json!("previous_app_not_in_faf")), "{s}");

    ceo.ok("POST", &format!("{q3}/approve"), None).await;
    let filed = json!({ "reference": "FTA-Q3", "filed_at": "2026-10-20" });
    let r = ceo.ok("POST", &format!("{q3}/mark-filed"), Some(filed)).await;
    assert_eq!((r["status"].as_str(), r["vat"]["payable"].as_str()), (Some("filed"), Some("4900.00")));
    let account = ceo.ok("GET", &format!("{base}/tax-account"), None).await;
    assert_eq!(account["obligations"][0]["assessed"], "4900.00", "{account}");

    // Moved on the last day of a quarter: the old app filed it, and nothing is asked.
    let (_, base) = moved(&mut ceo, "Falcon Quarter End LLC", "2026-06-30", TALLY).await;
    let r = ceo.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!((severity(&r, "previous_app_figures_missing"), &r["previous_app_days"]), (None, &json!([])));
    let out = &r["vat_accounts"]["output"];
    assert_eq!([&out["previous_app"], &out["timing"], &out["opening"]], ["0.00", "0.00", "150.00"], "{out}");

    // An opening journal typed by hand is a cut-over too, until something of the company's own comes before it.
    let cid = company(&mut ceo, "Falcon By Hand LLC").await;
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar.clone())).await;
    let journal = |date: &str, lines: Value| json!({ "date": date, "memo": "Opening balances", "lines": lines });
    let capital = json!([{ "account": "1010", "debit": "500" }, { "account": "3000", "credit": "500" }]);
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-07-05", capital))).await;
    let q3 = format!("{base}/filings/vat/2026-07-01");
    assert_eq!(ceo.ok("GET", &q3, None).await["previous_app_days"], json!([]), "capital paid in is no move");
    let opening = json!([{ "account": "1100", "debit": "1000" }, { "account": "3000", "credit": "1000" }]);
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-08-15", opening))).await;
    let days = json!([{ "company": cid, "from": "2026-07-01", "to": "2026-08-15" }]);
    assert_eq!(ceo.ok("GET", &q3, None).await["previous_app_days"], days);
    let bought = json!({ "date": "2026-07-20", "supplier_name": "Stationers", "supplier_trn": "100222333400003", "supplier_country": "AE",
        "description": "Paper", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard",
        "recoverable_percent": "100" });
    let bought = ceo.ok("POST", &format!("{base}/expenses"), Some(bought)).await["id"].as_str().unwrap().to_string();
    let r = ceo.ok("GET", &q3, None).await;
    assert_eq!((&r["previous_app_days"], severity(&r, "previous_app_figures_missing")), (&json!([]), None));

    // A return filed without them keeps its figures and warns.
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q3}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{q3}/approve"), None).await;
    ceo.ok("POST", &format!("{q3}/mark-filed"), Some(json!({ "reference": "FTA-H", "filed_at": "2026-10-20" }))).await;
    sqlx::query("UPDATE expenses SET imported_cutover = '2026-08-15' WHERE id = $1::uuid")
        .bind(&bought)
        .execute(&db)
        .await
        .unwrap();
    let r = ceo.ok("GET", &q3, None).await;
    assert_eq!((boxed(&r, "9")[1].as_str(), r["vat"]["payable"].as_str()), ("5.00", Some("-5.00")));
    assert_eq!(severity(&r, "previous_app_figures_missing"), None);
    assert_eq!(severity(&r, "previous_app_figures_unreported").as_deref(), Some("warning"), "{}", r["checks"]);
}

/// An account added while an import waits to write the chart: the code the import planned is taken, so the import is
/// refused instead of giving the code twice; run again, it takes the next free code.
#[tokio::test]
async fn an_import_never_gives_a_code_twice() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("codes-{run}@migrate.ae"), PW).await;
    let cid = company(&mut ceo, "Falcon Codes LLC").await;
    let base = format!("/api/companies/{cid}");
    let xml = "<ENVELOPE><BODY><IMPORTDATA><REQUESTDATA>\
        <TALLYMESSAGE><LEDGER NAME=\"Petty cash box\"><PARENT>Bank Accounts</PARENT><OPENINGBALANCE>-100.00</OPENINGBALANCE></LEDGER></TALLYMESSAGE>\
        <TALLYMESSAGE><LEDGER NAME=\"Partner\"><PARENT>Capital Account</PARENT><OPENINGBALANCE>100.00</OPENINGBALANCE></LEDGER></TALLYMESSAGE>\
        </REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>";
    let started =
        ceo.ok("POST", &format!("{base}/migrate"), Some(json!({ "source": "tally", "cutover": "2026-06-30" }))).await;
    let id = started["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/migrate/{id}/tally"), Some(json!({ "xml": xml }))).await;
    let mapping = json!({ "accounts": { "Petty cash box": "new", "Partner": "new" } });

    // Both wait for the chart: the account first, then the import, which planned 1600 before it waited.
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("bank_accounts:{cid}"))
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut a, accounts) = (ceo.clone(), format!("{base}/ledger/accounts"));
    let added = tokio::spawn(async move {
        a.call("POST", &accounts, Some(json!({ "code": "1600", "name": "Deposits", "type": "asset" }))).await.0
    });
    common::wait_blocked(&db, 1, "pg_advisory_xact_lock").await;
    let (mut b, import, body) = (ceo.clone(), format!("{base}/migrate/{id}/import"), mapping.clone());
    let imported = tokio::spawn(async move { b.call("POST", &import, Some(body)).await });
    common::wait_blocked(&db, 2, "pg_advisory_xact_lock").await;
    hold.commit().await.unwrap();
    let (added, (status, err)) = (added.await.unwrap(), imported.await.unwrap());
    if added == StatusCode::CREATED {
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("chart_changed")), "{err}");
        ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(mapping)).await;
    } else {
        assert_eq!((added, status), (StatusCode::UNPROCESSABLE_ENTITY, StatusCode::OK), "{err}");
    }
    let chart = ceo.ok("GET", &format!("{base}/ledger/accounts"), None).await;
    let mut codes: Vec<&str> =
        chart.as_array().unwrap().iter().filter(|a| a["custom"] == true).filter_map(|a| a["code"].as_str()).collect();
    codes.sort();
    let all = codes.len();
    codes.dedup();
    assert_eq!((codes.len(), all), (all, 2 + usize::from(added == StatusCode::CREATED)), "{chart}");
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-06-30"), None).await;
    let petty = if added == StatusCode::CREATED { "1601" } else { "1600" };
    assert_eq!((tb_row(&tb, petty), tb_row(&tb, "3300")), ((d("100"), Decimal::ZERO), (Decimal::ZERO, d("100"))));
}

/// A search of the archive reaches every document: here the oldest of 5,001, all newer ones not matching.
#[tokio::test]
async fn the_archive_search_reaches_the_oldest_document() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("archive-{}@falcon.ae", uuid::Uuid::new_v4()), PW).await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
                          "legal_id_authority": "DET", "vat_registered": false,
                          "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let cid: uuid::Uuid = made["company"]["id"].as_str().unwrap().parse().unwrap();
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    use fiscenvo::{company, crypto};
    let raw = crypto::parse_recovery_key(made["recovery_key"].as_str().unwrap()).unwrap();
    let dek =
        crypto::open_sealed_key(&crypto::recovery_secret(&raw), &company::recovery_aad(cid, 1), &wrapped).unwrap();
    let (mut ids, mut data) = (Vec::new(), Vec::new());
    for n in 0..5001 {
        let id = uuid::Uuid::now_v7();
        let doc = json!({ "number": format!("OLD-{n:05}"), "contact": "Oasis", "kind": "invoice" });
        data.push(company::seal_doc(&dek, "archived_documents", id, &doc));
        ids.push(id);
    }
    // OLD-00000 is the oldest, a day apart from the next.
    sqlx::query(
        "INSERT INTO archived_documents (id, company_id, source, kind, date, data) \
         SELECT x.id, $1, 'zoho', 'invoice', date '2010-01-01' + (x.n::int - 1), x.data \
         FROM unnest($2::uuid[], $3::bytea[]) WITH ORDINALITY AS x(id, data, n)",
    )
    .bind(cid)
    .bind(&ids)
    .bind(&data)
    .execute(&db)
    .await
    .unwrap();
    let archive = format!("/api/companies/{cid}/archive");
    let found = ceo.ok("GET", &format!("{archive}?q=old-00000"), None).await;
    assert_eq!((found.as_array().unwrap().len(), found[0]["number"].as_str()), (1, Some("OLD-00000")));
    // The newest 200, with or without a search that every document matches.
    for path in [archive.clone(), format!("{archive}?q=oasis")] {
        let list = ceo.ok("GET", &path, None).await;
        assert_eq!((list.as_array().unwrap().len(), list[0]["number"].as_str()), (200, Some("OLD-05000")), "{path}");
    }
}

/// What was entered of the old app belongs to the days up to the cut-over it was entered for: another opening asks for the
/// figures of its own days, none leaves none, in the return and in the audit file. An approved return keeps what it has.
#[tokio::test]
async fn the_previous_apps_figures_belong_to_their_days() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("days-{run}@migrate.ae"), PW).await;
    let cid = company(&mut ceo, "Falcon Days LLC").await;
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let journals = format!("{base}/ledger/journals");
    let opened = async |ceo: &mut Browser, date: &str| {
        let lines = json!([{ "account": "1100", "debit": "1000" }, { "account": "3000", "credit": "1000" }]);
        let journal = json!({ "date": date, "memo": "Opening balances", "lines": lines });
        ceo.ok("POST", &journals, Some(journal)).await["id"].as_str().unwrap().to_string()
    };
    let reverse = async |ceo: &mut Browser, journal: &str, date: &str| {
        ceo.ok("POST", &format!("{journals}/{journal}/reverse"), Some(json!({ "date": date }))).await;
    };
    let q3 = format!("{base}/filings/vat/2026-07-01");
    let entered = async |ceo: &mut Browser, amount: &str, vat: &str| {
        let body = json!({ "adjustments": {}, "previous_app": { &cid: { "1b": { "amount": amount, "vat": vat } } } });
        ceo.ok("PUT", &q3, Some(body)).await
    };
    // The return's payable and the VAT of the old app in the audit file.
    let shown = async |ceo: &mut Browser| {
        let r = ceo.ok("GET", &q3, None).await;
        let faf = ceo.ok("GET", &format!("{base}/faf?from=2026-07-01&to=2026-09-30"), None).await;
        let vat = faf["summary"]["previous_app"]["supplies_vat"].as_str().map(d);
        (d(r["vat"]["payable"].as_str().unwrap()), vat, r)
    };
    let missing =
        |r: &Value| r["checks"].as_array().unwrap().iter().any(|c| c["code"] == "previous_app_figures_missing");

    let first = opened(&mut ceo, "2026-08-15").await;
    entered(&mut ceo, "1000", "50").await;
    let (payable, faf, _) = shown(&mut ceo).await;
    assert_eq!((payable, faf), (d("50"), Some(d("50"))));
    reverse(&mut ceo, &first, "2026-08-15").await;
    let (payable, faf, r) = shown(&mut ceo).await;
    assert_eq!((payable, faf, missing(&r)), (d("0"), None, false), "no opening, no days before it");
    let second = opened(&mut ceo, "2026-08-31").await;
    let (payable, faf, r) = shown(&mut ceo).await;
    assert_eq!((payable, faf, missing(&r)), (d("0"), None, true), "16 more days: {}", r["checks"]);
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q3}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (status, err) = ceo.call("POST", &format!("{q3}/approve"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("previous_app_required")), "{err}");
    // A page still open from before sends the 50 of the days up to the 15th.
    let sent = |to: &str, vat: &str| {
        json!({ "adjustments": {}, "previous_app": { &cid: { "1b": { "amount": "1000", "vat": vat } } },
                "previous_app_days": [{ "company": cid, "from": "2026-07-01", "to": to }] })
    };
    let (status, err) = ceo.call("PUT", &q3, Some(sent("2026-08-15", "50"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("filing_changed")), "{err}");
    let r = ceo.ok("PUT", &q3, Some(sent("2026-08-31", "150"))).await;
    assert_eq!(d(r["vat"]["payable"].as_str().unwrap()), d("150"));
    entered(&mut ceo, "3000", "150").await;
    ceo.ok("POST", &format!("{q3}/approve"), None).await;
    reverse(&mut ceo, &second, "2026-08-31").await;
    let (payable, faf, _) = shown(&mut ceo).await;
    assert_eq!((payable, faf), (d("150"), Some(d("150"))), "as approved");
}

/// A Tally bill of 1 January with 30 days of credit, unpaid at the move of 30 June, falls due on 31 January: its 50 of
/// input tax goes back on 1 August. One without terms falls due by the company's own 30 days, on 9 February, which the
/// check says; its 50 goes back on 10 August.
#[tokio::test]
async fn a_tally_bill_falls_due_by_its_terms() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("terms-{run}@migrate.ae"), PW).await;
    let bill = |number: &str, date: &str, supplier: &str, credit: &str| {
        format!(
            r#"<TALLYMESSAGE><VOUCHER VCHTYPE="Purchase"><DATE>{date}</DATE><VOUCHERNUMBER>{number}</VOUCHERNUMBER><PARTYLEDGERNAME>{supplier}</PARTYLEDGERNAME>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>{supplier}</LEDGERNAME><AMOUNT>1050.00</AMOUNT><BILLALLOCATIONS.LIST><NAME>{number}</NAME><BILLTYPE>New Ref</BILLTYPE>{credit}<AMOUNT>1050.00</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Purchases</LEDGERNAME><AMOUNT>-1000.00</AMOUNT></ALLLEDGERENTRIES.LIST>
 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Input VAT 5%</LEDGERNAME><AMOUNT>-50.00</AMOUNT></ALLLEDGERENTRIES.LIST>
</VOUCHER></TALLYMESSAGE>"#
        )
    };
    let ledger = |name: &str, group: &str| {
        format!(r#"<TALLYMESSAGE><LEDGER NAME="{name}"><PARENT>{group}</PARENT></LEDGER></TALLYMESSAGE>"#)
    };
    let xml = [
        "<ENVELOPE>".to_string(),
        ledger("Gulf Supplies", "Sundry Creditors"),
        ledger("Desert Paper", "Sundry Creditors"),
        ledger("Purchases", "Purchase Accounts"),
        ledger("Input VAT 5%", "Duties &amp; Taxes"),
        bill("P-1", "20260101", "Gulf Supplies", "<BILLCREDITPERIOD>30 Days</BILLCREDITPERIOD>"),
        bill("P-2", "20260110", "Desert Paper", ""),
        "</ENVELOPE>".to_string(),
    ]
    .concat();
    let cid = company(&mut ceo, "Falcon Terms LLC").await;
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let body = json!({ "source": "tally", "cutover": "2026-06-30" });
    let id = ceo.ok("POST", &format!("{base}/migrate"), Some(body)).await["id"].as_str().unwrap().to_string();
    let read = ceo.ok("POST", &format!("{base}/migrate/{id}/tally"), Some(json!({ "xml": xml }))).await;
    let problems = read["report"]["problems"].as_array().unwrap();
    let told = problems.iter().find(|p| p["code"] == "bill_due_by_terms").unwrap_or_else(|| panic!("{read}"));
    assert_eq!((&told["count"], &told["days"], &told["numbers"]), (&json!(1), &json!(30), &json!(["P-2"])));
    ceo.ok("POST", &format!("{base}/migrate/{id}/import"), Some(json!({}))).await;
    let list = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    let due = |number: &str| {
        list.as_array().unwrap().iter().find(|e| e["document_number"] == number).unwrap()["due_date"].clone()
    };
    assert_eq!((due("P-1"), due("P-2")), (json!("2026-01-31"), json!("2026-02-09")));
    let q3 = ceo.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    let nine = q3["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap();
    assert_eq!(nine["adjustment"], "-100.00", "{}", q3["vat"]);
    let changes = q3["vat"]["input_vat"]["changes"].as_array().unwrap();
    let days: Vec<_> = changes.iter().map(|c| c["date"].as_str().unwrap()).collect();
    assert_eq!(days, ["2026-08-01", "2026-08-10"], "{changes:?}");
    // The supplier wrote P-1 off on 15 August: a cut-over of 31 August would put that before the move.
    let p1 = list.as_array().unwrap().iter().find(|e| e["document_number"] == "P-1").unwrap();
    let notice = json!({ "date": "2026-08-15", "amount": "1050" });
    ceo.ok("POST", &format!("{base}/expenses/{}/bad-debt-notice", p1["id"].as_str().unwrap()), Some(notice)).await;
    let later = json!({ "cutover": "2026-08-31", "reason": "Typed the wrong day" });
    let (status, err) = ceo.call("POST", &format!("{base}/opening-items/cutover"), Some(later)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cutover_documents")), "{err}");
    assert!(err["message"].as_str().unwrap().ends_with(": P-1"), "{err}");
    let after = ceo.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    let nine = after["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap();
    assert_eq!(nine["adjustment"], "-100.00", "given back once: {}", after["vat"]);
}

/// Two bills brought over with each other's amounts, and an invoice of the wrong customer: deleted with a reason and
/// imported right. Nothing was posted, so the ledger stays, and the check matches again. Once something counts on a
/// document it stays. A cut-over typed ten days late moves with its documents and its journal while no books are closed.
#[tokio::test]
async fn what_was_brought_over_wrongly_is_deleted_and_imported_right() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("undo-{run}@migrate.ae"), PW).await;
    let base = format!("/api/companies/{}", company(&mut ceo, "Falcon Undo LLC").await);
    let day = |n: i64| (fiscenvo::invoices::today() + time::Duration::days(n)).to_string();
    let (cut, right_cut) = (day(-100), day(-110));
    // Receivables 1,050 and payables 10,500.
    let lines = json!([{ "account": "1100", "debit": "1050" }, { "account": "3000", "debit": "9450" },
                       { "account": "2000", "credit": "10500" }]);
    let journal = json!({ "date": cut, "memo": "Opening balances", "lines": lines });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let row = |number: &str, contact: &str, open: &str| json!({ "number": number, "date": day(-120), "due_date": day(-90), "contact": contact, "open": open });
    let items = format!("{base}/opening-items");
    let body = |cutover: &str, kind: &str, rows: Value| json!({ "cutover": cutover, "kind": kind, "vat": "included", "rows": rows });
    let import = async |ceo: &mut Browser, kind: &str, rows: Value| {
        let r = ceo.ok("POST", &format!("{items}/import"), Some(body(&cut, kind, rows))).await;
        assert_eq!(r["checks"]["matches"], true, "{r}");
        r["new"].as_u64().unwrap()
    };
    let bill = async |ceo: &mut Browser, supplier: &str| {
        let all = ceo.ok("GET", &format!("{base}/expenses"), None).await;
        all.as_array().unwrap().iter().find(|e| e["supplier_name"] == supplier).cloned().unwrap()
    };
    let delete = |doc: &Value| format!("{items}/{}/delete", doc["id"].as_str().unwrap());
    let because = json!({ "reason": "The rows were swapped" });
    let books = async |ceo: &mut Browser, as_of: &str| {
        let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
        (tb_row(&tb, "1100"), tb_row(&tb, "2000"))
    };
    let opening = ((d("1050"), Decimal::ZERO), (Decimal::ZERO, d("10500")));

    let swapped = json!([row("L-1", "Lamps", "8400"), row("C-1", "Chairs", "2100")]);
    assert_eq!(import(&mut ceo, "bills", swapped).await, 2);
    let lamps = bill(&mut ceo, "Lamps").await;
    let (status, err) = ceo.call("POST", &delete(&lamps), Some(json!({}))).await;
    assert_eq!((status, err["fields"]["reason"].is_string()), (StatusCode::UNPROCESSABLE_ENTITY, true), "{err}");
    ceo.ok("POST", &delete(&lamps), Some(because.clone())).await;
    let chairs = bill(&mut ceo, "Chairs").await;
    ceo.ok("POST", &delete(&chairs), Some(because.clone())).await;
    assert_eq!(books(&mut ceo, &cut).await, opening, "nothing was posted");
    let restore = format!("{base}/trash/expense/{}/restore", lamps["id"].as_str().unwrap());
    let (status, err) = ceo.call("POST", &restore, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("opening_deleted")));
    let right = json!([row("L-1", "Lamps", "2100"), row("C-1", "Chairs", "8400")]);
    assert_eq!(import(&mut ceo, "bills", right).await, 2);
    // What is owed can be paid now; then the bill stays.
    let chairs = bill(&mut ceo, "Chairs").await;
    let pay = json!({ "date": day(-5), "amount": "8400", "method": "bank_transfer" });
    ceo.ok("POST", &format!("{base}/expenses/{}/payments", chairs["id"].as_str().unwrap()), Some(pay)).await;
    let (status, err) = ceo.call("POST", &delete(&chairs), Some(because.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("opening_in_use")));

    // The invoice gives its number back.
    assert_eq!(import(&mut ceo, "invoices", json!([row("INV-7", "Oasis", "1050")])).await, 1);
    let list = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    ceo.ok("POST", &delete(&list[0]), Some(because.clone())).await;
    assert_eq!(import(&mut ceo, "invoices", json!([row("INV-7", "Desert Rose", "1050")])).await, 1);
    let list = ceo.ok("GET", &format!("{base}/invoices"), None).await;
    assert_eq!((list.as_array().unwrap().len(), list[0]["number"].as_str()), (1, Some("INV-7")));
    let invoice = list[0]["id"].as_str().unwrap().to_string();

    // The old books ended ten days earlier.
    let change = |to: &str| json!({ "cutover": to, "reason": "Typed the wrong day" });
    let (status, err) = ceo.call("POST", &format!("{items}/cutover"), Some(change(&day(-121)))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cutover_documents")), "{err}");
    // The accountant asked for a reversal of the opening journal: while it waits, the journal is not reversed here as well.
    let mut rules = ceo.ok("GET", &format!("{base}/approvals"), None).await["settings"].clone();
    rules["journals"] = json!({ "enabled": true, "threshold_aed": null });
    ceo.ok("PUT", &format!("{base}/approvals/settings"), Some(rules)).await;
    let email = format!("omar-{run}@migrate.ae");
    let invite = json!({ "email": email, "role": "accountant" });
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(invite)).await;
    let mut omar = Browser::new(&app);
    omar.register("Omar", &email, PW).await;
    omar.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let journals = format!("{base}/ledger/journals");
    let entered = ceo.ok("GET", &journals, None).await;
    let entered = entered.as_array().unwrap().iter().find(|j| j["memo"] == "Opening balances").unwrap()["id"].clone();
    let reverse = format!("{journals}/{}/reverse", entered.as_str().unwrap());
    let (status, waiting) = omar.call("POST", &reverse, Some(json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{waiting}");
    let (status, err) = ceo.call("POST", &format!("{items}/cutover"), Some(change(&right_cut))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("cutover_reversal")), "{err}");
    assert!(err["message"].as_str().unwrap().ends_with(": Opening balances"), "{err}");
    let reject = format!("{journals}/{}/reject", waiting["id"].as_str().unwrap());
    ceo.ok("POST", &reject, Some(json!({ "comment": "The day is wrong, not the journal" }))).await;
    let moved = ceo.ok("POST", &format!("{items}/cutover"), Some(change(&right_cut))).await;
    assert_eq!((moved["documents"].as_u64(), moved["journals"].as_u64()), (Some(3), Some(1)), "{moved}");
    assert_eq!(books(&mut ceo, &right_cut).await, opening);
    assert_eq!(books(&mut ceo, &cut).await, opening, "once, not twice");
    let doc = ceo.ok("GET", &format!("{base}/invoices/{invoice}"), None).await;
    assert_eq!(doc["imported_cutover"], right_cut);
    let rows = json!([row("L-1", "Lamps", "2100"), row("C-1", "Chairs", "8400")]);
    let again = ceo.ok("POST", &format!("{items}/preview"), Some(body(&right_cut, "bills", rows))).await;
    assert_eq!((again["already"].as_u64(), again["checks"]["matches"].as_bool()), (Some(2), Some(true)), "{again}");
    // Closed over it, the cut-over and its documents stay.
    let close = json!({ "books_closed_until": day(-105) });
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(close)).await;
    let (status, err) = ceo.call("POST", &format!("{items}/cutover"), Some(change(&cut))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let (status, err) = ceo.call("POST", &format!("{items}/{invoice}/delete"), Some(because)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}
