//! End-to-end API test against a real PostgreSQL database.
//!
//! Run with: `DATABASE_URL_TEST=postgres://user:pass@localhost/einv_test cargo test --test api_flow`
//! (skipped when the variable is not set).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use common::{Browser, emailed_code, fake_smtp, test_config, verify_email};
use fiscenvo::crypto;
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

#[test]
fn the_client_address_is_the_last_forwarded_hop() {
    let cfg = test_config(String::new());
    let mut headers = axum::http::HeaderMap::new();
    // A client's own header line first, the trusted proxy's appended after it.
    headers.append("x-forwarded-for", "203.0.113.9".parse().unwrap());
    headers.append("x-forwarded-for", "198.51.100.1, 192.0.2.7".parse().unwrap());
    assert_eq!(fiscenvo::auth::client_ip(&headers, None, &cfg), "192.0.2.7");
}

fn company_profile() -> Value {
    json!({
        "legal_name": "Falcon Trading L.L.C",
        "trade_name": "Falcon",
        "legal_form": "llc",
        "legal_id_type": "TL",
        "legal_id": "1234567",
        "legal_id_authority": "Dubai DET",
        "vat_registered": true,
        "trn": "100123456700003",
        "lei": "5493001KJTIIGC8Y1R12",
        "duns": "150483782",
        "address": { "street": "Sheikh Zayed Road", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "email": "billing@falcon.ae",
        "bank": { "iban": "AE070331234567890123456", "account_name": "Falcon Trading" }
    })
}

#[tokio::test]
async fn full_business_and_security_flow() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut cfg = test_config(url);
    // Email is on: account recovery needs a code sent to the owner's address.
    let (smtp, inbox) = fake_smtp().await;
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let owner_email = format!("ceo-{run}@falcon.ae");
    let acct_email = format!("accountant-{run}@falcon.ae");
    let password = "correct horse battery staple";

    // --- Registration and session basics ------------------------------------------------------
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha CEO", &owner_email, password).await;
    verify_email(&mut ceo, &inbox, &owner_email).await;
    assert_eq!(ceo.ok("GET", "/api/me", None).await["companies"], json!([]));

    // A request without device headers (e.g. typed in the address bar) is refused but keeps the session.
    let unsigned = ceo.request("GET", "/api/me", "", false);
    assert_eq!(ceo.send(unsigned).await.0, StatusCode::UNAUTHORIZED);
    ceo.ok("GET", "/api/me", None).await;
    // A query as browsers send it (`'` percent-encoded), signed as sent: the session stays.
    ceo.ok("GET", "/api/me?q=D%27Souza%20(Dubai)", None).await;
    ceo.ok("GET", "/api/me", None).await;

    // --- Company creation with validation ------------------------------------------------------
    let mut bad = company_profile();
    bad["trn"] = json!("100123456700004");
    bad["lei"] = json!("5493001KJTIIGC8Y1R13");
    let (status, err) = ceo.call("POST", "/api/companies", Some(json!({ "profile": bad }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"]["profile.trn"], "invalid_trn");
    assert_eq!(err["fields"]["profile.lei"], "invalid_lei");

    let created = ceo.ok("POST", "/api/companies", Some(json!({ "profile": company_profile() }))).await;
    let cid = created["company"]["id"].as_str().unwrap().to_string();
    let recovery_key = created["recovery_key"].as_str().unwrap().to_string();
    assert_eq!(created["company"]["profile"]["tin"], "1001234567", "TIN derived from TRN");
    assert_eq!(ceo.ok("GET", "/api/me", None).await["companies"][0]["name"], "Falcon");

    // Business data is encrypted at rest.
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM companies WHERE id = $1::uuid").bind(&cid).fetch_one(&db).await.unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("Falcon"), "company profile must not be stored in plaintext");

    // --- Customer, invoice, issue, e-invoice ---------------------------------------------------
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok("POST", &format!("{base}/customers"), Some(json!({
            "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC",
            "trn": "100765432100003", "legal_id_type": "TL", "legal_id": "CN-1", "legal_id_authority": "Abu Dhabi DED",
            "address": { "street": "Khalifa Street", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" }
        })))
        .await;
    let customer_id = customer["id"].as_str().unwrap();

    let draft = ceo
        .ok("POST", &format!("{base}/invoices"), Some(json!({
            "kind": "invoice", "customer_id": customer_id, "issue_date": "2027-01-15", "currency": "AED",
            "payment_means": "30", "transaction_flags": "00000000",
            "lines": [
                { "description": "Laptop", "item_type": "G", "hs_code": "847130", "quantity": "2", "unit_code": "H87",
                  "unit_price": "4000", "discount_percent": "10", "tax_category": "S" },
                { "description": "Setup", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "500", "tax_category": "S" }
            ]
        })))
        .await;
    assert_eq!(draft["status"], "draft");
    assert_eq!(draft["totals"]["tax_exclusive"], "7700.00");
    assert_eq!(draft["totals"]["tax_total"], "385.00");
    assert_eq!(draft["totals"]["tax_inclusive"], "8085.00");
    let inv = draft["id"].as_str().unwrap().to_string();

    let issued = ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    assert_eq!(issued["number"], "INV-00001");
    assert_eq!(issued["type_code"], "380");
    assert_eq!(issued["due_date"], "2027-02-14", "due date from payment terms");
    let (status, _) = ceo.call("PUT", &format!("{base}/invoices/{inv}"), Some(draft.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT, "issued invoices are immutable");

    let (status, xml) = ceo.call("GET", &format!("{base}/invoices/{inv}/xml"), None).await;
    assert_eq!(status, StatusCode::OK);
    let xml = xml.as_str().unwrap();
    assert!(xml.contains("urn:peppol:pint:billing-1@ae-1") && xml.contains("<cbc:ID>INV-00001</cbc:ID>"));

    let (status, _) = ceo.call("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "no provider configured yet");
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(json!({ "provider": "sandbox" }))).await;
    let (status, _) = ceo
        .call(
            "PUT",
            &format!("{base}/einvoicing"),
            Some(json!({ "provider": "http", "endpoint_url": "http://169.254.169.254" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "plain-http endpoints are refused");
    // The write-only key stays with the URL it was given for: another URL without a key starts without one.
    let asp = |url: &str, key: Option<&str>| Some(json!({ "provider": "http", "endpoint_url": url, "api_key": key }));
    let settings = format!("{base}/einvoicing");
    assert_eq!(ceo.ok("PUT", &settings, asp("https://asp.example.ae", Some("k-1"))).await["has_api_key"], true);
    assert_eq!(ceo.ok("PUT", &settings, asp("https://asp.example.ae", None)).await["has_api_key"], true);
    assert_eq!(ceo.ok("PUT", &settings, asp("https://elsewhere.example", None)).await["has_api_key"], false);
    ceo.ok("PUT", &settings, Some(json!({ "provider": "sandbox" }))).await;
    let submitted = ceo.ok("POST", &format!("{base}/invoices/{inv}/submit"), None).await;
    assert_eq!(submitted["einvoice"]["status"], "accepted");

    // --- Payments, credit note, dashboard, VAT report -----------------------------------------
    let paid = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{inv}/payments"),
            Some(json!({ "date": "2027-01-20", "amount": "3000", "method": "bank_transfer" })),
        )
        .await;
    assert_eq!(paid["payment_status"], "partial");
    assert_eq!(paid["totals"]["due"], "5085.00");
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{inv}/payments"),
            Some(json!({ "date": "2027-01-20", "amount": "99999", "method": "cash" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "overpayment refused");

    let cn = ceo.ok("POST", &format!("{base}/invoices/{inv}/credit-note"), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    let mut cn_input = cn.clone();
    cn_input["lines"] = json!([cn["lines"][1]]); // credit only the setup line
    cn_input["issue_date"] = json!("2027-01-25");
    ceo.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn_input)).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    assert_eq!(cn["number"], "CN-00001");
    assert_eq!(cn["type_code"], "381");
    // Issued against an invoice with a balance, the credit note settles it first.
    assert_eq!((cn["totals"]["due"].as_str(), cn["payment_status"].as_str()), (Some("0.00"), Some("paid")), "{cn}");
    let invoice_due = |b: Value| b["totals"]["due"].as_str().unwrap().to_string();
    assert_eq!(invoice_due(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await), "4560.00");
    // Applied credit is one entry on both documents: removing it from the invoice frees the credit.
    let applied = cn["payments"][0]["id"].as_str().unwrap().to_string();
    let freed = ceo.ok("DELETE", &format!("{base}/invoices/{inv}/payments/{applied}"), None).await;
    assert_eq!(invoice_due(freed), "5085.00");
    assert_eq!(invoice_due(ceo.ok("GET", &format!("{base}/invoices/{cn_id}"), None).await), "525.00");
    // Apply part of it by hand, take that back from the credit note side, then refund all of it.
    let part = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{cn_id}/apply-credit"),
            Some(json!({ "invoice_id": inv, "amount": "100", "date": "2027-01-25" })),
        )
        .await;
    assert_eq!(invoice_due(part.clone()), "425.00");
    assert_eq!(invoice_due(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await), "4985.00");
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{cn_id}/apply-credit"),
            Some(json!({ "invoice_id": inv, "amount": "500", "date": "2027-01-25" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "more than the credit left");
    let part_id = part["payments"][0]["id"].as_str().unwrap().to_string();
    ceo.ok("DELETE", &format!("{base}/invoices/{cn_id}/payments/{part_id}"), None).await;
    let refunded = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{cn_id}/payments"),
            Some(json!({ "date": "2027-01-28", "amount": "525", "method": "30" })),
        )
        .await;
    assert_eq!((refunded["totals"]["due"].as_str(), refunded["payment_status"].as_str()), (Some("0.00"), Some("paid")));

    let vat = ceo.ok("GET", &format!("{base}/reports/vat?from=2027-01-01&to=2027-12-31"), None).await;
    assert_eq!(vat["boxes"]["box1_standard"]["taxable"], "7200.00"); // 7700 - 500
    assert_eq!(vat["boxes"]["box1_standard"]["vat"], "360.00");
    // The dashboard is the ageing report of today: documents dated later are in the report of a later day.
    let dash = ceo.ok("GET", &format!("{base}/dashboard"), None).await;
    let amount = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    let ageing = format!("{base}/ledger/reports/aged-receivables");
    let now = ceo.ok("GET", &ageing, None).await;
    assert_eq!(amount(&dash["receivable"]) - amount(&dash["credits"]), amount(&now["total"]));
    let buckets = ["current", "days_1_30", "days_31_60", "days_61_plus"];
    let aged: rust_decimal::Decimal = buckets.iter().map(|k| amount(&dash["aging"][k])).sum();
    assert_eq!(aged, amount(&dash["receivable"]), "every outstanding dirham sits in exactly one age bucket");
    assert_eq!(ceo.ok("GET", &format!("{ageing}?as_of=2027-12-31"), None).await["total"], "5085.00");
    assert_eq!(dash["monthly"].as_array().unwrap().len(), 12);
    assert!(
        dash["monthly"][0]["expenses"].is_string()
            && dash["top_customers"].is_array()
            && dash["recent_expenses"].is_array()
    );

    // --- Team: invite, accept, permissions -----------------------------------------------------
    let invite = ceo
        .ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acct_email, "role": "accountant" })))
        .await;
    let token = invite["token"].as_str().unwrap().to_string();
    let mut acct = Browser::new(&app);
    let (status, preview) = acct
        .send(acct.request("POST", "/api/invitations/preview", &json!({ "token": token }).to_string(), false))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["company_name"], "Falcon");

    acct.register("Omar Accountant", &acct_email, password).await;
    verify_email(&mut acct, &inbox, &acct_email).await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    assert_eq!(acct.ok("GET", &format!("{base}/invoices"), None).await.as_array().unwrap().len(), 2);
    let (status, _) =
        acct.call("POST", &format!("{base}/invitations"), Some(json!({ "email": "x@y.ae", "role": "viewer" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "accountants cannot invite");

    // --- Revocation rotates the company key -----------------------------------------------------
    let acct_id = acct.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    ceo.ok("DELETE", &format!("{base}/members/{acct_id}"), None).await;
    assert_eq!(acct.call("GET", &base, None).await.0, StatusCode::NOT_FOUND, "revoked member loses access");
    assert_eq!(ceo.ok("GET", &base, None).await["key_version"], 2);
    // A cancelled invitation grants nothing.
    let again =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acct_email, "role": "viewer" }))).await;
    ceo.ok("DELETE", &format!("{base}/invitations/{}", again["invitation"]["id"].as_str().unwrap()), None).await;
    let (status, _) = acct.call("POST", "/api/invitations/accept", Some(json!({ "token": again["token"] }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(acct.call("GET", &base, None).await.0, StatusCode::NOT_FOUND, "still not a member");
    // Only an owner grants (or withdraws the grant of) admin: an admin cannot cancel an admin's invitation.
    let adm_email = format!("adm-{run}@falcon.ae");
    let adm_invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": adm_email, "role": "admin" }))).await;
    let mut adm = Browser::new(&app);
    adm.register("Hamad", &adm_email, "correct horse battery staple").await;
    verify_email(&mut adm, &inbox, &adm_email).await;
    adm.ok("POST", "/api/invitations/accept", Some(json!({ "token": adm_invite["token"] }))).await;
    let other = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("adm2-{run}@falcon.ae"), "role": "admin" })),
        )
        .await;
    let cancel = format!("{base}/invitations/{}", other["invitation"]["id"].as_str().unwrap());
    assert_eq!(adm.call("DELETE", &cancel, None).await.0, StatusCode::FORBIDDEN);
    ceo.ok("DELETE", &cancel, None).await; // still there for the owner
    // Data was re-encrypted under the new key and is still readable by the remaining members.
    assert_eq!(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await["number"], "INV-00001");
    assert_eq!(ceo.ok("GET", &format!("{base}/customers"), None).await[0]["name"], "Oasis Retail");

    // --- Stolen cookie: another device presenting the cookie is rejected and the session revoked ---
    let mut thief = Browser::new(&app);
    thief.cookie = ceo.cookie.clone();
    let (status, err) = thief.call("GET", "/api/me", None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("session_binding_mismatch")));
    assert_eq!(ceo.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED, "hijacked session is burned");
    assert_eq!(ceo.login_mfa(&owner_email, password).await.0, StatusCode::OK);

    // A cookie + fingerprint copied without the non-extractable device key cannot sign requests.
    let mut copycat = Browser::new(&app);
    copycat.cookie = ceo.cookie.clone();
    copycat.fingerprint = ceo.fingerprint.clone();
    copycat.ip = ceo.ip.clone();
    let (status, err) = copycat.call("GET", "/api/me", None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("bad_signature")));
    assert_eq!(ceo.login_mfa(&owner_email, password).await.0, StatusCode::OK);

    // Replaying an exact signed request is refused, and it ends no session: a browser does it by itself when its
    // connection closed without an answer.
    let req = ceo.request("GET", "/api/me", "", true);
    let replay = Request::builder()
        .method("GET")
        .uri("/api/me")
        .header("cookie", req.headers()["cookie"].clone())
        .header("user-agent", "test-browser/1.0")
        .header("x-forwarded-for", req.headers()["x-forwarded-for"].clone())
        .header("x-einv-ts", req.headers()["x-einv-ts"].clone())
        .header("x-einv-fp", req.headers()["x-einv-fp"].clone())
        .header("x-einv-sig", req.headers()["x-einv-sig"].clone())
        .body(Body::empty())
        .unwrap();
    assert_eq!(ceo.send(req).await.0, StatusCode::OK);
    let (status, err) = ceo.send(replay).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("request_repeated")));
    ceo.ok("GET", "/api/me", None).await;

    // --- Wrong passwords are rate limited ------------------------------------------------------
    let mut guesser = Browser::new(&app);
    let target = format!("nobody-{run}@falcon.ae");
    for _ in 0..10 {
        assert_eq!(guesser.login(&target, "wrong password!!", None).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(guesser.login(&target, "wrong password!!", None).await.0, StatusCode::TOO_MANY_REQUESTS);

    // --- Account recovery with the company recovery key (still valid after rotation) ----------------
    let mut recovered = Browser::new(&app);
    let mut body = recovered.device();
    body["email"] = json!(owner_email);
    body["recovery_key"] = json!(recovery_key);
    body["new_password"] = json!("a brand new passphrase");
    // The recovery key alone is one factor: the server emails a code for the second.
    let (status, res) = recovered.send(recovered.request("POST", "/api/auth/recover", &body.to_string(), false)).await;
    assert_eq!((status, res["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("email_code_required")));
    body["email_code"] = json!(emailed_code(&inbox, &owner_email).await);
    let (status, res) = recovered.send(recovered.request("POST", "/api/auth/recover", &body.to_string(), false)).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(ceo.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED, "recovery ends all sessions");
    assert_eq!(Browser::new(&app).login(&owner_email, password, None).await.0, StatusCode::UNAUTHORIZED);
    // The old factors were bound to the old keys: the recovered session must enrol a new one first.
    let (status, err) = recovered.call("GET", &format!("{base}/invoices/{inv}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("mfa_setup_required")));

    // --- TOTP: enabling burns the code's time step, so the same code cannot be replayed at login ---
    let setup = recovered.ok("POST", "/api/auth/totp/setup", None).await;
    let secret = data_encoding::BASE32_NOPAD.decode(setup["secret"].as_str().unwrap().as_bytes()).unwrap();
    let code = totp_rs::Builder::new().with_secret(secret).build().unwrap().generate_current().to_string();
    recovered
        .ok(
            "POST",
            "/api/auth/totp/enable",
            Some(json!({ "secret": setup["secret"], "code": code, "password": "a brand new passphrase" })),
        )
        .await;
    assert_eq!(recovered.ok("GET", &format!("{base}/invoices/{inv}"), None).await["number"], "INV-00001");
    let mut device = Browser::new(&app);
    let (status, err) = device.login(&owner_email, "a brand new passphrase", None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("totp_required")));
    let (status, err) = device.login(&owner_email, "a brand new passphrase", Some(&code)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("totp_reused")), "a right code, used");
    // A right password with a wrong code: whoever it is knows the password, so it is audited and the user alerted. A
    // right code used twice (a retry after a lost answer) is not that.
    let (status, err) = device.login(&owner_email, "a brand new passphrase", Some("000000")).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_totp")));
    let failed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log a JOIN users u ON u.id = a.user_id \
         WHERE u.email = $1 AND a.action = 'user.totp_failed'",
    )
    .bind(&owner_email)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(failed, 1, "the wrong code only");
    assert_eq!(fiscenvo::alerts::find("user.totp_failed").map(|a| a.to), Some(fiscenvo::alerts::To::User));
    let events = recovered.ok("GET", "/api/auth/security-events", None).await;
    assert!(events.as_array().unwrap().iter().any(|e| e["action"] == "user.totp_failed"), "{events}");

    // --- Audit trail -----------------------------------------------------------------------------
    let log = recovered.ok("GET", &format!("{base}/audit"), None).await;
    let actions: Vec<&str> = log.as_array().unwrap().iter().filter_map(|e| e["action"].as_str()).collect();
    for want in ["company.created", "invoice.issued", "member.joined", "member.revoked", "user.recovered"] {
        assert!(actions.contains(&want), "missing audit action {want}: {actions:?}");
    }
}

/// Waits until `n` requests are blocked writing an invoice behind the row lock `holder` has, one after another: on the
/// `UPDATE`, or on the lock that reads the version the amendment history keeps (revisions::track).
async fn blocked_updates(db: &sqlx::PgPool, holder: &mut sqlx::PgConnection, n: i64) {
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(holder).await.unwrap();
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "WITH RECURSIVE behind AS ( \
               SELECT pid, query FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)) \
               UNION \
               SELECT a.pid, a.query FROM pg_stat_activity a JOIN behind b ON b.pid = ANY (pg_blocking_pids(a.pid))) \
             SELECT count(DISTINCT pid) FROM behind \
             WHERE query LIKE 'UPDATE invoices SET %' OR query LIKE 'SELECT data FROM invoices WHERE % FOR NO KEY UPDATE'",
        )
        .bind(holder)
        .fetch_one(db)
        .await
        .unwrap();
        if waiting >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{n} invoice updates never queued");
}

#[tokio::test]
async fn concurrent_writes_fx_credit_and_provider_errors() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    // Fake e-invoicing provider: an HTML page with 200 first, then a proper answer.
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let keys = seen.clone();
    // Status reads: the first is held until the test releases it and carries no id; later ones report a new id.
    let (held, release) =
        (std::sync::Arc::new(tokio::sync::Notify::new()), std::sync::Arc::new(tokio::sync::Notify::new()));
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (h2, r2) = (held.clone(), release.clone());
    let asp = axum::Router::new()
        .route(
            "/documents",
            axum::routing::post(move |h: axum::http::HeaderMap| {
                let keys = keys.clone();
                async move {
                    let mut k = keys.lock().unwrap();
                    k.push(h["idempotency-key"].to_str().unwrap().to_string());
                    if k.len() == 1 {
                        axum::response::Html("<html>Gateway login</html>").into_response()
                    } else {
                        axum::Json(json!({ "id": "ASP-1", "status": "submitted" })).into_response()
                    }
                }
            }),
        )
        .route(
            "/documents/{id}",
            axum::routing::get(move || {
                let (held, release, reads) = (h2.clone(), r2.clone(), reads.clone());
                async move {
                    if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        held.notify_one();
                        release.notified().await;
                        axum::Json(json!({ "status": "submitted" }))
                    } else {
                        axum::Json(json!({ "id": "ASP-2", "status": "submitted" }))
                    }
                }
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
    ceo.register("Aisha CEO", &format!("race-{run}@falcon.ae"), "correct horse battery staple").await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": company_profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({
                "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                "address": { "street": "Khalifa Street", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" }
            })),
        )
        .await;
    let invoice = |currency: &str, rate: Option<&str>| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": currency,
                "exchange_rate": rate, "payment_means": "30", "transaction_flags": "00000000",
                "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" }] })
    };
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("AED", None))).await;
    let id = draft["id"].as_str().unwrap().to_string();
    let path = format!("{base}/invoices/{id}");

    // Two payments that both fit the balance race: one lands, the other is refused, none is lost.
    ceo.ok("POST", &format!("{path}/issue"), None).await;
    let mut lock = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM invoices WHERE id = $1::uuid FOR UPDATE").bind(&id).execute(&mut *lock).await.unwrap();
    let pay = |amount: &str| {
        let (mut b, p) = (ceo.clone(), format!("{path}/payments"));
        let body = json!({ "date": "2026-12-05", "amount": amount, "method": "30" });
        tokio::spawn(async move { b.call("POST", &p, Some(body)).await })
    };
    let (first, second) = (pay("40"), pay("60"));
    blocked_updates(&db, &mut lock, 2).await;
    lock.commit().await.unwrap();
    let mut results = [first.await.unwrap(), second.await.unwrap()];
    results.sort_by_key(|r| r.0);
    assert_eq!((results[0].0, results[1].0), (StatusCode::OK, StatusCode::CONFLICT));
    assert_eq!(results[1].1["error"], "invoice_changed");
    let now = ceo.ok("GET", &path, None).await;
    assert_eq!(now["payments"].as_array().unwrap().len(), 1, "{now}");
    assert_eq!(now["payments"][0]["amount"], results[0].1["payments"][0]["amount"], "the acknowledged payment is kept");

    // A draft edit that started before the document was issued cannot overwrite it.
    let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("AED", None))).await;
    let id = draft["id"].as_str().unwrap().to_string();
    let path = format!("{base}/invoices/{id}");
    let mut lock = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM invoices WHERE id = $1::uuid FOR UPDATE").bind(&id).execute(&mut *lock).await.unwrap();
    let (mut b, p) = (ceo.clone(), format!("{path}/issue"));
    let issuing = tokio::spawn(async move { b.call("POST", &p, None).await });
    blocked_updates(&db, &mut lock, 1).await;
    let mut edit = draft.clone();
    edit["notes"] = json!("late edit");
    let (mut b, p) = (ceo.clone(), path.clone());
    let editing = tokio::spawn(async move { b.call("PUT", &p, Some(edit)).await });
    blocked_updates(&db, &mut lock, 2).await;
    lock.commit().await.unwrap();
    let (issued, edited) = (issuing.await.unwrap(), editing.await.unwrap());
    assert_eq!(issued.0, StatusCode::OK, "{}", issued.1);
    assert_eq!((edited.0, edited.1["error"].as_str()), (StatusCode::CONFLICT, Some("invoice_changed")));
    let now = ceo.ok("GET", &path, None).await;
    assert_eq!((now["status"].as_str(), now["notes"].as_str()), (Some("issued"), None));
    assert_eq!(
        (&now["number"], &now["uuid"], &now["issued_at"]),
        (&issued.1["number"], &issued.1["uuid"], &issued.1["issued_at"])
    );

    // A credit note for an invoice must use its rate (refused before it is issued), so its VAT adjustment matches ...
    let eur = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("EUR", Some("4")))).await;
    let eur_id = eur["id"].as_str().unwrap().to_string();
    let issued = ceo.ok("POST", &format!("{base}/invoices/{eur_id}/issue"), None).await;
    let mut cn = ceo.ok("POST", &format!("{base}/invoices/{eur_id}/credit-note"), None).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    cn["exchange_rate"] = json!("4.1");
    cn = ceo.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn.clone())).await; // the saved version, edited below
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("exchange_rate_mismatch")), "{err}");
    // ... while an open credit is applied to another invoice at another rate, its exchange difference booked (B063).
    let due = issued["totals"]["due"].as_str().unwrap().to_string();
    let today = time::OffsetDateTime::now_utc().date().to_string();
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{eur_id}/payments"),
        Some(json!({ "date": today, "amount": due, "method": "30" })),
    )
    .await;
    cn["exchange_rate"] = json!("4");
    cn["credit_note"]["original_number"] = json!("ANOTHER-SALE");
    cn["credit_note"]["original_issue_date"] = json!("2026-11-28");
    ceo.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn)).await;
    let cn = ceo.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    assert_eq!(cn["credit_note"]["original_number"], issued["number"]);
    assert_eq!(cn["credit_note"]["original_issue_date"], issued["issue_date"]);
    let xml = ceo.ok("GET", &format!("{base}/invoices/{cn_id}/xml"), None).await;
    let reference = format!(
        "<cac:InvoiceDocumentReference><cbc:ID>{}</cbc:ID><cbc:IssueDate>2026-12-01</cbc:IssueDate>",
        issued["number"].as_str().unwrap()
    );
    assert!(xml.as_str().unwrap().contains(&reference));
    assert_eq!(cn["payments"], json!([]), "its invoice was already paid: the credit stays open");
    let other = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("EUR", Some("4.2")))).await;
    let other_id = other["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{other_id}/issue"), None).await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{cn_id}/apply-credit"),
            Some(json!({ "invoice_id": other_id, "date": "2026-11-30" })),
        )
        .await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let applied =
        ceo.ok("POST", &format!("{base}/invoices/{cn_id}/apply-credit"), Some(json!({ "invoice_id": other_id }))).await;
    assert_eq!(
        (applied["payments"][0]["rate"].as_str(), applied["totals"]["due"].as_str()),
        (Some("4.2"), Some("0.00"))
    );

    // A provider answering 200 with an HTML page records nothing but the attempt: the document is queued for a
    // retry, which reuses the same key.
    ceo.ok("PUT", &format!("{base}/einvoicing"), Some(json!({ "provider": "http", "endpoint_url": asp_url }))).await;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{eur_id}/submit"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")));
    let now = ceo.ok("GET", &format!("{base}/invoices/{eur_id}"), None).await;
    assert_eq!((now["einvoice"]["status"].as_str(), now["einvoice"]["asp_ref"].as_str()), (Some("queued"), None));
    assert_eq!(now["einvoice"]["attempts"][0]["outcome"], "error", "{now}");
    let sent = ceo.ok("POST", &format!("{base}/invoices/{eur_id}/submit"), None).await;
    assert_eq!(
        (sent["einvoice"]["status"].as_str(), sent["einvoice"]["asp_ref"].as_str()),
        (Some("submitted"), Some("ASP-1"))
    );
    let keys = seen.lock().unwrap().clone();
    assert_eq!((keys.len(), &keys[0]), (2, &keys[1]));

    // A status read while another still waits on the provider is refused (the document's lease): the slow one
    // records what it was told (no id: ASP-1 stays), and a different id on the next read cannot replace it.
    let (mut b, p) = (ceo.clone(), format!("{base}/invoices/{eur_id}/refresh"));
    let slow = tokio::spawn(async move { b.call("POST", &p, None).await });
    held.notified().await;
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{eur_id}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("einvoice_busy")), "{err}");
    release.notify_one();
    let (status, done) = slow.await.unwrap();
    assert_eq!((status, done["einvoice"]["asp_ref"].as_str()), (StatusCode::OK, Some("ASP-1")), "{done}");
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{eur_id}/refresh"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("asp_error")));
    assert!(err["message"].as_str().unwrap().contains("different document"));
    let now = ceo.ok("GET", &format!("{base}/invoices/{eur_id}"), None).await;
    assert_eq!(now["einvoice"]["asp_ref"], "ASP-1");
}
