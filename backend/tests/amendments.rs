//! FTA Tax Accounting Software checklist: password rules and history, and the amendment history of
//! recorded entries and tax master data (docs/COMPLIANCE.md, docs/LEDGER.md "Amendments").
//! `DATABASE_URL_TEST=postgres://… cargo test --test amendments` (skipped when unset).
mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

fn profile() -> Value {
    json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    })
}

fn field_error(got: (StatusCode, Value), field: &str) -> Option<String> {
    assert_eq!(got.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", got.1);
    got.1["fields"][field].as_str().map(str::to_string)
}

#[tokio::test]
async fn password_rules_and_history() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("pw-{run}@falcon.ae");
    let mut b = Browser::new(&app);

    // Registration refuses common, sequential and email-based passwords.
    for weak in ["Password2026!".to_string(), "123456789012".into(), format!("my pw-{run} account")] {
        let mut body = b.device();
        body["name"] = json!("Aisha");
        body["email"] = json!(email);
        body["password"] = json!(weak);
        let got = b.send(b.request("POST", "/api/auth/register", &body.to_string(), false)).await;
        assert_eq!(field_error(got, "password").as_deref(), Some("too_common"), "{weak}");
    }
    b.register("Aisha", &email, PW).await;
    let user: uuid::Uuid = b.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().parse().unwrap();

    // A change may not repeat the current password or the last four before it.
    let pws =
        [PW, "a brand new passphrase", "third long passphrase", "fourth long passphrase", "fifth long passphrase"];
    let change = async |b: &mut Browser, from: &str, to: &str| {
        b.call("POST", "/api/auth/password", Some(json!({ "current_password": from, "new_password": to }))).await
    };
    assert_eq!(change(&mut b, PW, pws[1]).await.0, StatusCode::NO_CONTENT);
    assert_eq!(field_error(change(&mut b, pws[1], PW).await, "new_password").as_deref(), Some("password_reused"));
    assert_eq!(field_error(change(&mut b, pws[1], pws[1]).await, "new_password").as_deref(), Some("password_reused"));
    assert_eq!(
        field_error(change(&mut b, pws[1], "qwerty123456").await, "new_password").as_deref(),
        Some("too_common")
    );
    for w in pws[1..].windows(2) {
        assert_eq!(change(&mut b, w[0], w[1]).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(field_error(change(&mut b, pws[4], PW).await, "new_password").as_deref(), Some("password_reused"));
    assert_eq!(change(&mut b, pws[4], "sixth long passphrase").await.0, StatusCode::NO_CONTENT);
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM password_history WHERE user_id = $1")
        .bind(user)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(kept, 4, "the current password plus four previous ones");
    // Only Argon2id verifiers are kept, never the password.
    let leaked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM password_history WHERE user_id = $1 AND position(convert_to($2, 'UTF8') IN auth_hash) > 0)",
    )
    .bind(user)
    .bind(pws[1])
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(!leaked);
    // Five changes later the first password is out of the history.
    assert_eq!(change(&mut b, "sixth long passphrase", PW).await.0, StatusCode::NO_CONTENT);

    // Recovery: the check runs once the recovery key is proven, before an emailed code is spent.
    verify_email(&mut b, &inbox, &email).await;
    let created = b.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await;
    let mut r = Browser::new(&app);
    let mut body = r.device();
    body["email"] = json!(email);
    body["recovery_key"] = created["recovery_key"].clone();
    body["new_password"] = json!("sixth long passphrase");
    let got = r.send(r.request("POST", "/api/auth/recover", &body.to_string(), false)).await;
    assert_eq!(field_error(got, "new_password").as_deref(), Some("password_reused"));

    // Reset by email: a refused password does not burn the link; the link still works once.
    let forgot = json!({ "email": email }).to_string();
    assert_eq!(b.send(b.request("POST", "/api/auth/forgot", &forgot, false)).await.0, StatusCode::NO_CONTENT);
    let mail = wait_mail(&inbox, "/reset#").await;
    let token = mail.split("/reset#").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let mut fresh = Browser::new(&app);
    let mut body = fresh.device();
    body["token"] = json!(token);
    body["new_password"] = json!(PW);
    let got = fresh.send(fresh.request("POST", "/api/auth/reset", &body.to_string(), false)).await;
    assert_eq!(field_error(got, "new_password").as_deref(), Some("password_reused"));
    body["new_password"] = json!("the reset passphrase");
    let (status, res) = fresh.send(fresh.request("POST", "/api/auth/reset", &body.to_string(), false)).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let got = fresh.send(fresh.request("POST", "/api/auth/reset", &body.to_string(), false)).await;
    assert_eq!(field_error(got, "token").as_deref(), Some("invalid"), "reset links are single-use");
}

async fn bearer(app: &Router, token: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// The change of `field` in the newest revision: (old, new).
fn newest(history: &Value, field: &str) -> (Value, Value) {
    let c = history[0]["changes"].as_array().unwrap().iter().find(|c| c["field"] == field);
    let c = c.unwrap_or_else(|| panic!("no change of {field} in {history}"));
    (c["old"].clone(), c["new"].clone())
}

#[tokio::test]
async fn amendments_keep_before_and_after() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha Owner", &format!("ceo-{run}@falcon.ae"), PW).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let hist = |kind: &str, id: &str| format!("{base}/history/{kind}/{id}");

    // --- Tax settings and the company profile -------------------------------------------------------
    let calendar = |months: i32| json!({ "vat_period_months": months, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(3))).await;
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(3))).await; // unchanged: no revision
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(1))).await;
    let h = ceo.ok("GET", &hist("tax_settings", &cid), None).await;
    assert_eq!(h.as_array().unwrap().len(), 2, "{h}");
    assert_eq!(newest(&h, "vat_period_months"), (json!(3), json!(1)));
    assert_eq!((h[0]["user"].as_str(), h[0]["via"].as_str()), (Some("Aisha Owner"), None));
    let mut p = profile();
    p["legal_name"] = json!("Falcon General Trading LLC");
    ceo.ok("PUT", &base, Some(json!({ "profile": p }))).await;
    let h = ceo.ok("GET", &hist("companies", &cid), None).await;
    assert_eq!(newest(&h, "legal_name"), (json!("Falcon Trading LLC"), json!("Falcon General Trading LLC")));
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "qualifying_free_zone": true }))).await;
    let h = ceo.ok("GET", &hist("ct_profiles", &cid), None).await;
    assert_eq!(newest(&h, "qualifying_free_zone").1, json!(true));
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "basis": "cash" }))).await;
    let h = ceo.ok("GET", &hist("ledger_settings", &cid), None).await;
    assert_eq!(newest(&h, "basis").1, json!("cash"));

    // --- Customer tax fields, through an API token too -----------------------------------------------
    let mut customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let customer_id = customer["id"].as_str().unwrap().to_string();
    assert_eq!(ceo.ok("GET", &hist("customers", &customer_id), None).await, json!([]), "creating is not an amendment");
    customer["trn"] = json!("100765432200003");
    // The saved version (its `updated_at`) is what the next edit starts from.
    customer = ceo.ok("PUT", &format!("{base}/customers/{customer_id}"), Some(customer.clone())).await;
    let h = ceo.ok("GET", &hist("customers", &customer_id), None).await;
    assert_eq!(newest(&h, "trn"), (json!("100765432100003"), json!("100765432200003")));
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Zapier", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    customer["legal_name"] = json!("Oasis Retail Trading LLC");
    let (status, _) = bearer(&app, &token, "PUT", &format!("{base}/customers/{customer_id}"), customer.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let h = ceo.ok("GET", &hist("customers", &customer_id), None).await;
    assert_eq!((h.as_array().unwrap().len(), h[0]["via"].as_str()), (2, Some("Zapier")));
    // The plaintext audit log names the record only; the sealed revision holds no readable value.
    let readable: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revisions WHERE company_id = $1::uuid AND position(convert_to('100765432200003', 'UTF8') IN data) > 0) \
         OR EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1::uuid AND details::text LIKE '%100765432%')",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(!readable);

    // --- Items' tax data ------------------------------------------------------------------------------
    let item = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Export freight", "item_type": "S", "unit_code": "C62", "price": "900" })),
        )
        .await;
    let item_id = item["id"].as_str().unwrap().to_string();
    let mut edit = item.clone();
    edit["tax_category"] = json!("Z");
    ceo.ok("PUT", &format!("{base}/items/{item_id}"), Some(edit)).await;
    assert_eq!(newest(&ceo.ok("GET", &hist("items", &item_id), None).await, "tax_category"), (json!("S"), json!("Z")));

    // --- Invoices: draft edits, then payments on the issued document -----------------------------------
    let draft = json!({ "kind": "invoice", "customer_id": customer_id, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                        "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(draft.clone())).await;
    let inv_id = inv["id"].as_str().unwrap().to_string();
    let mut twice = draft.clone();
    twice["lines"][0]["quantity"] = json!("2");
    ceo.ok("PUT", &format!("{base}/invoices/{inv_id}"), Some(twice.clone())).await;
    let h = ceo.ok("GET", &hist("invoices", &inv_id), None).await;
    assert_eq!(newest(&h, "lines.0.quantity").1, json!("2"));
    ceo.ok("POST", &format!("{base}/invoices/{inv_id}/issue"), None).await;
    let (status, _) = ceo.call("PUT", &format!("{base}/invoices/{inv_id}"), Some(draft.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT, "issued documents are corrected by a credit note");
    let paid = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{inv_id}/payments"),
            Some(json!({ "date": "2026-12-05", "amount": "500", "method": "30" })),
        )
        .await;
    let h = ceo.ok("GET", &hist("invoices", &inv_id), None).await;
    assert_eq!(newest(&h, "payments.0.amount"), (Value::Null, paid["payments"][0]["amount"].clone()));

    // --- Expenses: edited in an open period with a revision, locked once the period is filed -----------
    let exp = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-01-10", "supplier_name": "DEWA", "description": "Electricity", "category": "utilities",
                         "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard" })),
        )
        .await;
    let exp_id = exp["id"].as_str().unwrap().to_string();
    let mut fixed = exp.clone();
    fixed["net_amount"] = json!("1200");
    fixed["vat_amount"] = json!("60");
    let saved = ceo.ok("PUT", &format!("{base}/expenses/{exp_id}"), Some(fixed.clone())).await;
    let h = ceo.ok("GET", &hist("expenses", &exp_id), None).await;
    assert_eq!(newest(&h, "net_amount"), (exp["net_amount"].clone(), saved["net_amount"].clone()));
    let jan = format!("{base}/filings/vat/2026-01-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{jan}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{jan}/approve"), None).await;
    ceo.ok("POST", &format!("{jan}/mark-filed"), Some(json!({ "reference": "FTA-VAT-1", "filed_at": "2026-02-20" })))
        .await;
    fixed["net_amount"] = json!("1300");
    let (status, err) = ceo.call("PUT", &format!("{base}/expenses/{exp_id}"), Some(fixed)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(ceo.ok("GET", &hist("expenses", &exp_id), None).await.as_array().unwrap().len(), 1);

    // --- Journals are never edited; adjustments are dated in an open period ----------------------------
    let l = format!("{base}/ledger");
    let journal = |date: &str| json!({ "date": date, "memo": "Accrual", "lines": [{ "account": "6900", "debit": "100" }, { "account": "2500", "credit": "100" }] });
    let (status, err) = ceo.call("POST", &format!("{l}/journals"), Some(journal("2026-01-31"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let j = ceo.ok("POST", &format!("{l}/journals"), Some(journal("2026-02-05"))).await;
    let j_id = j["id"].as_str().unwrap();
    let (status, err) =
        ceo.call("POST", &format!("{l}/journals/{j_id}/reverse"), Some(json!({ "date": "2026-01-31" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    ceo.ok("POST", &format!("{l}/journals/{j_id}/reverse"), Some(json!({ "date": "2026-02-28" }))).await;
    let (status, _) = ceo.call("PUT", &format!("{l}/journals/{j_id}"), Some(journal("2026-02-06"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no in-place edit of a journal");

    // --- Fixed assets -----------------------------------------------------------------------------------
    let asset =
        json!({ "name": "Van", "acquired": "2026-03-10", "cost": "60000", "residual": "0", "useful_life_months": 60 });
    let van = ceo.ok("POST", &format!("{l}/fixed-assets"), Some(asset.clone())).await;
    let van_id = van["id"].as_str().unwrap().to_string();
    let mut sold = asset.clone();
    sold["disposed"] = json!("2026-12-31");
    sold["proceeds"] = json!("50000");
    ceo.ok("PUT", &format!("{l}/fixed-assets/{van_id}"), Some(sold)).await;
    let h = ceo.ok("GET", &hist("fixed_assets", &van_id), None).await;
    assert_eq!(newest(&h, "disposed"), (Value::Null, json!("2026-12-31")));

    // --- Bank lines: categorisation and its undo ------------------------------------------------------
    let bank = format!("{base}/bank");
    let acc = ceo
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })))
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               07/12/2026;SALIK TOPUP;R3;100.00;;900.00\n";
    ceo.ok(
        "POST",
        &format!("{bank}/accounts/{}/import", acc["id"].as_str().unwrap()),
        Some(json!({ "content": csv, "filename": "statement" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions"), None).await;
    let line = lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "R3").expect("imported line");
    let line_id = line["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{bank}/transactions/{line_id}/categorise"), Some(json!({ "account": "6600" }))).await;
    ceo.ok("POST", &format!("{bank}/transactions/{line_id}/reset"), None).await;
    let h = ceo.ok("GET", &hist("bank_transactions", &line_id), None).await;
    assert_eq!(h.as_array().unwrap().len(), 2);
    assert_eq!(newest(&h, "account"), (json!("6600"), Value::Null));

    // --- Every member reads the history; it stays within the company -----------------------------------
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("viewer-{run}@falcon.ae"), "role": "viewer" })),
        )
        .await;
    let mut viewer = Browser::new(&app);
    viewer.register("Omar Viewer", &format!("viewer-{run}@falcon.ae"), PW).await;
    viewer.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(viewer.ok("GET", &hist("customers", &customer_id), None).await.as_array().unwrap().len(), 2);
    assert_eq!(viewer.call("GET", &hist("journals", &customer_id), None).await.0, StatusCode::NOT_FOUND);
    let other = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let elsewhere = ceo.ok("GET", &format!("/api/companies/{other}/history/customers/{customer_id}"), None).await;
    assert_eq!(elsewhere, json!([]));

    // --- Key rotation re-encrypts the revisions ---------------------------------------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let h = ceo.ok("GET", &hist("customers", &customer_id), None).await;
    assert_eq!(newest(&h, "legal_name").1, json!("Oasis Retail Trading LLC"));
    let h = ceo.ok("GET", &hist("expenses", &exp_id), None).await;
    assert_eq!(h.as_array().unwrap().len(), 1);

    // --- A record purged from the trash takes its history with it ----------------------------------------
    ceo.ok("DELETE", &format!("{base}/customers/{customer_id}"), None).await;
    sqlx::query("UPDATE customers SET deleted_at = now() - interval '31 days' WHERE id = $1::uuid")
        .bind(&customer_id)
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM revisions WHERE record_id = $1::uuid")
        .bind(&customer_id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);

    // --- An expense ever in the books is voided and kept, even after an edit sent it back for approval;
    // one that never reached the books is purged ------------------------------------------------------------
    let acc_email = format!("acc-{run}@falcon.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acc_email, "role": "accountant" }))).await;
    let mut clerk = Browser::new(&app);
    clerk.register("Omar Accountant", &acc_email, PW).await;
    clerk.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let rules = json!({ "enabled": true, "threshold_aed": "10000" });
    ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(rules)).await;
    let expense = |description: &str| {
        json!({ "date": "2026-12-03", "supplier_name": "DEWA", "description": description, "category": "utilities",
                "currency": "AED", "net_amount": "400", "vat_amount": "20", "treatment": "standard" })
    };
    let booked = ceo.ok("POST", &format!("{base}/expenses"), Some(expense("Electricity"))).await;
    let booked_id = booked["id"].as_str().unwrap().to_string();
    assert_eq!(booked["approval"], Value::Null, "the owner books directly");
    let edited = clerk.ok("PUT", &format!("{base}/expenses/{booked_id}"), Some(expense("Electricity, December"))).await;
    assert_eq!(edited["approval"], "pending", "the accountant's edit goes back to the approvers");
    assert_eq!(edited["ever_booked"], true, "it was in the books: deleting it voids it");
    let pending = clerk.ok("POST", &format!("{base}/expenses"), Some(expense("Water"))).await;
    let pending_id = pending["id"].as_str().unwrap().to_string();
    assert_eq!((pending["approval"].as_str(), pending["ever_booked"].as_bool()), (Some("pending"), Some(false)));
    for id in [&booked_id, &pending_id] {
        clerk.ok("DELETE", &format!("{base}/expenses/{id}"), None).await;
    }
    let listed = ceo.ok("GET", &format!("{base}/expenses"), None).await;
    assert!(!listed.as_array().unwrap().iter().any(|e| e["id"] == booked_id.as_str()), "out of the books");
    let bin = ceo.ok("GET", &format!("{base}/trash"), None).await;
    let item = |id: &str| bin.as_array().unwrap().iter().find(|t| t["id"] == id).unwrap().clone();
    assert_eq!((item(&booked_id)["kept"].as_bool(), item(&booked_id)["purge_at"].is_null()), (Some(true), true));
    assert_eq!((item(&pending_id)["kept"].as_bool(), item(&pending_id)["purge_at"].is_string()), (Some(false), true));
    sqlx::query("UPDATE expenses SET deleted_at = now() - interval '31 days' WHERE id = ANY($1::uuid[])")
        .bind([&booked_id, &pending_id])
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::trash::purge(&db).await.unwrap();
    let ids: Vec<String> = ceo
        .ok("GET", &format!("{base}/trash"), None)
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    assert!(ids.contains(&booked_id) && !ids.contains(&pending_id), "{ids:?}");
    assert_eq!(ceo.ok("GET", &hist("expenses", &booked_id), None).await.as_array().unwrap().len(), 1, "history kept");
    // Restoring brings it back as it was deleted: waiting for approval.
    ceo.ok("POST", &format!("{base}/trash/expense/{booked_id}/restore"), None).await;
    assert_eq!(
        ceo.ok("GET", &format!("{base}/expenses/{booked_id}"), None).await["description"],
        "Electricity, December"
    );

    // --- A bank account whose lines are kept for retention is not deleted with them ---------------------
    let acc_id = acc["id"].as_str().unwrap().to_string();
    let (status, err) = ceo.call("DELETE", &format!("{bank}/accounts/{acc_id}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("lines_kept")), "R3 has a history");
    let lines = ceo.ok("GET", &format!("{bank}/transactions"), None).await;
    assert!(lines["items"].as_array().unwrap().iter().any(|t| t["id"] == line_id.as_str()));
    // Archiving is the way out: out of imports, matching and the default line list; lines and history kept.
    let archive = format!("{bank}/accounts/{acc_id}/archive");
    assert_eq!(clerk.call("POST", &archive, Some(json!({ "archived": true }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ceo.ok("POST", &archive, Some(json!({ "archived": true }))).await["archived"], true);
    let listed = |v: &Value| v["items"].as_array().unwrap().iter().any(|t| t["id"] == line_id.as_str());
    assert!(!listed(&ceo.ok("GET", &format!("{bank}/transactions"), None).await));
    assert!(listed(&ceo.ok("GET", &format!("{bank}/transactions?account_id={acc_id}"), None).await));
    let archived = |(status, err): (StatusCode, Value)| (status, err["error"].as_str().map(str::to_string));
    let want = (StatusCode::CONFLICT, Some("account_archived".to_string()));
    let six = json!({ "account": "6600" });
    assert_eq!(archived(ceo.call("POST", &format!("{bank}/transactions/{line_id}/categorise"), Some(six)).await), want);
    let file = json!({ "content": "x", "filename": "s" });
    assert_eq!(archived(ceo.call("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(file)).await), want);
    assert_eq!(ceo.ok("GET", &hist("bank_transactions", &line_id), None).await.as_array().unwrap().len(), 2);
    assert_eq!(ceo.ok("POST", &archive, Some(json!({ "archived": false }))).await["archived"], false);

    // --- Nothing reaches a filed VAT period: payments, bank reconciliation, stock, stamp costs, POS -------
    let today = fiscenvo::filings::today();
    let day = today.to_string();
    // Before the current period is filed: a payment, a categorised bank line, goods, stamps and a till.
    let paid = ceo
        .ok(
            "POST",
            &format!("{base}/invoices/{inv_id}/payments"),
            Some(json!({ "date": day, "amount": "100", "method": "30" })),
        )
        .await;
    let pid = paid["payments"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap().to_string();
    let csv = format!(
        "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
         {d};PARKING;T1;100.00;;800.00\n{d};FUEL;T2;50.00;;750.00\n",
        d = format!("{:02}/{:02}/{}", today.day(), u8::from(today.month()), today.year())
    );
    ceo.ok("POST", &format!("{bank}/accounts/{acc_id}/import"), Some(json!({ "content": csv, "filename": "s2" })))
        .await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions"), None).await;
    let line = |r: &str| {
        lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == r).expect(r)["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (t1, t2) = (line("T1"), line("T2"));
    ceo.ok("POST", &format!("{bank}/transactions/{t1}/categorise"), Some(json!({ "account": "6600" }))).await;
    let paper = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper", "item_type": "G", "unit_code": "H87", "price": "10", "hs_code": "480256",
                         "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let excise = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                         "activities": ["importer"] });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(excise)).await;
    let cigs = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Falcon Gold 20s", "sku": "FG20", "item_type": "G", "unit_code": "H87", "price": "30",
                         "hs_code": "240220", "track_stock": true,
                         "excise": { "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let till = ceo.ok("POST", &format!("{base}/pos/sessions"), Some(json!({ "float": "0" }))).await;
    let sid = till["id"].as_str().unwrap().to_string();
    let now = format!("{base}/filings/vat/{}", today.replace_day(1).unwrap());
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{now}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{now}/approve"), None).await;
    ceo.ok("POST", &format!("{now}/mark-filed"), Some(json!({ "reference": "FTA-VAT-NOW", "filed_at": day }))).await;

    let locked = |(status, err): (StatusCode, Value)| (status, err["error"].as_str().map(str::to_string));
    let want = (StatusCode::CONFLICT, Some("period_locked".to_string()));
    let pay = json!({ "date": day, "amount": "10", "method": "30" });
    assert_eq!(locked(ceo.call("POST", &format!("{base}/invoices/{inv_id}/payments"), Some(pay)).await), want);
    assert_eq!(locked(ceo.call("DELETE", &format!("{base}/invoices/{inv_id}/payments/{pid}"), None).await), want);
    let six = json!({ "account": "6600" });
    assert_eq!(locked(ceo.call("POST", &format!("{bank}/transactions/{t2}/categorise"), Some(six)).await), want);
    assert_eq!(locked(ceo.call("POST", &format!("{bank}/transactions/{t1}/reset"), None).await), want);
    ceo.ok("POST", &format!("{bank}/transactions/{t2}/ignore"), Some(json!({ "ignored": true }))).await; // posts nothing
    let receipt = json!({ "kind": "receipt", "date": day, "quantity": "5", "unit_cost": "2" });
    assert_eq!(locked(ceo.call("POST", &format!("{base}/items/{paper}/movements"), Some(receipt)).await), want);
    let stamps = |cost: Option<&str>| json!({ "item_id": cigs, "first": "AE000000001", "last": "AE000000009", "date": day, "cost": cost });
    assert_eq!(locked(ceo.call("POST", &format!("{base}/excise/stamps"), Some(stamps(Some("5")))).await), want);
    ceo.ok("POST", &format!("{base}/excise/stamps"), Some(stamps(None))).await; // without a cost nothing is posted
    let close = json!({ "counted": "0" });
    assert_eq!(locked(ceo.call("POST", &format!("{base}/pos/sessions/{sid}/close"), Some(close)).await), want);
}
