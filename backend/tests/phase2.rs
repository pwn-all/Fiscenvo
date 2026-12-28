//! End-to-end test of phase 2: expenses, VAT/CT filings workflow, email (fake SMTP), AI (fake providers).
//!
//! `DATABASE_URL_TEST=postgres://… cargo test --test phase2` (skipped when unset).
//! Dates are derived from today's date so the test does not expire.

mod common;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use common::{Browser, fake_ai, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::filings::{self, Settings};
use fiscenvo::{AppState, app};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use time::Duration;
use tokio::sync::Notify;

fn profile() -> Value {
    json!({
        "legal_name": "Falcon Trading L.L.C", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1234567",
        "legal_id_authority": "Dubai DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "Sheikh Zayed Road", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    })
}

fn find_box<'a>(filing: &'a Value, id: &str) -> &'a Value {
    filing["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == id).unwrap()
}

#[tokio::test]
async fn expenses_filings_email_and_ai() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let (ai_url, ai_seen) = fake_ai().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    cfg.ai_anthropic_url = ai_url.clone();
    cfg.ai_openai_url = ai_url.clone();
    cfg.ai_qwen_url = ai_url.clone();
    cfg.ai_deepseek_url = ai_url.clone();
    let state = AppState::new(db.clone(), cfg);
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";

    let mut ceo = Browser::new(&app);
    ceo.register("Aisha CEO", &format!("ceo-{run}@falcon.ae"), pw).await;
    verify_email(&mut ceo, &inbox, &format!("ceo-{run}@falcon.ae")).await;
    let (_, health) = ceo.send(ceo.request("GET", "/api/health", "", false)).await;
    assert_eq!(health["email"], true);
    // Build identity, public like the version: a test binary is a community build, with its own checksum.
    let build = &health["build"];
    assert_eq!(
        (build["version"].as_str(), build["official"].as_bool()),
        (Some(env!("CARGO_PKG_VERSION")), Some(false))
    );
    assert_eq!(build["product"], fiscenvo::version::product());
    assert_eq!(build["binary_sha256"].as_str().map(str::len), Some(64));
    assert!(build["commit"].is_string() && build["built"].is_string());
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");

    // --- Tax calendar: quarterly VAT, stagger anchored on 1 Feb; CT year = calendar year -------------
    assert_eq!(ceo.ok("GET", &format!("{base}/filings"), None).await["configured"], false);
    let (status, _) = ceo
        .call(
            "PUT",
            &format!("{base}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-02-15", "ct_year_end_month": 12 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "mid-month registration needs its assigned period end");
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-02-01", "ct_year_end_month": 12, "reminders": true }))).await;
    let settings = Settings {
        vat_months: 3,
        vat_anchor: time::macros::date!(2026 - 02 - 01),
        vat_first_end: None,
        vat_changes: vec![],
        vat_final: None,
        ct_year_end_month: 12,
        reminders: true,
        ct_first: None,
        ct_uae_formation: false,
        ct_transitions: vec![],
        tourist_refunds: false,
        rc_declarations: "refuse".into(),
        holidays: Default::default(),
    };
    let today = filings::today();
    let p = filings::vat_period(&settings, filings::vat_period(&settings, today).start - Duration::days(1)); // last ended period
    let d = |offset: i64| (p.start + Duration::days(offset)).to_string();
    let overview = ceo.ok("GET", &format!("{base}/filings"), None).await;
    let listed = |o: &Value| o["vat"].as_array().unwrap().iter().any(|f| f["period_start"] == p.start.to_string());
    // Periods due before the company joined are hidden (filed elsewhere) until someone works on them here.
    assert_eq!(listed(&overview), p.due >= today, "{overview}");

    // --- Sales in the period -------------------------------------------------------------------------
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
    let line = |price: &str, cat: &str| json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": cat });
    // Dated in the last ended period: from the company's e-invoicing go-live (2027) an earlier date needs its reason.
    for (lines, day) in [(vec![line("10000", "S"), line("2000", "Z")], 5), (vec![line("4000", "S")], 20)] {
        let inv = ceo
            .ok("POST", &format!("{base}/invoices"), Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": d(day), "issue_date_reason": "Entered after the period for this scenario", "currency": "AED", "payment_means": "30", "transaction_flags": "00000000", "lines": lines })))
            .await;
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", inv["id"].as_str().unwrap()), None).await;
    }

    // --- Purchases --------------------------------------------------------------------------------------
    let expense = |body: Value| {
        let mut e = json!({ "date": d(10), "supplier_name": "Supplier", "description": "Purchase", "category": "other", "currency": "AED",
                            "net_amount": "1000", "vat_amount": "50", "treatment": "standard", "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        e
    };
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense(json!({ "supplier_trn": "100111222333003", "category": "rent" }))),
    )
    .await;
    let ent = ceo
        .ok("POST", &format!("{base}/expenses"), Some(expense(json!({ "supplier_trn": "100111222333003", "category": "entertainment", "net_amount": "500", "vat_amount": "25", "recoverable_percent": "0", "document_number": "EXP-ENT" }))))
        .await;
    let no_trn = ceo
        .ok("POST", &format!("{base}/expenses"), Some(expense(json!({ "net_amount": "200", "vat_amount": "10" }))))
        .await;
    ceo.ok("POST", &format!("{base}/expenses"), Some(expense(json!({ "treatment": "reverse_charge", "supplier_country": "US", "currency": "USD", "exchange_rate": "3.6725", "net_amount": "1000", "vat_amount": "50" })))).await;
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense(
            json!({ "treatment": "import_goods", "supplier_country": "CN", "net_amount": "3000", "vat_amount": "150" }),
        )),
    )
    .await;
    let (status, _) =
        ceo.call("POST", &format!("{base}/expenses"), Some(expense(json!({ "treatment": "exempt" })))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "exempt purchase with VAT is refused");
    let png = format!("data:image/png;base64,{}", base64_png());
    ceo.ok(
        "PUT",
        &format!("{base}/expenses/{}/attachment", no_trn["id"].as_str().unwrap()),
        Some(json!({ "file": png })),
    )
    .await;
    let (status, att) =
        ceo.call("GET", &format!("{base}/expenses/{}/attachment", no_trn["id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK, "{att}");

    // --- VAT 201 prefill ------------------------------------------------------------------------------
    let fpath = format!("{base}/filings/vat/{}", p.start);
    let f = ceo.ok("GET", &fpath, None).await;
    assert_eq!(f["status"], "open");
    assert_eq!(find_box(&f, "1b")["amount"], "14000.00", "Dubai standard-rated sales");
    assert_eq!(find_box(&f, "1b")["vat"], "700.00");
    assert_eq!(find_box(&f, "4")["amount"], "2000.00");
    assert_eq!(find_box(&f, "3")["amount"], "3672.50", "imported services, self-assessed");
    assert_eq!(find_box(&f, "3")["vat"], "183.63");
    assert_eq!(find_box(&f, "6")["vat"], "150.00");
    assert_eq!(find_box(&f, "9")["vat"], "60.00", "rent 50 + no-TRN 10; entertainment blocked");
    assert_eq!(find_box(&f, "10")["vat"], "333.63");
    assert_eq!(find_box(&f, "12")["vat"], "1033.63");
    assert_eq!(find_box(&f, "13")["vat"], "393.63");
    assert_eq!(f["vat"]["payable"], "640.00");
    let codes: Vec<&str> = f["checks"].as_array().unwrap().iter().map(|c| c["code"].as_str().unwrap()).collect();
    assert!(codes.contains(&"expense_missing_trn"), "{codes:?}");

    let (status, _) = ceo.call("PUT", &fpath, Some(json!({ "adjustments": { "1b": "25" } }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "output adjustments can only reduce tax");
    let (status, err) = ceo.call("PUT", &fpath, Some(json!({ "adjustments": { "8": "0.00", "11": "0.00" } }))).await;
    assert_eq!((status, err["fields"]["adjustments.8"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    // An input-tax adjustment may be positive, in box 9's column, the only input one (EmaraTax has none in box 10); the
    // form sends every adjustable box, even on a notes-only save (box 10's as zero from a form loaded before).
    let adjustable = ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "7", "9", "10"];
    let mut adj: serde_json::Map<String, Value> = adjustable.iter().map(|b| (b.to_string(), json!("0.00"))).collect();
    adj["9"] = json!("25.00");
    adj["7"] = json!("12.00");
    let f = ceo.ok("PUT", &fpath, Some(json!({ "adjustments": adj, "notes": "Late reverse-charge claim" }))).await;
    assert_eq!(find_box(&f, "13")["vat"], "418.63");
    assert_eq!((&find_box(&f, "9")["adjustment"], &find_box(&f, "10")["adjustment"]), (&json!("25.00"), &Value::Null));
    // Box 7 has no adjustment column on the form: its adjustment is its VAT, counted once in box 8.
    assert_eq!((find_box(&f, "7")["vat"].as_str(), &find_box(&f, "7")["adjustment"]), (Some("12.00"), &Value::Null));
    assert_eq!(find_box(&f, "12")["vat"], "1045.63");
    let f = ceo
        .ok("PUT", &fpath, Some(json!({ "adjustments": { "1b": "-40.00" }, "notes": "Bad debt relief INV-7" })))
        .await;
    assert_eq!(f["vat"]["payable"], "600.00");
    assert!(listed(&ceo.ok("GET", &format!("{base}/filings"), None).await), "listed once work has started");

    // --- Review workflow: ask accountants by email, checklist, approve ----------------------------------
    ceo.ok("POST", &format!("{fpath}/request-review"), None).await;
    let review_mail = wait_mail(&inbox, "asks you to confirm").await;
    assert!(review_mail.contains(&format!("https://books.test/c/{cid}/tax/vat/{}", p.start)), "{review_mail}");
    let (status, err) = ceo.call("POST", &format!("{fpath}/approve"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("checklist_incomplete")));
    for item in filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{fpath}/confirm"), Some(json!({ "item": item, "confirmed": true }))).await;
    }
    let f = ceo.ok("POST", &format!("{fpath}/approve"), None).await;
    assert_eq!(f["status"], "approved");
    assert_eq!(f["changed_since_approval"], false);
    // A late change to the data is flagged against the approved snapshot.
    // Blocked entertainment VAT is in no VAT 201 box, so this edit does not change the return…
    ceo.ok(
        "PUT",
        &format!("{base}/expenses/{}", ent["id"].as_str().unwrap()),
        Some(expense(
            json!({ "category": "entertainment", "net_amount": "600", "vat_amount": "30", "recoverable_percent": "0" }),
        )),
    )
    .await;
    assert_eq!(ceo.ok("GET", &fpath, None).await["changed_since_approval"], false);
    // …but a change to a box-9 purchase is flagged against the approved snapshot.
    ceo.ok(
        "PUT",
        &format!("{base}/expenses/{}", no_trn["id"].as_str().unwrap()),
        Some(expense(json!({ "net_amount": "300", "vat_amount": "15" }))),
    )
    .await;
    assert_eq!(ceo.ok("GET", &fpath, None).await["changed_since_approval"], true);

    // --- AI: Claude review of the return, ChatGPT reading a receipt -------------------------------------
    let (status, _) = ceo.call("POST", &format!("{fpath}/ai-review"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "AI is off by default");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let (status, _) =
        ceo.call("PUT", &format!("{base}/ai"), Some(json!({ "provider": "anthropic", "api_key": "sk-test" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "consent is required");
    let ai = ceo
        .ok(
            "PUT",
            &format!("{base}/ai"),
            Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
        )
        .await;
    assert_eq!(
        (ai["model"].as_str(), ai["has_api_key"].as_bool()),
        (Some("claude-haiku-5-5"), Some(true)),
        "cheapest model by default"
    );
    let f = ceo.ok("POST", &format!("{fpath}/ai-review"), None).await;
    assert_eq!(f["ai_review"]["findings"][0]["severity"], "warning");
    {
        let seen = ai_seen.lock().unwrap();
        let (headers, body) = seen.last().unwrap();
        assert_eq!(headers["x-api-key"], "sk-test");
        assert_eq!(headers["anthropic-version"], "2026-10-21");
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert!(body.get("fallbacks").is_none(), "Haiku 5.5 has no server-side fallback");
        assert_eq!(body["output_config"]["effort"], "medium");
        let sent = body["messages"][0]["content"][0]["text"].as_str().unwrap();
        assert!(!sent.contains("Oasis") && !sent.contains("Supplier"), "counterparty names are not sent to the AI");
    }
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "openai", "api_key": "sk-openai", "consent": true })),
    )
    .await;
    let ext = ceo.ok("POST", &format!("{base}/expenses/extract"), Some(json!({ "file": png }))).await;
    assert_eq!(ext["suggestion"]["supplier_trn"], "100111222333003", "TRN normalised and validated");
    assert_eq!(ext["suggestion"]["net_amount"], "1000.00");
    assert_eq!(ext["suggestion"]["category"], "utilities");
    {
        let seen = ai_seen.lock().unwrap();
        let (headers, body) = seen.last().unwrap();
        assert_eq!(headers["authorization"], "Bearer sk-openai");
        // OpenAI goes through the Responses API (structured output, nothing stored).
        assert_eq!((body["text"]["format"]["strict"].as_bool(), body["store"].as_bool()), (Some(true), Some(false)));
        assert!(body["input"][0]["content"].to_string().contains("data:image/png;base64,"));
    }
    // PDFs go to OpenAI as a file.
    let pdf = "data:application/pdf;base64,JVBERi0xLjQKJSVFT0YK";
    let ext = ceo.ok("POST", &format!("{base}/expenses/extract"), Some(json!({ "file": pdf }))).await;
    assert_eq!(ext["suggestion"]["net_amount"], "1000.00");
    {
        let seen = ai_seen.lock().unwrap();
        let file = &seen.last().unwrap().1["input"][0]["content"];
        assert!(file.to_string().contains("input_file") && file.to_string().contains("data:application/pdf;base64,"));
    }
    // Qwen: chat completions with a strict schema; images only.
    let qwen = ceo
        .ok("PUT", &format!("{base}/ai"), Some(json!({ "provider": "qwen", "api_key": "sk-ws-qwen", "consent": true })))
        .await;
    assert_eq!(qwen["model"], "qwen3.8-flash", "economy model by default");
    let ext = ceo.ok("POST", &format!("{base}/expenses/extract"), Some(json!({ "file": png }))).await;
    assert_eq!(ext["suggestion"]["net_amount"], "1000.00");
    {
        let seen = ai_seen.lock().unwrap();
        let (headers, body) = seen.last().unwrap();
        assert_eq!(headers["authorization"], "Bearer sk-ws-qwen");
        assert_eq!(
            (body["model"].as_str(), body["response_format"]["json_schema"]["strict"].as_bool()),
            (Some("qwen3.8-flash"), Some(true))
        );
        assert!(body["messages"][1]["content"].to_string().contains("data:image/png;base64,"));
    }
    let (status, err) = ceo.call("POST", &format!("{base}/expenses/extract"), Some(json!({ "file": pdf }))).await;
    assert_eq!((status.as_u16(), err["fields"]["file"].as_str()), (422, Some("unsupported_for_provider")), "{err}");
    // DeepSeek: a receipt image goes to the model that reads images, whatever model is set.
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "deepseek", "model": "deepseek-v4-pro", "api_key": "sk-deepseek", "consent": true })),
    )
    .await;
    ceo.ok("POST", &format!("{base}/expenses/extract"), Some(json!({ "file": png }))).await;
    {
        let seen = ai_seen.lock().unwrap();
        let (headers, body) = seen.last().unwrap();
        assert_eq!(
            (headers["authorization"].to_str().unwrap(), body["model"].as_str()),
            ("Bearer sk-deepseek", Some("deepseek-flash"))
        );
    }

    // --- Export, file, period lock -----------------------------------------------------------------------
    let (status, csv) = ceo.call("GET", &format!("{fpath}/export?format=csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.as_str().unwrap().contains("\"9\",\"Standard rated expenses\""));
    let (status, _) = ceo.call("POST", &format!("{fpath}/submit"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "manual filing by default");
    // The books changed after approval (above): filing needs the approver to confirm the approved figures were filed.
    let filed = json!({ "reference": "FTA-VAT-2026-0001", "filed_at": today.to_string() });
    let (status, err) = ceo.call("POST", &format!("{fpath}/mark-filed"), Some(filed.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("changed_since_approval")));
    let mut confirmed = filed;
    confirmed["accept_changes"] = json!(true);
    let f = ceo.ok("POST", &format!("{fpath}/mark-filed"), Some(confirmed)).await;
    assert_eq!(f["status"], "filed");
    let (status, err) = ceo.call("POST", &format!("{base}/expenses"), Some(expense(json!({})))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let late = ceo
        .ok("POST", &format!("{base}/invoices"), Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": d(15), "currency": "AED", "payment_means": "30", "transaction_flags": "00000000", "lines": [line("100", "S")] })))
        .await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{}/issue", late["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let (status, _) = ceo.call("POST", &format!("{fpath}/reopen"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "a filed return cannot be reopened");

    // --- Corporate Tax estimate -----------------------------------------------------------------------------
    let ct = filings::ct_period(&settings, p.start);
    let c = ceo.ok("GET", &format!("{base}/filings/ct/{}", ct.start), None).await;
    assert_eq!(c["ct"]["sbr_eligible"], true);
    assert_eq!(c["ct"]["taxable_person"], true);
    assert_eq!(c["ct"]["basis"], "accrual");
    assert_eq!(
        c["ct"]["add_backs"]["client_entertainment_addback"], "315.00",
        "50% of client entertainment cost (600 + 30 blocked VAT)"
    );
    // Old manual keys are refused: losses and entertainment are now derived from the books.
    let (status, _) = ceo
        .call(
            "PUT",
            &format!("{base}/filings/ct/{}", ct.start),
            Some(json!({ "adjustments": { "tax_losses_used": "1" } })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let c = ceo
        .ok("PUT", &format!("{base}/filings/ct/{}", ct.start), Some(json!({ "sbr_elected": true, "adjustments": {} })))
        .await;
    assert_eq!((c["ct"]["tax_due"].as_str(), c["ct"]["sbr_elected"].as_bool()), (Some("0.00"), Some(true)));
    assert!(c["ct"]["tax_without_sbr"].is_string(), "the pack shows the tax without the relief");

    // --- Team member resets the password by email; the owner restores access -----------------------------
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("acct-{run}@falcon.ae"), "role": "accountant" })),
        )
        .await;
    assert_eq!(invite["emailed"], true);
    wait_mail(&inbox, "invited you").await;
    let mut acct = Browser::new(&app);
    acct.register("Omar", &format!("acct-{run}@falcon.ae"), pw).await;
    verify_email(&mut acct, &inbox, &format!("acct-{run}@falcon.ae")).await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (status, _) = acct
        .send(acct.request(
            "POST",
            "/api/auth/forgot",
            &json!({ "email": format!("acct-{run}@falcon.ae") }).to_string(),
            false,
        ))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let mail = wait_mail(&inbox, "/reset#").await;
    let token = mail.split("/reset#").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let mut fresh = Browser::new(&app);
    let mut body = fresh.device();
    body["token"] = json!(token);
    body["new_password"] = json!("a new long passphrase");
    let (status, res) = fresh.send(fresh.request("POST", "/api/auth/reset", &body.to_string(), false)).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let (status, _) = fresh.send(fresh.request("POST", "/api/auth/reset", &body.to_string(), false)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "reset links are single-use");
    // The reset wiped the old factor with the old keys: enrol a new one before anything else.
    fresh.enrol_totp(&format!("acct-{run}@falcon.ae"), "a new long passphrase").await;
    assert_eq!(fresh.ok("GET", "/api/me", None).await["companies"][0]["has_key"], false);
    wait_mail(&inbox, "Restore access").await;
    let acct_id = fresh.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/members/{acct_id}/regrant"), None).await;
    assert_eq!(fresh.ok("GET", &format!("{base}/expenses"), None).await.as_array().unwrap().len(), 5);

    // --- Key rotation re-encrypts expenses, attachments, filings and AI settings ---------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(ceo.ok("GET", &fpath, None).await["status"], "filed");
    assert_eq!(ceo.ok("GET", &format!("{base}/ai"), None).await["provider"], "deepseek");
    let (status, _) =
        ceo.call("GET", &format!("{base}/expenses/{}/attachment", no_trn["id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK);

    // Guard: every company-key-encrypted column must be covered by key rotation (team::rotate). Users, sessions and
    // webhook addresses (WEBHOOK_KEY) are not encrypted with the company key.
    let mut encrypted: Vec<String> = sqlx::query_scalar(
        "SELECT table_name || '.' || column_name FROM information_schema.columns WHERE table_schema = 'public' \
         AND data_type = 'bytea' AND (column_name = 'data' OR column_name LIKE '%\\_enc') AND table_name NOT IN ('users', 'sessions', 'webhook_endpoints')",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    encrypted.sort();
    assert_eq!(
        encrypted,
        fiscenvo::registry::rotated_columns(),
        "a new encrypted column must also be re-encrypted in team::rotate"
    );

    // --- Reminders: one email per stage, never twice ---------------------------------------------------------
    // Counted for this company only: the other tests' companies share the database and the run.
    let mine = "SELECT count(*) FROM reminder_log WHERE company_id = $1::uuid";
    filings::send_reminders(&state).await.unwrap();
    let first: i64 = sqlx::query_scalar(mine).bind(&cid).fetch_one(&db).await.unwrap();
    let expected = ["vat", "ct"]
        .iter()
        .flat_map(|kind| {
            let mut out = Vec::new();
            let mut cursor = filings::period_of(kind, &settings, today).start - Duration::days(1);
            for _ in 0..2 {
                let q = filings::period_of(kind, &settings, cursor);
                cursor = q.start - Duration::days(1);
                let filed = *kind == "vat" && q.start == p.start;
                let stale = (today - q.due).whole_days() > 60;
                if !filed && !stale && filings::stage(kind, &q, today).is_some() {
                    out.push(q);
                }
            }
            out
        })
        .count();
    assert!(first as usize >= expected, "sent {first}, expected at least {expected} for this company");
    filings::send_reminders(&state).await.unwrap();
    let again: i64 = sqlx::query_scalar(mine).bind(&cid).fetch_one(&db).await.unwrap();
    assert_eq!(again, first, "each stage is sent once");
}

/// Idempotency keys the fake integrator received.
static SUBMIT_KEYS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// A fake Anthropic API and tax integrator that answer only when the test releases them, so a review or a
/// submission can be held mid-call.
async fn held_ai() -> (String, Arc<Notify>, Arc<Notify>) {
    let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (a, r) = (arrived.clone(), release.clone());
    let (a2, r2) = (arrived.clone(), release.clone());
    let router = axum::Router::new()
        .route(
            "/v1/messages",
            axum::routing::post(move || {
                let (a, r) = (a.clone(), r.clone());
                async move {
                    a.notify_one();
                    r.notified().await;
                    let review =
                        json!({ "findings": [{ "severity": "info", "title": "OK", "detail": "Nothing found." }] });
                    axum::Json(json!({ "model": "claude-haiku-5-5", "stop_reason": "end_turn",
                                       "content": [{ "type": "text", "text": review.to_string() }] }))
                }
            }),
        )
        .route(
            "/returns",
            axum::routing::post(move |headers: axum::http::HeaderMap| {
                let (a, r) = (a2.clone(), r2.clone());
                let key = headers.get("idempotency-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                let filed = key.contains(":vat:2026-04-01:");
                SUBMIT_KEYS.lock().unwrap().push(key);
                async move {
                    a.notify_one();
                    r.notified().await;
                    if filed {
                        return axum::Json(json!({ "reference": "INT-2", "status": "filed" }));
                    }
                    axum::Json(json!({ "id": "INT-1", "status": "submitted" }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, arrived, release)
}

async fn approve(b: &mut Browser, fpath: &str) {
    for item in filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{fpath}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{fpath}/approve"), None).await;
}

/// Requests that read a return before it was filed (an AI review, a reopen) never write over the filing.
#[tokio::test]
async fn stale_filing_writes_never_unlock_a_filed_period() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (ai_url, arrived, release) = held_ai().await;
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = ai_url.clone();
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha CEO", &format!("race-{run}@falcon.ae"), "correct horse battery staple").await;
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await;
    let cid: uuid::Uuid = company["company"]["id"].as_str().unwrap().parse().unwrap();
    let base = format!("/api/companies/{cid}");
    let settings = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let locked = async |day: time::Date| filings::is_locked(&db, cid, Some(day)).await.unwrap();
    let hooks = format!("{base}/webhooks");
    let hook = ceo.ok("POST", &hooks, Some(json!({"url":ai_url,"events":["filing.filed"]}))).await;

    // An AI review started on the approved January return; the return is filed while the model answers.
    let jan = format!("{base}/filings/vat/2026-01-01");
    approve(&mut ceo, &jan).await;
    let (mut tab, path) = (ceo.clone(), format!("{jan}/ai-review"));
    let review = tokio::spawn(async move { tab.call("POST", &path, None).await });
    arrived.notified().await;
    ceo.ok("POST", &format!("{jan}/mark-filed"), Some(json!({ "reference": "FTA-VAT-1", "filed_at": "2026-02-20" })))
        .await;
    release.notify_one();
    let (status, err) = review.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{err}");
    let f = ceo.ok("GET", &jan, None).await;
    assert_eq!((f["status"].as_str(), f["filing"]["reference"].as_str()), (Some("filed"), Some("FTA-VAT-1")));
    assert!(locked(time::macros::date!(2026 - 01 - 15)).await);
    let (status, _) = ceo.call("POST", &format!("{jan}/ai-review"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "a filed return is not reviewed");

    // A reopen reads the approved February return, then waits on the row while the return is filed.
    let feb = format!("{base}/filings/vat/2026-02-01");
    approve(&mut ceo, &feb).await;
    let mut filing = db.begin().await.unwrap();
    sqlx::query(
        "SELECT 1 FROM filings WHERE company_id = $1 AND kind = 'vat' AND period_start = '2026-02-01' FOR UPDATE",
    )
    .bind(cid)
    .execute(&mut *filing)
    .await
    .unwrap();
    let (mut tab, path) = (ceo.clone(), format!("{feb}/reopen"));
    let reopen = tokio::spawn(async move { tab.call("POST", &path, None).await });
    let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                   AND wait_event_type = 'Lock' AND query LIKE '%filings%')";
    let until_waiting = async {
        while !sqlx::query_scalar::<_, bool>(waiting).fetch_one(&db).await.unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), until_waiting).await.expect("the reopen waits on the row");
    // What mark-filed commits, as far as the period lock is concerned.
    sqlx::query(
        "UPDATE filings SET status = 'filed', updated_at = now() \
         WHERE company_id = $1 AND kind = 'vat' AND period_start = '2026-02-01'",
    )
    .bind(cid)
    .execute(&mut *filing)
    .await
    .unwrap();
    filing.commit().await.unwrap();
    let (status, err) = reopen.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("filing_changed")), "{err}");
    assert!(locked(time::macros::date!(2026 - 02 - 15)).await);

    // The March return is reopened and approved again while the integrator answers: the answer is about
    // figures that are no longer the approved ones, so it is reported, not recorded.
    ceo.ok("PUT", &format!("{base}/filing-provider"), Some(json!({ "provider": "http", "endpoint_url": ai_url })))
        .await;
    let mar = format!("{base}/filings/vat/2026-03-01");
    approve(&mut ceo, &mar).await;
    let (mut tab, path) = (ceo.clone(), format!("{mar}/submit"));
    let submit = tokio::spawn(async move { tab.call("POST", &path, None).await });
    arrived.notified().await;
    ceo.ok("POST", &format!("{mar}/reopen"), None).await;
    ceo.ok("POST", &format!("{mar}/approve"), None).await;
    release.notify_one();
    let (status, err) = submit.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("filing_changed")), "{err}");
    let f = ceo.ok("GET", &mar, None).await;
    assert_eq!((f["status"].as_str(), &f["filing"]), (Some("approved"), &Value::Null), "{f}");

    // Submitting the new approval is a new request to the integrator, not a retry of the old one.
    release.notify_one();
    ceo.ok("POST", &format!("{mar}/submit"), None).await;
    let keys = SUBMIT_KEYS.lock().unwrap().clone();
    let (old, new) = (&keys[keys.len() - 2], &keys[keys.len() - 1]);
    assert!(old.contains(":vat:2026-03-01:") && old != new, "{keys:?}");

    // Reopening a return the integrator holds keeps its submission in the audit trail: the FTA may still file it.
    assert_eq!(ceo.ok("GET", &mar, None).await["status"], "submitted");
    ceo.ok("POST", &format!("{mar}/reopen"), None).await;
    let kept: Option<String> = sqlx::query_scalar(
        "SELECT details->'submission'->>'reference' FROM audit_log WHERE company_id = $1 AND action = 'filing.reopened' \
         AND details->>'period_start' = '2026-03-01' ORDER BY id DESC LIMIT 1",
    )
    .bind(cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(kept.as_deref(), Some("INT-1"));

    // Both ways of filing notify subscribers once. No event for a submission alone.
    let apr = format!("{base}/filings/vat/2026-04-01");
    approve(&mut ceo, &apr).await;
    release.notify_one();
    assert_eq!(ceo.ok("POST", &format!("{apr}/submit"), None).await["status"], "filed");
    // The integrator said the FTA has it: its filed mark is not taken back.
    let (status, err) = ceo.call("POST", &format!("{apr}/take-back"), Some(json!({ "reason": "By mistake" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("provider_confirmed")), "{err}");
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT e.data->>'period_start' FROM webhook_events e JOIN webhook_deliveries d ON d.event_id=e.id \
         WHERE e.company_id=$1 AND e.type='filing.filed' AND e.data->>'kind'='vat' AND e.data->>'status'='filed' \
         ORDER BY 1",
    )
    .bind(cid)
    .fetch_all(&db)
    .await
    .unwrap();
    ceo.ok("DELETE", &format!("{hooks}/{}", hook["endpoint"]["id"].as_str().unwrap()), None).await;
    assert_eq!(events, ["2026-01-01", "2026-04-01"]);
}

/// A 1×1 PNG.
fn base64_png() -> &'static str {
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="
}

/// B168: the AI review sends at most 300 documents of a kind, those the automatic checks flagged first whatever their
/// amount, and says what it covered: 300 of 301 purchases, the one left out and its value. The return's figures still
/// use every purchase.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ai_review_states_its_coverage() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (ai_url, ai_seen) = fake_ai().await;
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = ai_url;
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("cover-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let settings = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-11-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    let purchase = |n: usize, net: &str, vat: &str, treatment: &str| {
        json!({ "date": "2026-11-10", "supplier_name": "Gulf Paper", "document_number": format!("GP-{n}"), "description": "Paper",
                "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": treatment })
    };
    // 300 exempt purchases of AED 1,000 and up (no check flags them), written by four tabs at once.
    let mut tabs = Vec::new();
    for t in 0..4 {
        let (mut tab, base) = (ceo.clone(), base.clone());
        tabs.push(tokio::spawn(async move {
            for n in (t..300).step_by(4) {
                tab.ok("POST", &format!("{base}/expenses"), Some(purchase(n, &(1000 + n).to_string(), "0", "exempt")))
                    .await;
            }
        }));
    }
    for t in tabs {
        t.await.unwrap();
    }
    // One small standard-rated purchase without its tax invoice on file: flagged, so sent whatever its amount.
    let mut small = purchase(999, "10", "0.50", "standard");
    small["document_number"] = json!("SMALL-1");
    ceo.ok("POST", &format!("{base}/expenses"), Some(small)).await;
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let f = ceo.ok("POST", &format!("{base}/filings/vat/2026-11-01/ai-review"), None).await;
    let c = &f["ai_review"]["coverage"];
    assert_eq!(c["selection"], "flagged_then_largest");
    assert_eq!(
        (
            &c["purchases"]["total"],
            &c["purchases"]["reviewed"],
            &c["purchases"]["flagged"],
            &c["purchases"]["left_out"]
        ),
        (&json!(301), &json!(300), &json!(1), &json!(1)),
        "{c}"
    );
    let left: f64 = c["purchases"]["left_out_net_aed"].as_str().unwrap().parse().unwrap();
    assert_eq!(left, 1000.0, "the smallest exempt purchase (GP-0) is left out");
    assert_eq!((&c["sales"]["total"], &c["sales"]["reviewed"]), (&json!(0), &json!(0)));
    let sent = {
        let seen = ai_seen.lock().unwrap();
        let (_, body) = seen.last().unwrap();
        serde_json::from_str::<Value>(body["messages"][0]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let docs = sent["purchase_documents"].as_array().unwrap();
    assert_eq!(docs.len(), 300);
    assert_eq!(docs[0]["document_number"], "SMALL-1", "the flagged one first");
    assert!(!docs.iter().any(|d| d["document_number"] == "GP-0"));
    assert_eq!(sent["coverage"], *c, "the model is told it sees a sample");
    // The return itself counts every purchase: box 9 holds the small one's VAT.
    assert_eq!(find_box(&f, "9")["vat"], "0.50");
}

async fn approved_return_with_bridge() -> Option<(Browser, String, String, Arc<Notify>, Arc<Notify>)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    cfg.allow_insecure_asp = true;
    let app = app(AppState::new(db, cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Owner", &format!("vat-{run}@falcon.ae"), "correct horse battery staple").await;
    let made = b.ok("POST", "/api/companies", Some(json!({"profile":profile()}))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    b.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({"vat_period_months":3,
        "vat_first_period_start":"2026-01-01","ct_year_end_month":12})),
    )
    .await;
    let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (incoming, wait) = (arrived.clone(), release.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new().route(
        "/returns",
        axum::routing::post(move || async move {
            incoming.notify_one();
            wait.notified().await;
            axum::Json(json!({"status":"filed","reference":"FTA-VAT"}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    b.ok("PUT", &format!("{base}/filing-provider"), Some(json!({"provider":"http","endpoint_url":endpoint}))).await;
    let path = format!("{base}/filings/vat/2026-07-01");
    approve(&mut b, &path).await;
    Some((b, base, path, arrived, release))
}

async fn late_purchase(b: &mut Browser, base: &str) {
    b.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(json!({"date":"2026-09-10","supplier_name":"Workshop",
        "description":"Parts","category":"office","currency":"AED","net_amount":"100000",
        "vat_amount":"5000","treatment":"standard","recoverable_percent":"100"})),
    )
    .await;
}

#[tokio::test]
async fn stale_approval_is_rejected_before_the_integrator_receives_it() {
    let Some((mut b, base, path, arrived, release)) = approved_return_with_bridge().await else { return };
    late_purchase(&mut b, &base).await;
    release.notify_one();
    assert_eq!(b.ok("GET", &path, None).await["changed_since_approval"], true);
    let (status, err) = b.call("POST", &format!("{path}/submit"), None).await;
    assert!(tokio::time::timeout(std::time::Duration::from_millis(20), arrived.notified()).await.is_err());
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("changed_since_approval")));
    assert_eq!(b.ok("GET", &path, None).await["status"], "approved");
}

#[tokio::test]
async fn a_purchase_during_submission_preserves_the_receipt_for_confirmation() {
    let Some((mut b, base, path, arrived, release)) = approved_return_with_bridge().await else { return };
    let (mut tab, url) = (b.clone(), format!("{path}/submit"));
    let pending = tokio::spawn(async move { tab.call("POST", &url, None).await });
    tokio::time::timeout(std::time::Duration::from_secs(15), arrived.notified()).await.unwrap();
    late_purchase(&mut b, &base).await;
    release.notify_one();
    let (status, answer) = pending.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["status"], "submitted");
    let stored = b.ok("GET", &path, None).await;
    assert_eq!(stored["changed_since_approval"], true);
    assert_eq!(stored["integrator_answer"]["reference"], "FTA-VAT");
    assert!(stored["filing"]["filed_at"].is_null());
    let account = b.ok("GET", &format!("{base}/tax-account"), None).await;
    assert_eq!(account["entries"], json!([]));
}

#[tokio::test]
async fn integrator_cannot_submit_an_unfinished_period() {
    let Some((mut b, base, _, arrived, release)) = approved_return_with_bridge().await else { return };
    let year = fiscenvo::filings::today().year() + 1;
    let path = format!("{base}/filings/vat/{year}-01-01");
    approve(&mut b, &path).await;
    release.notify_one();
    let (status, err) = b.call("POST", &format!("{path}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_not_ended")));
    assert!(tokio::time::timeout(std::time::Duration::from_millis(20), arrived.notified()).await.is_err());
    assert_eq!(b.ok("GET", &path, None).await["status"], "approved");
}

/// The integrator's key stays with the provider and address it was given for, like the e-invoicing provider's: an admin
/// who points the filing provider at another host without a key sends the next return there without the saved one.
#[tokio::test]
async fn a_new_integrator_address_drops_the_saved_key() {
    let Some((mut b, base, path, _, _)) = approved_return_with_bridge().await else { return };
    let provider = format!("{base}/filing-provider");
    let old = b.ok("GET", &provider, None).await["endpoint_url"].clone();
    let with_key = json!({ "provider": "http", "endpoint_url": old, "api_key": "integrator-secret" });
    assert_eq!(b.ok("PUT", &provider, Some(with_key)).await["has_api_key"], true);
    let same = json!({ "provider": "http", "endpoint_url": old });
    assert_eq!(b.ok("PUT", &provider, Some(same)).await["has_api_key"], true, "kept for the same address");
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let log = seen.clone();
    let router = axum::Router::new().route(
        "/returns",
        axum::routing::post(move |headers: axum::http::HeaderMap| async move {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string);
            log.lock().unwrap().push(auth);
            axum::Json(json!({ "status": "submitted", "reference": "OTHER" }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let moved = json!({ "provider": "http", "endpoint_url": other });
    assert_eq!(b.ok("PUT", &provider, Some(moved)).await["has_api_key"], false);
    b.ok("POST", &format!("{path}/submit"), None).await;
    assert_eq!(*seen.lock().unwrap(), vec![None], "no bearer token sent to the new host");
}

/// The integrator's address is any admin's choice: an answer longer than 1 MiB is refused without being read to its
/// end, and of a shorter one only the known status and short texts are kept.
#[tokio::test]
async fn an_integrators_long_answer_is_refused_and_a_wordy_one_cut() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let Some((mut b, base, path, _, _)) = approved_return_with_bridge().await else { return };
    let (flood, sent) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
    let (on, count) = (flood.clone(), sent.clone());
    let router = axum::Router::new().route(
        "/returns",
        axum::routing::post(move || async move {
            if !on.load(Ordering::SeqCst) {
                let body = json!({ "status": "x".repeat(5000), "id": "i".repeat(5000), "message": "m".repeat(5000) });
                return axum::Json(body).into_response();
            }
            // 64 MiB of one text, as fast as it is taken.
            let chunk = axum::body::Bytes::from(vec![b'a'; 1 << 20]);
            let parts = futures_util::stream::iter(0..64).map(move |i| {
                count.fetch_add(1, Ordering::SeqCst);
                let start = axum::body::Bytes::from_static(br#"{"status":"submitted","message":""#);
                Ok::<_, std::io::Error>(if i == 0 { start } else { chunk.clone() })
            });
            axum::body::Body::from_stream(parts).into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    b.ok("PUT", &format!("{base}/filing-provider"), Some(json!({ "provider": "http", "endpoint_url": endpoint })))
        .await;
    let (status, err) = b.call("POST", &format!("{path}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("integrator_error")), "{err}");
    assert!(sent.load(Ordering::SeqCst) < 64, "not read to its end");
    assert_eq!(b.ok("GET", &path, None).await["status"], "approved");
    flood.store(false, Ordering::SeqCst);
    let out = b.ok("POST", &format!("{path}/submit"), None).await;
    assert_eq!(out["status"], "submitted", "an unknown status is only a receipt");
    assert_eq!(out["filing"]["message"].as_str().map(str::len), Some(500));
    assert_eq!(out["filing"]["reference"].as_str().map(str::len), Some(100));
}
