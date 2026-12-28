//! CRM: pipeline stages and deals, notes and the customer timeline, tasks and their reminders, roles,
//! private notes, encryption at rest, key rotation and the trash. Rules: docs/CRM.md.
mod common;
#[path = "scenarios/support.rs"]
mod support;

use axum::http::StatusCode;
use common::{Browser, Inbox, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, crm};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

/// A member invited with `role`, registered, verified and joined.
async fn member(app: &axum::Router, owner: &mut Browser, base: &str, inbox: &Inbox, role: &str) -> Browser {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let email = format!("{role}-{run}@falcon.ae");
    let token =
        owner.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await["token"]
            .as_str()
            .unwrap()
            .to_string();
    let mut b = Browser::new(app);
    b.register(role, &email, PW).await;
    verify_email(&mut b, inbox, &email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": token }))).await;
    b
}

fn types(timeline: &Value) -> Vec<String> {
    timeline.as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn quote_keeps_the_stage_won_while_allocating_its_number() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Sales LLC", "المبيعات", "100123456700003")).await
    else {
        return;
    };
    let cust = co.owner.post(&co.p("customers"), json!({"kind":"individual","name":"Omar","address":{"street":"SZR","city":"Dubai","country":"AE","emirate":"DXB"}})).await;
    let d = co.owner.post(&co.p("crm/deals"), json!({"title":"Design","customer_id":cust["id"],"value":"500"})).await;
    let path = co.p(&format!("crm/deals/{}", support::id(&d)));
    let mut lock = co.db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id=$1 FOR NO KEY UPDATE")
        .bind(co.cid.parse::<uuid::Uuid>().unwrap())
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut tab = co.owner.b.clone();
    let (quote, won) = tokio::join!(
        async {
            tab.ok(
                "POST",
                &format!("{path}/document"),
                Some(json!({"kind":"quote","updated_at":d["updated_at"],"currency":"AED"})),
            )
            .await
        },
        async {
            common::wait_blocked(&co.db, 1, "UPDATE companies SET quote_seq").await;
            let won = co.owner.post(&format!("{path}/stage"), json!({"stage":"won"})).await;
            lock.commit().await.unwrap();
            won
        },
    );
    let current = co.owner.get(&path).await;
    assert_eq!(current["stage"], "won");
    assert_eq!(current["history"], won["history"]);
    assert_eq!(current["quote_ids"], json!([quote["document"]["id"]]));
}

#[tokio::test]
async fn deal_rate_requires_the_saved_currency_and_revision() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Design LLC", "التصميم", "100123456700003")).await
    else {
        return;
    };
    let cust = co.owner.post(&co.p("customers"), json!({"kind":"individual","name":"Omar","address":{"street":"SZR","city":"Dubai","country":"AE","emirate":"DXB"}})).await;
    let d = co
        .owner
        .post(
            &co.p("crm/deals"),
            json!({"stage":"won","title":"Design","customer_id":cust["id"],"value":"1000","currency":"USD"}),
        )
        .await;
    let path = co.p(&format!("crm/deals/{}/document", support::id(&d)));
    let mut req = json!({"kind":"invoice","exchange_rate":"4","currency":"EUR","updated_at":d["updated_at"]});
    let err = co.owner.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(req.clone())).await;
    assert_eq!(err["fields"]["currency"], "invalid");
    req["currency"] = json!("USD");
    req["updated_at"] = Value::Null;
    let err = co.owner.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(req.clone())).await;
    assert_eq!(err["fields"]["updated_at"], "required");
    req["updated_at"] = d["updated_at"].clone();
    req["exchange_rate"] = json!("3.6725");
    let made = co.owner.post(&path, req.clone()).await;
    let inv = co.owner.get(&co.p(&format!("invoices/{}", support::id(&made["document"])))).await;
    assert_eq!(inv["currency"], "USD");
    assert_eq!(inv["totals"]["lines"][0]["net_aed"], "3672.50");
    co.owner.fails(StatusCode::CONFLICT, "POST", &path, Some(req)).await;
}

/// A deal's quote or invoice is a sales document: a member whose sales access is none or view, even with full CRM
/// access, makes neither.
#[tokio::test]
async fn deal_documents_need_full_sales_access() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Pipeline LLC", "خط", "100123456700003")).await
    else {
        return;
    };
    let cust = co.owner.post(&co.p("customers"), json!({"kind":"individual","name":"Omar","address":{"street":"SZR","city":"Dubai","country":"AE","emirate":"DXB"}})).await;
    let d = co.owner.post(&co.p("crm/deals"), json!({"title":"Design","customer_id":cust["id"],"value":"500"})).await;
    let path = co.p(&format!("crm/deals/{}/document", support::id(&d)));
    let (cid, db): (uuid::Uuid, _) = (co.cid.parse().unwrap(), co.db.clone());
    let count = |table: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table} WHERE company_id = $1"
            )))
            .bind(cid)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    for (name, sales) in [("Noor", "none"), ("Vee", "view")] {
        let mut crm_only = co.member(name, "accountant", Some(json!({ "sales": sales }))).await;
        for kind in ["quote", "invoice"] {
            let body = json!({"kind": kind, "currency": "AED", "updated_at": d["updated_at"]});
            let err = crm_only.fails(StatusCode::FORBIDDEN, "POST", &path, Some(body)).await;
            assert_eq!(err["error"], "area_restricted", "sales {sales}, {kind}");
        }
    }
    assert_eq!((count("quotes").await, count("invoices").await), (0, 0), "nothing was made");
    let made = co.owner.post(&path, json!({"kind":"quote","currency":"AED","updated_at":d["updated_at"]})).await;
    assert_eq!(made["document"]["kind"], "quote");
}

/// A company that is not registered for VAT charges none on a deal's quote or invoice (Decree-Law Art. 65); a
/// registered one charges the standard rate.
#[tokio::test]
async fn deal_documents_follow_the_vat_registration() {
    let mut profile = support::profile("Small Studio LLC", "استوديو", "100123456700003");
    profile["vat_registered"] = json!(false);
    profile.as_object_mut().unwrap().remove("trn");
    let Some(mut co) = support::Co::start("Aisha", profile).await else { return };
    let cust = co.owner.post(&co.p("customers"), json!({"kind":"individual","name":"Omar","address":{"street":"SZR","city":"Dubai","country":"AE","emirate":"DXB"}})).await;
    let d = co.owner.post(&co.p("crm/deals"), json!({"title":"Design","customer_id":cust["id"],"value":"10000"})).await;
    let path = co.p(&format!("crm/deals/{}/document", support::id(&d)));
    let q = co.owner.post(&path, json!({"kind":"quote","currency":"AED","updated_at":d["updated_at"]})).await;
    let quote = co.owner.get(&co.p(&format!("quotes/{}", support::id(&q["document"])))).await;
    assert_eq!(quote["lines"][0]["tax_category"], "O", "{quote}");
    assert_eq!(
        (quote["totals"]["tax_total"].as_str(), quote["totals"]["tax_inclusive"].as_str()),
        (Some("0.00"), Some("10000.00"))
    );
    let d = co.owner.get(&co.p(&format!("crm/deals/{}", support::id(&d)))).await;
    let i = co.owner.post(&path, json!({"kind":"invoice","currency":"AED","updated_at":d["updated_at"]})).await;
    let inv = co.owner.get(&co.p(&format!("invoices/{}", support::id(&i["document"])))).await;
    assert_eq!(
        (inv["lines"][0]["tax_category"].as_str(), inv["totals"]["tax_inclusive"].as_str()),
        (Some("O"), Some("10000.00"))
    );

    let Some(mut vat) =
        support::Co::start("Aisha", support::profile("Big Studio LLC", "استوديو", "100123456700003")).await
    else {
        return;
    };
    let cust = vat.owner.post(&vat.p("customers"), json!({"kind":"individual","name":"Omar","address":{"street":"SZR","city":"Dubai","country":"AE","emirate":"DXB"}})).await;
    let d =
        vat.owner.post(&vat.p("crm/deals"), json!({"title":"Design","customer_id":cust["id"],"value":"10000"})).await;
    let path = vat.p(&format!("crm/deals/{}/document", support::id(&d)));
    let q = vat.owner.post(&path, json!({"kind":"quote","currency":"AED","updated_at":d["updated_at"]})).await;
    let quote = vat.owner.get(&vat.p(&format!("quotes/{}", support::id(&q["document"])))).await;
    assert_eq!(
        (quote["lines"][0]["tax_category"].as_str(), quote["totals"]["tax_inclusive"].as_str()),
        (Some("S"), Some("10500.00"))
    );
}

#[tokio::test]
async fn pipeline_notes_tasks_and_roles() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let state = AppState::new(db.clone(), cfg);
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let email = format!("crm-{run}@falcon.ae");
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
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

    // --- Pipeline stages ------------------------------------------------------------------------------
    let settings = ceo.ok("GET", &format!("{base}/crm/settings"), None).await;
    assert_eq!(settings["stages"].as_array().unwrap().len(), 6, "default pipeline");
    let mut stages = settings["stages"].clone();
    stages.as_array_mut().unwrap().retain(|s| s["kind"] != "lost");
    let (status, err) = ceo.call("PUT", &format!("{base}/crm/settings"), Some(json!({ "stages": stages }))).await;
    assert_eq!(
        (status, err["fields"]["stages"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("needs_open_won_lost"))
    );
    let mut stages = settings["stages"].clone();
    stages
        .as_array_mut()
        .unwrap()
        .insert(2, json!({ "id": "demo", "name": "Demo", "probability": 40, "kind": "open" }));
    let saved = ceo.ok("PUT", &format!("{base}/crm/settings"), Some(json!({ "stages": stages }))).await;
    assert_eq!(saved["stages"][2]["name"], "Demo");

    // --- Deals -------------------------------------------------------------------------------------------
    let deal = ceo
        .ok(
            "POST",
            &format!("{base}/crm/deals"),
            Some(json!({ "title": "Fit-out of the Khalifa St store", "customer_id": customer, "value": "48000" })),
        )
        .await;
    let deal_id = deal["id"].as_str().unwrap().to_string();
    assert_eq!((deal["stage"].as_str(), deal["probability"].as_u64()), (Some("lead"), Some(10)));
    assert_eq!(
        (deal["weighted_value"].as_str(), deal["customer_name"].as_str()),
        (Some("4800.00"), Some("Oasis Retail"))
    );
    let (status, _) =
        ceo.call("POST", &format!("{base}/crm/deals/{deal_id}/stage"), Some(json!({ "stage": "nope" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let moved = ceo.ok("POST", &format!("{base}/crm/deals/{deal_id}/stage"), Some(json!({ "stage": "demo" }))).await;
    assert_eq!((moved["stage_name"].as_str(), moved["closed_at"].as_str()), (Some("Demo"), None));
    let won = ceo.ok("POST", &format!("{base}/crm/deals/{deal_id}/stage"), Some(json!({ "stage": "won" }))).await;
    assert_eq!(won["stage_kind"], "won");
    assert!(won["closed_at"].is_string());
    assert_eq!(won["history"].as_array().unwrap().len(), 3, "lead → demo → won");
    // A stage that still holds deals cannot be removed.
    let mut fewer = saved["stages"].clone();
    fewer.as_array_mut().unwrap().retain(|s| s["id"] != "won");
    fewer.as_array_mut().unwrap().push(json!({ "id": "closed", "name": "Closed", "probability": 100, "kind": "won" }));
    let (status, err) = ceo.call("PUT", &format!("{base}/crm/settings"), Some(json!({ "stages": fewer }))).await;
    assert_eq!((status, err["fields"]["stages"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("stage_in_use")));
    // Won: an invoice draft and a quote for the deal, linked to it.
    let made = ceo
        .ok(
            "POST",
            &format!("{base}/crm/deals/{deal_id}/document"),
            Some(json!({ "kind": "invoice", "currency":"AED", "updated_at":won["updated_at"] })),
        )
        .await;
    let draft = ceo.ok("GET", &format!("{base}/invoices/{}", made["document"]["id"].as_str().unwrap()), None).await;
    assert_eq!(
        (draft["status"].as_str(), draft["totals"]["tax_inclusive"].as_str()),
        (Some("draft"), Some("50400.00"))
    );
    let made = ceo
        .ok(
            "POST",
            &format!("{base}/crm/deals/{deal_id}/document"),
            Some(json!({ "kind": "quote", "currency":"AED", "updated_at":made["deal"]["updated_at"] })),
        )
        .await;
    assert_eq!(made["deal"]["quote_ids"].as_array().unwrap().len(), 1);
    assert_eq!(made["deal"]["invoice_ids"].as_array().unwrap().len(), 1);
    let won_list = ceo.ok("GET", &format!("{base}/crm/deals?stage=won"), None).await;
    assert_eq!(won_list.as_array().unwrap().len(), 1);

    // --- Notes and the timeline -----------------------------------------------------------------------
    ceo.ok(
        "POST",
        &format!("{base}/crm/notes"),
        Some(json!({ "customer_id": customer, "kind": "call", "text": "Called Omar about the store layout" })),
    )
    .await;
    let on_deal = ceo
        .ok("POST", &format!("{base}/crm/notes"), Some(json!({ "deal_id": deal_id, "text": "Site visit booked" })))
        .await;
    assert_eq!(on_deal["customer_id"], customer, "a note on a deal lands on its customer's timeline");
    let issued = ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{}/payments", issued["id"].as_str().unwrap()),
        Some(json!({ "date": draft["issue_date"], "amount": "1000", "method": "30" })),
    )
    .await;
    let timeline = ceo.ok("GET", &format!("{base}/customers/{customer}/timeline"), None).await;
    let kinds = types(&timeline);
    for kind in ["call", "note", "deal_created", "deal_stage", "invoice_issued", "payment", "quote_created"] {
        assert!(kinds.contains(&kind.to_string()), "{kind} in {kinds:?}");
    }

    // --- Tasks and reminders --------------------------------------------------------------------------
    let task = ceo
        .ok(
            "POST",
            &format!("{base}/crm/tasks"),
            Some(json!({ "title": "Send the revised layout", "due_date": "2026-01-02", "customer_id": customer, "deal_id": deal_id })),
        )
        .await;
    assert_eq!((task["overdue"].as_bool(), task["assignee_name"].as_str()), (Some(true), Some("Aisha")));
    let mine = ceo.ok("GET", &format!("{base}/crm/tasks"), None).await;
    assert_eq!(mine.as_array().unwrap().len(), 1);
    let before = inbox.lock().unwrap().len();
    assert!(crm::send_reminders(&state).await.unwrap() >= 1);
    assert_eq!(crm::send_reminders(&state).await.unwrap(), 0, "once a day");
    for _ in 0..100 {
        if inbox.lock().unwrap().len() > before {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let reminder =
        inbox.lock().unwrap()[before..].iter().find(|m| m.contains(&email)).cloned().expect("reminder emailed");
    assert!(!common::decode_mail(&reminder).contains("revised layout"), "no task titles leave the encrypted store");
    let done = ceo
        .ok(
            "PUT",
            &format!("{base}/crm/tasks/{}", task["id"].as_str().unwrap()),
            Some(json!({ "title": "Send the revised layout", "done": true })),
        )
        .await;
    assert_eq!(done["done"], true);
    assert_eq!(ceo.ok("GET", &format!("{base}/crm/tasks"), None).await.as_array().unwrap().len(), 0, "done tasks hide");

    // --- Encryption at rest ---------------------------------------------------------------------------
    for (table, secret) in [
        ("SELECT data FROM crm_deals WHERE company_id = $1", "Khalifa St store"),
        ("SELECT data FROM crm_notes WHERE company_id = $1", "store layout"),
        ("SELECT data FROM crm_tasks WHERE company_id = $1", "revised layout"),
    ] {
        let rows: Vec<Vec<u8>> =
            sqlx::query_scalar(table).bind(uuid::Uuid::parse_str(&cid).unwrap()).fetch_all(&db).await.unwrap();
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|r| !String::from_utf8_lossy(r).contains(secret)), "{table} holds plaintext");
    }

    // --- Roles and private notes --------------------------------------------------------------------
    let mut viewer = member(&app, &mut ceo, &base, &inbox, "viewer").await;
    let mut acct = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    assert_eq!(viewer.ok("GET", &format!("{base}/crm/deals"), None).await.as_array().unwrap().len(), 1);
    let (status, _) = viewer.call("POST", &format!("{base}/crm/deals"), Some(json!({ "title": "x" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) =
        viewer.call("POST", &format!("{base}/crm/notes"), Some(json!({ "customer_id": customer, "text": "x" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = acct.call("PUT", &format!("{base}/crm/settings"), Some(json!({ "stages": stages }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only admins shape the pipeline");
    let own = acct
        .ok(
            "POST",
            &format!("{base}/crm/notes"),
            Some(json!({ "customer_id": customer, "kind": "meeting", "text": "Met their CFO" })),
        )
        .await;
    let ceo_note =
        timeline.as_array().unwrap().iter().find(|e| e["type"] == "call").unwrap()["id"].as_str().unwrap().to_string();
    let (status, _) =
        acct.call("PUT", &format!("{base}/crm/notes/{ceo_note}"), Some(json!({ "text": "rewritten" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "notes are edited by their author or an admin");
    let mut private = saved.clone();
    private["private_notes"] = json!(true);
    ceo.ok("PUT", &format!("{base}/crm/settings"), Some(private)).await;
    let seen = types(&acct.ok("GET", &format!("{base}/customers/{customer}/timeline"), None).await);
    assert!(seen.contains(&"meeting".to_string()) && !seen.contains(&"call".to_string()), "{seen:?}");
    let all = types(&ceo.ok("GET", &format!("{base}/customers/{customer}/timeline"), None).await);
    assert!(all.contains(&"meeting".to_string()) && all.contains(&"call".to_string()), "admins see every note");

    // --- Key rotation, trash --------------------------------------------------------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(
        ceo.ok("GET", &format!("{base}/crm/deals/{deal_id}"), None).await["title"],
        "Fit-out of the Khalifa St store"
    );
    assert_eq!(ceo.ok("GET", &format!("{base}/crm/settings"), None).await["private_notes"], true);
    ceo.ok("DELETE", &format!("{base}/crm/deals/{deal_id}"), None).await;
    ceo.ok("DELETE", &format!("{base}/crm/notes/{}", own["id"].as_str().unwrap()), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/crm/deals"), None).await.as_array().unwrap().len(), 0);
    let trash = ceo.ok("GET", &format!("{base}/trash"), None).await;
    let labels: Vec<&str> = trash.as_array().unwrap().iter().filter_map(|t| t["label"].as_str()).collect();
    assert!(labels.contains(&"Fit-out of the Khalifa St store") && labels.contains(&"Met their CFO"), "{labels:?}");
    ceo.ok("POST", &format!("{base}/trash/deal/{deal_id}/restore"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/crm/deals"), None).await.as_array().unwrap().len(), 1);

    // Private notes stay private in the trash: another accountant neither sees nor restores them.
    ceo.ok("DELETE", &format!("{base}/crm/notes/{ceo_note}"), None).await;
    let theirs = acct.ok("GET", &format!("{base}/trash"), None).await;
    assert!(!theirs.as_array().unwrap().iter().any(|t| t["id"] == ceo_note.as_str()), "{theirs}");
    let (status, _) = acct.call("POST", &format!("{base}/trash/note/{ceo_note}/restore"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let mine = ceo.ok("GET", &format!("{base}/trash"), None).await;
    assert!(mine.as_array().unwrap().iter().any(|t| t["id"] == ceo_note.as_str()), "the author's admin still sees it");
}

/// A company with one customer, its owner signed in: (database, owner, company id, customer id).
async fn company_with_customer(url: String) -> (sqlx::PgPool, Browser, String, String) {
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url);
    cfg.smtp_url = Some(smtp);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    let email = format!("crm-race-{run}@falcon.ae");
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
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
    (db, ceo, cid, customer)
}

/// A quote or invoice made from a deal while someone else edits the deal: the document is linked, and neither side
/// saves its stale copy of the deal over the other's change.
#[tokio::test]
async fn deal_documents_and_concurrent_edits() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (db, mut ceo, cid, customer) = company_with_customer(url).await;
    let base = format!("/api/companies/{cid}");
    let deal = ceo
        .ok(
            "POST",
            &format!("{base}/crm/deals"),
            Some(json!({ "title": "Store fit-out", "customer_id": customer, "value": "1000" })),
        )
        .await;
    let deal_id = deal["id"].as_str().unwrap().to_string();
    let path = format!("{base}/crm/deals/{deal_id}");
    let document = format!("{path}/document");

    // The quote waits on the company's quote numbering, its copy of the deal still open, while the deal is won.
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR NO KEY UPDATE")
        .bind(&cid)
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut tab, at, quote) = (
        ceo.clone(),
        document.clone(),
        json!({ "kind": "quote", "currency": "AED", "updated_at": deal["updated_at"] }),
    );
    let quoting = tokio::spawn(async move { tab.call("POST", &at, Some(quote)).await });
    common::wait_behind(&db, holder, 1).await;
    ceo.ok("POST", &format!("{path}/stage"), Some(json!({ "stage": "won" }))).await;
    hold.commit().await.unwrap();
    assert_eq!(quoting.await.unwrap().0, StatusCode::OK);
    let now = ceo.ok("GET", &path, None).await;
    assert_eq!(now["stage_kind"], "won", "the quote does not reopen the deal");
    assert_eq!(now["quote_ids"].as_array().unwrap().len(), 1);

    // An invoice waits to be linked while an edit of the deal, read before the link, waits to be saved.
    let mut hold = db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
    sqlx::query("SELECT 1 FROM crm_deals WHERE id = $1::uuid FOR UPDATE")
        .bind(&deal_id)
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut tab, at, invoice) = (
        ceo.clone(),
        document.clone(),
        json!({ "kind": "invoice", "currency": "AED", "updated_at": now["updated_at"] }),
    );
    let invoicing = tokio::spawn(async move { tab.call("POST", &at, Some(invoice)).await });
    common::wait_behind(&db, holder, 1).await;
    let edit = json!({ "title": "Store fit-out, phase 1", "customer_id": customer, "value": "1000", "stage": "won" });
    let (mut tab, at) = (ceo.clone(), path.clone());
    let editing = tokio::spawn(async move { tab.call("PUT", &at, Some(edit)).await });
    common::wait_behind(&db, holder, 2).await;
    hold.commit().await.unwrap();
    assert_eq!(invoicing.await.unwrap().0, StatusCode::OK);
    assert_eq!(editing.await.unwrap().0, StatusCode::OK);
    let now = ceo.ok("GET", &path, None).await;
    assert_eq!(
        (
            now["title"].as_str(),
            now["invoice_ids"].as_array().unwrap().len(),
            now["quote_ids"].as_array().unwrap().len()
        ),
        (Some("Store fit-out, phase 1"), 1, 1),
        "the edit keeps the links made meanwhile"
    );
}

/// A foreign-currency deal's document is priced at a rate for the deal's saved currency, never one the form showed
/// for an unsaved change.
#[tokio::test]
async fn deal_documents_price_the_saved_currency() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let (_, mut ceo, cid, customer) = company_with_customer(url).await;
    let base = format!("/api/companies/{cid}");
    // A rate is for the currency the form showed: one for another currency than the saved deal's prices nothing.
    let usd = json!({ "title": "Store fit-out, phase 2", "customer_id": customer, "value": "1000", "currency": "USD", "stage": "won" });
    let usd = ceo.ok("POST", &format!("{base}/crm/deals"), Some(usd)).await;
    let (version, usd) = (usd["updated_at"].clone(), usd["id"].as_str().unwrap().to_string());
    let document = format!("{base}/crm/deals/{usd}/document");
    let eur = json!({ "kind": "invoice", "currency": "EUR", "exchange_rate": "4", "updated_at": version });
    let (status, err) = ceo.call("POST", &document, Some(eur)).await;
    assert_eq!((status, err["fields"]["currency"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let (status, err) = ceo.call("POST", &document, Some(json!({ "kind": "invoice", "exchange_rate": "4" }))).await;
    assert_eq!((status, err["fields"]["currency"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let deal = ceo.ok("GET", &format!("{base}/crm/deals/{usd}"), None).await;
    assert!(deal["invoice_ids"].as_array().unwrap().is_empty(), "nothing was created");
    let made = ceo
        .ok(
            "POST",
            &document,
            Some(json!({ "kind": "invoice", "currency": "USD", "exchange_rate": "3.6725", "updated_at": version })),
        )
        .await;
    let inv = ceo.ok("GET", &format!("{base}/invoices/{}", made["document"]["id"].as_str().unwrap()), None).await;
    assert_eq!((inv["currency"].as_str(), inv["exchange_rate"].as_str()), (Some("USD"), Some("3.6725")));
}

fn individual(name: &str) -> Value {
    json!({ "kind": "individual", "name": name, "email": "one@oasis.ae",
            "address": { "street": "SZR", "city": "Dubai", "country": "AE", "emirate": "DXB" } })
}

/// Sam has left the company, and a customer, a purchase and a deal are in the trash: what names them takes every other
/// change, and only naming them anew is refused.
#[tokio::test]
async fn names_of_who_left_and_what_was_deleted_stop_no_change() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Handover LLC", "تسليم", "100123456700003")).await
    else {
        return;
    };
    let sam = co.member("Sam", "accountant", None).await.id;
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    let fields =
        json!([{ "key": "manager", "record": "customer", "label": "Manager", "type": "link", "link": "member" }]);
    u.put(&p("custom-fields"), json!({ "fields": fields })).await;
    let mut managed = individual("Omar");
    managed["custom_fields"] = json!({ "manager": sam });
    let managed = p(&format!("customers/{}", support::id(&u.post(&p("customers"), managed).await)));
    let gone = support::id(&u.post(&p("customers"), individual("Huda")).await);
    let deal = u
        .post(&p("crm/deals"), json!({ "title": "Fit-out", "owner_id": sam, "customer_id": gone, "value": "5" }))
        .await;
    let deal = p(&format!("crm/deals/{}", support::id(&deal)));
    let lost = support::id(&u.post(&p("crm/deals"), json!({ "title": "Lost" })).await);
    let task = u
        .post(&p("crm/tasks"), json!({ "title": "Call", "assignee_id": sam, "deal_id": lost, "customer_id": gone }))
        .await;
    let bill = json!({ "date": support::today().to_string(), "supplier_name": "Tower", "description": "Rent",
                       "category": "rent", "currency": "AED", "net_amount": "100", "vat_amount": "0", "treatment": "exempt" });
    let bill = support::id(&u.post(&p("expenses"), bill).await);
    let file = "data:application/pdf;base64,JVBERi0xLjQKJSVFT0Y=";
    let lease = json!({ "file": file, "filename": "lease.pdf", "party": "customer", "customer_id": gone, "expense_ids": [bill] });
    let lease = p(&format!("contracts/{}", support::id(&u.post(&p("contracts"), lease).await)));
    let folder = support::id(&u.post(&p("files/folders"), json!({ "name": "Board", "members": [sam] })).await);
    let shop = |name: &str| {
        json!({ "name": name, "customer_id": gone, "billing": "project_rate", "hourly_rate": "400",
                "members": [{ "user_id": sam, "cost_rate": "150" }] })
    };
    let project = p(&format!("projects/{}", support::id(&u.post(&p("projects"), shop("Shop")).await)));
    let rule = json!({ "name": "Tell", "object": "customer", "event": "created",
                       "actions": [{ "kind": "notify", "members": [sam, u.id], "text": "New" }, { "kind": "task", "text": "Call", "member": sam }] });
    let rule = p(&format!("automation-rules/{}", support::id(&u.post(&p("automation-rules"), rule).await)));

    u.ok("DELETE", &p(&format!("members/{sam}")), None).await;
    for path in [format!("customers/{gone}"), format!("expenses/{bill}"), format!("crm/deals/{lost}")] {
        u.ok("DELETE", &p(&path), None).await;
    }

    let mut c = u.get(&managed).await;
    c["email"] = json!("two@oasis.ae");
    let c = u.put(&managed, c).await;
    assert_eq!(
        (c["email"].as_str(), c["custom_fields"]["manager"].as_str()),
        (Some("two@oasis.ae"), Some(sam.as_str()))
    );
    let won = u.post(&format!("{deal}/stage"), json!({ "stage": "won" })).await;
    assert_eq!((won["stage"].as_str(), won["owner_name"].as_str()), (Some("won"), Some("Sam")));
    assert_eq!(won["history"][1]["by_name"], "Aisha", "a name, not an id: {won}");
    let mut done = task.clone();
    done["done"] = json!(true);
    let done = u.put(&p(&format!("crm/tasks/{}", support::id(&task))), done).await;
    assert_eq!((done["done"].as_bool(), done["assignee_name"].as_str()), (Some(true), Some("Sam")));
    let ended = u.put(&lease, json!({ "end_date": "2027-12-31", "status": "terminated" })).await;
    assert_eq!((&ended["status"], &ended["expense_ids"]), (&json!("terminated"), &json!([bill])));
    u.put(&p(&format!("files/folders/{folder}")), json!({ "name": "Board 2027", "members": [sam] })).await;
    assert_eq!(u.put(&project, shop("Shop, phase 2")).await["name"], "Shop, phase 2");
    let mut x = u.get(&rule).await;
    x["name"] = json!("Tell us");
    assert_eq!(u.put(&rule, x).await["name"], "Tell us");
    u.post(&p("crm/notes"), json!({ "deal_id": deal.rsplit('/').next(), "text": "Handed over" })).await;

    // Chosen now, Sam and the deleted customer are refused.
    let refused = StatusCode::UNPROCESSABLE_ENTITY;
    let e = u.fails(refused, "POST", &p("crm/deals"), Some(json!({ "title": "New", "owner_id": sam }))).await;
    assert_eq!(e["fields"]["owner_id"], "invalid");
    let e = u.fails(refused, "POST", &p("files/folders"), Some(json!({ "name": "New", "members": [sam] }))).await;
    assert_eq!(e["fields"]["members"], "not_found");
    let e = u.fails(refused, "POST", &p("crm/tasks"), Some(json!({ "title": "New", "customer_id": gone }))).await;
    assert_eq!(e["fields"]["customer_id"], "invalid");
}

/// A deal deleted while in Proposal comes back into the first open stage once Proposal is gone, and the stages can be
/// saved again.
#[tokio::test]
async fn a_restored_deal_is_on_the_board() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Board LLC", "لوحة", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    let deal =
        support::id(&u.post(&p("crm/deals"), json!({ "title": "Kiosk", "value": "5", "stage": "proposal" })).await);
    u.ok("DELETE", &p(&format!("crm/deals/{deal}")), None).await;
    let mut settings = u.get(&p("crm/settings")).await;
    settings["stages"].as_array_mut().unwrap().retain(|s| s["id"] != "proposal");
    u.put(&p("crm/settings"), settings.clone()).await;
    u.ok("POST", &p(&format!("trash/deal/{deal}/restore")), None).await;
    let back = u.get(&p(&format!("crm/deals/{deal}"))).await;
    assert_eq!((back["stage"].as_str(), back["stage_name"].as_str()), (Some("lead"), Some("Lead")), "{back}");
    u.put(&p("crm/settings"), settings).await;
}

/// The quote of a won deal became an invoice: the deal shows it, and a second invoice is made only when confirmed.
#[tokio::test]
async fn a_deal_knows_the_invoice_of_its_quote() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Won LLC", "فوز", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    let customer = u.post(&p("customers"), individual("Omar")).await["id"].clone();
    let deal = json!({ "title": "Kiosk", "value": "1000", "stage": "won", "customer_id": customer });
    let deal = u.post(&p("crm/deals"), deal).await;
    let path = p(&format!("crm/deals/{}", support::id(&deal)));
    let make = |kind: &str, deal: &Value, another: bool| json!({ "kind": kind, "currency": "AED", "updated_at": deal["updated_at"], "another": another });
    let quote = support::id(&u.post(&format!("{path}/document"), make("quote", &deal, false)).await["document"]);
    u.post(&p(&format!("quotes/{quote}/convert")), json!({})).await;
    let deal = u.get(&path).await;
    let made = deal["invoice_ids"].as_array().unwrap().clone();
    assert_eq!(made.len(), 1, "{deal}");
    let again =
        u.fails(StatusCode::CONFLICT, "POST", &format!("{path}/document"), Some(make("invoice", &deal, false))).await;
    assert_eq!(again["error"], "deal_invoiced");
    let second = u.post(&format!("{path}/document"), make("invoice", &deal, true)).await;
    assert_eq!(second["deal"]["invoice_ids"].as_array().unwrap().len(), 2);
    // With both drafts in the trash nothing is charged yet: no question.
    for id in second["deal"]["invoice_ids"].as_array().unwrap() {
        u.ok("DELETE", &p(&format!("invoices/{}", id.as_str().unwrap())), None).await;
    }
    let deal = u.get(&path).await;
    assert_eq!(deal["invoice_ids"], json!([]), "a deleted draft is no document of the deal");
    u.post(&format!("{path}/document"), make("invoice", &deal, false)).await;
}

/// A won deal of AED 1,000 is invoiced once (AED 1,050 with VAT) unless somebody confirms more: not twice by two members
/// at once, nor directly and then through its quote, as an invoice or as a sales order.
#[tokio::test]
async fn a_deal_is_invoiced_once_whichever_way_comes_first() {
    let Some(mut co) = support::Co::start("Aisha", support::profile("Once LLC", "مرة", "100123456700003")).await
    else {
        return;
    };
    let mut sam = co.member("Sam", "accountant", None).await;
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;
    let customer = u.post(&p("customers"), individual("Omar")).await["id"].clone();
    let won = json!({ "title": "Kiosk", "value": "1000", "stage": "won", "customer_id": customer });
    let make = |kind: &str, deal: &Value| json!({ "kind": kind, "currency": "AED", "updated_at": deal["updated_at"] });

    let deal = u.post(&p("crm/deals"), won.clone()).await;
    let document = p(&format!("crm/deals/{}/document", support::id(&deal)));
    let body = make("invoice", &deal);
    let (a, b) =
        tokio::join!(u.call("POST", &document, Some(body.clone())), sam.call("POST", &document, Some(body.clone())));
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort_unstable();
    assert_eq!(outcomes, [200, 409], "{} / {}", a.1, b.1);
    let drafts = u.get(&p("invoices")).await;
    let totals: Vec<&str> = drafts.as_array().unwrap().iter().map(|i| i["total"].as_str().unwrap()).collect();
    assert_eq!(totals, ["1050.00"]);

    let deal = u.post(&p("crm/deals"), won).await;
    let path = p(&format!("crm/deals/{}", support::id(&deal)));
    let quote = support::id(&u.post(&format!("{path}/document"), make("quote", &deal)).await["document"]);
    let deal = u.get(&path).await;
    u.post(&format!("{path}/document"), make("invoice", &deal)).await;
    for way in ["convert", "order"] {
        let way = p(&format!("quotes/{quote}/{way}"));
        assert_eq!(u.fails(StatusCode::CONFLICT, "POST", &way, None).await["error"], "deal_invoiced");
    }
    assert_eq!(u.get(&p(&format!("quotes/{quote}"))).await["status"], "draft", "nothing is left half done");
    u.post(&p(&format!("quotes/{quote}/convert")), json!({ "another": true })).await;
    assert_eq!(u.get(&path).await["invoice_ids"].as_array().unwrap().len(), 2);
}
