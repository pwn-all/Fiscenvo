//! Sales to consumers (B2C, docs/E-INVOICING.md): a simplified tax invoice that is numbered and counted
//! in the VAT return but is not an e-invoice, so it is never sent to the ASP; B2B rules stay as they were.
//! `DATABASE_URL_TEST=postgres://… cargo test --test b2c` (skipped when unset).
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use serde_json::json;

#[tokio::test]
async fn consumer_sales_are_vat_documents_but_not_einvoices() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // A provider that counts what reaches it.
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let asp = axum::Router::new().route(
        "/documents",
        axum::routing::post(move || {
            let n = h.fetch_add(1, Ordering::SeqCst) + 1;
            async move { axum::Json(json!({ "id": format!("ASP-{n}"), "status": "submitted" })) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let asp_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, asp).await.unwrap() });
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("b2c-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(json!({ "provider": "http", "endpoint_url": asp_url }))).await;
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    // E-invoicing from the start of 2027 (voluntarily: the books here show no Revenue for the first phase).
    ceo.ok("PUT", &format!("{base}/einvoicing/profile"), Some(json!({ "voluntary_from": "2027-01-01" }))).await;

    let customer = |kind: &str, name: &str, trn: Option<&str>| {
        json!({ "kind": kind, "name": name, "legal_name": name, "trn": trn,
                "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })
    };
    let mut ids = Vec::new();
    for body in [
        customer("individual", "Shopify customers", None),
        customer("business", "Oasis Retail LLC", None),
        customer("individual", "Omar (sole trader)", Some("100765432100003")),
    ] {
        ids.push(ceo.ok("POST", &format!("{base}/customers"), Some(body)).await["id"].as_str().unwrap().to_string());
    }
    let [consumer, firm, sole] = <[String; 3]>::try_from(ids).unwrap();
    let draft = |customer: &str| {
        json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2027-01-05", "currency": "AED",
                "lines": [{ "description": "T-shirt", "item_type": "G", "hs_code": "61091000", "quantity": "2",
                            "unit_code": "H87", "unit_price": "50", "tax_category": "S" }] })
    };

    // --- A consumer: a simplified tax invoice, numbered, never sent ------------------------------
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&consumer))).await;
    let id = d["id"].as_str().unwrap().to_string();
    assert_eq!(d["b2c"], true, "the draft says what issuing it makes");
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{id}"), None).await["b2c"], true);
    let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    assert_eq!((issued["status"].as_str(), issued["b2c"].as_bool()), (Some("issued"), Some(true)));
    assert!(issued["number"].as_str().unwrap().ends_with("00001"));
    assert_eq!(issued["type_code"], "380");
    for path in ["submit", "xml"] {
        let method = if path == "xml" { "GET" } else { "POST" };
        let (status, err) = ceo.call(method, &format!("{base}/invoices/{id}/{path}"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_einvoice")), "{path}");
    }
    let (status, _) = ceo.call("GET", &format!("{base}/invoices/{id}/pdf"), None).await;
    assert_eq!(status, StatusCode::OK);
    // Its credit note (dated in an earlier return) is a consumer document too. A draft is dated today: from 2027 that
    // would be the return below.
    let mut cn = ceo.ok("POST", &format!("{base}/invoices/{id}/credit-note"), None).await;
    assert_eq!(cn["b2c"], true);
    let cn_id = cn["id"].as_str().unwrap().to_string();
    cn["issue_date"] = json!("2026-12-31");
    ceo.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn)).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    assert_eq!((cn["b2c"].as_bool(), cn["type_code"].as_str()), (Some(true), Some("381")));
    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{cn_id}/submit"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // --- B2B: a business without a TIN is still refused; a registered individual is an e-invoice ---
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&firm))).await;
    assert_eq!(d["b2c"], false);
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["fields"]["customer.tin"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&sole))).await;
    let b2b = d["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{b2b}/issue"), None).await;
    assert_eq!(issued["b2c"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing reached the provider");

    // --- The VAT return counts it; only the B2B document is flagged as not sent -------------------
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    let boxes = vat["vat"]["boxes"].as_array().unwrap();
    // The company is in Dubai: 100 + 5 VAT to the consumer and the same to the sole trader.
    let dubai = boxes.iter().find(|b| b["box"] == "1b").unwrap();
    assert_eq!((dubai["amount"].as_str(), dubai["vat"].as_str()), (Some("200.00"), Some("10.00")), "{boxes:?}");
    assert_eq!(vat["vat"]["documents"]["invoices"], 2);
    let not_sent = vat["checks"].as_array().unwrap().iter().find(|c| c["code"] == "einvoice_not_sent").unwrap();
    assert_eq!(not_sent["refs"], json!([b2b]), "{not_sent}");

    // The B2B one goes to the provider as before.
    let sent = ceo.ok("POST", &format!("{base}/invoices/{b2b}/submit"), None).await;
    assert_eq!(sent["einvoice"]["status"], "submitted");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // --- A credit note follows the invoice it corrects, not the customer's data today -------------
    // Omar deregisters: a credit note on his e-invoice is still an e-invoice, so it needs his TIN.
    let mut omar = customer("individual", "Omar (sole trader)", None);
    ceo.ok("PUT", &format!("{base}/customers/{sole}"), Some(omar.clone())).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{b2b}/credit-note"), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    assert_eq!((status, err["fields"]["customer.tin"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    omar["tin"] = json!("1007654321");
    ceo.ok("PUT", &format!("{base}/customers/{sole}"), Some(omar)).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    assert_eq!((cn["b2c"].as_bool(), cn["type_code"].as_str()), (Some(false), Some("381")));

    // --- Only an issued invoice of the same customer passes its status on -------------------------
    // The consumer's credit note moved to a business is refused, not issued without the buyer checks.
    let cn = ceo.ok("POST", &format!("{base}/invoices/{id}/credit-note"), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    let mut moved = cn.clone();
    moved["customer_id"] = json!(firm);
    ceo.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(moved)).await;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    let refused = (status, err["fields"]["credit_note.original_invoice_id"].as_str());
    assert_eq!(refused, (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "{err}");
    // An ordinary invoice carrying a credit-note reference is checked as what it is.
    let mut tagged = draft(&firm);
    tagged["credit_note"] = json!({ "original_invoice_id": id, "reason_code": "DL8.61.1.C" });
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(tagged)).await;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["fields"]["customer.tin"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));

    // A summary invoice's credit note keeps the period it covers (ibr-138-ae).
    let mut summary = draft(&sole);
    summary["transaction_flags"] = json!("00010000");
    summary["period_start"] = json!("2026-12-01");
    summary["period_end"] = json!("2026-12-31");
    summary["supply_date"] = summary["period_end"].clone();
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(summary)).await;
    let id = d["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{id}/credit-note"), None).await;
    assert_eq!((cn["period_start"].as_str(), cn["period_end"].as_str()), (Some("2026-12-01"), Some("2026-12-31")));
}
