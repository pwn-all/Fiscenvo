//! End-to-end API test against a real PostgreSQL database.
//!
//! Run with: `DATABASE_URL_TEST=postgres://user:pass@localhost/einv_test cargo test --test api_flow`
//! (skipped when the variable is not set).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, emailed_code, fake_smtp, test_config, verify_email};
use fiscenvo::crypto;
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
            Some(json!({ "invoice_id": inv, "amount": "100" })),
        )
        .await;
    assert_eq!(invoice_due(part.clone()), "425.00");
    assert_eq!(invoice_due(ceo.ok("GET", &format!("{base}/invoices/{inv}"), None).await), "4985.00");
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{base}/invoices/{cn_id}/apply-credit"),
            Some(json!({ "invoice_id": inv, "amount": "500" })),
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
    let dash = ceo.ok("GET", &format!("{base}/dashboard"), None).await;
    assert_eq!(dash["receivable"], "5085.00");
    let aged: rust_decimal::Decimal = ["current", "days_1_30", "days_31_60", "days_61_plus"]
        .iter()
        .map(|k| dash["aging"][k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap())
        .sum();
    assert_eq!(aged.to_string(), "5085.00", "every outstanding dirham sits in exactly one age bucket");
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

    // Replaying an exact signed request is refused.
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
    assert_eq!(ceo.send(replay).await.0, StatusCode::UNAUTHORIZED);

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
    assert_eq!((status, err["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_totp")));

    // --- Audit trail -----------------------------------------------------------------------------
    let log = recovered.ok("GET", &format!("{base}/audit"), None).await;
    let actions: Vec<&str> = log.as_array().unwrap().iter().filter_map(|e| e["action"].as_str()).collect();
    for want in ["company.created", "invoice.issued", "member.joined", "member.revoked", "user.recovered"] {
        assert!(actions.contains(&want), "missing audit action {want}: {actions:?}");
    }
}
