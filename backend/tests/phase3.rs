//! End-to-end test of phase 3: trash, document inbox, import/export.
//! `DATABASE_URL_TEST=postgres://… cargo test --test phase3` (skipped when unset).

mod common;

use axum::http::StatusCode;
use common::{Browser, fake_ai, test_config};
use fiscenvo::{AppState, app, trash};
use serde_json::{Value, json};

const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

fn profile(name: &str) -> Value {
    json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1234567", "legal_id_authority": "Dubai DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "Sheikh Zayed Road", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    })
}

#[tokio::test]
async fn trash_documents_import_export() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let (ai_url, _) = fake_ai().await;
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = ai_url;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), pw).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon Trading LLC") }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");

    // --- Trash: delete → hidden → listed → restored; purge after 30 days ---------------------------
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({
                "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" }
            })),
        )
        .await;
    let cust_id = customer["id"].as_str().unwrap().to_string();
    let line = json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" });
    let new_invoice = |date: &str| json!({ "kind": "invoice", "customer_id": cust_id, "issue_date": date, "currency": "AED", "payment_means": "30", "transaction_flags": "00000000", "lines": [line] });
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(new_invoice("2026-11-10"))).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices"), Some(new_invoice("2026-11-11"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", issued["id"].as_str().unwrap()), None).await;
    let (status, _) = ceo.call("DELETE", &format!("{base}/invoices/{}", issued["id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "issued invoices never go to the trash");
    ceo.ok("DELETE", &format!("{base}/invoices/{}", draft["id"].as_str().unwrap()), None).await;
    ceo.ok("DELETE", &format!("{base}/customers/{cust_id}"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/customers"), None).await, json!([]));
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len(), 1);
    let bin = ceo.ok("GET", &format!("{base}/trash"), None).await;
    let types: Vec<&str> = bin.as_array().unwrap().iter().map(|t| t["type"].as_str().unwrap()).collect();
    assert_eq!(types, vec!["customer", "invoice"], "newest first");
    assert_eq!(bin[0]["label"], "Oasis");
    assert_eq!(bin[0]["deleted_by"], "Aisha");
    let (status, _) = ceo.call("POST", &format!("{base}/trash/customer/{cust_id}/purge"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no manual 'delete forever'");
    ceo.ok("POST", &format!("{base}/trash/customer/{cust_id}/restore"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/customers"), None).await[0]["name"], "Oasis");
    // Simulate 31 days passing for the trashed draft.
    sqlx::query("UPDATE invoices SET deleted_at = now() - interval '31 days' WHERE id = $1::uuid")
        .bind(draft["id"].as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert!(trash::purge(&db).await.unwrap() >= 1);
    assert_eq!(ceo.ok("GET", &format!("{base}/trash"), None).await, json!([]));

    // --- Document inbox: upload a receipt photo, parse with AI, save as an expense ------------------
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/documents"),
            Some(json!({ "filename": "x.svg", "file": "data:image/svg+xml;base64,PHN2Zy8+" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "only photos and PDFs");
    let doc = ceo
        .ok("POST", &format!("{base}/documents"), Some(json!({ "filename": "C:\\scans\\dewa.png", "file": PNG })))
        .await;
    assert_eq!((doc["status"].as_str(), doc["filename"].as_str()), (Some("new"), Some("dewa.png")));
    let doc_id = doc["id"].as_str().unwrap().to_string();
    let (status, _) = ceo.call("POST", &format!("{base}/documents/{doc_id}/parse"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "AI must be switched on first");
    // Results read on the user's device are re-validated by the server like cloud AI output.
    let raw = json!({ "supplier_name": "DEWA", "supplier_trn": "12345", "date": "2026-10-05", "net_amount": "1,000.00",
                      "vat_amount": "50.00", "category": "utilities", "confidence": "high", "notes": "ok" });
    let (status, _) = ceo
        .call("PUT", &format!("{base}/documents/{doc_id}/parsed"), Some(json!({ "raw": raw, "engine": "magic" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let local =
        ceo.ok("PUT", &format!("{base}/documents/{doc_id}/parsed"), Some(json!({ "raw": raw, "engine": "ocr" }))).await;
    assert_eq!(local["status"], "parsed");
    assert_eq!(local["parsed"]["engine"], "ocr");
    assert_eq!(local["parsed"]["suggestion"]["net_amount"], "1000.00");
    assert!(local["parsed"]["suggestion"].get("supplier_trn").is_none(), "invalid TRN dropped");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let parsed = ceo.ok("POST", &format!("{base}/documents/{doc_id}/parse"), None).await;
    assert_eq!(parsed["status"], "parsed");
    let mut expense = parsed["parsed"]["suggestion"].clone();
    assert_eq!(expense["supplier_trn"], "100111222333003");
    expense["description"] = json!("Electricity October");
    let converted =
        ceo.ok("POST", &format!("{base}/documents/{doc_id}/convert"), Some(json!({ "expense": expense }))).await;
    assert_eq!(converted["document"]["status"], "converted");
    assert_eq!(converted["expense"]["has_attachment"], true, "the original file travels with the expense");
    let (status, _) = ceo
        .call("GET", &format!("{base}/expenses/{}/attachment", converted["expense"]["id"].as_str().unwrap()), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) =
        ceo.call("POST", &format!("{base}/documents/{doc_id}/convert"), Some(json!({ "expense": expense }))).await;
    assert_eq!(status, StatusCode::CONFLICT, "a document converts once");

    // --- Import from another app (rows already mapped by the browser) -----------------------------
    let rows = json!([
        { "kind": "business", "name": "Zeta Foods", "legal_name": "Zeta Foods LLC", "trn": "100555666777003",
          "address": { "street": "Al Wasl Rd", "city": "Dubai", "emirate": "DXB", "country": "AE" } },
        { "kind": "business", "name": "oasis", "legal_name": "Duplicate by name",
          "address": { "street": "x", "city": "y", "emirate": "AUH", "country": "AE" } },
        { "kind": "business", "name": "Broken", "trn": "123", "address": { "street": "x", "city": "y", "country": "AE" } },
        { "kind": "business", "name": "Riyadh Co", "legal_name": "Riyadh Co", "address": { "street": "King Fahd Rd", "city": "Riyadh", "region": "Riyadh", "country": "SA" } }
    ]);
    let dry = ceo.ok("POST", &format!("{base}/import/customers"), Some(json!({ "rows": rows, "dry_run": true }))).await;
    assert_eq!((dry["created"]["customers"].as_u64(), dry["skipped"].as_u64()), (Some(2), Some(1)));
    assert_eq!(dry["errors"][0]["row"], 2, "0-based index into rows");
    assert_eq!(dry["errors"][0]["fields"]["trn"], "invalid_trn");
    assert_eq!(
        ceo.ok("GET", &format!("{base}/customers"), None).await.as_array().unwrap().len(),
        1,
        "dry run creates nothing"
    );
    ceo.ok("POST", &format!("{base}/import/customers"), Some(json!({ "rows": rows }))).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/customers"), None).await.as_array().unwrap().len(), 3);
    let exp_rows = json!([
        { "date": "2026-11-03", "supplier_name": "Etisalat", "supplier_trn": "100222333444003", "document_number": "E-1", "description": "Internet",
          "category": "utilities", "currency": "AED", "net_amount": "500", "vat_amount": "25", "treatment": "standard", "recoverable_percent": "100" },
        { "date": "2026-11-03", "supplier_name": "Etisalat", "supplier_trn": "100222333444003", "document_number": "E-1", "description": "Internet (dup)",
          "category": "utilities", "currency": "AED", "net_amount": "500", "vat_amount": "25", "treatment": "standard", "recoverable_percent": "100" }
    ]);
    let r = ceo.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": exp_rows }))).await;
    assert_eq!((r["created"]["expenses"].as_u64(), r["skipped"].as_u64()), (Some(1), Some(1)));

    // --- CSV export and full backup → restore into a second company --------------------------------
    let (status, csv) = ceo.call("GET", &format!("{base}/export/customers.csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.as_str().unwrap().starts_with('\u{feff}') && csv.as_str().unwrap().contains("Zeta Foods"));
    let (status, _) =
        ceo.call("POST", &format!("{base}/export"), Some(json!({ "password": "wrong password!!" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "backup needs the password");
    let backup = ceo.ok("POST", &format!("{base}/export"), Some(json!({ "password": pw }))).await;
    assert_eq!(backup["format"], "fiscenvo/backup");
    assert_eq!(backup["invoices"].as_array().unwrap().len(), 1);

    let cid2 = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon Two LLC") }))).await["company"]
        ["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base2 = format!("/api/companies/{cid2}");
    let dry =
        ceo.ok("POST", &format!("{base2}/import/backup"), Some(json!({ "backup": backup, "dry_run": true }))).await;
    assert_eq!(dry["created"], json!({ "customers": 3, "invoices": 1, "expenses": 2 }), "{dry}");
    ceo.ok("POST", &format!("{base2}/import/backup"), Some(json!({ "backup": backup }))).await;
    let again = ceo.ok("POST", &format!("{base2}/import/backup"), Some(json!({ "backup": backup }))).await;
    assert_eq!(again["created"], json!({ "customers": 0, "invoices": 0, "expenses": 0 }), "re-importing is idempotent");
    let invoices2 = ceo.ok("GET", &format!("{base2}/invoices"), None).await;
    assert_eq!(invoices2[0]["number"], "INV-00001", "issued invoices keep their numbers");
    // Numbering continues after the imported invoice.
    let customers2 = ceo.ok("GET", &format!("{base2}/customers"), None).await;
    let oasis2 = customers2.as_array().unwrap().iter().find(|c| c["name"] == "Oasis").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut inv = new_invoice("2026-12-01");
    inv["customer_id"] = json!(oasis2);
    let d2 = ceo.ok("POST", &format!("{base2}/invoices"), Some(inv)).await;
    let i2 = ceo.ok("POST", &format!("{base2}/invoices/{}/issue", d2["id"].as_str().unwrap()), None).await;
    assert_eq!(i2["number"], "INV-00002");
    let (status, xml) =
        ceo.call("GET", &format!("{base2}/invoices/{}/xml", invoices2[0]["id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        xml.as_str().unwrap().contains("<cbc:ID>INV-00001</cbc:ID>"),
        "imported issued invoice still renders its e-invoice"
    );

    // --- Key rotation covers documents ------------------------------------------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let (status, _) = ceo.call("GET", &format!("{base}/documents/{doc_id}/file"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ceo.ok("GET", &format!("{base}/documents"), None).await[0]["status"], "converted");
}
