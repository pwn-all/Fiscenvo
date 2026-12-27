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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    let imported = json!({
        "currency": "USD", "treatment": "reverse_charge", "total_amount": "100.10", "vat_amount": "0",
        "lines": [
            {"description":"Hosting","net_amount":"100.10","vat_amount":"0","treatment":"reverse_charge"},
            {"description":"Setup","net_amount":"0","treatment":"zero"}
        ]
    });
    let local =
        ceo.ok("PUT", &format!("{base}/documents/{doc_id}/parsed"), Some(json!({"raw":imported,"engine":"ocr"}))).await;
    let service = &local["parsed"]["suggestion"];
    assert_eq!(service["net_amount"], "100.10");
    assert_eq!(service["vat_amount"], "5.005");
    assert_eq!(service["lines"][0]["vat_amount"], "5.005");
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
    // Two tabs (or a double click) convert at once: one expense.
    let (path, body) = (format!("{base}/documents/{doc_id}/convert"), json!({ "expense": expense }));
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(ceo.call("POST", &path, Some(body.clone())), tab.call("POST", &path, Some(body)));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    let converted = if a.0 == StatusCode::OK { a.1 } else { b.1 };
    let dewa = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    assert_eq!(dewa.as_array().unwrap().iter().filter(|e| e["description"] == "Electricity October").count(), 1);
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
        // The same row again: the document twice (rows that differ would be its lines), skipped as a duplicate.
        { "date": "2026-11-03", "supplier_name": "Etisalat", "supplier_trn": "100222333444003", "document_number": "E-1", "description": "Internet",
          "category": "utilities", "currency": "AED", "net_amount": "500", "vat_amount": "25", "treatment": "standard", "recoverable_percent": "100" }
    ]);
    let r = ceo.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": exp_rows }))).await;
    assert_eq!((r["created"]["expenses"].as_u64(), r["skipped"].as_u64()), (Some(1), Some(1)));
    // A credit note settles the invoice it corrects: one applied-credit entry links both documents.
    let iid = issued["id"].as_str().unwrap();
    ceo.ok(
        "POST",
        &format!("{base}/automation-rules"),
        Some(json!({"name":"Settled","object":"invoice","event":"paid",
        "actions":[{"kind":"task","text":"Close account"}]})),
    )
    .await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{iid}/credit-note"), None).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{}/issue", cn["id"].as_str().unwrap()), None).await;
    assert_eq!(cn["payments"][0]["applied_with"], iid);
    let settled: i64 =
        sqlx::query_scalar("SELECT count(*) FROM automation_events WHERE record_id=$1::uuid AND event='paid'")
            .bind(iid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(settled, 1);

    // --- CSV export and full backup → restore into a second company --------------------------------
    let (status, csv) = ceo.call("GET", &format!("{base}/export/customers.csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.as_str().unwrap().starts_with('\u{feff}') && csv.as_str().unwrap().contains("Zeta Foods"));
    let (status, _) =
        ceo.call("POST", &format!("{base}/export"), Some(json!({ "password": "wrong password!!" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "backup needs the password");
    let backup = ceo.ok("POST", &format!("{base}/export"), Some(json!({ "password": pw }))).await;
    assert_eq!(backup["format"], "fiscenvo/backup");
    assert_eq!(backup["invoices"].as_array().unwrap().len(), 2);

    let cid2 = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon Two LLC") }))).await["company"]
        ["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base2 = format!("/api/companies/{cid2}");
    // A row-by-row merge must not remove the hold on the credit by restoring just one side.
    let mut pending = backup.clone();
    pending["expenses"] = json!([]);
    let notes = pending["invoices"].as_array_mut().unwrap();
    let credit_id = notes.iter().find(|r| r["kind"] == "credit_note").unwrap()["id"].clone();
    let payment_id = uuid::Uuid::new_v4();
    for r in notes {
        r["doc"]["payments"] = json!([]);
        if r["kind"] == "invoice" {
            r["doc"]["payments"] = json!([{"id":payment_id,"method":"48","amount":"100","date":"2026-11-03","online":true,"provider":"stripe","reference":"charge"}]);
            r["doc"]["online_refunds"] = json!([{"id":uuid::Uuid::new_v4(),"credit_note_id":credit_id,"payment_id":payment_id,"provider":"stripe","amount":"100","status":"pending","payment_reference":"charge","created_at":"2026-11-03T08:30:00Z"}]);
        }
    }
    for dry_run in [true, false] {
        let (status, result) = ceo
            .call("POST", &format!("{base2}/import/backup"), Some(json!({"backup":pending,"dry_run":dry_run})))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{result}");
        assert_eq!(result["error"], "pending_backup_refund");
    }
    assert_eq!(ceo.ok("GET", &format!("{base2}/invoices"), None).await, json!([]));
    // Closed history can travel with the documents once the old credit id is replaced.
    let restored = ceo.ok("POST", "/api/companies", Some(json!({"profile":profile("Falcon Refunds LLC")}))).await;
    let target = format!("/api/companies/{}", restored["company"]["id"].as_str().unwrap());
    let rows = pending["invoices"].as_array_mut().unwrap();
    let inv = rows.iter_mut().find(|r| r["kind"] == "invoice").unwrap();
    inv["doc"]["online_refunds"][0]["status"] = json!("failed");
    let saved = ceo.ok("POST", &format!("{target}/import/backup"), Some(json!({"backup":pending}))).await;
    assert_eq!(saved["created"]["invoices"], 2, "{saved}");
    let docs = ceo.ok("GET", &format!("{target}/invoices"), None).await;
    let cn = docs.as_array().unwrap().iter().find(|d| d["kind"] == "credit_note").unwrap()["id"].as_str().unwrap();
    assert_ne!(credit_id, cn);
    let history = ceo.ok("GET", &format!("{target}/invoices/{cn}"), None).await;
    assert_eq!(history["online_refunds"][0]["credit_note_id"], cn);

    let dry =
        ceo.ok("POST", &format!("{base2}/import/backup"), Some(json!({ "backup": backup, "dry_run": true }))).await;
    assert_eq!(dry["created"], json!({ "customers": 3, "invoices": 2, "expenses": 2 }), "{dry}");
    ceo.ok("POST", &format!("{base2}/import/backup"), Some(json!({ "backup": backup }))).await;
    let again = ceo.ok("POST", &format!("{base2}/import/backup"), Some(json!({ "backup": backup }))).await;
    assert_eq!(again["created"], json!({ "customers": 0, "invoices": 0, "expenses": 0 }), "re-importing is idempotent");
    let invoices2 = ceo.ok("GET", &format!("{base2}/invoices"), None).await;
    let restored = |n: &str| {
        let found = invoices2.as_array().unwrap().iter().find(|i| i["number"] == n);
        found.expect("issued invoices keep their numbers")["id"].as_str().unwrap().to_string()
    };
    let (inv2_id, cn2_id) = (restored("INV-00001"), restored("CN-00001"));
    // The restored documents point at each other, so the applied credit can be undone.
    let cn2 = ceo.ok("GET", &format!("{base2}/invoices/{cn2_id}"), None).await;
    assert_eq!(cn2["credit_note"]["original_invoice_id"], inv2_id.as_str());
    assert_eq!(cn2["payments"][0]["applied_with"], inv2_id.as_str());
    let pid = cn2["payments"][0]["id"].as_str().unwrap();
    let undone = ceo.ok("DELETE", &format!("{base2}/invoices/{inv2_id}/payments/{pid}"), None).await;
    assert_eq!(undone["totals"]["due"], "1050.00");
    assert_eq!(ceo.ok("GET", &format!("{base2}/invoices/{cn2_id}"), None).await["payments"], json!([]));

    // Both buyers were removed before export. Only the original frozen buyer may use the credit.
    let restored = ceo.ok("POST", "/api/companies", Some(json!({"profile":profile("Falcon Three LLC")}))).await;
    let third = format!("/api/companies/{}", restored["company"]["id"].as_str().unwrap());
    let mut detached = backup.clone();
    detached["customers"] = json!([]);
    detached["expenses"] = json!([]);
    let rows = detached["invoices"].as_array_mut().unwrap();
    for r in rows.iter_mut() {
        r["doc"]["payments"] = json!([]);
    }
    let mut other = rows.iter().find(|r| r["kind"] == "invoice").unwrap().clone();
    let buyer = uuid::Uuid::new_v4();
    other["id"] = json!(uuid::Uuid::new_v4());
    other["number"] = json!("INV-00002");
    other["doc"]["uuid"] = json!(uuid::Uuid::new_v4());
    other["doc"]["customer_id"] = json!(buyer);
    other["doc"]["customer"]["id"] = json!(buyer);
    other["doc"]["customer"]["name"] = json!("Different buyer");
    other["doc"]["customer"]["trn"] = json!("100112233444003");
    rows.push(other);
    let r = ceo.ok("POST", &format!("{third}/import/backup"), Some(json!({"backup":detached}))).await;
    assert_eq!(r["created"]["invoices"], 3, "{r}");
    let docs = ceo.ok("GET", &format!("{third}/invoices"), None).await;
    let by_number =
        |number: &str| docs.as_array().unwrap().iter().find(|d| d["number"] == number).unwrap()["id"].as_str().unwrap();
    let apply = format!("{third}/invoices/{}/apply-credit", by_number("CN-00001"));
    let (status, _) = ceo.call("POST", &apply, Some(json!({"invoice_id":by_number("INV-00002")}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    ceo.ok("POST", &apply, Some(json!({"invoice_id":by_number("INV-00001")}))).await;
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
    let (status, xml) = ceo.call("GET", &format!("{base2}/invoices/{inv2_id}/xml"), None).await;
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

/// A grey `w` × `h` PNG.
fn png(w: u32, h: u32) -> Vec<u8> {
    use std::io::Write;
    let chunk = |out: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend(kind);
        out.extend(data);
        out.extend(crc.sum().to_be_bytes());
    };
    let mut header = [w.to_be_bytes(), h.to_be_bytes()].concat();
    header.extend([8, 0, 0, 0, 0]);
    let rows: Vec<u8> = (0..h).flat_map(|_| std::iter::once(0).chain(std::iter::repeat_n(128, w as usize))).collect();
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&rows).unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &z.finish().unwrap());
    chunk(&mut out, b"IEND", &[]);
    out
}

/// B005 (FTA Decision 4/2026 Art. 2): photos of the pages of one paper document become one PDF, every page in the order
/// taken, with its page count; it converts to a purchase whose file is that PDF and whose versions show the pages.
#[tokio::test]
async fn pages_photographed_one_by_one_make_one_document() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pages-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile("Falcon Trading LLC") }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let docs = format!("/api/companies/{cid}/documents");
    let page = |w: u32| {
        format!(
            "data:image/png;base64,{}",
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png(w, 4))
        )
    };
    let doc =
        ceo.ok("POST", &docs, Some(json!({ "filename": "IMG_0001.jpg", "pages": [page(7), page(9), page(8)] }))).await;
    assert_eq!(
        (&doc["mime"], &doc["pages"], &doc["filename"]),
        (&json!("application/pdf"), &json!(3), &json!("IMG_0001.pdf"))
    );
    let res = tower::ServiceExt::oneshot(
        app.clone(),
        ceo.request("GET", &format!("{docs}/{}/file", doc["id"].as_str().unwrap()), "", true),
    )
    .await
    .unwrap();
    let pdf = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8_lossy(&pdf);
    assert_eq!(text.matches("/Type/Page").count() - text.matches("/Type/Pages").count(), 3);
    let at = |w: u32| text.find(&format!("/Width {w}")).unwrap();
    assert!(at(7) < at(9) && at(9) < at(8), "in the order photographed");

    // Each page is checked like a file, the count too; a PDF is not a page.
    let pdf_page = "data:application/pdf;base64,JVBERi0xLjQK";
    for (body, field, want) in [
        (json!({ "filename": "x.jpg", "pages": [page(7), pdf_page] }), "pages.1", "invalid_image"),
        (json!({ "filename": "x.jpg", "pages": [page(7), "data:image/png;base64,AAAA"] }), "pages.1", "invalid_image"),
        (json!({ "filename": "x.jpg", "pages": vec![page(1); 31] }), "pages", "too_long"),
        (json!({ "filename": "x.jpg", "pages": [page(7)], "file": PNG }), "file", "invalid"),
    ] {
        let (status, err) = ceo.call("POST", &docs, Some(body)).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(want)), "{err}");
    }

    // Saved as a purchase: the PDF is its file, the first version, with its pages.
    let expense = json!({ "date": "2026-11-12", "supplier_name": "Office Mart", "supplier_trn": "100765432100003",
        "description": "Office supplies", "category": "office", "currency": "AED", "net_amount": "100", "vat_amount": "5",
        "treatment": "standard", "recoverable_percent": "100" });
    let converted = ceo
        .ok("POST", &format!("{docs}/{}/convert", doc["id"].as_str().unwrap()), Some(json!({ "expense": expense })))
        .await;
    let eid = converted["expense"]["id"].as_str().unwrap();
    let versions = ceo.ok("GET", &format!("/api/companies/{cid}/expenses/{eid}/attachments"), None).await;
    assert_eq!(versions.as_array().unwrap().len(), 1);
    assert_eq!(
        (&versions[0]["pages"], &versions[0]["type"], &versions[0]["current"]),
        (&json!(3), &json!("application/pdf"), &json!(true))
    );
    let sha = fiscenvo::crypto::hex(&fiscenvo::crypto::sha256(&pdf));
    assert_eq!(versions[0]["sha256"], sha, "the same PDF, byte for byte");
}
