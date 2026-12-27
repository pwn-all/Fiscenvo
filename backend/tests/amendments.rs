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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db.clone(), test_config(url))));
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
    // Written off: a sale for a price goes on an invoice (LEDGER.md "Selling a fixed asset").
    sold["disposed"] = json!("2026-12-31");
    sold["proceeds"] = json!("0");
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
    ceo.ok(
        "POST",
        &format!("{now}/mark-filed"),
        Some(json!({ "reference": "FTA-VAT-NOW", "filed_at": (today + time::Duration::days(32)).to_string() })),
    )
    .await;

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

/// A member of `base` with `role`, signed in with `PW`.
async fn member(
    app: &Router,
    inbox: &common::Inbox,
    owner: &mut Browser,
    base: &str,
    email: &str,
    role: &str,
) -> Browser {
    let invite = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register("Omar", email, PW).await;
    verify_email(&mut b, inbox, email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    b
}

/// FTA checklist 2.23: with "corrections by adjusting entries only" on, a posted purchase or asset is corrected
/// by reversing it and entering it again (docs/LEDGER.md "Corrections by adjusting entries").
#[tokio::test]
async fn corrections_by_adjusting_entries_only() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("adj-{run}@falcon.ae");
    ceo.register("Aisha Owner", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let (l, e) = (format!("{base}/ledger"), format!("{base}/expenses"));
    let error = |(status, err): (StatusCode, Value)| (status, err["error"].as_str().unwrap_or_default().to_string());
    let refused = |code: &str| (StatusCode::CONFLICT, code.to_string());

    // --- Off by default; switching it is an owner's or admin's, kept in the history ---------------------
    assert_eq!(ceo.ok("GET", &format!("{l}/settings"), None).await["adjusting_entries_only"], false);
    let mut acc = member(&app, &inbox, &mut ceo, &base, &format!("acc-{run}@falcon.ae"), "accountant").await;
    let on = json!({ "adjusting_entries_only": true });
    assert_eq!(acc.call("PUT", &format!("{l}/settings"), Some(on.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ceo.ok("PUT", &format!("{l}/settings"), Some(on)).await["adjusting_entries_only"], true);
    let h = ceo.ok("GET", &format!("{base}/history/ledger_settings/{cid}"), None).await;
    assert_eq!(newest(&h, "adjusting_entries_only"), (json!(false), json!(true)));
    let rules = json!({ "enabled": true, "threshold_aed": "10000" });
    ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(rules)).await;

    // --- A posted purchase: amounts, tax, dates, supplier, accounts and deletion are refused ------------
    let purchase = |net: &str, vat: &str, date: &str| {
        json!({ "date": date, "supplier_name": "DEWA", "supplier_trn": "100111222333003", "description": "Electricity",
                "category": "utilities", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard" })
    };
    let p1 = ceo.ok("POST", &e, Some(purchase("1000", "50", "2026-11-10"))).await;
    let p1_id = p1["id"].as_str().unwrap().to_string();
    assert_eq!(ceo.ok("GET", &format!("{e}/{p1_id}"), None).await["adjusting_only"], true);
    for (field, value) in [
        ("net_amount", "900"),
        ("vat_amount", "45"),
        ("treatment", "zero"),
        ("date", "2026-11-11"),
        ("supplier_name", "SEWA"),
        ("supplier_trn", "100111222444003"),
        ("category", "rent"),
        ("description", "Water"),
    ] {
        let mut x = p1.clone();
        x[field] = json!(value);
        if field == "treatment" {
            x["vat_amount"] = json!("0");
        }
        let got = error(ceo.call("PUT", &format!("{e}/{p1_id}"), Some(x)).await);
        assert_eq!(got, refused("adjusting_entries_only"), "{field}");
    }
    let got = error(ceo.call("DELETE", &format!("{e}/{p1_id}"), None).await);
    assert_eq!(got, refused("adjusting_entries_only"));
    // Notes, the Corporate Tax tags and the payment are not the posted purchase.
    let mut x = p1.clone();
    (x["notes"], x["private_percent"], x["paid_at"]) = (json!("Meter 42"), json!("10"), json!("2026-11-12"));
    let p1 = ceo.ok("PUT", &format!("{e}/{p1_id}"), Some(x)).await;
    assert_eq!((p1["notes"].as_str(), p1["approval"].as_str()), (Some("Meter 42"), None));
    let attachment = format!("data:application/pdf;base64,{}", "JVBERi0xLjQK");
    let put = ceo.call("PUT", &format!("{e}/{p1_id}/attachment"), Some(json!({ "file": attachment }))).await;
    assert_eq!(put.0, StatusCode::NO_CONTENT);
    let p1 = ceo.ok("GET", &format!("{e}/{p1_id}"), None).await;
    // Its tracking dimensions post with its cost (B115): moving it to another branch is refused; sent as posted, kept.
    let branch = json!({ "name": "Branch", "values": [{ "name": "Dubai" }, { "name": "Abu Dhabi" }] });
    let branch = ceo.ok("POST", &format!("{base}/dimensions"), Some(branch)).await;
    let (dxb, auh) = (branch["values"][0]["id"].as_str().unwrap(), branch["values"][1]["id"].as_str().unwrap());
    let mut tagged = purchase("400", "20", "2027-01-12");
    tagged["dims"] = json!({ dxb: "100" });
    let p4 = ceo.ok("POST", &e, Some(tagged)).await;
    let p4_path = format!("{e}/{}", p4["id"].as_str().unwrap());
    let mut x = p4.clone();
    x["dims"] = json!({ auh: "100" });
    assert_eq!(error(ceo.call("PUT", &p4_path, Some(x)).await), refused("adjusting_entries_only"));
    let mut x = p4.clone();
    x["notes"] = json!("Dubai shop");
    assert_eq!(ceo.ok("PUT", &p4_path, Some(x)).await["dims"], json!({ dxb: "100" }));

    // --- Drafts (waiting for approval) stay editable and deletable ---------------------------------------
    let draft = acc.ok("POST", &e, Some(purchase("300", "15", "2026-11-15"))).await;
    assert_eq!(draft["approval"], "pending");
    let draft_id = draft["id"].as_str().unwrap();
    let mut x = draft.clone();
    (x["net_amount"], x["vat_amount"]) = (json!("320"), json!("16"));
    acc.ok("PUT", &format!("{e}/{draft_id}"), Some(x)).await;
    assert_eq!(acc.call("DELETE", &format!("{e}/{draft_id}"), None).await.0, StatusCode::NO_CONTENT);

    // --- Reverse and re-enter: one transaction, linked both ways -----------------------------------------
    let mut fixed = p1.clone();
    (fixed["net_amount"], fixed["vat_amount"]) = (json!("800"), json!("40"));
    let body = json!({ "updated_at": p1["updated_at"], "replacement": fixed });
    let r = ceo.ok("POST", &format!("{e}/{p1_id}/reverse"), Some(body)).await;
    let copy_id = r["replacement"]["id"].as_str().unwrap().to_string();
    assert_eq!(r["reversed"]["reversal"]["replaced_by"], copy_id.as_str());
    assert_eq!(r["replacement"]["corrects"], p1_id.as_str());
    let copy = ceo.ok("GET", &format!("{e}/{copy_id}"), None).await;
    assert_eq!((copy["notes"].as_str(), copy["paid_at"].as_str()), (Some("Meter 42"), Some("2026-11-12")));
    assert_eq!((copy["has_attachment"].as_bool(), copy["approval"].as_str()), (Some(true), None));
    let h = ceo.ok("GET", &hist_of(&base, "expenses", &p1_id), None).await;
    assert_eq!(newest(&h, "reversal.replaced_by"), (Value::Null, json!(copy_id)));
    // A reversed purchase is kept as it is.
    for (method, path) in [("PUT", format!("{e}/{p1_id}")), ("DELETE", format!("{e}/{p1_id}"))] {
        assert_eq!(error(ceo.call(method, &path, Some(p1.clone())).await), refused("already_reversed"), "{method}");
    }
    let again = ceo.call("POST", &format!("{e}/{p1_id}/reverse"), Some(json!({}))).await;
    assert_eq!(error(again), refused("already_reversed"));
    // Reversed without a copy: what a deletion was.
    let p3 = ceo.ok("POST", &e, Some(purchase("200", "10", "2026-11-20"))).await;
    let p3_id = p3["id"].as_str().unwrap().to_string();
    let r = ceo.ok("POST", &format!("{e}/{p3_id}/reverse"), Some(json!({}))).await;
    assert_eq!(r["replacement"], Value::Null);

    // --- Payments still work: a bank line pays a purchase; a matched one is reset before it is reversed ---
    let p2 = ceo.ok("POST", &e, Some(purchase("500", "25", "2026-11-25"))).await;
    let p2_id = p2["id"].as_str().unwrap().to_string();
    let bank = format!("{base}/bank");
    let acct = ceo
        .ok("POST", &format!("{bank}/accounts"), Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })))
        .await;
    let csv = "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
               26/11/2026;DEWA BILL;R1;525.00;;475.00\n";
    let import = format!("{bank}/accounts/{}/import", acct["id"].as_str().unwrap());
    ceo.ok("POST", &import, Some(json!({ "content": csv, "filename": "statement" }))).await;
    let lines = ceo.ok("GET", &format!("{bank}/transactions"), None).await;
    let line = lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "R1").unwrap()["id"].clone();
    let links = json!({ "links": [{ "kind": "expense", "id": p2_id }] });
    ceo.ok("POST", &format!("{bank}/transactions/{}/match", line.as_str().unwrap()), Some(links)).await;
    let got = error(ceo.call("POST", &format!("{e}/{p2_id}/reverse"), Some(json!({}))).await);
    assert_eq!(got, refused("reconciled"));

    // --- The VAT return and the books: the reversal nets out in the purchase's own period -----------------
    let vat = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let box9 = vat["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap().clone();
    assert_eq!((box9["amount"].as_str(), box9["vat"].as_str()), (Some("1300.00"), Some("65.00")), "800 + 500: {box9}");
    let tb = ceo.ok("GET", &format!("{l}/reports/trial-balance?as_of=2026-12-31"), None).await;
    let balance = |c: &str| {
        let r = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == c).unwrap();
        let n = |k: &str| r[k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
        (n("debit") - n("credit")).to_string()
    };
    assert_eq!((balance("6200"), balance("1300")), ("1300.00".into(), "65.00".into()), "{tb}");
    let postings = ceo.ok("GET", &format!("{l}/postings?from=2026-11-01&to=2026-11-30"), None).await;
    for id in [&p1_id, &p3_id] {
        let mine: Vec<&Value> = postings.as_array().unwrap().iter().filter(|p| p["source_id"] == id.as_str()).collect();
        assert!(mine.iter().any(|p| p["memo"].as_str().unwrap().starts_with("Reversal: ")), "{mine:?}");
        assert!(mine.iter().all(|p| p["date"].as_str().unwrap().starts_with("2026-11")), "dated as the purchase");
        let mut net = std::collections::BTreeMap::<String, rust_decimal::Decimal>::new();
        for l in mine.iter().flat_map(|p| p["lines"].as_array().unwrap()) {
            let n = |k: &str| l[k].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
            *net.entry(l["account"].as_str().unwrap().into()).or_default() += n("debit") - n("credit");
        }
        assert!(net.values().all(|v| v.is_zero()), "the entries and their reversal net to nothing: {net:?}");
    }

    // --- Fixed assets: acquisition and depreciation stay, a disposal is recorded once ---------------------
    let van =
        json!({ "name": "Van", "acquired": "2026-11-01", "cost": "60000", "residual": "0", "useful_life_months": 60 });
    let van_id =
        ceo.ok("POST", &format!("{l}/fixed-assets"), Some(van.clone())).await["id"].as_str().unwrap().to_string();
    let asset = format!("{l}/fixed-assets/{van_id}");
    let mut x = van.clone();
    x["cost"] = json!("65000");
    assert_eq!(error(ceo.call("PUT", &asset, Some(x)).await), refused("adjusting_entries_only"));
    let mut x = van.clone();
    x["dims"] = json!({ auh: "100" });
    assert_eq!(
        error(ceo.call("PUT", &asset, Some(x)).await),
        refused("adjusting_entries_only"),
        "its depreciation posts there"
    );
    let mut sold = van.clone();
    (sold["notes"], sold["disposed"], sold["proceeds"]) = (json!("Written off"), json!("2026-12-10"), json!("0"));
    ceo.ok("PUT", &asset, Some(sold.clone())).await;
    sold["disposed"] = json!("2026-12-11");
    assert_eq!(error(ceo.call("PUT", &asset, Some(sold)).await), refused("adjusting_entries_only"));
    let mut right = van.clone();
    right["cost"] = json!("65000");
    let r = ceo.ok("POST", &format!("{asset}/reverse"), Some(json!({ "replacement": right }))).await;
    let new_van = r["replaced_by"].as_str().unwrap().to_string();
    let list = ceo.ok("GET", &format!("{l}/fixed-assets"), None).await;
    let find = |id: &str| list.as_array().unwrap().iter().find(|a| a["id"] == id).unwrap().clone();
    assert_eq!(find(&van_id)["reversal"]["replaced_by"], new_van.as_str());
    assert_eq!(
        (find(&new_van)["corrects"].as_str(), find(&new_van)["cost"].as_str()),
        (Some(van_id.as_str()), Some("65000"))
    );
    assert_eq!(error(ceo.call("PUT", &asset, Some(van.clone())).await), refused("already_reversed"));
    let vans = ceo.ok("GET", &format!("{l}/postings?from=2026-11-01&to=2026-11-30"), None).await;
    let acquired = |id: &str| {
        vans.as_array().unwrap().iter().filter(|p| p["source_id"] == id && p["source"] == "fixed_asset").count()
    };
    assert_eq!((acquired(&van_id), acquired(&new_van)), (2, 1), "the acquisition, its reversal, the new one");

    // --- Off again: edited in place, as before --------------------------------------------------------------
    ceo.ok("PUT", &format!("{l}/settings"), Some(json!({ "adjusting_entries_only": false }))).await;
    let mut x = copy.clone();
    x["net_amount"] = json!("850");
    ceo.ok("PUT", &format!("{e}/{copy_id}"), Some(x)).await;
    let log = ceo.ok("GET", &format!("{base}/audit"), None).await;
    let count = |a: &str| log.as_array().unwrap().iter().filter(|x| x["action"] == a).count();
    assert_eq!(
        (count("ledger.adjusting_entries_only"), count("expense.reversed"), count("ledger.asset_reversed")),
        (2, 2, 1)
    );
}

fn hist_of(base: &str, kind: &str, id: &str) -> String {
    format!("{base}/history/{kind}/{id}")
}

/// FTA checklist 2.14: an owner or admin makes a member change their password at the next sign-in.
#[tokio::test]
async fn password_change_at_next_sign_in() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("pwc-{run}@falcon.ae");
    ceo.register("Aisha Owner", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let email = format!("omar-{run}@falcon.ae");
    let mut omar = member(&app, &inbox, &mut ceo, &base, &email, "accountant").await;
    // Omar also owns another company: a token reaching only this one, and one reaching both.
    let other = omar.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let other_base = format!("/api/companies/{other}");
    omar.ok("PUT", &format!("{other_base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let mut new_token = async |companies: Value| {
        let body = json!({ "name": "Sheets", "scope": "read", "expires_days": 30, "company_ids": companies });
        omar.ok("POST", &format!("{base}/tokens"), Some(body)).await["token"].as_str().unwrap().to_string()
    };
    let token = new_token(json!([cid])).await;
    let both = new_token(json!([cid, other])).await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let id_of = |m: &Value, name: &str| {
        m["members"].as_array().unwrap().iter().find(|x| x["name"] == name).unwrap()["user_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (omar_id, ceo_id) = (id_of(&members, "Omar"), id_of(&members, "Aisha Owner"));
    let require = |uid: &str| format!("{base}/members/{uid}/require-password-change");

    // Only an owner or admin asks it of someone they manage, never of themselves.
    assert_eq!(omar.call("POST", &require(&ceo_id), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ceo.call("POST", &require(&ceo_id), None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(ceo.call("POST", &require(&omar_id), None).await.0, StatusCode::NO_CONTENT);
    let members = ceo.ok("GET", &format!("{base}/members"), None).await;
    let flag = |m: &Value| {
        m["members"].as_array().unwrap().iter().find(|x| x["name"] == "Omar").unwrap()["password_change_required"]
            .clone()
    };
    assert_eq!(flag(&members), true);
    let log = ceo.ok("GET", &format!("{base}/audit"), None).await;
    assert!(log.as_array().unwrap().iter().any(|x| x["action"] == "member.password_change_required"));

    // Their sessions ended; the next sign-in reaches only the password change and sign-out, the API nothing.
    assert_eq!(omar.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    let (status, res) = omar.login_mfa(&email, PW).await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(omar.ok("GET", "/api/me", None).await["user"]["password_change_required"], true);
    let blocked = |(status, err): (StatusCode, Value)| (status, err["error"].as_str().unwrap_or_default().to_string());
    let want = (StatusCode::FORBIDDEN, "password_change_required".to_string());
    assert_eq!(blocked(omar.call("GET", &format!("{base}/expenses"), None).await), want);
    assert_eq!(blocked(omar.call("GET", "/api/auth/sessions", None).await), want);
    // Their tokens lost this company for good; the other company's access is that company's to judge.
    let reach =
        async |token: &str, base: &str| bearer(&app, token, "GET", &format!("{base}/expenses"), Value::Null).await.0;
    assert_eq!(reach(&token, &base).await, StatusCode::UNAUTHORIZED, "a token of this company only is gone");
    assert_eq!(reach(&both, &base).await, StatusCode::NOT_FOUND);
    assert_eq!(reach(&both, &other_base).await, StatusCode::OK);

    // The change re-wraps their keys as any change does: company data opens, the flag is gone.
    let change = json!({ "current_password": PW, "new_password": "a fresh passphrase for omar" });
    assert_eq!(omar.call("POST", "/api/auth/password", Some(change)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(omar.ok("GET", "/api/me", None).await["user"]["password_change_required"], false);
    omar.ok("GET", &format!("{base}/expenses"), None).await;
    // The change does not bring the revoked token access back.
    assert_eq!(reach(&token, &base).await, StatusCode::UNAUTHORIZED);
    assert_eq!(reach(&both, &base).await, StatusCode::NOT_FOUND);
    assert_eq!(reach(&both, &other_base).await, StatusCode::OK);
    assert_eq!(flag(&ceo.ok("GET", &format!("{base}/members"), None).await), false);
    let mut again = Browser::new(&app);
    let (status, _) = again.login_mfa(&email, "a fresh passphrase for omar").await;
    assert_eq!(status, StatusCode::OK);
    again.ok("GET", &format!("{base}/expenses"), None).await;

    // A session without a second factor cannot enrol one while the change is required: it would outlive the change.
    let mut sara = Browser::new(&app);
    let sara_email = format!("sara-{run}@falcon.ae");
    sara.register_raw("Sara", &sara_email, PW).await;
    sqlx::query("UPDATE users SET password_change_required = true WHERE lower(email) = lower($1)")
        .bind(&sara_email)
        .execute(&db)
        .await
        .unwrap();
    for path in ["/api/auth/totp/setup", "/api/auth/passkeys/options"] {
        assert_eq!(blocked(sara.call("POST", path, Some(json!({}))).await), want, "{path}");
    }
    assert_eq!(sara.ok("GET", "/api/me", None).await["user"]["password_change_required"], true);
    let change = json!({ "current_password": PW, "new_password": "sara chose another passphrase" });
    assert_eq!(sara.call("POST", "/api/auth/password", Some(change)).await.0, StatusCode::NO_CONTENT);
    sara.ok("POST", "/api/auth/totp/setup", None).await;
}

/// Review fixes of reverse and re-enter: a correction that needs approval waits for it with the purchase still in the
/// books; responses carry the setting; a reversed purchase keeps its file and supplier link; imports take no
/// reversal links and do not count reversed purchases as recorded.
#[tokio::test]
async fn reverse_and_reenter_with_approvals_and_imports() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("rr-{run}@falcon.ae");
    ceo.register("Aisha Owner", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;
    let rules = json!({ "enabled": true, "threshold_aed": "10000" });
    ceo.ok("PUT", &format!("{base}/expense-approvals/settings"), Some(rules)).await;
    let mut acc = member(&app, &inbox, &mut ceo, &base, &format!("acc-{run}@falcon.ae"), "accountant").await;
    let e = format!("{base}/expenses");
    let error = |(status, err): (StatusCode, Value)| (status, err["error"].as_str().unwrap_or_default().to_string());
    let refused = |code: &str| (StatusCode::CONFLICT, code.to_string());
    let purchase = |net: &str, vat: &str, number: &str| {
        json!({ "date": "2026-11-10", "supplier_name": "DEWA", "supplier_trn": "100111222333003", "document_number": number,
                "description": "Electricity", "category": "utilities", "currency": "AED", "net_amount": net,
                "vat_amount": vat, "treatment": "standard" })
    };
    let box9 = async |ceo: &mut Browser| {
        let vat = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
        vat["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == "9").unwrap()["vat"].clone()
    };

    // The create response carries the setting.
    let p = ceo.ok("POST", &e, Some(purchase("1000", "50", "INV-1"))).await;
    assert_eq!(p["adjusting_only"], true);
    let p_id = p["id"].as_str().unwrap().to_string();

    // An accountant's correction waits for approval, and the purchase stays in the books until it is approved.
    let mut fixed = p.clone();
    (fixed["net_amount"], fixed["vat_amount"]) = (json!("800"), json!("40"));
    let correction = |fixed: &Value, version: &Value| json!({ "updated_at": version, "replacement": fixed });
    let r = acc.ok("POST", &format!("{e}/{p_id}/reverse"), Some(correction(&fixed, &p["updated_at"]))).await;
    assert_eq!(
        (r["reversed"]["reversal"].clone(), r["replacement"]["approval"].as_str()),
        (Value::Null, Some("pending"))
    );
    assert_eq!(r["replacement"]["corrects"], p_id.as_str());
    let copy = r["replacement"]["id"].as_str().unwrap().to_string();
    // While it waits, no other reversal of the purchase: it would leave the correction nothing to reverse.
    let mut again = correction(&fixed, &p["updated_at"]);
    again["replacement"]["allow_duplicate"] = json!(true);
    let got = error(acc.call("POST", &format!("{e}/{p_id}/reverse"), Some(again)).await);
    assert_eq!(got, refused("correction_pending"), "a second correction");
    let got = error(ceo.call("POST", &format!("{e}/{p_id}/reverse"), Some(json!({}))).await);
    assert_eq!(got, refused("correction_pending"), "a plain reversal");
    assert_eq!(box9(&mut ceo).await, "50.00", "the purchase, not yet its correction");
    // Rejected, the purchase stays; approved, the purchase is reversed with it, and the response carries the setting.
    ceo.ok("POST", &format!("{e}/{copy}/reject"), Some(json!({ "comment": "Check the meter" }))).await;
    assert_eq!(ceo.ok("GET", &format!("{e}/{p_id}"), None).await["reversal"], Value::Null);
    let approved = ceo.ok("POST", &format!("{e}/{copy}/approve"), Some(json!({}))).await;
    assert_eq!(approved["adjusting_only"], true);
    let p = ceo.ok("GET", &format!("{e}/{p_id}"), None).await;
    assert_eq!(p["reversal"]["replaced_by"], copy.as_str());
    assert_eq!(box9(&mut ceo).await, "40.00", "the correction only");

    // A correction made from an older version of the purchase is not approved: it would undo the change since.
    let p2 = ceo.ok("POST", &e, Some(purchase("500", "25", "INV-6"))).await;
    let p2_id = p2["id"].as_str().unwrap().to_string();
    let mut fixed2 = p2.clone();
    fixed2["net_amount"] = json!("450");
    fixed2["vat_amount"] = json!("22.50");
    let r = acc.ok("POST", &format!("{e}/{p2_id}/reverse"), Some(correction(&fixed2, &p2["updated_at"]))).await;
    let copy2 = r["replacement"]["id"].as_str().unwrap().to_string();
    let mut noted = p2.clone();
    noted["notes"] = json!("Meter replaced");
    ceo.ok("PUT", &format!("{e}/{p2_id}"), Some(noted)).await;
    let got = error(ceo.call("POST", &format!("{e}/{copy2}/approve"), Some(json!({}))).await);
    assert_eq!(got, refused("correction_outdated"));
    assert_eq!(ceo.ok("GET", &format!("{e}/{p2_id}"), None).await["reversal"], Value::Null, "still in the books");

    // A supplier relink answers with the setting too.
    let dewa =
        ceo.ok("POST", &format!("{base}/suppliers"), Some(json!({ "name": "DEWA", "trn": "100111222333003" }))).await;
    let relinked = ceo.ok("PUT", &format!("{e}/{p2_id}/supplier"), Some(json!({ "supplier_id": dewa["id"] }))).await;
    assert_eq!(relinked["adjusting_only"], true);

    // A reversed purchase keeps its file and its supplier link.
    let file = json!({ "file": format!("data:application/pdf;base64,{}", "JVBERi0xLjQK") });
    let got = error(ceo.call("PUT", &format!("{e}/{p_id}/attachment"), Some(file)).await);
    assert_eq!(got, refused("already_reversed"));
    let relink = json!({ "supplier_id": uuid::Uuid::now_v7() });
    assert_eq!(
        error(ceo.call("PUT", &format!("{e}/{p_id}/supplier"), Some(relink)).await),
        refused("already_reversed")
    );

    // An owner's correction is posted at once, and the response carries the setting.
    let q = ceo.ok("POST", &e, Some(purchase("300", "15", "INV-2"))).await;
    let q_id = q["id"].as_str().unwrap();
    let r = ceo.ok("POST", &format!("{e}/{q_id}/reverse"), Some(correction(&q, &q["updated_at"]))).await;
    assert_eq!(
        (r["replacement"]["approval"].clone(), r["replacement"]["adjusting_only"].clone()),
        (Value::Null, json!(true))
    );

    // Imports: a reversed row stays out, `corrects` is dropped, a reversed purchase's document is not a duplicate.
    let gone = ceo.ok("POST", &e, Some(purchase("200", "10", "INV-3"))).await;
    ceo.ok("POST", &format!("{e}/{}/reverse", gone["id"].as_str().unwrap()), Some(json!({}))).await;
    let mut reversed = purchase("100", "5", "INV-4");
    reversed["reversal"] = json!({ "at": "2026-11-11T00:00:00Z", "by": uuid::Uuid::now_v7(), "replaced_by": null });
    let mut linked = purchase("70", "3.50", "INV-5");
    linked["corrects"] = json!(p_id);
    let rows = json!({ "rows": [purchase("200", "10", "INV-3"), reversed, linked] });
    let report = ceo.ok("POST", &format!("{base}/import/expenses"), Some(rows)).await;
    assert_eq!((report["created"]["expenses"].as_u64(), report["skipped"].as_u64()), (Some(2), Some(1)), "{report}");
    assert_eq!(report["duplicates"], json!([]), "{report}");
    let list = ceo.ok("GET", &e, None).await;
    let imported =
        |n: &str| list.as_array().unwrap().iter().filter(|x| x["document_number"] == n).cloned().collect::<Vec<_>>();
    assert!(imported("INV-4").is_empty(), "the reversed row is not imported");
    assert_eq!((imported("INV-5").len(), imported("INV-5")[0]["corrects"].clone()), (1, Value::Null));
    assert_eq!(imported("INV-3").iter().filter(|x| x["reversal"].is_null()).count(), 1, "entered again");

    // The JSON backup import does the same, and leaves out a correction still waiting (unlinked, it would not
    // reverse its original once approved).
    let mut waiting = purchase("60", "3", "INV-7");
    (waiting["approval"], waiting["corrects"]) = (json!("pending"), json!(p_id));
    let mut linked = purchase("80", "4", "INV-8");
    linked["corrects"] = json!(p_id);
    let mut reversed = purchase("90", "4.50", "INV-9");
    reversed["reversal"] = json!({ "at": "2026-11-11T00:00:00Z", "by": uuid::Uuid::now_v7(), "replaced_by": null });
    let gone = ceo.ok("POST", &e, Some(purchase("40", "2", "INV-10"))).await;
    ceo.ok("POST", &format!("{e}/{}/reverse", gone["id"].as_str().unwrap()), Some(json!({}))).await;
    let backup = json!({ "format": "fiscenvo/backup", "version": 1,
                         "expenses": [waiting, linked, reversed, purchase("40", "2", "INV-10")] });
    let report = ceo.ok("POST", &format!("{base}/import/backup"), Some(json!({ "backup": backup }))).await;
    assert_eq!((report["created"]["expenses"].as_u64(), report["skipped"].as_u64()), (Some(2), Some(2)), "{report}");
    let list = ceo.ok("GET", &e, None).await;
    let imported =
        |n: &str| list.as_array().unwrap().iter().filter(|x| x["document_number"] == n).cloned().collect::<Vec<_>>();
    assert!(imported("INV-7").is_empty() && imported("INV-9").is_empty(), "the waiting and the reversed rows");
    assert_eq!((imported("INV-8").len(), imported("INV-8")[0]["corrects"].clone()), (1, Value::Null));
    assert_eq!(imported("INV-10").iter().filter(|x| x["reversal"].is_null()).count(), 1, "entered again");

    // A correction waiting for the purchase's row while a plain reversal holds it finds the purchase reversed: no
    // copy is left waiting with nothing to reverse.
    let p3 = ceo.ok("POST", &e, Some(purchase("150", "7.50", "INV-11"))).await;
    let p3_id = p3["id"].as_str().unwrap().to_string();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM expenses WHERE id = $1::uuid FOR UPDATE").bind(&p3_id).execute(&mut *tx).await.unwrap();
    let row_lock = "SELECT data, updated_at FROM expenses WHERE id = $1";
    let mut fixed3 = p3.clone();
    fixed3["net_amount"] = json!("140");
    fixed3["vat_amount"] = json!("7");
    let (db_ref, reverse_url, mut plain) = (&db, format!("{e}/{p3_id}/reverse"), ceo.clone());
    let (alone, corrected, _) = tokio::join!(
        plain.call("POST", &reverse_url, Some(json!({}))),
        async {
            common::wait_blocked(db_ref, 1, row_lock).await;
            acc.call("POST", &reverse_url, Some(correction(&fixed3, &p3["updated_at"]))).await
        },
        async move {
            common::wait_blocked(db_ref, 2, row_lock).await;
            tx.commit().await.unwrap();
        }
    );
    assert_eq!(alone.0, StatusCode::CREATED, "{}", alone.1);
    assert_eq!(error(corrected), refused("already_reversed"));
    let left = ceo.ok("GET", &e, None).await;
    assert!(!left.as_array().unwrap().iter().any(|x| x["corrects"] == p3_id.as_str()), "no copy waits");
}

/// A token grant waiting on the company lock while an owner or admin requires a password change is refused once it
/// gets the lock: no new grant while the change is pending.
#[tokio::test]
async fn no_grant_while_a_password_change_is_required() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let ceo_email = format!("grant-{run}@falcon.ae");
    ceo.register("Aisha Owner", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let email = format!("omar-grant-{run}@falcon.ae");
    let mut omar = member(&app, &inbox, &mut ceo, &base, &email, "accountant").await;
    let omar_id: uuid::Uuid = omar.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().parse().unwrap();

    // What `require_password_change` does, holding the company row while a token request waits for it.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR UPDATE").bind(&cid).execute(&mut *tx).await.unwrap();
    let body = json!({ "name": "Sheets", "scope": "read", "expires_days": 30 });
    let (db_ref, tokens_url) = (&db, format!("{base}/tokens"));
    let (made, _) = tokio::join!(omar.call("POST", &tokens_url, Some(body)), async move {
        // The token's row references the company: its insert waits for the lock.
        common::wait_blocked(db_ref, 1, "INSERT INTO api_tokens (id, user_id, company_id").await;
        sqlx::query("UPDATE users SET password_change_required = true WHERE id = $1")
            .bind(omar_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    });
    assert_eq!((made.0, made.1["error"].as_str()), (StatusCode::FORBIDDEN, Some("password_change_required")));
    let tokens: i64 = sqlx::query_scalar("SELECT count(*) FROM api_tokens WHERE user_id = $1")
        .bind(omar_id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(tokens, 0, "nothing was granted");

    // A grant for another company does not wait for this company's lock: it waits for the user's row instead.
    sqlx::query("UPDATE users SET password_change_required = false WHERE id = $1")
        .bind(omar_id)
        .execute(&db)
        .await
        .unwrap();
    let other = omar.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let other_base = format!("/api/companies/{other}");
    omar.ok("PUT", &format!("{other_base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR UPDATE").bind(&cid).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE users SET password_change_required = true WHERE id = $1")
        .bind(omar_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let body = json!({ "name": "Sheets", "scope": "read", "expires_days": 30, "company_ids": [other] });
    let other_tokens = format!("{other_base}/tokens");
    let (made, _) = tokio::join!(omar.call("POST", &other_tokens, Some(body)), async move {
        common::wait_blocked(db_ref, 1, "SELECT password_change_required FROM users WHERE id = $1 FOR UPDATE").await;
        tx.commit().await.unwrap();
    });
    assert_eq!((made.0, made.1["error"].as_str()), (StatusCode::FORBIDDEN, Some("password_change_required")));
}

/// An asset overlay saved during a reversal of its purchase is refused, and a reversal needs every entry it reverses
/// or removes in an open period, later month-ends included.
#[tokio::test]
async fn reversal_dates_and_overlay_race() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db.clone(), test_config(url))));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha Owner", &format!("revd-{run}@falcon.ae"), PW).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let first = today.replace_day(1).unwrap();
    let bought = (first - time::Duration::days(1)).replace_day(15).unwrap(); // mid last month
    let next = (first + time::Duration::days(40)).replace_day(1).unwrap(); // next month, after today
    let l = format!("{base}/ledger");
    let van = json!({ "name": "Van", "acquired": bought.to_string(), "cost": "12000", "residual": "0", "useful_life_months": 12 });
    let van_id = ceo.ok("POST", &format!("{l}/fixed-assets"), Some(van)).await["id"].as_str().unwrap().to_string();
    let laptop = json!({ "date": bought.to_string(), "supplier_name": "Sharaf DG", "description": "Laptop", "category": "office",
                         "currency": "AED", "net_amount": "6000", "vat_amount": "300", "treatment": "standard",
                         "capitalize": true, "useful_life_months": 12 });
    let laptop_id = ceo.ok("POST", &format!("{base}/expenses"), Some(laptop)).await["id"].as_str().unwrap().to_string();

    // The overlay of the laptop, saved while its purchase is being reversed, waits for the reversal (the purchase's row
    // lock, taken before anything is read) and finds the purchase gone from the register, as any reversed one is.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM expenses WHERE id = $1::uuid FOR UPDATE")
        .bind(&laptop_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let (mut a, mut b) = (ceo.clone(), ceo.clone());
    let reverse_lock = "SELECT data, updated_at FROM expenses WHERE id = $1";
    let overlay_lock = "SELECT id FROM expenses WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE";
    let overlay = json!({ "name": "", "acquired": bought.to_string(), "cost": "0", "residual": "0", "useful_life_months": 12,
                          "notes": "Serial 42" });
    let (db_ref, reverse_url) = (&db, format!("{base}/expenses/{laptop_id}/reverse"));
    let (reversed, saved, _) = tokio::join!(
        a.call("POST", &reverse_url, Some(json!({}))),
        async {
            common::wait_blocked(db_ref, 1, reverse_lock).await;
            b.call("PUT", &format!("{l}/fixed-assets/{laptop_id}"), Some(overlay)).await
        },
        async move {
            common::wait_blocked(db_ref, 1, reverse_lock).await;
            common::wait_blocked(db_ref, 1, overlay_lock).await;
            tx.commit().await.unwrap();
        }
    );
    assert_eq!(reversed.0, StatusCode::CREATED, "{}", reversed.1);
    assert_eq!((saved.0, saved.1["error"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")));

    // Once next month's return has been filed: reversing the van would take next month's depreciation out of it.
    let filing = format!("{base}/filings/vat/{next}");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{filing}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{filing}/approve"), None).await;
    let filed = json!({ "reference": "FTA-VAT-N", "filed_at": (next + time::Duration::days(32)).to_string() });
    ceo.ok("POST", &format!("{filing}/mark-filed"), Some(filed)).await;
    let (status, err) = ceo.call("POST", &format!("{l}/fixed-assets/{van_id}/reverse"), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// A company of its own with a verified owner: `(app, inbox, owner, base, company id, run)`.
async fn company_with_owner(prefix: &str) -> Option<(Router, common::Inbox, Browser, String, String, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(common::later_filings(AppState::new(db, cfg)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let email = format!("{prefix}-{run}@falcon.ae");
    ceo.register("Aisha Owner", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("/api/companies/{cid}/tax-settings"), Some(calendar)).await;
    Some((app, inbox, ceo, format!("/api/companies/{cid}"), cid, run))
}

/// The bytes of a GET (a file).
async fn file_of(b: &Browser, path: &str) -> (StatusCode, Vec<u8>) {
    let res = b.app.clone().oneshot(b.request("GET", path, "", true)).await.unwrap();
    let status = res.status();
    (status, res.into_body().collect().await.unwrap().to_bytes().to_vec())
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes))
}

/// B029: the audit trail pages through every entry once, in a stable order, filters exactly by dates (UAE days),
/// member, action and record, exports a sealed file "Check a return file" verifies, lists the amendments of a period,
/// and an issue whose audit entry cannot be written is not issued (FTA RD 3.2.3; checklist 2.24).
#[tokio::test]
async fn audit_trail_pages_filters_exports_and_commits_with_the_action() {
    let Some((app, inbox, mut ceo, base, cid, run)) = company_with_owner("audit").await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    // 2,500 entries over January and February 2026, every 30 minutes from New Year in the UAE; ten by nobody.
    sqlx::query(
        "INSERT INTO audit_log (company_id, user_id, action, details, ip, created_at) \
         SELECT $1::uuid, CASE WHEN g <= 2500 THEN $2::uuid END, \
                CASE WHEN g % 2 = 0 THEN 'invoice.issued' ELSE 'expense.created' END, jsonb_build_object('n', g), \
                '127.0.0.1', timestamptz '2026-01-01 00:00:00+04' + g * interval '30 minutes' \
         FROM generate_series(1, 2510) g",
    )
    .bind(&cid)
    .bind(&me)
    .execute(&db)
    .await
    .unwrap();
    let record = uuid::Uuid::new_v4().to_string();
    for (at, details) in
        [("2026-01-31 23:59:59+04", json!({})), ("2026-02-01 00:00:00+04", json!({ "expense_id": record }))]
    {
        sqlx::query(
            "INSERT INTO audit_log (company_id, user_id, action, details, created_at) VALUES ($1::uuid, $2::uuid, 'test.boundary', $3, $4::timestamptz)",
        )
        .bind(&cid)
        .bind(&me)
        .bind(&details)
        .bind(at)
        .execute(&db)
        .await
        .unwrap();
    }
    let audit = format!("{base}/audit");
    let range = "from=2026-01-01&to=2026-02-28";
    let (mut seen, mut before) = (Vec::new(), None::<i64>);
    loop {
        let cursor = before.map(|b| format!("&before={b}")).unwrap_or_default();
        let page = ceo.ok("GET", &format!("{audit}?{range}&limit=500{cursor}"), None).await;
        let ids: Vec<i64> = page.as_array().unwrap().iter().map(|e| e["id"].as_i64().unwrap()).collect();
        if ids.is_empty() {
            break;
        }
        before = ids.last().copied();
        seen.extend(ids);
    }
    assert_eq!(seen.len(), 2512, "every entry of the two months");
    assert!(seen.windows(2).all(|w| w[0] > w[1]), "newest first, each once");
    let count = async |b: &mut Browser, q: &str| {
        b.ok("GET", &format!("{audit}?{q}&limit=500"), None).await.as_array().unwrap().len()
    };
    assert_eq!(count(&mut ceo, &format!("{range}&action=invoice.issued&before=999999999999")).await, 500);
    let all = async |b: &mut Browser, q: &str| {
        let (mut n, mut before) = (0, i64::MAX);
        loop {
            let page = b.ok("GET", &format!("{audit}?{q}&limit=500&before={before}"), None).await;
            let page = page.as_array().unwrap();
            if page.is_empty() {
                return n;
            }
            n += page.len();
            before = page.last().unwrap()["id"].as_i64().unwrap();
        }
    };
    assert_eq!(all(&mut ceo, &format!("{range}&action=invoice.issued")).await, 1255);
    assert_eq!(all(&mut ceo, &format!("{range}&action=invoice.")).await, 1255, "every action of a kind");
    assert_eq!(all(&mut ceo, &format!("{range}&user_id={me}")).await, 2502, "not the ten by nobody");
    assert_eq!(all(&mut ceo, &format!("{range}&record={record}")).await, 1);
    // UAE days: 23:59:59 on 31 January is January's, midnight is February's.
    assert_eq!(count(&mut ceo, "from=2026-01-31&to=2026-01-31&action=test.boundary").await, 1);
    assert_eq!(count(&mut ceo, "from=2026-02-01&to=2026-02-01&action=test.boundary").await, 1);
    for (q, field) in [
        ("from=2026-13-01", "from"),
        ("to=2026-01-01&from=2026-02-01", "to"),
        ("limit=501", "limit"),
        ("user_id=nobody", "user_id"),
        ("action=DROP%20TABLE", "action"),
    ] {
        let (status, err) = ceo.call("GET", &format!("{audit}?{q}"), None).await;
        assert_eq!((status, err["fields"][field].is_string()), (StatusCode::UNPROCESSABLE_ENTITY, true), "{q}: {err}");
    }

    // January as a sealed CSV: exactly its entries, verified unchanged; one byte edited is a change.
    let january: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND created_at >= '2026-01-01 00:00+04' \
         AND created_at < '2026-02-01 00:00+04'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    let (status, csv) = file_of(&ceo, &format!("{audit}/export?from=2026-01-01&to=2026-01-31&format=csv")).await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8(csv.clone()).unwrap();
    assert_eq!(text.lines().count() as i64, january + 2, "a header, the entries and the seal");
    assert!(text.lines().nth(1).unwrap().contains("2025-12-31T20:30:00Z"), "oldest first, 00:30 in the UAE");
    let check = format!("{base}/filings/check-file");
    let verdict = async |b: &mut Browser, mime: &str, bytes: &[u8]| {
        b.ok("POST", &check, Some(json!({ "file": data_url(mime, bytes) }))).await["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(verdict(&mut ceo, "text/csv", &csv).await, "unchanged");
    let edited = text.replacen("expense.created", "expense.createe", 1);
    assert_eq!(verdict(&mut ceo, "text/csv", edited.as_bytes()).await, "changed");
    let (_, json_file) = file_of(&ceo, &format!("{audit}/export?from=2026-02-01&to=2026-02-28&format=json")).await;
    assert_eq!(verdict(&mut ceo, "application/json", &json_file).await, "unchanged");
    let doc: Value = serde_json::from_slice(&json_file).unwrap();
    assert_eq!(
        (&doc["list"], &doc["from"], &doc["to"]),
        (&json!("audit_log"), &json!("2026-02-01"), &json!("2026-02-28"))
    );

    // Viewers and accountants see none of it.
    for (role, who) in [("viewer", "v"), ("accountant", "a")] {
        let mut m = member(&app, &inbox, &mut ceo, &base, &format!("{who}-{run}@falcon.ae"), role).await;
        for path in [audit.clone(), format!("{audit}/export"), format!("{audit}/amendments")] {
            assert_eq!(m.call("GET", &path, None).await.0, StatusCode::FORBIDDEN, "{role} {path}");
        }
    }

    // The amendments of the period: an edited purchase and a customer's new TRN, before and after.
    let purchase = json!({ "date": "2026-11-10", "supplier_name": "DEWA", "supplier_trn": "100111222333003",
        "description": "Electricity", "category": "utilities", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
        "treatment": "standard" });
    let p = ceo.ok("POST", &format!("{base}/expenses"), Some(purchase)).await;
    let mut edit = p.clone();
    edit["description"] = json!("Electricity and water");
    ceo.ok("PUT", &format!("{base}/expenses/{}", p["id"].as_str().unwrap()), Some(edit)).await;
    let c = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let mut moved = c.clone();
    moved["trn"] = json!("100765432200003");
    ceo.ok("PUT", &format!("{base}/customers/{}", c["id"].as_str().unwrap()), Some(moved)).await;
    let today = ceo.ok("GET", &format!("{base}/audit/amendments?from=2026-01-01"), None).await;
    let change = |kind: &str, field: &str| {
        today.as_array().unwrap().iter().filter(|a| a["kind"] == kind).find_map(|a| {
            a["changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["field"] == field)
                .map(|x| (x["old"].clone(), x["new"].clone()))
        })
    };
    assert_eq!(change("expenses", "description"), Some((json!("Electricity"), json!("Electricity and water"))));
    assert_eq!(change("customers", "trn"), Some((json!("100765432100003"), json!("100765432200003"))));
    let only = ceo.ok("GET", &format!("{base}/audit/amendments?kind=customers"), None).await;
    assert!(only.as_array().unwrap().iter().all(|a| a["kind"] == "customers"));
    let (_, csv) = file_of(&ceo, &format!("{base}/audit/amendments?format=csv&kind=customers")).await;
    assert!(String::from_utf8(csv.clone()).unwrap().contains("\"trn\",\"100765432100003\",\"100765432200003\""));
    assert_eq!(verdict(&mut ceo, "text/csv", &csv).await, "unchanged");
    assert_eq!(
        ceo.call("GET", &format!("{base}/audit/amendments?kind=passwords"), None).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // An issue whose audit entry cannot be written is rolled back with it.
    let line = json!({ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "100", "tax_category": "S" });
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": "2026-11-11",
            "currency": "AED", "payment_means": "30", "transaction_flags": "00000000", "lines": [line] })),
        )
        .await;
    let f = format!("fail_audit_{run}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION {f}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.company_id = '{cid}' AND NEW.action = 'invoice.issued' THEN RAISE EXCEPTION 'audit store down'; END IF; \
         RETURN NEW; END $$; CREATE TRIGGER {f} BEFORE INSERT ON audit_log FOR EACH ROW EXECUTE FUNCTION {f}();"
    )))
    .execute(&db)
    .await
    .unwrap();
    let issue = format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap());
    let status = ceo.call("POST", &issue, None).await.0;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP TRIGGER {f} ON audit_log; DROP FUNCTION {f}();")))
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", draft["id"].as_str().unwrap()), None).await;
    assert_eq!((&inv["status"], &inv["number"]), (&json!("draft"), &Value::Null), "not issued without its audit entry");
    assert_eq!(ceo.ok("POST", &issue, None).await["status"], "issued");
}

/// B004: a purchase's source file is never lost: replacing or removing it keeps it as a version with its SHA-256, who
/// and when; history and the audit trail name both hashes; under adjusting entries only a booked purchase can gain a
/// file but not lose one; a filed period takes no change.
#[tokio::test]
async fn purchase_files_keep_every_version() {
    let Some((_, _, mut ceo, base, _, _)) = company_with_owner("files").await else { return };
    let e = format!("{base}/expenses");
    let purchase = json!({ "date": "2026-11-10", "supplier_name": "DEWA", "supplier_trn": "100111222333003",
        "description": "Electricity", "category": "utilities", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
        "treatment": "standard" });
    let id = ceo.ok("POST", &e, Some(purchase.clone())).await["id"].as_str().unwrap().to_string();
    let (a, b2) = (b"%PDF-1.4\n% first tax invoice\n".to_vec(), b"%PDF-1.4\n% corrected tax invoice\n".to_vec());
    let sha = |x: &[u8]| fiscenvo::crypto::hex(&fiscenvo::crypto::sha256(x));
    let put = async |b: &mut Browser, file: Option<&[u8]>| {
        b.call(
            "PUT",
            &format!("{e}/{id}/attachment"),
            Some(json!({ "file": file.map(|f| data_url("application/pdf", f)) })),
        )
        .await
    };
    assert_eq!(put(&mut ceo, Some(&a)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(put(&mut ceo, Some(&b2)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(file_of(&ceo, &format!("{e}/{id}/attachment")).await.1, b2, "the newest is the purchase's file");
    let versions = ceo.ok("GET", &format!("{e}/{id}/attachments"), None).await;
    let v = versions.as_array().unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(
        (&v[0]["sha256"], &v[0]["current"], &v[0]["removed_by"]),
        (&json!(sha(&a)), &json!(false), &json!("Aisha Owner"))
    );
    assert_eq!(
        (&v[1]["sha256"], &v[1]["current"], &v[1]["added_by"]),
        (&json!(sha(&b2)), &json!(true), &json!("Aisha Owner"))
    );
    assert_eq!(file_of(&ceo, &format!("{e}/{id}/attachments/1")).await.1, a, "the first one, byte for byte");
    assert_eq!(file_of(&ceo, &format!("{e}/{id}/attachments/2")).await.1, b2);
    assert_eq!(file_of(&ceo, &format!("{e}/{id}/attachments/3")).await.0, StatusCode::NOT_FOUND);
    let h = ceo.ok("GET", &format!("{base}/history/expenses/{id}"), None).await;
    assert_eq!(newest(&h, "attachment.sha256"), (json!(sha(&a)), json!(sha(&b2))));
    let audit = ceo.ok("GET", &format!("{base}/audit?action=expense.attachment_updated"), None).await;
    assert_eq!(
        (&audit[0]["details"]["old_sha256"], &audit[0]["details"]["new_sha256"]),
        (&json!(sha(&a)), &json!(sha(&b2)))
    );
    // Removed: no file on the purchase, both kept.
    assert_eq!(put(&mut ceo, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(file_of(&ceo, &format!("{e}/{id}/attachment")).await.0, StatusCode::NOT_FOUND);
    let versions = ceo.ok("GET", &format!("{e}/{id}/attachments"), None).await;
    assert!(versions.as_array().unwrap().iter().all(|v| v["current"] == false && v["removed_at"].is_string()));
    assert_eq!(file_of(&ceo, &format!("{e}/{id}/attachments/2")).await.1, b2);

    // Adjusting entries only: a booked purchase gains a file, never loses one.
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;
    assert_eq!(put(&mut ceo, Some(&a)).await.0, StatusCode::NO_CONTENT);
    let (status, err) = put(&mut ceo, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("adjusting_entries_only")));
    assert_eq!(put(&mut ceo, Some(&b2)).await.0, StatusCode::NO_CONTENT, "a new version is still allowed");
    assert_eq!(ceo.ok("GET", &format!("{e}/{id}/attachments"), None).await.as_array().unwrap().len(), 4);
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": false }))).await;

    // A filed period takes no new file.
    let q4 = format!("{base}/filings/vat/2026-10-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{q4}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{q4}/approve"), None).await;
    ceo.ok("POST", &format!("{q4}/mark-filed"), Some(json!({ "reference": "FTA-1", "filed_at": "2027-01-01" }))).await;
    let (status, err) = put(&mut ceo, Some(&a)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// A credit note settles the invoice it corrects in the transaction that issues it: the server stops in between and
/// neither is there. One a version left issued without settling settles on the next visit, once; the member who then
/// takes the credit off the invoice again keeps it off.
#[tokio::test]
async fn a_credit_note_and_the_invoice_it_settles_never_part() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let name = format!("note-{}", fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>()));
    let app = app(AppState::new(common::named_pool(&url, &name).await, test_config(url.clone())));
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha Owner", &format!("{name}@falcon.ae"), PW).await;
    let made = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile() }))).await;
    let key = made["recovery_key"].as_str().unwrap().to_string();
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(customer)).await["id"].clone();
    let sale = json!({ "kind": "invoice", "customer_id": customer, "issue_date": "2026-11-01", "currency": "AED",
        "payment_means": "30", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(sale)).await["id"].as_str().unwrap().to_string();
    let invoice = format!("{base}/invoices/{inv}");
    ceo.ok("POST", &format!("{invoice}/issue"), None).await;
    let mut draft = ceo.ok("POST", &format!("{invoice}/credit-note"), None).await;
    let cn = draft["id"].as_str().unwrap().to_string();
    let note = format!("{base}/invoices/{cn}");
    draft["issue_date"] = json!("2026-11-20");
    draft["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    draft["credit_note"]["reason"] = json!("Cancelled");
    ceo.ok("PUT", &note, Some(draft)).await;
    // What is left of each, and how often the credit is on them. 1,000.00 and 5% VAT: 1,050.00.
    let state = async |b: &mut Browser| {
        let (i, c) = (b.ok("GET", &invoice, None).await, b.ok("GET", &note, None).await);
        let n = |v: &Value| v["payments"].as_array().unwrap().len();
        let due = |v: &Value| v["totals"]["due"].as_str().unwrap().to_string();
        (c["status"].as_str().unwrap().to_string(), due(&i), due(&c), n(&i), n(&c))
    };
    let is = |s: &str, i: &str, c: &str, n: usize| (s.to_string(), i.to_string(), c.to_string(), n, n);

    // Every change of an issued document is kept as a revision: the settling is the first the issue writes.
    let mut gate = db.begin().await.unwrap();
    common::lock_table(&mut gate, "LOCK TABLE revisions IN SHARE MODE").await;
    let (mut tab, to) = (ceo.clone(), format!("{note}/issue"));
    let issuing = tokio::spawn(async move { tab.call("POST", &to, None).await });
    common::kill_blocked(&db, &name).await;
    gate.rollback().await.unwrap();
    assert!(issuing.await.unwrap().0.is_server_error());
    assert_eq!(state(&mut ceo).await, is("draft", "1050.00", "1050.00", 0));
    ceo.ok("POST", &format!("{note}/issue"), None).await;
    assert_eq!(state(&mut ceo).await, is("issued", "0.00", "0.00", 1));

    // As a version that settled after the issue left them when it was cut off in between.
    for id in [&inv, &cn] {
        common::edit_sealed(&db, &base, &key, "invoices", id, |d| {
            d["payments"] = json!([]);
            d.as_object_mut().unwrap().remove("settles_on_issue");
        })
        .await;
    }
    sqlx::query("DELETE FROM revisions WHERE record_id = ANY($1::uuid[])")
        .bind(vec![inv.clone(), cn.clone()])
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(state(&mut ceo).await, is("issued", "1050.00", "1050.00", 0));
    let run = format!("{base}/automation/run");
    // Not into closed books.
    let settings = format!("{base}/ledger/settings");
    ceo.ok("PUT", &settings, Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["credit_notes"], 0);
    let reopen = json!({ "books_closed_until": null, "reason": "To correct an invoice" });
    ceo.ok("PUT", &settings, Some(reopen)).await;
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["credit_notes"], 1);
    assert_eq!(state(&mut ceo).await, is("issued", "0.00", "0.00", 1));
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["credit_notes"], 0);
    let applied = ceo.ok("GET", &note, None).await["payments"][0]["id"].as_str().unwrap().to_string();
    ceo.ok("DELETE", &format!("{note}/payments/{applied}"), None).await;
    assert_eq!(ceo.ok("POST", &run, None).await["repaired"]["credit_notes"], 0, "the member's decision");
    assert_eq!(state(&mut ceo).await, is("issued", "1050.00", "1050.00", 0));
}
