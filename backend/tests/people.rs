//! People (HR) and recruitment end to end (docs/PEOPLE.md): HR profiles kept apart from pay, the org chart,
//! employee self-service that never reaches anyone else, UAE documents with expiry reminders and approvals,
//! the careers page (file checks, consent, a honeypot and the rate limit), the applicant pipeline with
//! interview and rejection emails, hiring into a profile, the retention purge and key rotation.
//! `DATABASE_URL_TEST=postgres://… cargo test --test people`.
mod common;

use axum::http::StatusCode;
use base64::Engine;
use common::{Browser, fake_smtp, test_config, verify_email, wait_mail};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};
use time::Duration;

const PW: &str = "correct horse battery staple";

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn pdf(body: &[u8]) -> String {
    let mut b = b"%PDF-1.7\n".to_vec();
    b.extend_from_slice(body);
    format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(b))
}

fn field(err: &Value, name: &str) -> Option<String> {
    err["fields"][name].as_str().map(str::to_string)
}

#[tokio::test]
async fn people_and_recruitment_end_to_end() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (smtp, inbox) = fake_smtp().await;
    let mut cfg = test_config(url.clone());
    cfg.smtp_url = Some(smtp);
    let state = AppState::new(db.clone(), cfg);
    let no_mail = AppState::new(db.clone(), test_config(url));
    let app = app(state.clone());
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let today = fiscenvo::invoices::today();
    let day = |n: i64| (today + Duration::days(n)).to_string();

    let ceo_email = format!("ceo-{run}@people.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &ceo_email, PW).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "email": "hr@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let p = |t: &str| format!("{base}/{t}");
    let mut members = Vec::new();
    for (name, role) in [("Sara", "admin"), ("Omar", "accountant"), ("Ravi", "employee"), ("Lina", "employee")] {
        let email = format!("{}-{run}@people.ae", name.to_lowercase());
        let invite = ceo.ok("POST", &p("invitations"), Some(json!({ "email": email, "role": role }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &email, PW).await;
        verify_email(&mut b, &inbox, &email).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        members.push(b);
    }
    let [mut sara, mut omar, mut ravi, mut lina] = members.try_into().ok().unwrap();
    let uids = ceo.ok("GET", &p("members"), None).await;
    let uid = |name: &str| {
        uids["members"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap()["user_id"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // --- People and Payroll are separate areas ----------------------------------------------------------
    // An HR manager: an admin with payroll closed (only an owner restricts an admin).
    ceo.ok("PUT", &p(&format!("members/{}/access", uid("Sara"))), Some(json!({ "access": { "payroll": "none" } })))
        .await;
    assert_eq!(omar.call("GET", &p("people"), None).await.0, StatusCode::FORBIDDEN, "accountants see no HR data");
    assert_eq!(omar.call("GET", &p("recruitment/applicants"), None).await.0, StatusCode::FORBIDDEN);
    let mut head = sara
        .ok(
            "POST",
            &p("people"),
            Some(json!({ "name": "Khalid Head", "nationality": "AE", "joining_date": "2020-01-05", "designation": "General Manager",
                         "department": "Management", "contract_type": "full_time", "notice_days": 90 })),
        )
        .await;
    assert!(head.get("basic").is_none() && head.get("iban").is_none(), "People shows no pay: {head}");
    assert_eq!(head["payroll_ready"], false);
    head.as_object_mut().unwrap().remove("updated_at"); // saved again below, whatever changed since

    // Both proposed reporting lines are valid in the old chart. Only one can be committed.
    let peer = ceo
        .ok("POST", &p("people"), Some(json!({"name":"Manager Two","nationality":"AE","joining_date":"2020-01-05"})))
        .await;
    let (a, b) = (p(&format!("people/{}", id(&head))), p(&format!("people/{}", id(&peer))));
    let (mut h, mut u) = (head.clone(), peer.clone());
    h["manager_id"] = peer["id"].clone();
    u["manager_id"] = head["id"].clone();
    let mut gate = db.begin().await.unwrap();
    let holders: Vec<i32> =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM employees WHERE company_id=$1::uuid ORDER BY id FOR UPDATE")
            .bind(&cid)
            .fetch_all(&mut *gate)
            .await
            .unwrap();
    let (left, right, ()) = tokio::join!(sara.call("PUT", &a, Some(h)), ceo.call("PUT", &b, Some(u)), async {
        common::wait_behind(&db, holders[0], 2).await;
        gate.commit().await.unwrap();
    });
    assert_ne!(left.0.is_success(), right.0.is_success());
    let refused = if left.0.is_success() { right } else { left };
    assert_eq!(
        (refused.0, field(&refused.1, "manager_id").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("cycle"))
    );
    ceo.ok("PUT", &a, Some(head.clone())).await;
    assert!(ceo.call("DELETE", &b, None).await.0.is_success());
    let (status, err) = sara.call("GET", &p("employees"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    // Contract terms follow the Labour Law (probation six months at most, notice 30 to 90 days).
    let (status, err) = sara
        .call(
            "POST",
            &p("people"),
            Some(
                json!({ "name": "X", "nationality": "IN", "joining_date": "2026-01-01", "probation_end": "2026-07-15",
                         "notice_days": 14 }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(field(&err, "probation_end").as_deref(), Some("probation_too_long"), "{err}");
    assert_eq!(field(&err, "notice_days").as_deref(), Some("out_of_range"));
    let ravi_p = sara
        .ok(
            "POST",
            &p("people"),
            Some(json!({ "name": "Ravi Kumar", "nationality": "IN", "joining_date": day(-400), "designation": "Accountant",
                         "department": "Finance", "manager_id": id(&head), "work_email": "ravi@falcon.ae",
                         "probation_end": day(-300), "user_id": uid("Ravi"),
                         "checklist": [{ "kind": "onboarding", "title": "Laptop and email", "done": true }],
                         "assets": [{ "kind": "laptop", "description": "ThinkPad T14", "serial": "PF-123", "assigned_on": day(-400) }] })),
        )
        .await;
    let lina_p = sara
        .ok(
            "POST",
            &p("people"),
            Some(json!({ "name": "Lina Haddad", "nationality": "JO", "joining_date": day(-30), "designation": "Clerk",
                         "department": "Finance", "manager_id": id(&ravi_p), "user_id": uid("Lina") })),
        )
        .await;
    let (status, err) = sara
        .call(
            "PUT",
            &p(&format!("people/{}", id(&lina_p))),
            Some(json!({ "name": "Lina Haddad", "nationality": "JO",
            "joining_date": day(-30), "user_id": uid("Ravi") })),
        )
        .await;
    assert_eq!((status, field(&err, "user_id").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("taken")));
    // An admin cannot link (or unlink) their own login: it would let them approve their own time.
    let (status, err) = sara
        .call(
            "POST",
            &p("people"),
            Some(json!({ "name": "Sara Admin", "nationality": "AE", "joining_date": day(-30),
                                               "user_id": uid("Sara") })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("own_request")), "{err}");
    // The login link decides whose record self-service and the clock show: a write token edits the profile
    // but needs the full scope to change the link (as `PUT attendance/people/:id`).
    ceo.ok("PUT", &p("ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let write = ceo
        .ok("POST", &p("tokens"), Some(json!({ "name": "HR sync", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let lina_path = p(&format!("people/{}", id(&lina_p)));
    let by_token = |body: &Value| {
        axum::http::Request::builder()
            .method("PUT")
            .uri(&lina_path)
            .header("authorization", format!("Bearer {write}"))
            .header("content-type", "application/json")
            .header("x-forwarded-for", common::random_ip())
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    };
    let mut lina_in = json!({ "name": "Lina Haddad", "nationality": "JO", "joining_date": day(-30), "designation": "Clerk",
                              "department": "Finance", "manager_id": id(&ravi_p), "user_id": uid("Lina") });
    assert_eq!(tower::ServiceExt::oneshot(app.clone(), by_token(&lina_in)).await.unwrap().status(), StatusCode::OK);
    lina_in["user_id"] = Value::Null;
    assert_eq!(
        tower::ServiceExt::oneshot(app.clone(), by_token(&lina_in)).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // The org chart, and no loops.
    let chart = sara.ok("GET", &p("people/org-chart"), None).await;
    let top = chart["roots"].as_array().unwrap();
    assert_eq!(top.len(), 1, "{chart}");
    assert_eq!(top[0]["name"], "Khalid Head");
    assert_eq!(top[0]["reports"][0]["name"], "Ravi Kumar");
    assert_eq!(top[0]["reports"][0]["reports"][0]["name"], "Lina Haddad");
    let mut looped = head.clone();
    looped["manager_id"] = json!(id(&lina_p));
    let (status, err) = sara.call("PUT", &p(&format!("people/{}", id(&head))), Some(looped)).await;
    assert_eq!((status, field(&err, "manager_id").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("cycle")));

    // Payroll keeps the pay; neither side overwrites the other's fields. A pay run waits for the pay.
    let (status, err) = ceo.call("POST", &p("payroll/runs"), Some(json!({ "month": &day(0)[..7] }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("payroll_details_missing")), "{err}");
    let row = json!({ "employee_id": id(&ravi_p), "basic": "9000" });
    let checked = ceo
        .ok("POST", &p("payroll/import"), Some(json!({ "month": &day(0)[..7], "dry_run": true, "rows": [row] })))
        .await;
    assert_eq!(checked["rows"][0]["errors"]["employee"], "payroll_details_missing", "{checked}");
    let mut pay = ceo.ok("GET", &p(&format!("employees/{}", id(&ravi_p))), None).await;
    assert_eq!(pay["payroll_ready"], false);
    for (k, v) in [
        ("person_id", "12345678"),
        ("routing_code", "803320101"),
        ("iban", "AE070331234567890123456"),
        ("basic", "9000"),
    ] {
        pay[k] = json!(v);
    }
    let pay = ceo.ok("PUT", &p(&format!("employees/{}", id(&ravi_p))), Some(pay)).await;
    assert_eq!(pay["payroll_ready"], true);
    let mut hr = sara.ok("GET", &p(&format!("people/{}", id(&ravi_p))), None).await;
    assert_eq!((hr["department"].as_str(), hr["person_id"].as_str()), (Some("Finance"), Some("12345678")));
    hr["designation"] = json!("Senior Accountant");
    sara.ok("PUT", &p(&format!("people/{}", id(&ravi_p))), Some(hr)).await;
    let pay = ceo.ok("GET", &p(&format!("employees/{}", id(&ravi_p))), None).await;
    assert_eq!((pay["basic"].as_str(), pay["designation"].as_str()), (Some("9000"), Some("Senior Accountant")));

    // --- Documents: HR adds them, the employee renews one, HR approves ------------------------------------
    let docs = |e: &Value| p(&format!("people/{}/documents", id(e)));
    let passport = sara
        .ok("POST", &docs(&ravi_p), Some(json!({ "kind": "passport", "number": "Z1234567", "issued_on": day(-3000),
                                                  "expires_on": day(20), "file": pdf(b"passport scan"), "filename": "passport.pdf" })))
        .await;
    assert_eq!((passport["status"].as_str(), passport["days_left"].as_i64()), (Some("current"), Some(20)));
    sara.ok(
        "POST",
        &docs(&ravi_p),
        Some(json!({ "kind": "residence_visa", "number": "201/2025/123", "expires_on": day(70) })),
    )
    .await;
    let old_eid = sara
        .ok(
            "POST",
            &docs(&ravi_p),
            Some(json!({ "kind": "emirates_id", "number": "784-1990-1234567-1",
                                                              "expires_on": day(-3) })),
        )
        .await;
    let (status, err) =
        sara.call("POST", &docs(&ravi_p), Some(json!({ "kind": "visa", "expires_on": "tomorrow" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (field(&err, "kind").as_deref(), field(&err, "expires_on").as_deref()),
        (Some("invalid"), Some("invalid_date"))
    );

    // Self-service: their own record only.
    let me = ravi.ok("GET", &p("people/me"), None).await;
    assert_eq!((me["name"].as_str(), me["manager_name"].as_str()), (Some("Ravi Kumar"), Some("Khalid Head")));
    assert!(me.get("basic").is_none() && me["documents"].as_array().unwrap().len() == 3, "{me}");
    let me = ravi
        .ok(
            "PUT",
            &p("people/me"),
            Some(json!({ "phone": "+971501234567", "emergency_name": "Priya", "emergency_phone": "+919800000000" })),
        )
        .await;
    assert_eq!(me["personal"]["emergency_name"], "Priya");
    assert_eq!(me["department"], "Finance", "the employee cannot change HR fields, only their contacts");
    for (method, path) in [
        ("GET", p("people")),
        ("GET", p(&format!("people/{}", id(&lina_p)))),
        ("GET", p(&format!("people/{}", id(&ravi_p)))),
        ("GET", p("people/documents")),
        ("GET", p(&format!("people/documents/{}/file", id(&passport)))),
        ("POST", p(&format!("people/documents/{}/approve", id(&passport)))),
        ("GET", p("recruitment/applicants")),
        ("GET", p("employees")),
    ] {
        assert_eq!(ravi.call(method, &path, Some(json!({}))).await.0, StatusCode::FORBIDDEN, "{method} {path}");
    }
    let (status, _) = ravi
        .call("POST", &p("people/me/documents"), Some(json!({ "kind": "emirates_id", "expires_on": day(700) })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "an upload needs the file");
    let renewed = ravi
        .ok(
            "POST",
            &p("people/me/documents"),
            Some(json!({ "kind": "emirates_id", "number": "784-1990-1234567-1",
                                                           "expires_on": day(700), "file": pdf(b"new id card") })),
        )
        .await;
    assert_eq!(renewed["status"], "pending");
    let (status, err) = ravi
        .call(
            "POST",
            &p("people/me/documents"),
            Some(json!({ "kind": "passport", "file": pdf(b"<< /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >>") })),
        )
        .await;
    assert_eq!(
        (status, field(&err, "file").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("active_content")),
        "HR opens these in the browser"
    );
    assert_eq!(
        ravi.call("GET", &p(&format!("people/me/documents/{}/file", id(&renewed))), None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        lina.call("GET", &p(&format!("people/me/documents/{}/file", id(&renewed))), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(lina.ok("GET", &p("people/me"), None).await["documents"], json!([]), "Lina sees only her own");
    let mut unlinked = Browser::new(&app);
    let email = format!("noor-{run}@people.ae");
    let invite = ceo.ok("POST", &p("invitations"), Some(json!({ "email": email, "role": "employee" }))).await;
    unlinked.register("Noor", &email, PW).await;
    verify_email(&mut unlinked, &inbox, &email).await;
    unlinked.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (status, err) = unlinked.call("GET", &p("people/me"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::NOT_FOUND, Some("no_profile")));

    // The bell and the expiry report.
    let bell = sara.ok("GET", &p("notifications?notices=true"), None).await;
    assert_eq!(
        bell["hr_documents"],
        json!({ "expiring": 2, "pending": 1, "certificates": 0, "emiratisation": 0 }),
        "the passport and the expired ID (60 days)"
    );
    assert!(omar.ok("GET", &p("notifications?notices=true"), None).await["hr_documents"].is_null());
    let report = sara.ok("GET", &p("people/documents"), None).await;
    let kinds: Vec<&str> = report.as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["emirates_id", "passport", "residence_visa", "emirates_id"], "soonest first, the upload last");
    assert_eq!(report[0]["employee_name"], "Ravi Kumar");
    sara.ok("POST", &p(&format!("people/documents/{}/approve", id(&renewed))), None).await;
    let (status, _) = sara.call("POST", &p(&format!("people/documents/{}/approve", id(&renewed))), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "decided once");
    let status_of = async |doc: &Value| -> String {
        sqlx::query_scalar("SELECT status FROM employee_documents WHERE id = $1::uuid")
            .bind(id(doc))
            .fetch_one(&db)
            .await
            .unwrap()
    };
    assert_eq!(status_of(&old_eid).await, "replaced", "the renewed card replaces the expired one");

    // Reminders: once per stage, by email to owners and admins, from the hourly housekeeping (no key).
    let reminded = async |doc: &Value| -> Option<i32> {
        sqlx::query_scalar("SELECT reminded FROM employee_documents WHERE id = $1::uuid")
            .bind(id(doc))
            .fetch_one(&db)
            .await
            .unwrap()
    };
    // Other companies in the test database get their own reminders: count this company's only.
    let ours = || -> Vec<String> {
        let raw = inbox.lock().unwrap().clone();
        raw.iter()
            .filter(|m| m.contains(&ceo_email))
            .map(|m| common::decode_mail(m))
            .filter(|m| m.contains("employee document(s)"))
            .collect()
    };
    fiscenvo::people::send_reminders(&no_mail).await.unwrap();
    assert_eq!(reminded(&passport).await, None, "without a mail server the stage is not spent");
    fiscenvo::people::send_reminders(&state).await.unwrap();
    for _ in 0..100 {
        if !ours().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let mail = ours().pop().expect("a reminder email");
    assert!(mail.contains("1 employee document(s)") && !mail.contains("Ravi") && !mail.contains("Z1234567"), "{mail}");
    assert_eq!(reminded(&passport).await, Some(30), "20 days left: the 30-day stage");
    fiscenvo::people::send_reminders(&state).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(ours().len(), 1, "never twice for the same stage");
    // A configured 90-day stage reaches the visa (70 days left).
    let mut settings = sara.ok("GET", &p("people/settings"), None).await;
    settings["reminder_days"] = json!([30, 90, 7]);
    let settings = sara.ok("PUT", &p("people/settings"), Some(settings)).await;
    assert_eq!(settings["reminder_days"], json!([90, 30, 7]));
    fiscenvo::people::send_reminders(&state).await.unwrap();
    let visa_reminded: Option<i32> = sqlx::query_scalar(
        "SELECT reminded FROM employee_documents WHERE employee_id = $1::uuid AND kind = 'residence_visa'",
    )
    .bind(id(&ravi_p))
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(visa_reminded, Some(90));
    // A leaver's documents stop reminding and leave the bell.
    let mut hr = sara.ok("GET", &p(&format!("people/{}", id(&ravi_p))), None).await;
    hr["end_date"] = json!(day(10));
    hr["checklist"] = json!([{ "kind": "offboarding", "title": "Final settlement", "settlement": true }]);
    let hr = sara.ok("PUT", &p(&format!("people/{}", id(&ravi_p))), Some(hr)).await;
    assert_eq!(hr["checklist"][0]["settlement"], true);
    assert_eq!(reminded(&passport).await, Some(0));
    assert_eq!(sara.ok("GET", &p("notifications?notices=true"), None).await["hr_documents"]["expiring"], 0);
    // Self-service shows neither HR's checklist nor the planned end date, the admin-only fields or Payroll's state.
    let me = ravi.ok("GET", &p("people/me"), None).await;
    for k in ["checklist", "end_date", "custom_fields", "payroll_ready"] {
        assert!(me.get(k).is_none(), "{k}: {me}");
    }
    assert_eq!(me["work_email"], "ravi@falcon.ae");
    // Payroll's end date drives the reminders too, an upload waiting for HR included.
    let waiting = ravi
        .ok(
            "POST",
            &p("people/me/documents"),
            Some(json!({ "kind": "work_permit", "expires_on": day(15), "file": pdf(b"permit") })),
        )
        .await;
    assert_eq!(reminded(&waiting).await, Some(0), "a leaver's upload does not remind");
    // The bell counts what the report lists: a leaver's documents, the waiting upload included, are in neither.
    let report = sara.ok("GET", &p("people/documents"), None).await;
    let report = report.as_array().unwrap();
    assert!(report.iter().all(|d| d["employee_id"] != ravi_p["id"]), "{report:?}");
    let waiting_in_report = report.iter().filter(|d| d["status"] == "pending").count();
    let bell = sara.ok("GET", &p("notifications?notices=true"), None).await;
    assert_eq!(bell["hr_documents"]["pending"].as_u64(), Some(waiting_in_report as u64));
    let mut pay = ceo.ok("GET", &p(&format!("employees/{}", id(&ravi_p))), None).await;
    pay["end_date"] = Value::Null;
    let pay = ceo.ok("PUT", &p(&format!("employees/{}", id(&ravi_p))), Some(pay)).await;
    assert_eq!((reminded(&passport).await, reminded(&waiting).await), (None, None), "staying after all");
    sara.ok("POST", &p(&format!("people/documents/{}/approve", id(&waiting))), None).await;
    let mut pay = pay;
    pay["end_date"] = json!(day(10));
    ceo.ok("PUT", &p(&format!("employees/{}", id(&ravi_p))), Some(pay)).await;
    assert_eq!((reminded(&passport).await, reminded(&waiting).await), (Some(0), Some(0)));

    // --- Recruitment ---------------------------------------------------------------------------------------
    let job = sara
        .ok(
            "POST",
            &p("recruitment/jobs"),
            Some(json!({ "title": "Accountant", "department": "Finance", "location": "Dubai", "contract_type": "full_time",
                         "description": "IFRS, VAT returns.", "status": "open" })),
        )
        .await;
    let draft = sara.ok("POST", &p("recruitment/jobs"), Some(json!({ "title": "Driver", "status": "draft" }))).await;
    let careers = sara.ok("POST", &p("recruitment/careers"), None).await;
    let link = careers["url"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
    let mut visitor = Browser::new(&app);
    let page = visitor.ok("GET", &format!("/api/careers/{link}"), None).await;
    assert_eq!(page["company"], "Falcon Trading LLC");
    assert_eq!(page["jobs"].as_array().unwrap().len(), 1, "only open positions: {page}");
    assert_eq!(page["retention_days"], 180);
    let apply = format!("/api/careers/{link}/apply");
    let form = |cv: String| {
        json!({ "job_id": id(&job), "name": "Mariam Khan", "email": format!("mariam-{run}@example.ae"),
                "phone": "+971501112233", "message": "Five years in audit.", "cv": cv, "cv_name": "cv.pdf", "consent": true })
    };
    let count = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM applicants WHERE company_id = $1::uuid")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let mut no_consent = form(pdf(b"cv"));
    no_consent["consent"] = json!(false);
    let (status, err) = visitor.call("POST", &apply, Some(no_consent)).await;
    assert_eq!((status, field(&err, "consent").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let exe =
        format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(b"MZ\x90\0evil"));
    let (status, err) = visitor.call("POST", &apply, Some(form(exe))).await;
    assert_eq!((status, field(&err, "cv").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_file")));
    let (status, err) = visitor.call("POST", &apply, Some(form(pdf(&vec![b' '; 3 * 1024 * 1024])))).await;
    assert_eq!((status, field(&err, "cv").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("too_large")));
    let mut bot = form(pdf(b"cv"));
    bot["website"] = json!("http://spam.example");
    assert_eq!(visitor.call("POST", &apply, Some(bot)).await.0, StatusCode::ACCEPTED);
    assert_eq!(count().await, 0, "the honeypot stores nothing");
    assert_eq!(visitor.call("POST", &apply, Some(form(pdf(b"Mariam's CV")))).await.0, StatusCode::ACCEPTED);
    let (status, _) = visitor.call("POST", &apply, Some(form(pdf(b"again")))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "five tries an hour from one address");
    let mut other = Browser::new(&app);
    let mut second = form(pdf(b"Omar's CV"));
    (second["name"], second["email"]) = (json!("Omar Saleh"), json!(format!("omar-{run}@example.ae")));
    assert_eq!(other.call("POST", &apply, Some(second.clone())).await.0, StatusCode::ACCEPTED);
    let mut closed = second.clone();
    closed["job_id"] = json!(id(&draft));
    let (status, err) = other.call("POST", &apply, Some(closed)).await;
    assert_eq!((status, field(&err, "job_id").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("closed")));
    let sealed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM applicants WHERE company_id = $1::uuid AND sealed IS NOT NULL")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(sealed, 2, "sealed to the careers key until a member opens them");

    // The pipeline.
    let list = sara.ok("GET", &p("recruitment/applicants"), None).await;
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 2);
    let mariam = list.iter().find(|a| a["name"] == "Mariam Khan").unwrap().clone();
    let omar_a = list.iter().find(|a| a["name"] == "Omar Saleh").unwrap().clone();
    assert_eq!((mariam["stage"].as_str(), mariam["source"].as_str()), (Some("new"), Some("careers")));
    let a_path = |a: &Value, t: &str| p(&format!("recruitment/applicants/{}{t}", id(a)));
    let res = tower::ServiceExt::oneshot(sara.app.clone(), sara.request("GET", &a_path(&mariam, "/cv"), "", true))
        .await
        .unwrap();
    assert_eq!(res.headers()["content-disposition"], "attachment", "a CV is never shown inline");
    let mut edit = sara.ok("GET", &a_path(&mariam, ""), None).await;
    assert!(edit["consent_at"].is_string());
    edit["stage"] = json!("nowhere");
    let (status, err) = sara.call("PUT", &a_path(&mariam, ""), Some(edit.clone())).await;
    assert_eq!((status, field(&err, "stage").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    edit["stage"] = json!("interview");
    edit["rating"] = json!(4);
    edit["offer"] = json!({ "start_date": day(45), "salary": "12000" });
    let edit = sara.ok("PUT", &a_path(&mariam, ""), Some(edit)).await;
    assert_eq!((edit["stage"].as_str(), edit["rating"].as_i64()), (Some("interview"), Some(4)));
    sara.ok("POST", &a_path(&mariam, "/notes"), Some(json!({ "text": "Strong on VAT." }))).await;
    let at = format!("{}T10:30", day(3));
    let (status, err) = sara
        .call(
            "POST",
            &a_path(&mariam, "/interviews"),
            Some(json!({ "at": "soon", "minutes": 45, "interviewers": [uid("Omar")] })),
        )
        .await;
    assert_eq!((status, field(&err, "at").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_date")));
    let with = sara
        .ok(
            "POST",
            &a_path(&mariam, "/interviews"),
            Some(json!({ "at": at, "minutes": 45, "location": "Office 12, Business Bay", "interviewers": [uid("Omar")], "notify": true })),
        )
        .await;
    assert_eq!((with["next_interview"].as_str(), with["emailed"].as_i64()), (Some(at.as_str()), Some(2)));
    assert_eq!(with["notes"][0]["text"], "Strong on VAT.");
    let invitation = wait_mail(&inbox, "invite you to an interview").await;
    assert!(invitation.contains("Dear Mariam Khan") && invitation.contains("Office 12, Business Bay"), "{invitation}");
    // Whoever is outside the company answers the company, not the server's operator; its own members get the note as before.
    let headers = |part: &str| {
        let all = inbox.lock().unwrap();
        all.iter().find(|m| common::decode_mail(m).contains(part)).unwrap().split("\n\n").next().unwrap().to_string()
    };
    let ours = |h: &str| {
        h.contains("From: \"Falcon Trading LLC\" <no-reply@books.test>") && h.contains("Reply-To: hr@falcon.ae")
    };
    let invited = headers("invite you to an interview");
    assert!(ours(&invited) && invited.contains(&format!("To: mariam-{run}@example.ae")), "{invited}");
    wait_mail(&inbox, "Interview with Mariam Khan").await;
    assert!(!headers("Interview with Mariam Khan").contains("Reply-To:"));
    assert!(ours(&headers("invited you to join")), "{}", headers("invited you to join"));
    // A stage in use cannot be removed.
    let mut s = sara.ok("GET", &p("people/settings"), None).await;
    s["stages"] = json!([{ "id": "new", "name": "New" }, { "id": "offer", "name": "Offer" }]);
    let (status, err) = sara.call("PUT", &p("people/settings"), Some(s)).await;
    assert_eq!(
        (status, field(&err, "stages").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("stage_has_applicants"))
    );

    // Hire: a prefilled employee profile, without pay.
    let hired = sara.ok("POST", &a_path(&mariam, "/hire"), Some(json!({ "nationality": "PK" }))).await;
    let employee = &hired["employee"];
    assert_eq!(
        (employee["name"].as_str(), employee["designation"].as_str(), employee["department"].as_str()),
        (Some("Mariam Khan"), Some("Accountant"), Some("Finance"))
    );
    assert_eq!(employee["joining_date"].as_str(), Some(day(45).as_str()), "from the offer");
    assert_eq!(employee["personal"]["email"].as_str(), Some(format!("mariam-{run}@example.ae").as_str()));
    assert_eq!(
        (hired["applicant"]["status"].as_str(), employee["payroll_ready"].as_bool()),
        (Some("hired"), Some(false))
    );
    assert_eq!(hired["applicant"]["employee_id"], employee["id"]);
    let (status, _) = sara.call("POST", &a_path(&mariam, "/hire"), Some(json!({ "nationality": "PK" }))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Reject with an email, then the retention purge.
    let rejected = sara.ok("POST", &a_path(&omar_a, "/reject"), Some(json!({ "notify": true }))).await;
    assert_eq!((rejected["status"].as_str(), rejected["emailed"].as_bool()), (Some("rejected"), Some(true)));
    wait_mail(&inbox, "will not take it further").await;
    assert!(ours(&headers("will not take it further")));
    let late = sara
        .ok("POST", &p("recruitment/applicants"), Some(json!({ "name": "Late Applicant", "job_id": id(&job) })))
        .await;
    sara.ok("POST", &a_path(&late, "/reject"), Some(json!({}))).await;
    sqlx::query("UPDATE applicants SET decided_at = now() - interval '181 days' WHERE id = $1::uuid")
        .bind(id(&omar_a))
        .execute(&db)
        .await
        .unwrap();
    fiscenvo::recruit::purge(&db).await.unwrap();
    assert_eq!(sara.call("GET", &a_path(&omar_a, ""), None).await.0, StatusCode::NOT_FOUND, "deleted with the CV");
    assert_eq!(sara.call("GET", &a_path(&late, ""), None).await.0, StatusCode::OK, "rejected today: kept");
    assert_eq!(sara.call("GET", &a_path(&mariam, ""), None).await.0, StatusCode::OK, "hired: kept");
    let purged: Option<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE company_id = $1::uuid AND action = 'recruitment.applicants_purged'",
    )
    .bind(&cid)
    .fetch_optional(&db)
    .await
    .unwrap();
    assert_eq!(purged, Some(json!({ "count": 1 })));
    sara.ok("DELETE", &a_path(&late, ""), None).await;

    // Unpublished: the page is gone, the link and key stay.
    sara.ok("DELETE", &p("recruitment/careers"), None).await;
    assert_eq!(visitor.call("GET", &format!("/api/careers/{link}"), None).await.0, StatusCode::NOT_FOUND);

    // A member who leaves the company leaves their employee record too: HR saves the profile as it is, and a
    // new invitation does not bring self-service back by itself.
    ceo.ok("DELETE", &p(&format!("members/{}", uid("Lina"))), None).await;
    let lina_hr = ceo.ok("GET", &p(&format!("people/{}", id(&lina_p))), None).await;
    assert_eq!(lina_hr["user_id"], Value::Null);
    ceo.ok("PUT", &p(&format!("people/{}", id(&lina_p))), Some(lina_hr)).await;

    // --- Key rotation re-encrypts all of it ---------------------------------------------------------------
    ceo.ok("POST", &p("rotate-key"), None).await;
    assert_eq!(ceo.ok("GET", &p(&format!("people/{}", id(&ravi_p))), None).await["assets"][0]["serial"], "PF-123");
    assert_eq!(ceo.call("GET", &p(&format!("people/documents/{}/file", id(&passport))), None).await.0, StatusCode::OK);
    assert_eq!(ceo.ok("GET", &a_path(&mariam, ""), None).await["notes"][0]["text"], "Strong on VAT.");
    assert_eq!(ceo.call("GET", &a_path(&mariam, "/cv"), None).await.0, StatusCode::OK);
    assert_eq!(ceo.ok("GET", &p("people/settings"), None).await["stages"][2]["id"], "interview");
    ceo.ok("POST", &p("recruitment/careers"), None).await;
    let mut third = form(pdf(b"third"));
    third["email"] = json!(format!("third-{run}@example.ae"));
    assert_eq!(Browser::new(&app).call("POST", &apply, Some(third)).await.0, StatusCode::ACCEPTED);
    assert_eq!(
        ceo.ok("GET", &p("recruitment/applicants"), None).await.as_array().unwrap().len(),
        2,
        "opened after rotation"
    );
    // A backlog is opened a batch at a time, all of it.
    for n in 0..12 {
        let mut f = form(pdf(b"backlog"));
        f["email"] = json!(format!("backlog-{n}-{run}@example.ae"));
        assert_eq!(Browser::new(&app).call("POST", &apply, Some(f)).await.0, StatusCode::ACCEPTED);
    }
    assert_eq!(ceo.ok("GET", &p("recruitment/applicants"), None).await.as_array().unwrap().len(), 14);
    // The page's daily quota counts stored applications only: a bot or a broken form does not use it up.
    sqlx::query(
        "INSERT INTO rate_limits (key, hits, expires_at) VALUES ($1, 200, now() + interval '1 day') \
         ON CONFLICT (key) DO UPDATE SET hits = 200, expires_at = now() + interval '1 day'",
    )
    .bind(format!("careers-apply-page:{link}"))
    .execute(&db)
    .await
    .unwrap();
    let mut bot = form(pdf(b"cv"));
    bot["website"] = json!("http://spam.example");
    assert_eq!(Browser::new(&app).call("POST", &apply, Some(bot)).await.0, StatusCode::ACCEPTED);
    let mut broken = form(pdf(b"cv"));
    broken["consent"] = json!(false);
    assert_eq!(Browser::new(&app).call("POST", &apply, Some(broken)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(Browser::new(&app).call("POST", &apply, Some(form(pdf(b"cv")))).await.0, StatusCode::TOO_MANY_REQUESTS);
}

/// Unemployment insurance (ILOE) policies remind like other documents and a renewal replaces the old one; the
/// Emiratisation targets count current UAE nationals in skilled jobs, insured with the GPSSA and paid the minimum wage,
/// for owners and admins who reach both People and Payroll.
#[tokio::test]
async fn iloe_and_emiratisation() {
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
    let today = fiscenvo::invoices::today();
    let day = |n: i64| (today + Duration::days(n)).to_string();
    let email = format!("ceo-{run}@emirati.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Oasis Services LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let p = |t: &str| format!("/api/companies/{cid}/{t}");

    // --- ILOE: an expiring policy reminds, a renewal replaces it ---------------------------------------------------
    let hassan = ceo
        .ok("POST", &p("people"), Some(json!({ "name": "Hassan", "nationality": "EG", "joining_date": "2025-06-01" })))
        .await;
    let docs = p(&format!("people/{}/documents", id(&hassan)));
    let policy =
        ceo.ok("POST", &docs, Some(json!({ "kind": "iloe", "number": "ILOE-1", "expires_on": day(30) }))).await;
    assert_eq!(ceo.ok("GET", &p("notifications?notices=true"), None).await["hr_documents"]["expiring"], 1);
    fiscenvo::people::send_reminders(&state).await.unwrap();
    let reminded: Option<i32> = sqlx::query_scalar("SELECT reminded FROM employee_documents WHERE id = $1::uuid")
        .bind(id(&policy))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(reminded, Some(30), "the 30-day stage, like any document");
    ceo.ok("POST", &docs, Some(json!({ "kind": "iloe", "number": "ILOE-2", "expires_on": day(395) }))).await;
    let status: String = sqlx::query_scalar("SELECT status FROM employee_documents WHERE id = $1::uuid")
        .bind(id(&policy))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(status, "replaced");

    // --- Emiratisation at 31 December 2026: 50 current employees (a leaver left out), 40 in skilled jobs ------------
    let emirati = |name: &str, person: &str, basic: &str| {
        json!({ "name": name, "person_id": person, "nationality": "AE", "joining_date": "2024-01-01",
                "routing_code": "803320101", "iban": "AE070331234567890123456", "basic": basic, "housing": "0",
                "transport": "0", "other_allowances": "0", "pension": { "scheme": "gpssa", "registered_on": "2024-01-01" } })
    };
    let mariam = ceo.ok("POST", &p("employees"), Some(emirati("Mariam", "501", "7000"))).await;
    let saeed = ceo.ok("POST", &p("employees"), Some(emirati("Saeed", "502", "5500"))).await;
    for e in [&mariam, &saeed] {
        let mut hr = ceo.ok("GET", &p(&format!("people/{}", id(e))), None).await;
        hr["skilled"] = json!(true);
        ceo.ok("PUT", &p(&format!("people/{}", id(e))), Some(hr)).await;
    }
    for i in 0..47 {
        let body = json!({ "name": format!("Staff {i}"), "nationality": "IN", "joining_date": "2025-01-01", "skilled": i < 38 });
        ceo.ok("POST", &p("people"), Some(body)).await;
    }
    ceo.ok(
        "POST",
        &p("people"),
        Some(json!({ "name": "Gone", "nationality": "IN", "joining_date": "2024-01-01", "end_date": "2026-06-30", "skilled": true })),
    )
    .await;
    // Two people not on payroll, a contractor in a skilled job among them, are none of its employees.
    for (i, skilled) in [(0, true), (1, false)] {
        let body = json!({ "name": format!("Contractor {i}"), "nationality": "IN", "joining_date": "2025-01-01",
                           "skilled": skilled, "off_payroll": true });
        ceo.ok("POST", &p("people"), Some(body)).await;
    }
    let path = p("people/emiratisation?as_of=2026-12-31");
    let r = ceo.ok("GET", &path, None).await;
    assert_eq!(
        (&r["employees"], &r["skilled"], &r["band"], &r["target"], &r["counted"], &r["shortfall"]),
        (&json!(50), &json!(40), &json!("large"), &json!(4), &json!(1), &json!(3)),
        "{r}"
    );
    assert_eq!(
        r["not_counted"],
        json!([{ "employee_id": saeed["id"], "name": "Saeed", "reason": "below_minimum_wage" }])
    );
    // A company of 20–49 in a listed sector (MoHRE counts its permits: the band is a setting), with its own fine.
    let mut s = ceo.ok("GET", &p("people/settings"), None).await;
    s["emiratisation"] = json!({ "band": "small", "listed_sector": true, "fine": "96000" });
    ceo.ok("PUT", &p("people/settings"), Some(s)).await;
    let r = ceo.ok("GET", &path, None).await;
    assert_eq!((&r["target"], &r["shortfall"], &r["fine"]), (&json!(2), &json!(1), &json!("96000.00")), "{r}");
    // People and Payroll both: an HR admin without payroll, or a payroll admin without People, is refused.
    let mut admins = Vec::new();
    for (name, area) in [("Hr", "payroll"), ("Pay", "people")] {
        let mail = format!("{}-{run}@emirati.ae", name.to_lowercase());
        let invite = ceo.ok("POST", &p("invitations"), Some(json!({ "email": mail, "role": "admin" }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &mail, PW).await;
        verify_email(&mut b, &inbox, &mail).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        let members = ceo.ok("GET", &p("members"), None).await;
        let uid =
            members["members"].as_array().unwrap().iter().find(|m| m["email"] == mail).unwrap()["user_id"].clone();
        let access = json!({ "access": { area: "none" } });
        ceo.ok("PUT", &p(&format!("members/{}/access", uid.as_str().unwrap())), Some(access)).await;
        admins.push(b);
    }
    for b in &mut admins {
        let (status, err) = b.call("GET", &path, None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    }
}

/// Adding an employee asks for the pay in the same flow (docs/PEOPLE.md "Adding an employee"): set now, later in
/// Payroll (a bell notice to those who may set it), or not on payroll; never from someone without payroll access.
/// A pay run names everyone it would leave out instead of paying them zero.
#[tokio::test]
async fn adding_an_employee_with_pay_terms() {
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
    let email = format!("ceo-{run}@paystart.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &email, PW).await;
    verify_email(&mut ceo, &inbox, &email).await;
    let profile = json!({
        "legal_name": "Pearl Services LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let p = |t: &str| format!("/api/companies/{cid}/{t}");
    // An HR manager without pay, and an admin who may only look at payroll.
    let mut admins = Vec::new();
    for (name, level) in [("Hana", "none"), ("Vera", "view")] {
        let mail = format!("{}-{run}@paystart.ae", name.to_lowercase());
        let invite = ceo.ok("POST", &p("invitations"), Some(json!({ "email": mail, "role": "admin" }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &mail, PW).await;
        verify_email(&mut b, &inbox, &mail).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        let members = ceo.ok("GET", &p("members"), None).await;
        let uid = members["members"].as_array().unwrap().iter().find(|m| m["email"] == mail).unwrap()["user_id"]
            .as_str()
            .unwrap()
            .to_string();
        ceo.ok("PUT", &p(&format!("members/{uid}/access")), Some(json!({ "access": { "payroll": level } }))).await;
        admins.push(b);
    }
    let [mut hana, mut vera] = admins.try_into().ok().unwrap();
    let month = fiscenvo::invoices::today().to_string()[..7].to_string();
    let person = |name: &str| json!({ "name": name, "nationality": "IN", "joining_date": format!("{month}-01") });
    let with = |name: &str, pay: Value| {
        let mut b = person(name);
        b["pay"] = pay;
        b
    };
    let bank = |basic: &str| json!({ "basic": basic, "routing_code": "803320101", "iban": "AE070331234567890123456" });

    // --- Amounts are checked before anything adds them up; nothing is stored on a refusal -----------------------
    let max = "79228162514264337593543950335"; // rust_decimal's largest: two of them would overflow a sum
    for (pay, name, code) in [
        (json!({}), "pay.basic", "required"),
        (json!({ "basic": "0" }), "pay.basic", "required"),
        (json!({ "basic": "-1" }), "pay.basic", "out_of_range"),
        (json!({ "basic": "10000000.01" }), "pay.basic", "out_of_range"),
        (json!({ "basic": "100.001" }), "pay.basic", "invalid_decimal"),
        (json!({ "basic": "5000", "housing": "10000000.01" }), "pay.housing", "out_of_range"),
        (
            json!({ "basic": max, "housing": max, "transport": max, "other_allowances": max }),
            "pay.basic",
            "out_of_range",
        ),
        (json!({ "basic": "5000", "transport": "-0.01" }), "pay.transport", "out_of_range"),
        (json!({ "basic": "5000", "iban": "GB29NWBK60161331926819" }), "pay.iban", "invalid_iban"),
        (json!({ "basic": "5000", "routing_code": "12" }), "pay.routing_code", "invalid"),
        (json!({ "basic": "5000", "hours_per_week": "200" }), "pay.hours_per_week", "out_of_range"),
    ] {
        let (status, err) = ceo.call("POST", &p("people"), Some(with("X", pay.clone()))).await;
        assert_eq!(
            (status, field(&err, name).as_deref()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some(code)),
            "{pay}: {err}"
        );
    }
    let (status, _) =
        ceo.call("POST", &p("people"), Some(with("X", json!({ "basic": "99999999999999999999999999999999" })))).await;
    assert!(status.is_client_error(), "beyond a decimal: {status}");
    let mut both = with("X", json!({ "basic": "5000" }));
    both["off_payroll"] = json!(true);
    let (status, err) = ceo.call("POST", &p("people"), Some(both)).await;
    assert_eq!((status, field(&err, "off_payroll").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("with_pay")));
    assert_eq!(ceo.ok("GET", &p("people"), None).await.as_array().unwrap().len(), 0, "nothing stored");

    // --- Set now: the pay lands in Payroll, People's answer shows none of it ------------------------------------
    let mut body = with(
        "Ravi Kumar",
        json!({ "basic": "10000000.00", "housing": "3000", "transport": "500.50",
                                             "routing_code": "803320101", "iban": "ae07 0331 2345 6789 0123 456" }),
    );
    body["person_id"] = json!("12345678");
    let ravi = ceo.ok("POST", &p("people"), Some(body)).await;
    assert!(["basic", "housing", "iban", "routing_code"].iter().all(|k| ravi.get(k).is_none()), "{ravi}");
    assert_eq!((ravi["payroll_ready"].as_bool(), ravi["off_payroll"].as_bool()), (Some(true), Some(false)));
    let pay = ceo.ok("GET", &p(&format!("employees/{}", id(&ravi))), None).await;
    assert_eq!(
        (pay["basic"].as_str(), pay["fixed_monthly"].as_str(), pay["iban"].as_str()),
        (Some("10000000.00"), Some("10003500.50"), Some("AE070331234567890123456")),
        "the upper limit itself is a salary"
    );
    // Later: only a basic salary (the bank details follow), or nothing at all; or not on payroll.
    let lina = ceo.ok("POST", &p("people"), Some(with("Lina Haddad", json!({ "basic": "6123.45" })))).await;
    assert_eq!(lina["payroll_ready"], false);
    let omar = ceo.ok("POST", &p("people"), Some(person("Omar Saleh"))).await;
    let mut partner = person("Khalid Partner");
    partner["off_payroll"] = json!(true);
    let partner = ceo.ok("POST", &p("people"), Some(partner)).await;
    assert_eq!((partner["off_payroll"].as_bool(), partner["payroll_ready"].as_bool()), (Some(true), Some(false)));

    // --- Only those who may change pay set it -------------------------------------------------------------------
    for b in [&mut hana, &mut vera] {
        let (status, err) = b.call("POST", &p("people"), Some(with("Y", json!({ "basic": "5000" })))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    }
    let mut off = person("Y");
    off["off_payroll"] = json!(true);
    assert_eq!(hana.call("POST", &p("people"), Some(off)).await.0, StatusCode::FORBIDDEN, "not on payroll is pay too");
    let sami = hana.ok("POST", &p("people"), Some(person("Sami Nasser"))).await;
    assert_eq!(sami["payroll_ready"], false);
    assert_eq!(hana.call("GET", &p(&format!("employees/{}", id(&sami))), None).await.0, StatusCode::FORBIDDEN);
    // A hire carries the pay the same way.
    let applicant = |name: &str| json!({ "name": name, "email": format!("{}@mail.ae", name.to_lowercase()) });
    let a1 = ceo.ok("POST", &p("recruitment/applicants"), Some(applicant("Noor"))).await;
    let a2 = ceo.ok("POST", &p("recruitment/applicants"), Some(applicant("Yusuf"))).await;
    let hire = |a: &Value| p(&format!("recruitment/applicants/{}/hire", id(a)));
    let hired = json!({ "nationality": "PK", "joining_date": format!("{month}-01"), "pay": { "basic": "7000", "housing": "1500" } });
    assert_eq!(hana.call("POST", &hire(&a2), Some(hired.clone())).await.0, StatusCode::FORBIDDEN);
    let noor = ceo.ok("POST", &hire(&a1), Some(hired)).await["employee"].clone();
    let noor_pay = ceo.ok("GET", &p(&format!("employees/{}", id(&noor))), None).await;
    assert_eq!((noor_pay["basic"].as_str(), noor_pay["housing"].as_str()), (Some("7000"), Some("1500")));
    let audit: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT action, details->>'pay' FROM audit_log WHERE company_id = $1::uuid \
         AND action IN ('people.profile_created', 'recruitment.applicant_hired') ORDER BY id",
    )
    .bind(&cid)
    .fetch_all(&db)
    .await
    .unwrap();
    let words: Vec<&str> = audit.iter().filter_map(|(_, w)| w.as_deref()).collect();
    assert_eq!(words, ["set", "set", "pending", "off_payroll", "pending", "set"], "{audit:?}");
    let logged: String =
        sqlx::query_scalar("SELECT string_agg(details::text, ' ') FROM audit_log WHERE company_id = $1::uuid")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(!logged.contains("6123.45") && !logged.contains("10000000.00"), "no amounts in the audit log");

    // --- The bell tells those who may set pay, nobody else --------------------------------------------------------
    let pay_notice = |v: &Value| v["notices"].as_array().unwrap().iter().find(|n| n["code"] == "pay_missing").cloned();
    let notice = pay_notice(&ceo.ok("GET", &p("notifications?notices=true"), None).await).expect("a notice");
    assert_eq!(
        (notice["n"].as_i64(), notice["tone"].as_str()),
        (Some(4), Some("warn")),
        "Lina, Omar, Sami, Noor: {notice}"
    );
    assert!(pay_notice(&hana.ok("GET", &p("notifications?notices=true"), None).await).is_none());

    // --- A run names everyone it would leave out, and pays nobody zero --------------------------------------------
    let (status, err) = ceo.call("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("payroll_details_missing")), "{err}");
    let message = err["message"].as_str().unwrap();
    for name in ["Lina Haddad", "Omar Saleh", "Sami Nasser", "Noor"] {
        assert!(message.contains(name), "{name} in {message}");
    }
    assert!(!message.contains("Ravi") && !message.contains("Khalid"), "{message}");
    // Payroll completes three and marks one not on payroll.
    for (i, e) in [&lina, &omar, &noor].into_iter().enumerate() {
        let path = p(&format!("employees/{}", id(e)));
        let mut d = ceo.ok("GET", &path, None).await;
        for (k, v) in bank(d["basic"].as_str().filter(|b| *b != "0").unwrap_or("4500")).as_object().unwrap() {
            d[k] = v.clone();
        }
        d["person_id"] = json!(format!("2000000{i}"));
        assert_eq!(ceo.ok("PUT", &path, Some(d)).await["payroll_ready"], true);
    }
    let path = p(&format!("employees/{}", id(&sami)));
    let mut d = ceo.ok("GET", &path, None).await;
    d["off_payroll"] = json!(true);
    d["housing"] = json!("10000000.01");
    let (status, err) = ceo.call("PUT", &path, Some(d.clone())).await;
    assert_eq!((status, field(&err, "housing").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    d["housing"] = json!("0");
    assert_eq!(ceo.ok("PUT", &path, Some(d)).await["off_payroll"], true);
    assert!(pay_notice(&ceo.ok("GET", &p("notifications?notices=true"), None).await).is_none());
    let draft = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
    let mut paid: Vec<&str> = draft["lines"].as_array().unwrap().iter().map(|l| l["name"].as_str().unwrap()).collect();
    paid.sort();
    assert_eq!(paid, ["Lina Haddad", "Noor", "Omar Saleh", "Ravi Kumar"], "partners are not in a run");
    assert!(
        draft["lines"].as_array().unwrap().iter().all(|l| l["fixed"].as_str().unwrap().parse::<f64>().unwrap() > 0.0)
    );
    // A register line for someone not on payroll is refused too.
    let row = json!({ "employee_id": id(&partner), "basic": "100" });
    let checked =
        ceo.ok("POST", &p("payroll/import"), Some(json!({ "month": month, "dry_run": true, "rows": [row] }))).await;
    assert_eq!(checked["rows"][0]["errors"]["employee"], "not_on_payroll", "{checked}");
    // Payroll's own form: not on payroll needs no pay, and the amounts given are still checked.
    let base = json!({ "name": "Rana", "nationality": "LB", "joining_date": "2026-01-01", "off_payroll": true });
    let mut big = base.clone();
    big["other_allowances"] = json!("10000000.01");
    let (status, err) = ceo.call("POST", &p("employees"), Some(big)).await;
    assert_eq!(
        (status, field(&err, "other_allowances").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let rana = ceo.ok("POST", &p("employees"), Some(base)).await;
    assert_eq!((rana["off_payroll"].as_bool(), rana["payroll_ready"].as_bool()), (Some(true), Some(false)));
    // A final settlement is Payroll's pay too: refused for someone not on payroll.
    let (status, err) = ceo
        .call(
            "POST",
            &p("payroll/settlements"),
            Some(json!({ "employee_id": id(&rana), "last_day": format!("{month}-01"), "reason": "resignation" })),
        )
        .await;
    assert_eq!(
        (status, field(&err, "off_payroll").as_deref()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_on_payroll")),
        "{err}"
    );
}

/// A ClamAV daemon for tests: reads one INSTREAM and answers FOUND when the file holds the EICAR test string.
async fn fake_clamd() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let scanned = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = scanned.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut command = [0u8; 10];
                s.read_exact(&mut command).await.unwrap();
                assert_eq!(&command, b"zINSTREAM\0");
                let mut file = Vec::new();
                loop {
                    let len = s.read_u32().await.unwrap() as usize;
                    if len == 0 {
                        break;
                    }
                    let mut chunk = vec![0u8; len];
                    s.read_exact(&mut chunk).await.unwrap();
                    file.extend_from_slice(&chunk);
                }
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let eicar = b"EICAR-STANDARD-ANTIVIRUS-TEST-FILE";
                let found = file.windows(eicar.len()).any(|w| w == eicar);
                let reply: &[u8] = if found { b"stream: Eicar-Test-Signature FOUND\0" } else { b"stream: OK\0" };
                let _ = s.write_all(reply).await;
            });
        }
    });
    (format!("tcp://{addr}"), scanned)
}

/// B164: with a scanner set up, the careers form refuses a CV carrying the EICAR test signature with a clear error and
/// stores nothing, takes a normal PDF, and an employee's own upload is scanned the same way. A scanner that does not
/// answer refuses uploads, unless the operator chose to take them unscanned.
#[tokio::test]
async fn uploads_from_outside_are_scanned_for_malware() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (clamd, scanned) = fake_clamd().await;
    let mut cfg = test_config(url.clone());
    cfg.clamd = Some(clamd);
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("scan-{run}@people.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let p = |t: &str| format!("/api/companies/{cid}/{t}");
    let job = ceo.ok("POST", &p("recruitment/jobs"), Some(json!({ "title": "Accountant", "status": "open" }))).await;
    let careers = ceo.ok("POST", &p("recruitment/careers"), None).await;
    let link = careers["url"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
    let apply = format!("/api/careers/{link}/apply");
    let form = |cv: String, who: &str| {
        json!({ "job_id": id(&job), "name": who, "email": format!("{who}-{run}@example.ae"), "cv": cv, "cv_name": "cv.pdf",
                "consent": true })
    };
    let count = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM applicants WHERE company_id = $1::uuid")
            .bind(&cid)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let eicar = br"%X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*";
    let mut visitor = Browser::new(&app);
    let (status, err) = visitor.call("POST", &apply, Some(form(pdf(eicar), "mariam"))).await;
    assert_eq!((status, field(&err, "cv").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("malware")), "{err}");
    assert_eq!(count().await, 0, "nothing of it is stored");
    assert_eq!(visitor.call("POST", &apply, Some(form(pdf(b"Mariam's CV"), "mariam"))).await.0, StatusCode::ACCEPTED);
    assert_eq!(count().await, 1, "a normal PDF still saves");
    assert_eq!(scanned.load(std::sync::atomic::Ordering::SeqCst), 2);
    // An employee's own document: refused the same way.
    let email = format!("ravi-scan-{run}@people.ae");
    let invite = ceo.ok("POST", &p("invitations"), Some(json!({ "email": email, "role": "employee" }))).await;
    let mut ravi = Browser::new(&app);
    ravi.register("Ravi", &email, PW).await;
    ravi.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let uid = ceo.ok("GET", &p("members"), None).await["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "Ravi")
        .unwrap()["user_id"]
        .clone();
    let person = json!({ "name": "Ravi Kumar", "nationality": "IN", "joining_date": "2026-01-01", "user_id": uid });
    ceo.ok("POST", &p("people"), Some(person)).await;
    let doc = |file: String| json!({ "kind": "passport", "expires_on": "2030-01-01", "file": file });
    let (status, err) = ravi.call("POST", &p("people/me/documents"), Some(doc(pdf(eicar)))).await;
    assert_eq!((status, field(&err, "file").as_deref()), (StatusCode::UNPROCESSABLE_ENTITY, Some("malware")), "{err}");
    ravi.ok("POST", &p("people/me/documents"), Some(doc(pdf(b"passport")))).await;

    // The scanner does not answer: refused by default, taken unscanned when the operator says so.
    let mut down = test_config(url.clone());
    down.clamd = Some("tcp://127.0.0.1:9".into());
    let closed = app_with(&db, down.clone());
    let mut v2 = Browser::new(&closed);
    let (status, err) = v2.call("POST", &apply, Some(form(pdf(b"Omar's CV"), "omar"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("scanner_unavailable")));
    down.clamd_fail_open = true;
    let open = app_with(&db, down);
    let mut v3 = Browser::new(&open);
    assert_eq!(v3.call("POST", &apply, Some(form(pdf(b"Omar's CV"), "omar"))).await.0, StatusCode::ACCEPTED);
}

fn app_with(db: &sqlx::PgPool, cfg: fiscenvo::config::Config) -> axum::Router {
    app(AppState::new(db.clone(), cfg))
}
