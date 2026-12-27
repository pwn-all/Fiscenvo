//! The practice view lists exactly the signed-in person's companies, with their role and figures read
//! with their own keys; API tokens cannot use it.
mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn profile(name: &str) -> Value {
    json!({ "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
            "vat_registered": true, "trn": "100123456700003",
            "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" } })
}

async fn company(b: &mut Browser, name: &str) -> String {
    b.ok("POST", "/api/companies", Some(json!({ "profile": profile(name) }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn invite(owner: &mut Browser, cid: &str, email: &str, role: &str, member: &mut Browser) {
    let token = owner
        .ok("POST", &format!("/api/companies/{cid}/invitations"), Some(json!({ "email": email, "role": role })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    member.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
}

#[tokio::test]
async fn practice_lists_own_companies_with_their_figures() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let acct_email = format!("practice-{run}@falcon.ae");
    let mut acct = Browser::new(&app);
    acct.register("Omar", &acct_email, "correct horse battery staple").await;
    let mut other = Browser::new(&app);
    other.register("Sara", &format!("client-{run}@falcon.ae"), "correct horse battery staple").await;

    // Omar owns one company and is invited into two of Sara's; a fourth is Sara's alone.
    let own = company(&mut acct, "Omar Accounting LLC").await;
    let books = company(&mut other, "Sara Trading LLC").await;
    let read_only = company(&mut other, "Sara Holdings LLC").await;
    let private = company(&mut other, "Sara Private LLC").await;
    invite(&mut other, &books, &acct_email, "accountant", &mut acct).await;
    invite(&mut other, &read_only, &acct_email, "viewer", &mut acct).await;

    // An overdue invoice in Sara Trading, a draft in Omar's own company.
    let base = format!("/api/companies/{books}");
    let customer = other
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let line = json!([{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": "1000", "tax_category": "S" }]);
    let draft = other
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-09-01", "due_date": "2026-10-01",
                         "currency": "AED", "payment_means": "30", "transaction_flags": "00000000", "lines": line })),
        )
        .await;
    other.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let own_customer = acct
        .ok(
            "POST",
            &format!("/api/companies/{own}/customers"),
            Some(json!({ "kind": "business", "name": "Desert Rose", "legal_name": "Desert Rose LLC", "trn": "100234567800003",
                         "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    acct.ok(
        "POST",
        &format!("/api/companies/{own}/invoices"),
        Some(
            json!({ "kind": "invoice", "customer_id": own_customer["id"], "issue_date": "2026-12-01", "currency": "AED",
                     "payment_means": "30", "transaction_flags": "00000000", "lines": line }),
        ),
    )
    .await;

    let view = acct.ok("GET", "/api/practice", None).await;
    let rows = view["companies"].as_array().unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [own.as_str(), books.as_str(), read_only.as_str()], "own memberships only, never {private}");
    let by = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap().clone();
    let (o, b, r) = (by(&own), by(&books), by(&read_only));
    assert_eq!(
        (o["role"].as_str(), b["role"].as_str(), r["role"].as_str()),
        (Some("owner"), Some("accountant"), Some("viewer"))
    );
    assert!(rows.iter().all(|r| r["available"] == true), "{view}");
    assert_eq!(
        (b["receivable"].as_str(), b["overdue"].as_str(), b["overdue_count"].as_i64()),
        (Some("1050.00"), Some("1050.00"), Some(1))
    );
    assert_eq!((o["draft_count"].as_i64(), o["receivable"].as_str()), (Some(1), Some("0.00")));
    assert_eq!(b["approvals"], 0, "an accountant does not decide approvals");
    assert_eq!((view["total"].as_i64(), view["truncated"].as_bool()), (Some(3), Some(false)));

    // Sessions only: an API token gets nothing.
    acct.ok("PUT", &format!("/api/companies/{own}/ai/enabled"), Some(json!({ "enabled": true, "consent": true })))
        .await;
    let token = acct
        .ok("POST", &format!("/api/companies/{own}/tokens"), Some(json!({ "name": "CLI", "scope": "read" })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let req = Request::builder()
        .uri("/api/practice")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let _ = res.into_body().collect().await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
