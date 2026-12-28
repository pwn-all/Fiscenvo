//! Scenario 6: a trading company with data in every module takes a full encrypted backup and restores it into a
//! new company. Every invariant holds in both, and every figure (trial balance on both bases, profit and loss,
//! VAT returns, FAF summary, stock valuation, receivables, payables, advances, bank) is identical.

use axum::http::StatusCode;
use base64::Engine;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

const ZIP_PW: &str = "Dhow at dawn on the creek 2026";
const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
const PDF: &str = "data:application/pdf;base64,JVBERi0xLjQKJSBzY2VuYXJpbwo=";

/// Polls a backup job until it stops running.
async fn wait(u: &mut User, base: &str, job: &str) -> Value {
    for _ in 0..1200 {
        let j = u.get(&format!("{base}/backup/jobs/{job}")).await;
        if !["running", "checking", "restoring"].contains(&j["status"].as_str().unwrap()) {
            return j;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("backup job {job} did not finish");
}

/// Exports the company and downloads every part.
async fn export(u: &mut User, base: &str) -> Vec<Vec<u8>> {
    let job = u
        .post(&format!("{base}/backup/export"), json!({ "password": PW, "zip_password": ZIP_PW, "part_size_mb": 1 }))
        .await;
    let done = wait(u, base, &id(&job)).await;
    assert_eq!(done["status"], "ready", "{done}");
    let mut parts = Vec::new();
    for p in done["info"]["parts"].as_array().unwrap() {
        let path = format!("{base}/backup/jobs/{}/parts/{}", id(&job), p["n"]);
        let res = tower::ServiceExt::oneshot(u.b.app.clone(), u.b.request("GET", &path, "", true)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        parts.push(axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec());
    }
    parts
}

/// Uploads the parts into `base` (an empty company), checks them, then restores.
async fn restore(u: &mut User, base: &str, parts: &[Vec<u8>]) -> Value {
    let job = id(&u.post(&format!("{base}/backup/restore"), json!({})).await);
    for (i, part) in parts.iter().enumerate() {
        let data = base64::engine::general_purpose::STANDARD.encode(part);
        u.post(&format!("{base}/backup/jobs/{job}/chunks"), json!({ "file": i + 1, "seq": 0, "data": data })).await;
    }
    u.post(&format!("{base}/backup/jobs/{job}/run"), json!({ "password": ZIP_PW, "dry_run": true })).await;
    assert_eq!(wait(u, base, &job).await["status"], "checked");
    u.post(&format!("{base}/backup/jobs/{job}/run"), json!({ "password": ZIP_PW, "dry_run": false })).await;
    wait(u, base, &job).await
}

/// The dollar account: reconciled, USD 1,050 on the statement and in the account, AED 3,856.13 in its ledger code.
async fn check_usd(u: &mut User, base: &str, account: &str, as_of: &str) -> String {
    let accounts = u.get(&format!("{base}/bank/accounts")).await;
    let a = accounts["accounts"].as_array().unwrap().iter().find(|a| a["id"] == account).unwrap().clone();
    assert_eq!(
        (a["counts"]["unmatched"].as_u64(), d(&a["statement_balance"]), d(&a["balance"])),
        (Some(0), dec("1050"), dec("1050")),
        "{a}"
    );
    let code = a["ledger_code"].as_str().unwrap().to_string();
    assert_eq!(tb(u, base, as_of).await.get(&code), dec("3856.13"), "USD 1,050 at the invoice's 3.6725");
    code
}

/// Every figure the books show, for comparing two companies.
async fn figures(u: &mut User, base: &str, as_of: &str) -> Value {
    let l = format!("{base}/ledger/reports");
    let mut f = json!({
        "tb": u.get(&format!("{l}/trial-balance?as_of={as_of}")).await,
        "tb_cash": u.get(&format!("{l}/trial-balance?as_of={as_of}&basis=cash")).await,
        "pl": u.get(&format!("{l}/profit-and-loss?from=2026-01-01&to={as_of}")).await,
        "bs": u.get(&format!("{l}/balance-sheet?as_of={as_of}")).await,
        "vat_oct": u.get(&format!("{base}/filings/vat/2026-10-01")).await["vat"],
        "vat_nov": u.get(&format!("{base}/filings/vat/2026-11-01")).await["vat"],
        "faf_nov": u.get(&format!("{base}/faf/check?from=2026-11-01&to=2026-11-30")).await,
        "stock": u.get(&format!("{base}/stock/valuation?date={as_of}")).await,
        "ar": receivables(u, base, as_of).await.to_string(),
        "ap": payables(u, base, as_of).await.to_string(),
        "advances": advances(u, base).await.to_string(),
        "dashboard_aging": u.get(&format!("{base}/dashboard")).await["aging"],
    });
    // Ids differ between the companies.
    for list in ["rows", "locations"] {
        for row in f["stock"][list].as_array_mut().unwrap() {
            for k in ["id", "item_id", "location_id"] {
                row.as_object_mut().unwrap().remove(k);
            }
        }
    }
    f
}

#[tokio::test]
async fn backup_round_trip_keeps_every_figure() {
    let Some(mut co) =
        Co::start("مريم الكعبي", profile("Al Noor Trading LLC", "النور للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let now = today().to_string();
    co.owner
        .put(
            &co.p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    co.owner.put(&co.p("logo"), json!({ "logo": PNG })).await;
    // An accountant who may only look at the bank, and a viewer.
    let mut omar = co.member("عمر حداد", "accountant", Some(json!({ "bank": "view" }))).await;
    let mut layla = co.member("ليلى يوسف", "viewer", None).await;

    // --- Opening: capital into the bank, a tracked item with opening stock -------------------------------------
    let bank = co.p("bank");
    let acc = id(&co
        .owner
        .post(
            &format!("{bank}/accounts"),
            json!({ "name": "Emirates NBD Current", "iban": "AE070331234567890123456",
                                                   "opening_balance": "50000", "opening_date": "2026-09-30" }),
        )
        .await);
    co.owner
        .post(
            &co.p("ledger/journals"),
            json!({ "date": "2026-09-30", "memo": "Share capital paid in",
                     "lines": [{ "account": "1010", "debit": "50000" }, { "account": "3000", "credit": "50000" }] }),
        )
        .await;
    let oud = id(&omar
        .post(
            &co.p("items"),
            json!({ "name": "Oud perfume 100ml", "sku": "OUD-100", "item_type": "G", "unit_code": "H87", "price": "250",
                     "hs_code": "330300", "cost": "90", "track_stock": true, "tax_category": "S" }),
        )
        .await);
    omar.post(
        &co.p(&format!("items/{oud}/movements")),
        json!({ "kind": "opening", "date": "2026-10-01", "quantity": "200", "unit_cost": "90" }),
    )
    .await;
    check_books(&mut omar, &base, &now, "opening", Expect::default()).await;

    // --- Sales: AED and USD invoices, a payment, a credit note, an order with a deposit ------------------------
    let addr = json!({ "street": "Al Wasl Road", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let souq = id(&omar
        .post(
            &co.p("customers"),
            json!({ "kind": "business", "name": "Souq Al Bahar Gifts", "legal_name": "Souq Al Bahar Gifts LLC",
                     "legal_name_ar": "هدايا سوق البحر ذ.م.م", "trn": "100765432100003", "address": addr }),
        )
        .await);
    let marina = id(&omar
        .post(
            &co.p("customers"),
            json!({ "kind": "business", "name": "Marina Hotels", "legal_name": "Marina Hotels FZ LLC",
                     "legal_name_ar": "فنادق المارينا", "trn": "100222333444003", "address": addr }),
        )
        .await);
    let goods = |qty: &str| {
        json!([{ "description": "Oud perfume 100ml", "item_type": "G", "hs_code": "330300", "quantity": qty,
                  "unit_code": "H87", "unit_price": "250", "tax_category": "S", "item_id": oud }])
    };
    let invoice = |customer: &str, date: &str, currency: &str, lines: Value| {
        let mut v = json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": currency,
                            "payment_means": "30", "transaction_flags": "00000000", "lines": lines });
        if currency == "USD" {
            v["exchange_rate"] = json!("3.6725");
        }
        v
    };
    let issue = async |u: &mut User, body: Value| -> Value {
        let draft = u.post(&co.p("invoices"), body).await;
        u.post(&co.p(&format!("invoices/{}/issue", id(&draft))), json!({})).await
    };
    let inv1 = issue(&mut omar, invoice(&souq, "2026-10-05", "AED", goods("20"))).await; // 5,250.00
    let consulting = json!([{ "description": "Fragrance consulting", "item_type": "S", "quantity": "10", "unit_code": "HUR",
                              "unit_price": "100", "tax_category": "S" }]);
    let inv2 = issue(&mut omar, invoice(&marina, "2026-11-03", "USD", consulting)).await; // USD 1,050.00
    let inv3 = issue(&mut omar, invoice(&marina, "2026-11-10", "AED", goods("4"))).await; // 1,050.00
    let cn = omar.post(&co.p(&format!("invoices/{}/credit-note", id(&inv3))), json!({})).await;
    let mut cn_body = cn.clone();
    cn_body["issue_date"] = json!("2026-11-12");
    cn_body["lines"][0]["quantity"] = json!("1"); // one bottle came back
    cn_body["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    omar.put(&co.p(&format!("invoices/{}", id(&cn))), cn_body).await;
    omar.post(&co.p(&format!("invoices/{}/issue", id(&cn))), json!({})).await;
    // A sales order with a 20% deposit, issued and paid on its own.
    let order = omar
        .post(
            &co.p("sales-orders"),
            json!({ "customer_id": souq, "issue_date": "2026-11-15", "currency": "AED", "payment_means": "30",
                     "transaction_flags": "00000000", "lines": goods("40") }),
        )
        .await;
    let o = co.p(&format!("sales-orders/{}", id(&order)));
    omar.post(&format!("{o}/status"), json!({ "status": "confirmed" })).await;
    let dep = omar.post(&format!("{o}/deposit"), json!({ "percent": "20" })).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut dep_doc = omar.get(&co.p(&format!("invoices/{dep}"))).await;
    dep_doc["issue_date"] = json!("2026-11-16");
    omar.put(&co.p(&format!("invoices/{dep}")), dep_doc).await;
    let dep_doc = omar.post(&co.p(&format!("invoices/{dep}/issue")), json!({})).await;
    assert_eq!(d(&dep_doc["totals"]["tax_inclusive"]), dec("2100"), "20% of 10,000 plus VAT");
    check_books(&mut omar, &base, &now, "sales", Expect::default()).await;

    // --- Purchases: a purchase order received and billed, a paid bill, an unpaid bill, a USD reverse charge ----
    let po = omar
        .post(
            &co.p("purchase-orders"),
            json!({ "supplier": { "name": "Arabian Oud Factory LLC", "trn": "100345678900003", "email": "sales@oudfactory.ae" },
                     "issue_date": "2026-11-02", "expected_date": "2026-11-09", "currency": "AED",
                     "lines": [{ "item_id": oud, "description": "Oud perfume 100ml", "quantity": "100", "unit_code": "H87",
                                 "unit_price": "95", "tax_category": "S" }] }),
        )
        .await;
    let po_url = co.p(&format!("purchase-orders/{}", id(&po)));
    omar.post(&format!("{po_url}/mark-sent"), json!({})).await;
    omar.post(
        &format!("{po_url}/receive"),
        json!({ "date": "2026-11-09", "lines": [{ "line": 0, "quantity": "100" }] }),
    )
    .await;
    check_books(
        &mut omar,
        &base,
        &now,
        "goods received, not billed",
        Expect { unbilled: dec("9500"), ..Default::default() },
    )
    .await;
    let billed =
        omar.post(&format!("{po_url}/bill"), json!({ "date": "2026-11-10", "document_number": "AOF-1182" })).await;
    // Owed until the batch run at the end of the year.
    let mut bill = billed["expense"].clone();
    bill["paid_at"] = json!("2030-12-31");
    omar.put(&co.p(&format!("expenses/{}", id(&bill))), bill).await;
    let expense =
        |date: &str, supplier: &str, trn: Option<&str>, number: &str, category: &str, net: &str, vat: &str| {
            json!({ "date": date, "supplier_name": supplier, "supplier_trn": trn, "document_number": number,
                "description": format!("{supplier} {number}"), "category": category, "currency": "AED",
                "net_amount": net, "vat_amount": vat, "treatment": "standard" })
        };
    let dewa = omar
        .post(&co.p("expenses"), {
            let mut e = expense("2026-11-04", "DEWA", Some("100111222333003"), "DW-7781", "utilities", "1200", "60");
            e["paid_at"] = json!("2030-12-31"); // paid by the bank line below
            e
        })
        .await;
    omar.post(
        &co.p("expenses"),
        expense("2026-10-01", "Emaar Properties", Some("100444555666003"), "RENT-Q4", "rent", "24000", "1200"),
    )
    .await;
    omar.post(
        &co.p("expenses"),
        json!({ "date": "2026-11-20", "supplier_name": "Shopify Inc", "supplier_country": "US", "document_number": "SH-55",
                 "description": "Online shop subscription", "category": "software", "currency": "USD", "exchange_rate": "3.6725",
                 "net_amount": "300", "vat_amount": "15", "treatment": "reverse_charge" }),
    )
    .await;
    check_books(&mut omar, &base, &now, "purchases", Expect::default()).await;

    // --- Bank: the statement, reconciled line by line ----------------------------------------------------------
    let csv = format!(
        "Emirates NBD Account Statement\nAccount;AE070331234567890123456\n\n\
         Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
         01/10/2026;EMAAR PROPERTIES RENT Q4;B1;25,200.00;;24,800.00\n\
         08/10/2026;TT FROM SOUQ AL BAHAR {n1};B2;;5,250.00;30,050.00\n\
         06/11/2026;DEWA DW-7781;B3;1,260.00;;28,790.00\n\
         18/11/2026;TT FROM SOUQ AL BAHAR ADVANCE;B4;;2,100.00;30,890.00\n\
         20/11/2026;SHOPIFY SUBSCRIPTION USD 300;B5;1,101.75;;29,788.25\n\
         28/11/2026;BANK CHARGES;B7;52.50;;29,735.75\n",
        n1 = inv1["number"].as_str().unwrap(),
    );
    let closing = dec("29735.75");
    // The hotel pays its dollar invoice into the dollar account.
    let usd_acc = id(&co
        .owner
        .post(
            &format!("{bank}/accounts"),
            json!({ "name": "Emirates NBD USD", "currency": "USD", "exchange_rate": "3.6725" }),
        )
        .await);
    let usd_csv = "Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
                   25/11/2026;TT FROM MARINA HOTELS;U1;;1,050.00;1,050.00\n";
    // The accountant may only look at the bank: the owner imports and reconciles.
    let refused = omar
        .fails(StatusCode::FORBIDDEN, "POST", &format!("{bank}/accounts/{acc}/import"), Some(json!({ "content": csv })))
        .await;
    assert_eq!(refused["error"], "area_restricted");
    let imported = co
        .owner
        .post(
            &format!("{bank}/accounts/{acc}/import"),
            json!({ "content": csv, "format": null, "filename": "enbd-nov.csv" }),
        )
        .await;
    assert_eq!(imported["imported"], 6, "{imported}");
    co.owner
        .post(
            &format!("{bank}/accounts/{usd_acc}/import"),
            json!({ "content": usd_csv, "format": null, "filename": "enbd-usd.csv" }),
        )
        .await;
    let lines = co.owner.get(&format!("{bank}/transactions?account_id={acc}&limit=50")).await;
    let line = |reference: &str| {
        lines["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["reference"] == reference)
            .map(id)
            .unwrap_or_else(|| panic!("{reference}: {lines}"))
    };
    let expenses = co.owner.get(&co.p("expenses")).await;
    let rent = expenses.as_array().unwrap().iter().find(|e| e["document_number"] == "RENT-Q4").map(id).unwrap();
    let shopify = expenses.as_array().unwrap().iter().find(|e| e["document_number"] == "SH-55").map(id).unwrap();
    let matches = [
        ("B1", json!([{ "kind": "expense", "id": rent }])),
        ("B2", json!([{ "kind": "invoice", "id": id(&inv1) }])),
        ("B3", json!([{ "kind": "expense", "id": id(&dewa) }])),
        ("B4", json!([{ "kind": "invoice", "id": dep }])),
        ("B5", json!([{ "kind": "expense", "id": shopify }])),
    ];
    // Unambiguous lines were matched on import; the rest by hand. Either way each line pays its document.
    for (reference, links) in matches {
        let l = lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == reference).unwrap();
        if l["status"] == "matched" {
            assert_eq!(l["links"][0]["id"], links[0]["id"], "{reference} matched on import: {l}");
        } else {
            co.owner.post(&format!("{bank}/transactions/{}/match", line(reference)), json!({ "links": links })).await;
        }
    }
    co.owner.post(&format!("{bank}/transactions/{}/categorise", line("B7")), json!({ "account": "7100" })).await;
    let usd_lines = co.owner.get(&format!("{bank}/transactions?account_id={usd_acc}")).await;
    let u1 = &usd_lines["items"][0];
    if u1["status"] != "matched" {
        co.owner
            .post(
                &format!("{bank}/transactions/{}/match", id(u1)),
                json!({ "links": [{ "kind": "invoice", "id": id(&inv2) }] }),
            )
            .await;
    }
    check_bank(&mut co.owner, &base, &acc, &now, closing, "bank reconciled").await;
    let usd_code = check_usd(&mut co.owner, &base, &usd_acc, &now).await;
    check_books(&mut omar, &base, &now, "bank reconciled", Expect::default()).await;

    // --- Every other module: payroll, POS, projects, claims, CRM, people, files, fixed assets, budgets --------
    co.owner
        .post(
            &co.p("employees"),
            json!({ "name": "Rashid Al Suwaidi", "person_id": "12345678", "nationality": "AE", "designation": "Store keeper",
                     "joining_date": "2024-03-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
                     "basic": "6000", "housing": "2500", "transport": "500", "other_allowances": "0" }),
        )
        .await;
    let run = id(&co.owner.post(&co.p("payroll/runs"), json!({ "month": "2026-10" })).await);
    co.owner.b.approve_payroll(&co.p(&format!("payroll/runs/{run}"))).await;
    co.owner
        .put(
            &co.p("payroll/settings"),
            json!({ "employer_id": "330895", "routing_code": "203526101", "payment_account": "1000" }),
        )
        .await;
    co.owner.post(&co.p(&format!("payroll/runs/{run}/paid")), json!({ "date": "2026-10-30" })).await;
    let t =
        check_books(&mut co.owner, &base, &now, "payroll paid", Expect { payroll_clear: true, ..Default::default() })
            .await;
    assert_eq!(t.get("1000"), dec("-9000"), "salaries paid in cash from the payroll account");
    // The cash for it came from the owner.
    co.owner
        .post(
            &co.p("ledger/journals"),
            json!({ "date": "2026-10-30", "memo": "Owner cash for October salaries",
                     "lines": [{ "account": "1000", "debit": "9000" }, { "account": "3000", "credit": "9000" }] }),
        )
        .await;

    let pos = co.p("pos");
    let session = co.owner.post(&format!("{pos}/sessions"), json!({ "float": "500", "device": "till-1" })).await;
    co.owner
        .post(
            &format!("{pos}/sales"),
            json!({ "lines": [{ "item_id": oud, "quantity": "2" }], "payments": [{ "method": "cash", "amount": "525" }], "device": "till-1" }),
        )
        .await;
    co.owner.post(&format!("{pos}/sessions/{}/close", id(&session)), json!({ "counted": "1020" })).await; // 5 short

    let member = co.owner.get(&co.p("projects")).await["members"][0]["id"].clone();
    let project = co
        .owner
        .post(
            &co.p("projects"),
            json!({ "name": "Marina Hotels scent design", "customer_id": marina, "billing": "project_rate",
                     "hourly_rate": "400", "members": [{ "user_id": member, "cost_rate": "150" }] }),
        )
        .await;
    co.owner
        .post(
            &co.p("time-entries"),
            json!({ "project_id": project["id"], "date": "2026-11-18", "minutes": 180, "task": "Design", "description": "Lobby scent trials" }),
        )
        .await;
    let claim = id(&co.owner.post(&co.p("claims"), json!({ "title": "Abu Dhabi client visit" })).await);
    co.owner
        .post(
            &co.p(&format!("claims/{claim}/receipts")),
            json!({ "date": "2026-11-21", "supplier_name": "Careem", "amount": "105", "vat_amount": "5",
                     "vat_document": "simplified", "category": "travel", "file": PNG }),
        )
        .await;
    co.owner.post(&co.p(&format!("claims/{claim}/submit")), json!({})).await;
    let deal = co
        .owner
        .post(
            &co.p("crm/deals"),
            json!({ "title": "Hotel chain annual supply", "customer_id": marina, "value": "120000" }),
        )
        .await;
    co.owner.post(&co.p("crm/notes"), json!({ "deal_id": deal["id"], "text": "اجتماع مع مدير المشتريات" })).await;
    let person = co
        .owner
        .post(
            &co.p("people"),
            json!({ "name": "Fatima Al Hashimi", "nationality": "AE", "joining_date": "2026-11-01", "department": "Sales",
                     "manager_id": null, "work_email": format!("fatima-{}@alnoor.ae", co.run) }),
        )
        .await;
    co.owner
        .post(
            &co.p(&format!("people/{}/documents", id(&person))),
            json!({ "kind": "passport", "number": "P7654321", "expires_on": "2031-05-01", "file": PDF }),
        )
        .await;
    let folder = co.owner.post(&co.p("files/folders"), json!({ "name": "Contracts", "retention_years": 5 })).await;
    co.owner
        .post(
            &co.p("files"),
            json!({ "folder_id": folder["id"], "filename": "lease.pdf", "file": PDF, "tags": ["lease"],
                     "links": [{ "kind": "customer", "id": souq }] }),
        )
        .await;
    co.owner
        .post(
            &co.p("ledger/fixed-assets"),
            json!({ "name": "Delivery van", "acquired": "2026-10-10", "cost": "60000", "residual": "0", "useful_life_months": 60, "paid_from": "3000" }),
        )
        .await;
    co.owner
        .post(&co.p("budgets"), json!({ "name": "خطة 2026", "start": "2026-01-01", "from_actuals_percent": "10" }))
        .await;
    check_books(&mut omar, &base, &now, "every module", Expect::default()).await;

    // --- VAT: October filed, November prepared; both reconcile with the ledger and the FAF ---------------------
    check_vat(&mut omar, &base, "2026-10-01", "2026-10-31", "October").await;
    file_vat(&mut co.owner, &base, "2026-10-01", "FTA-VAT-2026-10", "2026-11-20").await;
    let nov = check_vat(&mut omar, &base, "2026-11-01", "2026-11-30", "November").await;
    assert_eq!(vat_box(&nov, "3"), (dec("1101.75"), dec("55.09"), Decimal::ZERO), "imported services, self-assessed");
    // The viewer reads the books but changes nothing; nobody writes into the filed month.
    layla.get(&co.p("ledger/reports/trial-balance")).await;
    layla
        .fails(StatusCode::FORBIDDEN, "POST", &co.p("invoices"), Some(invoice(&souq, "2026-11-20", "AED", goods("1"))))
        .await;
    let locked = co
        .owner
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &co.p("expenses"),
            Some(expense("2026-10-20", "Late Supplier", None, "L-1", "office", "100", "0")),
        )
        .await;
    assert_eq!(locked["error"], "period_locked");
    // The owner sees the payroll postings; an accountant's books leave them out.
    let before = figures(&mut co.owner, &base, &now).await;

    // --- Full encrypted backup, restored into a new company -----------------------------------------------------
    let parts = export(&mut co.owner, &base).await;
    let target = co
        .owner
        .post(
            "/api/companies",
            json!({ "profile": profile("Al Noor Trading Restored LLC", "النور للتجارة", "100123456700003") }),
        )
        .await;
    let target = format!("/api/companies/{}", target["company"]["id"].as_str().unwrap());
    let done = restore(&mut co.owner, &target, &parts).await;
    assert_eq!(done["status"], "restored", "{done}");

    // The same invariants hold in the restored company, and every figure is identical.
    check_books(&mut co.owner, &target, &now, "restored", Expect { payroll_clear: true, ..Default::default() }).await;
    check_vat(&mut co.owner, &target, "2026-11-01", "2026-11-30", "restored November").await;
    let accounts = co.owner.get(&format!("{target}/bank/accounts")).await["accounts"].clone();
    let restored =
        |currency: &str| accounts.as_array().unwrap().iter().find(|a| a["currency"] == currency).map(id).unwrap();
    check_bank(&mut co.owner, &target, &restored("AED"), &now, closing, "restored bank").await;
    assert_eq!(check_usd(&mut co.owner, &target, &restored("USD"), &now).await, usd_code);
    let after = figures(&mut co.owner, &target, &now).await;
    for (k, v) in before.as_object().unwrap() {
        assert_eq!(v, &after[k], "{k} differs after the restore");
    }
    let filed = co.owner.get(&format!("{target}/filings/vat/2026-10-01")).await;
    assert_eq!(filed["status"], "filed", "the filed return and its lock come back");
    let locked = co
        .owner
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &format!("{target}/expenses"),
            Some(expense("2026-10-20", "Late Supplier", None, "L-1", "office", "100", "0")),
        )
        .await;
    assert_eq!(locked["error"], "period_locked");
    // Members are not part of a backup: the restoring owner holds the copy alone.
    assert_eq!(omar.call("GET", &target, None).await.0, StatusCode::NOT_FOUND);
}
