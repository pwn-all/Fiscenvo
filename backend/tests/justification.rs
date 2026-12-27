//! Answering a bank's "what was this payment for?": from a bank line matched to an invoice with a
//! contract, one PDF (cover letter, invoice, contract) and a ZIP of the originals; what is missing when
//! nothing is linked; an AI draft from the facts only. Rules: docs/CRM.md.
mod common;

use axum::http::StatusCode;
use axum::{Json, routing::post};
use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const CSV: &str = "Account Statement\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
05/12/2026;\"TT FROM OASIS RETAIL INV-00001\";R1;;1,050.00;2,050.00\n\
08/12/2026;TRANSFER FROM UNKNOWN;R5;;700.00;2,750.00\n\
09/12/2026;TRANSFER TO GULF SUPPLIES;R6;250.00;;2,500.00\n";

async fn download(app: &axum::Router, b: &Browser, path: &str, body: Value) -> (StatusCode, String, Vec<u8>) {
    let req = b.request("POST", path, &body.to_string(), true);
    let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
    let status = res.status();
    let kind = res.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    (status, kind, axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec())
}

/// Fake Anthropic provider writing the letter (it must only be sent the facts).
async fn fake_writer() -> String {
    let router = axum::Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| async move {
            let facts = body["messages"][0]["content"].to_string();
            let letter = json!({ "letter_en": format!("Dear Sir or Madam, about INV-00001 ({}).", facts.contains("INV-00001")),
                                 "letter_ar": "السادة المحترمون" });
            Json(json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": letter.to_string() }] }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

#[tokio::test]
async fn bank_payment_justification() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = fake_writer().await;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("justify-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "bank": { "iban": "AE070331234567890123456" },
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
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
                         "legal_id_type": "TL", "legal_id": "CN-1234567", "legal_id_authority": "DET",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "1000", "tax_category": "S" }] })),
        )
        .await;
    let invoice = ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let invoice_id = invoice["id"].as_str().unwrap().to_string();
    let acc = ceo
        .ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main", "opening_balance": "1000" })))
        .await;
    let imported = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts/{}/import", acc["id"].as_str().unwrap()),
            Some(json!({ "content": CSV, "filename": "statement" })),
        )
        .await;
    assert_eq!(imported["automation"]["invoices"], 1, "R1 matched to INV-00001: {imported}");
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let line = |r: &str| {
        lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == r).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (matched, unknown) = (line("R1"), line("R5"));

    // --- Nothing linked: what is missing ----------------------------------------------------------------
    let f = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "bank_tx_id": unknown }))).await;
    assert_eq!(f["missing"], json!(["invoice", "contract"]));
    assert!(f["letter_en"].as_str().unwrap().contains("[describe the goods or services]"), "gaps stay visible");
    // Money out is described as paid, never as received.
    let f = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "bank_tx_id": line("R6") }))).await;
    let (en, ar) = (f["letter_en"].as_str().unwrap(), f["letter_ar"].as_str().unwrap());
    assert_eq!(f["payment"]["direction"], "out");
    assert!(en.contains("paid on 2026-12-09 (reference R6) to ") && !en.contains("received"), "{en}");
    assert!(!ar.contains("مستلمة") && !en.contains("our customer"), "{ar}");
    // An invoice with no payment recorded: due, not received.
    let open = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-12-01", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Design", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "200", "tax_category": "S" }] })),
        )
        .await;
    let open = ceo.ok("POST", &format!("{base}/invoices/{}/issue", open["id"].as_str().unwrap()), None).await;
    let f = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "invoice_id": open["id"] }))).await;
    let en = f["letter_en"].as_str().unwrap();
    assert!(en.contains("due from Oasis Retail LLC") && !en.contains("received"), "{en}");
    assert!(!f["letter_ar"].as_str().unwrap().contains("مستلمة"));

    // Applying a credit on issue clears both documents without a receipt or refund.
    let cn = ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", open["id"].as_str().unwrap()), None).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{}/issue", cn["id"].as_str().unwrap()), None).await;
    for doc in [&open, &cn] {
        let f = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "invoice_id": doc["id"] }))).await;
        let (en, ar) = (f["letter_en"].as_str().unwrap(), f["letter_ar"].as_str().unwrap());
        assert!(en.contains("credit applied") && !en.contains(" due ") && !en.contains("received"), "{en}");
        assert!(!ar.contains("المستحقة") && !ar.contains("مستلمة"), "{ar}");
        assert_eq!(f["invoices"][0]["due"], "0.00");
    }

    // --- Invoice without a contract: the customer's contracts are offered -------------------------------
    let pdf = {
        let req = ceo.request("GET", &format!("{base}/invoices/{invoice_id}/pdf"), "", true);
        let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
        axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()
    };
    let data_url = format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(&pdf));
    let contract = ceo
        .ok(
            "POST",
            &format!("{base}/contracts"),
            Some(json!({ "file": data_url, "filename": "supply.pdf", "customer_id": customer, "title": "Supply agreement",
                         "start_date": "2026-01-01" })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let f = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "bank_tx_id": matched }))).await;
    assert_eq!(f["missing"], json!(["contract"]));
    assert_eq!(f["candidates"][0]["id"], contract, "offered for linking");

    // --- Linked: complete facts and letter -------------------------------------------------------------
    ceo.ok("PUT", &format!("{base}/contracts/{contract}"), Some(json!({ "invoice_ids": [invoice_id] }))).await;
    let f = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "bank_tx_id": matched }))).await;
    assert_eq!(f["missing"], json!([]));
    assert_eq!((f["payment"]["amount"].as_str(), f["payment"]["reference"].as_str()), (Some("1050.00"), Some("R1")));
    assert_eq!(f["customer"]["trn"], "100765432100003");
    let letter = f["letter_en"].as_str().unwrap();
    for part in ["INV-00001", "Supply agreement", "AED 1050.00", "TRN 100765432100003", "Falcon Trading LLC"] {
        assert!(letter.contains(part), "{part} in {letter}");
    }
    assert!(f["letter_ar"].as_str().unwrap().contains("INV-00001"));
    // The same from the invoice payment instead of the bank line.
    let by_invoice = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "invoice_id": invoice_id }))).await;
    assert_eq!(
        (by_invoice["invoices"][0]["number"].as_str(), by_invoice["contracts"][0]["id"].as_str()),
        (Some("INV-00001"), Some(contract.as_str()))
    );

    // --- One PDF: cover letter, invoice, contract --------------------------------------------------------
    let (status, kind, bundle) = download(
        &app,
        &ceo,
        &format!("{base}/justification/pdf"),
        json!({ "bank_tx_id": matched, "letter_en": "Edited letter", "letter_ar": "رسالة معدلة" }),
    )
    .await;
    assert_eq!((status, kind.as_str()), (StatusCode::OK, "application/pdf"));
    let pages = |b: &[u8]| krilla::pdf::Pdf::new(b.to_vec()).unwrap().pages().len();
    assert_eq!(pages(&bundle), 1 + pages(&pdf) + pages(&pdf), "cover + invoice + contract");

    // --- A ZIP of the originals ----------------------------------------------------------------------------
    let (status, kind, zip) =
        download(&app, &ceo, &format!("{base}/justification/zip"), json!({ "bank_tx_id": matched })).await;
    assert_eq!((status, kind.as_str()), (StatusCode::OK, "application/zip"));
    assert!(zip.starts_with(b"PK\x03\x04"));
    let names = String::from_utf8_lossy(&zip);
    for n in ["letter.txt", "INV-00001.pdf", "supply.pdf"] {
        assert!(names.contains(n), "{n} in the archive");
    }

    // --- AI draft: only with AI on, from the facts ----------------------------------------------------------
    let (status, _) =
        ceo.call("POST", &format!("{base}/justification/draft"), Some(json!({ "bank_tx_id": matched }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "AI is off");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let d = ceo.ok("POST", &format!("{base}/justification/draft"), Some(json!({ "bank_tx_id": matched }))).await;
    assert!(d["letter_en"].as_str().unwrap().contains("(true)"), "the facts were sent: {d}");

    // The assistant and MCP get the tools through the registry.
    for t in ["prepare_payment_justification", "list_contracts", "create_deal", "add_customer_note", "list_my_tasks"] {
        assert!(fiscenvo::registry::find(t).is_some(), "{t}");
    }
}
