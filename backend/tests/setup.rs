//! The first-setup checklist: owners and admins mark steps done or skipped and dismiss the reminder; a step
//! whose service is configured is done whatever was marked; nobody below admin reads or changes it.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

async fn join(owner: &mut Browser, base: &str, email: &str, role: &str, member: &mut Browser) {
    member.register("Omar", email, PW).await;
    let invite = owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    member.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
}

#[tokio::test]
async fn setup_checklist() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha", &format!("setup-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let url = format!("{base}/setup");
    let state = |v: &Value, step: &str| v["steps"][step].as_str().unwrap_or_default().to_string();

    // A new company: every step to do, the reminder not dismissed.
    let fresh = owner.ok("GET", &url, None).await;
    assert_eq!(fresh["dismissed"], false);
    let steps = fresh["steps"].as_object().unwrap();
    assert_eq!(steps.len(), fiscenvo::setup::STEPS.len());
    assert!(steps.values().all(|s| s == "todo"), "{fresh}");

    // Marks: skipped, done, back to do.
    let mark = |step: &str, state: &str| json!({ "step": step, "state": state });
    assert_eq!(state(&owner.ok("PUT", &url, Some(mark("phone", "skipped"))).await, "phone"), "skipped");
    owner.ok("PUT", &url, Some(mark("messengers", "done"))).await;
    let v = owner.ok("PUT", &url, Some(mark("phone", "todo"))).await;
    assert_eq!((state(&v, "phone"), state(&v, "messengers")), ("todo".into(), "done".into()));
    owner.ok("PUT", &url, Some(mark("email", "skipped"))).await;

    // Validation.
    for (body, field, code) in [
        (mark("fax", "done"), "step", "invalid"),
        (mark("email", "maybe"), "state", "invalid"),
        (json!({ "step": "email" }), "state", "required"),
        (json!({}), "step", "required"),
    ] {
        let (status, err) = owner.call("PUT", &url, Some(body.clone())).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{body}");
    }

    // The built-in sandbox transmits nothing: e-invoicing is not set up with it.
    owner.ok("PUT", &format!("{base}/einvoicing"), Some(json!({ "provider": "sandbox" }))).await;
    assert_eq!(state(&owner.ok("GET", &url, None).await, "einvoicing"), "todo");
    // Configured services are done, whatever was marked: an e-invoicing provider's live service, a customer, a team
    // member.
    let live = json!({ "provider": "http", "endpoint_url": "https://asp.example.ae", "api_key": "k-1" });
    owner.ok("PUT", &format!("{base}/einvoicing"), Some(live)).await;
    owner
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let mut accountant = Browser::new(&app);
    join(&mut owner, &base, &format!("acc-{run}@falcon.ae"), "accountant", &mut accountant).await;
    // Corrections by adjusting entries only (B100): done once the ledger setting is on.
    owner.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;
    let v = owner.ok("GET", &url, None).await;
    for step in ["einvoicing", "crm", "team", "messengers", "corrections"] {
        assert_eq!(state(&v, step), "done", "{step}: {v}");
    }
    assert_eq!((state(&v, "email"), state(&v, "ai")), ("skipped".into(), "todo".into()));

    // Dismissing keeps the marks.
    let v = owner.ok("PUT", &url, Some(json!({ "dismissed": true }))).await;
    assert_eq!((v["dismissed"].as_bool(), state(&v, "email")), (Some(true), "skipped".into()));

    // Owners and admins only.
    assert_eq!(accountant.call("GET", &url, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(accountant.call("PUT", &url, Some(mark("ai", "skipped"))).await.0, StatusCode::FORBIDDEN);
    let mut admin = Browser::new(&app);
    join(&mut owner, &base, &format!("admin-{run}@falcon.ae"), "admin", &mut admin).await;
    let v = admin.ok("PUT", &url, Some(mark("ai", "skipped"))).await;
    assert_eq!((state(&v, "ai"), v["dismissed"].as_bool()), ("skipped".into(), Some(true)));
    let stored: String = sqlx::query_scalar("SELECT setup::text FROM companies WHERE id = $1::uuid")
        .bind(&cid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(stored.contains("\"ai\": \"skipped\""), "{stored}");
}
