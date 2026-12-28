//! Contracts: an encrypted file plus terms, AI-read suggestions a person confirms, links to invoices,
//! notice and expiry reminders, roles and the trash. Rules: docs/CRM.md.
mod common;

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::{Json, routing::post};
use base64::Engine;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, contracts};
use serde_json::{Value, json};

/// Fake Anthropic provider that reads any contract the same way and records what it was sent.
async fn fake_reader(
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
) -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let router = axum::Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            s.lock().unwrap().push(body);
            started.notify_one();
            let release = release.clone();
            async move {
                release.notified().await;
                let terms = json!({ "title": "Supply agreement", "parties": "Falcon Trading LLC and Oasis Retail LLC",
                                    "subject": "Shop fit-out works", "value": "48,000.00", "currency": "aed",
                                    "start_date": "2026-01-01", "end_date": "2026-12-31", "renewal": "auto",
                                    "notice_days": "60", "confidence": "high", "notes": null, "extra": "ignored" });
                Json(json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": terms.to_string() }] }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

#[tokio::test]
async fn contracts_files_terms_and_reminders() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (ai_url, ai_seen) = fake_reader(started.clone(), release.clone()).await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    cfg.ai_anthropic_url = ai_url;
    let state = AppState::new(db.clone(), cfg);
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    let email = format!("contracts-{run}@falcon.ae");
    ceo.register("Aisha", &email, pw).await;
    verify_email(&mut ceo, &inbox, &email).await;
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
    // A real PDF to use as the contract file.
    let (_, pdf) = {
        let req = ceo.request("GET", &format!("{base}/invoices/{invoice_id}/pdf"), "", true);
        let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec();
        ((), bytes)
    };
    assert!(pdf.starts_with(b"%PDF"));
    let data_url = format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(&pdf));

    // --- Upload: sealed file, validated terms -------------------------------------------------------
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/contracts"),
            Some(json!({ "file": "data:text/plain;base64,aGVsbG8=", "customer_id": customer })),
        )
        .await;
    assert_eq!((status, err["fields"]["file"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_image")));
    let (status, err) = ceo
        .call("POST", &format!("{base}/contracts"), Some(json!({ "file": data_url, "filename": "oasis.pdf" })))
        .await;
    assert_eq!((status, err["fields"]["customer_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let c = ceo
        .ok(
            "POST",
            &format!("{base}/contracts"),
            Some(json!({ "file": data_url, "filename": "C:\\docs\\oasis.pdf", "customer_id": customer })),
        )
        .await;
    let contract = c["id"].as_str().unwrap().to_string();
    assert_eq!(
        (c["title"].as_str(), c["filename"].as_str(), c["state"].as_str()),
        (Some("oasis.pdf"), Some("oasis.pdf"), Some("active"))
    );
    let raw: Vec<u8> = sqlx::query_scalar("SELECT file_enc FROM contracts WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&contract).unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!raw.windows(4).any(|w| w == b"%PDF"), "the file is encrypted at rest");
    let back = {
        let req = ceo.request("GET", &format!("{base}/contracts/{contract}/file"), "", true);
        let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
        axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()
    };
    assert_eq!(back, pdf);

    // --- AI reads the terms; only a suggestion until confirmed ----------------------------------------
    let (status, err) = ceo.call("POST", &format!("{base}/contracts/{contract}/read"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "AI is off: {err}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    // An edit committed while extraction is in flight keeps its value, expiry and reminder.
    let mut tab = ceo.clone();
    let path = format!("{base}/contracts/{contract}");
    let (read, ()) = tokio::join!(async { ceo.ok("POST", &format!("{path}/read"), None).await }, async {
        tokio::time::timeout(std::time::Duration::from_secs(10), started.notified()).await.unwrap();
        tab.ok("PUT", &path, Some(json!({"value":"150000","currency":"AED","end_date":"2027-12-31","notice_days":30})))
            .await;
        sqlx::query("UPDATE contracts SET reminded_on = CURRENT_DATE WHERE id = $1")
            .bind(contract.parse::<uuid::Uuid>().unwrap())
            .execute(&db)
            .await
            .unwrap();
        release.notify_one();
    });
    assert_eq!(read["value"], "150000");
    let saved = ceo.ok("GET", &path, None).await;
    assert_eq!(saved["end_date"], "2027-12-31");
    assert_eq!(saved["notice_days"], 30);
    let intact: bool = sqlx::query_scalar(
        "SELECT notice_date = DATE '2027-12-01' AND reminded_on IS NOT NULL FROM contracts WHERE id=$1",
    )
    .bind(contract.parse::<uuid::Uuid>().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(intact);
    let sug = &read["suggestion"];
    assert_eq!(
        (sug["value"].as_str(), sug["currency"].as_str(), sug["notice_days"].as_u64()),
        (Some("48000.00"), Some("AED"), Some(60))
    );
    assert!(sug.get("extra").is_none(), "unknown fields are dropped");
    assert_eq!(read["title"], "oasis.pdf", "nothing changes until a person confirms");
    let sent = ai_seen.lock().unwrap().last().unwrap().to_string();
    assert!(sent.contains("\"document\""), "the PDF went to the AI as a document");
    let confirmed = ceo
        .ok(
            "PUT",
            &format!("{base}/contracts/{contract}"),
            Some(json!({ "title": "Supply agreement", "subject": "Shop fit-out works", "value": "48000", "currency": "AED",
                         "start_date": "2026-01-01", "end_date": "2026-12-31", "renewal": "auto", "notice_days": 60,
                         "invoice_ids": [invoice_id] })),
        )
        .await;
    assert!(confirmed["suggestion"].is_null());
    assert_eq!(confirmed["invoice_ids"][0], invoice_id);
    let (status, err) =
        ceo.call("PUT", &format!("{base}/contracts/{contract}"), Some(json!({ "start_date": "2027-01-01" }))).await;
    assert_eq!((status, err["fields"]["end_date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("before_start")));
    let linked = ceo.ok("GET", &format!("{base}/contracts?invoice_id={invoice_id}"), None).await;
    assert_eq!(linked.as_array().unwrap().len(), 1);

    // --- One customer's contract never reaches another's e-invoice -------------------------------------
    let palm = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Palm", "legal_name": "Palm LLC", "trn": "100999888700003",
                         "address": { "street": "Corniche", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .clone();
    let path = format!("{base}/contracts/{contract}");
    let bill = |to: &Value| {
        json!({ "kind": "invoice", "customer_id": to, "issue_date": "2026-12-01", "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000",
                "lines": [{ "description": "Support", "item_type": "S", "quantity": "1", "unit_code": "C62",
                            "unit_price": "1000", "tax_category": "S" }] })
    };
    let mut drafts = Vec::new();
    for _ in 0..2 {
        let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(bill(&json!(customer)))).await;
        drafts.push(draft["id"].as_str().unwrap().to_string());
    }
    let ids = json!([invoice_id, drafts[0], drafts[1]]);
    ceo.ok("PUT", &path, Some(json!({ "invoice_ids": ids }))).await;
    // The second draft becomes Palm's: its link goes, and its e-invoice names no contract.
    ceo.ok("PUT", &format!("{base}/invoices/{}", drafts[1]), Some(bill(&palm))).await;
    assert_eq!(ceo.ok("GET", &path, None).await["invoice_ids"], json!([invoice_id, drafts[0]]));
    for (draft, named) in drafts.iter().zip([true, false]) {
        ceo.ok("POST", &format!("{base}/invoices/{draft}/issue"), None).await;
        let xml = ceo.ok("GET", &format!("{base}/invoices/{draft}/xml"), None).await;
        let xml = xml.as_str().unwrap();
        assert_eq!(xml.contains("ContractDocumentReference"), named, "{xml}");
        assert_eq!(xml.contains("Supply agreement"), named);
    }
    // Nor is it linked again, by hand either.
    let (status, err) = ceo.call("PUT", &path, Some(json!({ "invoice_ids": [drafts[1]] }))).await;
    assert_eq!(
        (status, err["fields"]["invoice_ids"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("other_customer"))
    );
    let f = ceo.ok("POST", &format!("{base}/justification"), Some(json!({ "invoice_id": drafts[1] }))).await;
    assert_eq!(f["contracts"], json!([]), "a bank asking about Palm's payment sees no contract of another");
    // The contract becomes Palm's: the invoices of its former customer are not.
    let moved = ceo.ok("PUT", &path, Some(json!({ "customer_id": palm }))).await;
    assert_eq!(moved["invoice_ids"], json!([]));
    ceo.ok("PUT", &path, Some(json!({ "customer_id": customer, "invoice_ids": [invoice_id] }))).await;

    // --- Suppliers, expiry state ----------------------------------------------------------------------
    let supplier = ceo
        .ok(
            "POST",
            &format!("{base}/contracts"),
            Some(json!({ "file": data_url, "filename": "lease.pdf", "party": "supplier", "supplier_name": "Emaar Properties",
                         "title": "Office lease", "start_date": "2024-01-01", "end_date": "2025-12-31" })),
        )
        .await;
    assert_eq!((supplier["party"].as_str(), supplier["state"].as_str()), (Some("supplier"), Some("expired")));

    // --- A linked document deleted since: the contract is extended all the same; the link stays while the document is in
    // the trash and goes once it is deleted for good --------------------------------------------------
    let expense = json!({ "date": "2026-12-01", "supplier_name": "Emaar Properties", "supplier_country": "AE",
        "description": "Rent", "category": "rent", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
        "treatment": "standard", "recoverable_percent": "100", "payment_method": "bank_transfer" });
    let expense = ceo.ok("POST", &format!("{base}/expenses"), Some(expense)).await["id"].clone();
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(bill(&json!(customer)))).await["id"].clone();
    let lease = format!("{base}/contracts/{}", supplier["id"].as_str().unwrap());
    for (path, field, gone, left, trash) in [
        (&lease, "expense_ids", &expense, json!([]), "expenses"),
        (&path, "invoice_ids", &draft, json!([invoice_id]), "invoices"),
    ] {
        let mut ids = left.as_array().unwrap().clone();
        ids.push(gone.clone());
        ceo.ok("PUT", path, Some(json!({ field: ids }))).await;
        ceo.ok("DELETE", &format!("{base}/{trash}/{}", gone.as_str().unwrap()), None).await;
        let extended = ceo.ok("PUT", path, Some(json!({ "end_date": "2027-12-31", field: ids }))).await;
        assert_eq!((extended["end_date"].as_str(), &extended[field]), (Some("2027-12-31"), &json!(ids)));
        sqlx::query(if trash == "expenses" {
            "DELETE FROM expenses WHERE id = $1::uuid"
        } else {
            "DELETE FROM invoices WHERE id = $1::uuid"
        })
        .bind(gone.as_str().unwrap())
        .execute(&db)
        .await
        .unwrap();
        let extended = ceo.ok("PUT", path, Some(json!({ "end_date": "2028-12-31", field: ids }))).await;
        assert_eq!((extended["end_date"].as_str(), &extended[field]), (Some("2028-12-31"), &left));
        let (status, err) = ceo.call("PUT", path, Some(json!({ field: ids }))).await;
        let got = (status, err["fields"][field].as_str());
        assert_eq!(got, (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "a link made now: {err}");
    }

    // The contract becomes Palm's while a draft for its former customer is in the trash: restored, that is not Palm's.
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(bill(&json!(customer)))).await["id"].clone();
    ceo.ok("PUT", &path, Some(json!({ "invoice_ids": [draft] }))).await;
    ceo.ok("DELETE", &format!("{base}/invoices/{}", draft.as_str().unwrap()), None).await;
    assert_eq!(ceo.ok("PUT", &path, Some(json!({ "customer_id": palm }))).await["invoice_ids"], json!([]));
    ceo.ok("PUT", &path, Some(json!({ "customer_id": customer, "invoice_ids": [invoice_id] }))).await;

    // --- One that renews by itself runs on by its own length, its reminders too -------------------------
    let now = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let year = now.year();
    let auto = json!({ "file": data_url, "filename": "care.pdf", "customer_id": customer, "title": "Maintenance",
        "start_date": "2024-01-01", "end_date": "2024-12-31", "renewal": "auto", "notice_days": 60 });
    let auto = ceo.ok("POST", &format!("{base}/contracts"), Some(auto)).await;
    // From 2 November on, the notice that comes next is of the next year's term.
    let noticed = if (u8::from(now.month()), now.day()) > (11, 1) { year + 1 } else { year };
    let (term, notice) = (format!("{year}-12-31"), format!("{noticed}-11-01"));
    assert_eq!(
        (auto["state"].as_str(), auto["end_date"].as_str(), auto["term_end"].as_str(), auto["notice_date"].as_str()),
        (Some("active"), Some("2024-12-31"), Some(&*term), Some(&*notice))
    );
    let auto: uuid::Uuid = auto["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE contracts SET end_date = DATE '2024-12-31', notice_date = DATE '2024-11-01' WHERE id = $1")
        .bind(auto)
        .execute(&db)
        .await
        .unwrap();
    ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    let stored: (time::Date, time::Date) = sqlx::query_as("SELECT end_date, notice_date FROM contracts WHERE id = $1")
        .bind(auto)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!((stored.0.to_string(), stored.1.to_string()), (term, notice), "moved on by the company's next visit");
    // Out of the way of the reminders below, on whatever day this runs.
    ceo.ok("DELETE", &format!("{base}/contracts/{auto}"), None).await;

    // --- Reminders: notice date within a week, once ---------------------------------------------------
    let today = time::OffsetDateTime::now_utc().date();
    let soon = today + time::Duration::days(3);
    ceo.ok(
        "PUT",
        &format!("{base}/contracts/{contract}"),
        Some(json!({ "start_date": "2026-01-01", "end_date": (soon + time::Duration::days(60)).to_string(), "notice_days": 60 })),
    )
    .await;
    // null clears a term (and its reminder dates); an absent field keeps it.
    let cleared = ceo
        .ok(
            "PUT",
            &format!("{base}/contracts/{contract}"),
            Some(json!({ "end_date": null, "notice_days": null, "subject": null })),
        )
        .await;
    assert_eq!(
        (cleared["end_date"].is_null(), cleared["notice_days"].is_null(), cleared["subject"].is_null()),
        (true, true, true),
        "{cleared}"
    );
    assert_eq!((cleared["start_date"].as_str(), cleared["value"].as_str()), (Some("2026-01-01"), Some("48000")));
    let stored: (Option<time::Date>, Option<time::Date>) =
        sqlx::query_as("SELECT end_date, notice_date FROM contracts WHERE id = $1")
            .bind(contract.parse::<uuid::Uuid>().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(stored, (None, None), "no reminder for a cleared end date");
    ceo.ok(
        "PUT",
        &format!("{base}/contracts/{contract}"),
        Some(json!({ "end_date": (soon + time::Duration::days(60)).to_string(), "notice_days": 60 })),
    )
    .await;
    // Without a mail server the reminder is not spent: it goes out once there is one.
    let unmailed = AppState::new(db.clone(), test_config(std::env::var("DATABASE_URL_TEST").unwrap()));
    assert_eq!(contracts::send_reminders(&unmailed).await.unwrap(), 0);
    let before = inbox.lock().unwrap().len();
    assert!(contracts::send_reminders(&state).await.unwrap() >= 1);
    assert_eq!(contracts::send_reminders(&state).await.unwrap(), 0, "not again this week");
    let mut got = None;
    for _ in 0..100 {
        got = inbox.lock().unwrap()[before..].iter().find(|m| m.contains(&email)).cloned();
        if got.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let mail = common::decode_mail(&got.expect("reminder emailed to the owner"));
    assert!(mail.contains("notice date") && !mail.contains("Supply agreement"), "no contract titles in email");

    // --- Timeline, roles, trash ---------------------------------------------------------------------
    let timeline = ceo.ok("GET", &format!("{base}/customers/{customer}/timeline"), None).await;
    assert!(timeline.as_array().unwrap().iter().any(|e| e["type"] == "contract" && e["title"] == "Supply agreement"));
    let mut viewer = Browser::new(&app);
    let viewer_email = format!("viewer-{run}@falcon.ae");
    let token = ceo
        .ok("POST", &format!("{base}/invitations"), Some(json!({ "email": viewer_email, "role": "viewer" })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    viewer.register("Vera", &viewer_email, pw).await;
    verify_email(&mut viewer, &inbox, &viewer_email).await;
    viewer.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    assert_eq!(viewer.ok("GET", &format!("{base}/contracts"), None).await.as_array().unwrap().len(), 2);
    let (status, _) = viewer
        .call("POST", &format!("{base}/contracts"), Some(json!({ "file": data_url, "customer_id": customer })))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let after = {
        let req = ceo.request("GET", &format!("{base}/contracts/{contract}/file"), "", true);
        let res = tower::ServiceExt::oneshot(app.clone(), req).await.unwrap();
        axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()
    };
    assert_eq!(after, pdf, "the file survives key rotation");
    ceo.ok("DELETE", &format!("{base}/contracts/{contract}"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/contracts"), None).await.as_array().unwrap().len(), 1);
    ceo.ok("POST", &format!("{base}/trash/contract/{contract}/restore"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/contracts"), None).await.as_array().unwrap().len(), 2);
}
