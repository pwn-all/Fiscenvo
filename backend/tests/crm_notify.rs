//! CRM tasks with a due time, reminders when they come due, snooze, and the notification bell
//! (`GET /notifications`), scoped to the member and their role; the agent's task tool with a time.
//! Rules: docs/CRM.md. Its own binary: reminders read every company's tasks, so they must not race the
//! once-a-day check in tests/crm.rs.
mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Browser, Inbox, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app, crm};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const PW: &str = "correct horse battery staple";

/// A member invited with `role`, registered, verified and joined; returns the browser and the email.
async fn member(app: &axum::Router, owner: &mut Browser, base: &str, inbox: &Inbox, role: &str) -> (Browser, String) {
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
    (b, email)
}

fn iso(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap()
}

fn titles(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap().to_string()).collect()
}

/// Task reminder emails sent to `email` so far.
fn reminders(inbox: &Inbox, email: &str) -> usize {
    inbox
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m.contains(email) && common::decode_mail(m).contains("task(s) due or overdue"))
        .count()
}

async fn wait_reminders(inbox: &Inbox, email: &str, n: usize) {
    for _ in 0..100 {
        if reminders(inbox, email) >= n {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await; // and nothing more arrives
    assert_eq!(reminders(inbox, email), n, "task reminders to {email}");
}

#[tokio::test]
async fn timed_tasks_reminders_and_the_bell() {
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
    let email = format!("bell-{run}@falcon.ae");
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
            Some(json!({ "kind": "business", "name": "Omar Trading", "legal_name": "Omar Trading LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let deal = ceo
        .ok(
            "POST",
            &format!("{base}/crm/deals"),
            Some(json!({ "title": "Warehouse racking", "customer_id": customer })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // --- Timed tasks: create, list, overdue by the exact time -------------------------------------------
    let now = OffsetDateTime::now_utc();
    let uae = |t: OffsetDateTime| t.to_offset(time::macros::offset!(+4));
    let today = uae(now).date();
    let task = |title: &str, due: Value| {
        let mut body = json!({ "title": title, "customer_id": customer, "deal_id": deal });
        body.as_object_mut().unwrap().extend(due.as_object().unwrap().clone());
        body
    };
    let tasks = format!("{base}/crm/tasks");
    let later = now + Duration::hours(5);
    let callback = ceo.ok("POST", &tasks, Some(task("Call Omar back", json!({ "due_at": iso(later) })))).await;
    let at = OffsetDateTime::parse(callback["due_at"].as_str().unwrap(), &Rfc3339).unwrap();
    assert_eq!(at.unix_timestamp(), later.unix_timestamp() - i64::from(later.second()), "kept to the minute");
    assert_eq!(callback["due_date"], uae(at).date().to_string(), "the due date is the UAE day of the time");
    assert_eq!(callback["overdue"], false);
    let missed = ceo
        .ok("POST", &tasks, Some(task("Send the quote", json!({ "due_at": iso(now - Duration::minutes(2)) }))))
        .await;
    assert_eq!(missed["overdue"], true, "overdue from the exact time, the same day");
    let dated = ceo.ok("POST", &tasks, Some(task("Check the stock", json!({ "due_date": today.to_string() })))).await;
    assert_eq!((dated["overdue"].as_bool(), dated["due_at"].as_str()), (Some(false), None), "date-only: due all day");
    ceo.ok(
        "POST",
        &tasks,
        Some(task("Plan next week", json!({ "due_date": (today + Duration::days(3)).to_string() }))),
    )
    .await;
    let (status, err) = ceo.call("POST", &tasks, Some(task("x", json!({ "due_at": "16:00 tomorrow" })))).await;
    assert_eq!((status, err["fields"]["due_at"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_date")));
    // Without an offset a time is UAE time.
    let local = ceo.ok("POST", &tasks, Some(task("Board call", json!({ "due_at": "2030-01-02T09:30" })))).await;
    assert_eq!(
        (local["due_at"].as_str(), local["due_date"].as_str()),
        (Some("2030-01-02T05:30:00Z"), Some("2030-01-02"))
    );
    let list = ceo.ok("GET", &tasks, None).await;
    let order = titles(&list);
    let pos = |t: &str| order.iter().position(|x| x == t).unwrap();
    assert!(pos("Send the quote") < pos("Check the stock"), "a timed task first, then those due any time that day");
    assert!(pos("Plan next week") < pos("Board call"), "{order:?}");
    // An edit that leaves the time alone keeps it (the list's Done checkbox sends the task back).
    let mut edited = list.as_array().unwrap().iter().find(|t| t["title"] == "Call Omar back").unwrap().clone();
    edited["notes"] = json!("Ask about the second warehouse");
    let edited = ceo.ok("PUT", &format!("{tasks}/{}", callback["id"].as_str().unwrap()), Some(edited)).await;
    assert_eq!(edited["due_at"], callback["due_at"]);

    // --- The bell: the member's own open tasks due by today ---------------------------------------------
    let bell = ceo.ok("GET", &format!("{base}/notifications"), None).await;
    let mut expect = vec!["Send the quote", "Check the stock"];
    if uae(at).date() == today {
        expect.insert(1, "Call Omar back"); // not when 5 hours from now is already tomorrow in the UAE
    }
    assert_eq!(titles(&bell["tasks"]), expect, "{bell}");
    let first = &bell["tasks"][0];
    assert_eq!(
        (first["customer_name"].as_str(), first["deal_title"].as_str()),
        (Some("Omar Trading"), Some("Warehouse racking"))
    );
    assert!(bell.get("notices").is_none(), "notices only when asked: the minute refresh stays light");
    let full = ceo.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert!(full["notices"].is_array() && full["low_stock"].is_u64(), "{full}");

    // Roles: an accountant sees only their own tasks, a viewer theirs (none); employees and cashiers no bell.
    let (mut acct, acct_email) = member(&app, &mut ceo, &base, &inbox, "accountant").await;
    let (mut viewer, _) = member(&app, &mut ceo, &base, &inbox, "viewer").await;
    let (mut employee, _) = member(&app, &mut ceo, &base, &inbox, "employee").await;
    let (mut cashier, _) = member(&app, &mut ceo, &base, &inbox, "cashier").await;
    let acct_id = acct.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();
    let mut theirs = task("Follow up with Omar", json!({ "due_at": iso(now + Duration::hours(2)) }));
    theirs["assignee_id"] = json!(acct_id);
    let theirs = ceo.ok("POST", &tasks, Some(theirs)).await;
    let theirs_id = theirs["id"].as_str().unwrap().to_string();
    let acct_bell = acct.ok("GET", &format!("{base}/notifications"), None).await;
    let expect: Vec<String> =
        if uae(now + Duration::hours(2)).date() == today { vec!["Follow up with Omar".into()] } else { vec![] };
    assert_eq!(titles(&acct_bell["tasks"]), expect);
    assert!(
        !titles(&ceo.ok("GET", &format!("{base}/notifications"), None).await["tasks"])
            .contains(&"Follow up with Omar".into())
    );
    assert_eq!(viewer.ok("GET", &format!("{base}/notifications?notices=true"), None).await["tasks"], json!([]));
    // Below viewer the bell holds only one's own clock-out reminder (docs/ATTENDANCE.md): no CRM, no notices.
    for b in [&mut employee, &mut cashier] {
        let bell = b.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
        assert_eq!(
            (&bell["tasks"], &bell["notices"], &bell["low_stock"]),
            (&json!([]), &json!([]), &json!(0)),
            "{bell}"
        );
    }

    // --- Reminders at the due time, once; a new time re-arms ---------------------------------------------
    let reminded = |id: String| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<time::Date>>("SELECT reminded_on FROM crm_tasks WHERE id = $1")
                .bind(uuid::Uuid::parse_str(&id).unwrap())
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    crm::send_reminders(&state).await.unwrap();
    assert_eq!(reminded(theirs_id.clone()).await, None, "not due yet: no reminder");
    wait_reminders(&inbox, &acct_email, 0).await;
    // Comes due (the clock reaches it; moved in the database, so nothing re-arms).
    sqlx::query("UPDATE crm_tasks SET due_at = now() - interval '1 minute', due_date = $2 WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&theirs_id).unwrap())
        .bind(today)
        .execute(&db)
        .await
        .unwrap();
    // Without a mail server the task is not claimed: it is reminded of once there is one.
    let unmailed = AppState::new(db.clone(), test_config(std::env::var("DATABASE_URL_TEST").unwrap()));
    assert_eq!(crm::send_reminders(&unmailed).await.unwrap(), 0);
    assert_eq!(reminded(theirs_id.clone()).await, None);
    assert!(crm::send_reminders(&state).await.unwrap() >= 1);
    crm::send_reminders(&state).await.unwrap();
    wait_reminders(&inbox, &acct_email, 1).await;
    assert_eq!(reminded(theirs_id.clone()).await, Some(today));
    // Snooze 1 hour (what the bell does): a new due time, the reminder re-armed, sent when that time comes.
    let mut snoozed = acct.ok("GET", &tasks, None).await[0].clone();
    snoozed["due_at"] = json!(iso(OffsetDateTime::now_utc() + Duration::hours(1)));
    acct.ok("PUT", &format!("{tasks}/{theirs_id}"), Some(snoozed)).await;
    assert_eq!(reminded(theirs_id.clone()).await, None, "re-armed");
    crm::send_reminders(&state).await.unwrap();
    assert_eq!(reminded(theirs_id.clone()).await, None, "the snoozed time has not come");
    sqlx::query("UPDATE crm_tasks SET due_at = now() - interval '1 minute', due_date = $2 WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&theirs_id).unwrap())
        .bind(today)
        .execute(&db)
        .await
        .unwrap();
    crm::send_reminders(&state).await.unwrap();
    crm::send_reminders(&state).await.unwrap();
    wait_reminders(&inbox, &acct_email, 2).await;
    let mail = inbox.lock().unwrap().iter().rev().find(|m| m.contains(&acct_email)).cloned().unwrap();
    assert!(!common::decode_mail(&mail).contains("Omar"), "no titles or names leave the encrypted store");
    // Done from the bell: gone from it.
    let mut done = acct.ok("GET", &tasks, None).await[0].clone();
    done["done"] = json!(true);
    acct.ok("PUT", &format!("{tasks}/{theirs_id}"), Some(done)).await;
    assert_eq!(acct.ok("GET", &format!("{base}/notifications"), None).await["tasks"], json!([]));
    let (status, _) =
        viewer.call("PUT", &format!("{tasks}/{theirs_id}"), Some(json!({ "title": "x", "done": true }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewers read their tasks, accountants change them");

    // --- The agent's task tool takes a time ("in 5 hours") ------------------------------------------------
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "Bot", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let mcp = |args: Value| {
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "create_task", "arguments": args } });
        let req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(call.to_string()))
            .unwrap();
        let app = app.clone();
        async move {
            let res = app.oneshot(req).await.unwrap();
            let v: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
            v["result"].clone()
        }
    };
    let asked = OffsetDateTime::now_utc();
    let r = mcp(json!({ "title": "Call Omar back about racking", "customer": "Omar", "due_in_minutes": 300 })).await;
    assert_eq!(r["isError"], false, "{r}");
    let created = &r["structuredContent"]["created"];
    let due = OffsetDateTime::parse(created["due_at"].as_str().unwrap(), &Rfc3339).unwrap();
    assert!((due - asked - Duration::hours(5)).abs() < Duration::minutes(2), "in 5 hours: {due}");
    assert_eq!(created["customer_id"], customer.as_str());
    let r = mcp(json!({ "title": "Meet Omar", "due_at": "2030-03-04T16:00:00+04:00" })).await;
    assert_eq!(r["structuredContent"]["created"]["due_at"], "2030-03-04T12:00:00Z", "{r}");
    let r = mcp(json!({ "title": "Never", "due_in_minutes": -5 })).await;
    assert_eq!(r["isError"], true);

    // Leave nothing that could come due during another test run.
    sqlx::query("UPDATE crm_tasks SET done = true WHERE company_id = $1")
        .bind(uuid::Uuid::parse_str(&cid).unwrap())
        .execute(&db)
        .await
        .unwrap();
}
