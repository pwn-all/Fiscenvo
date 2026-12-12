//! Time and attendance end to end: schedules with a holiday, a short day and Ramadan; employees clocking in and
//! out with breaks; a forgotten clock-out closed and flagged; edit requests and leave decided by a manager (never
//! by the person themself); leave balances; a month's timesheet with overtime, night, rest-day and holiday work
//! approved and locked; its payroll suggestion applied to a run without counting twice and kept in the WPS file;
//! the report and its exports; and each employee seeing only their own time.
//! `DATABASE_URL_TEST=postgres://… cargo test --test attendance`.
mod common;

use axum::http::StatusCode;
use common::{Browser, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn at(day: &str, time: &str) -> String {
    format!("{day}T{time}:00+04:00")
}

/// A day's punches: in, an optional break, out.
fn day(date: &str, from: &str, to: &str, brk: Option<(&str, &str)>) -> Value {
    let mut p = vec![json!({ "kind": "in", "at": at(date, from) })];
    if let Some((a, b)) = brk {
        p.push(json!({ "kind": "break_start", "at": at(date, a) }));
        p.push(json!({ "kind": "break_end", "at": at(date, b) }));
    }
    p.push(json!({ "kind": "out", "at": at(date, to) }));
    json!(p)
}

fn employee(name: &str, person: &str, joining: &str, end: Option<&str>) -> Value {
    json!({ "name": name, "person_id": person, "nationality": "IN", "joining_date": joining, "end_date": end,
            "routing_code": "803320101", "iban": "AE070331234567890123456", "basic": "6000", "housing": "3000",
            "transport": "0", "other_allowances": "0", "department": "Operations" })
}

#[tokio::test]
async fn time_and_attendance_end_to_end() {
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
    let pw = "correct horse battery staple";
    let ceo_email = format!("ceo-{run}@time.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &ceo_email, pw).await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "email": "billing@falcon.ae",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let att = format!("{base}/attendance");
    let mut members = Vec::new();
    for (name, role) in [("Eva", "employee"), ("Noor", "employee"), ("Sara", "admin"), ("Omar", "accountant")] {
        let email = format!("{}-{run}@time.ae", name.to_lowercase());
        let invite =
            ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
        let mut b = Browser::new(&app);
        b.register(name, &email, pw).await;
        verify_email(&mut b, &inbox, &email).await;
        b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
        members.push(b);
    }
    let [mut eva, mut noor, mut sara, mut omar] = members.try_into().ok().unwrap();
    let users = ceo.ok("GET", &format!("{base}/members"), None).await;
    let user = |name: &str| {
        users["members"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap()["user_id"].clone()
    };
    // Automation rules hear of leave and approved timesheets (docs/CUSTOMIZATION.md), each change once.
    let rule = |object: &str, event: &str| {
        json!({ "name": format!("{object} {event}"), "object": object, "event": event,
                "actions": [{ "kind": "notify", "members": [user("Aisha")], "text": format!("{object} {event}: {{employee_name}}") }] })
    };
    let mut rules = Vec::new();
    for (object, event) in [("leave", "requested"), ("leave", "approved"), ("timesheet", "approved")] {
        rules.push(id(&ceo.ok("POST", &format!("{base}/automation-rules"), Some(rule(object, event))).await));
    }

    // --- Employees, a schedule, calendar exceptions ----------------------------------------------
    let e_eva =
        id(&ceo.ok("POST", &format!("{base}/employees"), Some(employee("Eva", "1001", "2024-01-01", None))).await);
    let e_noor =
        id(&ceo.ok("POST", &format!("{base}/employees"), Some(employee("Noor", "1002", "2026-06-01", None))).await);
    let e_sara =
        id(&ceo.ok("POST", &format!("{base}/employees"), Some(employee("Sara", "1003", "2025-01-01", None))).await);
    let e_karim = id(&ceo
        .ok("POST", &format!("{base}/employees"), Some(employee("Karim", "1004", "2024-01-01", Some("2026-11-19"))))
        .await);
    let settings = ceo.ok("GET", &format!("{att}/settings"), None).await;
    assert!(settings["version"].is_null() && settings["policy"]["annual_leave_days"].is_null(), "asked, not assumed");
    let hours = json!({ "start": "08:00", "end": "17:00", "break_minutes": 60 });
    let ramadan = json!({ "kind": "ramadan", "name": "Ramadan", "from": "2026-11-09", "to": "2026-11-13" });
    let body = json!({
        "version": null,
        "policy": { "grace_minutes": 5, "annual_leave_days": "calendar", "record_network": true,
                    "rates": { "overtime": "1.25", "night": "1.5", "rest_day": "1.5", "holiday": "1.5", "basis": "basic", "pay_rest_days": true } },
        "schedules": [{ "name": "Office", "days": [hours, hours, hours, hours, hours, null, null] }],
        "exceptions": [
            { "kind": "holiday", "name": "Founders' Day", "from": "2026-11-03", "to": "2026-11-03" },
            { "kind": "short_day", "name": "Early close", "from": "2026-11-04", "to": "2026-11-04", "hours": "5" },
            ramadan,
        ],
    });
    let mut cheap = body.clone();
    cheap["policy"]["rates"]["overtime"] = json!("1.10");
    let (status, err) = ceo.call("PUT", &format!("{att}/settings"), Some(cheap)).await;
    assert_eq!(
        (status, err["fields"]["policy.rates.overtime"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "never below the law: {err}"
    );
    let settings = ceo.ok("PUT", &format!("{att}/settings"), Some(body.clone())).await;
    assert_eq!(settings["schedules"][0]["weekly_minutes"], 2400);
    assert_eq!(settings["schedules"][0]["over_legal"], false);
    let (status, _) = ceo.call("PUT", &format!("{att}/settings"), Some(body.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT, "a stale version is not saved over a newer one");
    let holidays = ceo.ok("GET", &format!("{att}/holidays?year=2027"), None).await;
    let names: Vec<&str> =
        holidays["holidays"].as_array().unwrap().iter().map(|h| h["name"].as_str().unwrap()).collect();
    assert!(
        names.contains(&"Eid Al Fitr") && names.contains(&"National Day") && names.contains(&"Ramadan"),
        "{names:?}"
    );

    // Link members to their records; Noor is still in probation in November.
    let link = |user: Value, extra: Value| {
        let mut b = json!({ "user_id": user, "overtime_exempt": false, "annual_adjustment": "0" });
        b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        b
    };
    ceo.ok("PUT", &format!("{att}/people/{e_eva}"), Some(link(user("Eva"), json!({})))).await;
    ceo.ok(
        "PUT",
        &format!("{att}/people/{e_noor}"),
        Some(link(user("Noor"), json!({ "probation_end": "2026-11-30" }))),
    )
    .await;
    ceo.ok("PUT", &format!("{att}/people/{e_sara}"), Some(link(user("Sara"), json!({})))).await;
    let (status, err) = ceo.call("PUT", &format!("{att}/people/{e_karim}"), Some(link(user("Eva"), json!({})))).await;
    assert_eq!(
        (status, err["fields"]["user_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("linked_elsewhere"))
    );
    assert_eq!(eva.ok("GET", &base, None).await["clocks"], true);
    assert_eq!(omar.ok("GET", &base, None).await["clocks"], false);

    // --- Clocking in and out, with a break ---------------------------------------------------------
    let me = eva.ok("GET", &format!("{att}/me"), None).await;
    assert_eq!((me["linked"].as_bool(), me["state"].as_str()), (Some(true), Some("out")));
    assert_eq!(
        eva.call("POST", &format!("{att}/me/punch"), Some(json!({ "action": "out" }))).await.0,
        StatusCode::CONFLICT
    );
    let me = eva
        .ok("POST", &format!("{att}/me/punch"), Some(json!({ "action": "in", "note": "Site visit, Al Quoz" })))
        .await;
    assert_eq!(me["state"], "in");
    let punch = &me["open"]["punches"][0];
    assert_eq!((punch["source"].as_str(), punch["note"].as_str()), (Some("app"), Some("Site visit, Al Quoz")));
    assert!(punch["network"].as_str().unwrap().ends_with(".0/24"), "only the network: {punch}");
    assert_eq!(
        eva.call("POST", &format!("{att}/me/punch"), Some(json!({ "action": "in" }))).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        eva.call("POST", &format!("{att}/me/punch"), Some(json!({ "action": "break_end" }))).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        eva.ok("POST", &format!("{att}/me/punch"), Some(json!({ "action": "break_start" }))).await["state"],
        "break"
    );
    assert_eq!(eva.ok("POST", &format!("{att}/me/punch"), Some(json!({ "action": "break_end" }))).await["state"], "in");
    let team = sara.ok("GET", &format!("{att}/team"), None).await;
    let row = team["people"].as_array().unwrap().iter().find(|p| p["name"] == "Eva").unwrap();
    assert_eq!(row["state"], "in", "who is in now");
    let me = eva.ok("POST", &format!("{att}/me/punch"), Some(json!({ "action": "out" }))).await;
    assert_eq!((me["state"].as_str(), !me["shifts"].as_array().unwrap().is_empty()), (Some("out"), true));

    // --- A forgotten clock-out ---------------------------------------------------------------------
    // A manager clocked Eva in on 1 December and nobody clocked her out.
    let open = ceo
        .ok(
            "POST",
            &format!("{att}/shifts"),
            Some(json!({ "employee_id": e_eva, "date": "2026-12-01",
            "punches": [{ "kind": "in", "at": at("2026-12-01", "08:00") }], "reason": "Badge reader down" })),
        )
        .await;
    let me = eva.ok("GET", &format!("{att}/me"), None).await;
    assert_eq!(
        (me["open"]["forgotten"].as_bool(), me["remind"].as_bool(), me["state"].as_str()),
        (Some(true), Some(true), Some("out"))
    );
    let bell = eva.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    let codes: Vec<&str> = bell["notices"].as_array().unwrap().iter().map(|n| n["code"].as_str().unwrap()).collect();
    assert_eq!(
        (codes, bell["tasks"].as_array().unwrap().len()),
        (vec!["clock_out_missing"], 0),
        "only her own reminder"
    );
    let (status, err) = eva.call("POST", &format!("{att}/me/punch"), Some(json!({ "action": "out" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("forgotten")));
    // Clocking in closes it at the planned end (17:00), flagged for a correction.
    eva.ok("POST", &format!("{att}/me/punch"), Some(json!({ "action": "in" }))).await;
    let me = eva.ok("POST", &format!("{att}/me/punch"), Some(json!({ "action": "out" }))).await;
    assert_eq!(me["state"], "out");
    let dec = eva.ok("GET", &format!("{att}/me?month=2026-12"), None).await;
    let closed = dec["shifts"].as_array().unwrap().iter().find(|s| s["id"] == open["id"]).unwrap().clone();
    assert_eq!(
        (closed["auto_closed"].as_bool(), closed["punches"][1]["at"].as_str()),
        (Some(true), Some("2026-12-01T17:00:00+04:00"))
    );
    let line = dec["sheet"]["days"].as_array().unwrap().iter().find(|d| d["date"] == "2026-12-01").unwrap();
    assert_eq!((line["missing_out"].as_bool(), line["worked"].as_u64()), (Some(true), Some(480)));

    // --- An edit request, decided by someone else ---------------------------------------------------
    let req = json!({ "shift_id": open["id"], "punches": day("2026-12-01", "08:00", "18:30", Some(("12:00", "13:00"))), "reason": "Left at 18:30" });
    let (status, _) = noor.call("POST", &format!("{att}/me/requests"), Some(req.clone())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not her shift");
    eva.ok("POST", &format!("{att}/me/requests"), Some(req)).await;
    let bell = ceo.ok("GET", &format!("{base}/notifications?notices=true"), None).await;
    assert!(
        bell["notices"].as_array().unwrap().iter().any(|n| n["code"] == "attendance_pending" && n["n"] == 1),
        "{bell}"
    );
    assert_eq!(
        noor.call("POST", &format!("{att}/shifts/{}/approve", id(&open)), Some(json!({}))).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        sara.call("POST", &format!("{att}/shifts/{}/reject", id(&open)), Some(json!({}))).await.0,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a reason"
    );
    sara.ok("POST", &format!("{att}/shifts/{}/approve", id(&open)), Some(json!({}))).await;
    let dec = eva.ok("GET", &format!("{att}/me?month=2026-12"), None).await;
    let line = dec["sheet"]["days"].as_array().unwrap().iter().find(|d| d["date"] == "2026-12-01").unwrap();
    assert_eq!(
        (line["missing_out"].as_bool(), line["worked"].as_u64(), line["overtime"].as_u64()),
        (Some(false), Some(570), Some(90))
    );
    // A missed day asked for by Sara herself: only another admin or the owner decides.
    let sara_req = json!({ "date": "2026-12-02", "punches": day("2026-12-02", "08:00", "12:00", None), "reason": "Forgot my phone" });
    let mine = sara.ok("POST", &format!("{att}/me/requests"), Some(sara_req)).await;
    let missed = mine["shifts"].as_array().unwrap().iter().find(|s| s["day"] == "2026-12-02").unwrap().clone();
    let (status, err) = sara.call("POST", &format!("{att}/shifts/{}/approve", id(&missed)), Some(json!({}))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("own_request")));
    ceo.ok("POST", &format!("{att}/shifts/{}/reject", id(&missed)), Some(json!({ "comment": "National Day" }))).await;

    // --- Leave and balances -------------------------------------------------------------------------
    let leave = |kind: &str, from: &str, to: &str| json!({ "kind": kind, "from": from, "to": to });
    let me = eva.ok("POST", &format!("{att}/me/leave"), Some(leave("annual", "2027-01-04", "2027-01-10"))).await;
    let req = me["leave"][0].clone();
    assert_eq!((req["status"].as_str(), req["days"].as_u64()), (Some("pending"), Some(7)), "calendar days");
    assert_eq!(me["balances"]["annual"]["pending"], 7);
    let (status, err) =
        eva.call("POST", &format!("{att}/me/leave"), Some(leave("sick", "2027-01-08", "2027-01-08"))).await;
    assert_eq!((status, err["fields"]["from"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("overlap")));
    sara.ok("POST", &format!("{att}/leave/{}/approve", id(&req)), Some(json!({}))).await;
    let me = eva.ok("GET", &format!("{att}/me"), None).await;
    let annual = &me["balances"]["annual"];
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let days = (today - time::macros::date!(2024 - 01 - 01)).whole_days() + 1;
    let accrued = fiscenvo::calc::round2(rust_decimal::Decimal::from(30 * days) / rust_decimal::Decimal::from(365));
    assert_eq!(
        (annual["accrued"].as_str(), annual["taken"].as_str()),
        (Some(accrued.to_string().as_str()), Some("7")),
        "{annual}"
    );
    // Working days instead: the same week is five days.
    let current = ceo.ok("GET", &format!("{att}/settings"), None).await;
    let mut working = body.clone();
    working["version"] = current["version"].clone();
    working["policy"]["annual_leave_days"] = json!("working");
    working["schedules"] = current["schedules"].clone();
    working["exceptions"] = current["exceptions"].clone();
    ceo.ok("PUT", &format!("{att}/settings"), Some(working)).await;
    assert_eq!(eva.ok("GET", &format!("{att}/me"), None).await["leave"][0]["days"], 5);
    // Sick leave in probation is unpaid (Art. 31(2)); Noor cannot cancel Eva's leave.
    noor.ok("POST", &format!("{att}/me/leave"), Some(leave("sick", "2026-11-23", "2026-11-24"))).await;
    assert_eq!(noor.call("DELETE", &format!("{att}/me/leave/{}", id(&req)), None).await.0, StatusCode::NOT_FOUND);
    let pending = ceo.ok("GET", &format!("{att}/team"), None).await["leave"].clone();
    let noor_sick = pending.as_array().unwrap().iter().find(|l| l["name"] == "Noor").unwrap().clone();
    ceo.ok("POST", &format!("{att}/leave/{}/approve", id(&noor_sick)), Some(json!({}))).await;
    let sheet = ceo.ok("GET", &format!("{att}/timesheets/{e_noor}?month=2026-11"), None).await;
    let t = &sheet["sheet"]["totals"];
    assert_eq!((t["unpaid_leave_days"].as_u64(), t["paid_leave_days"].as_u64()), (Some(2), Some(0)), "{t}");
    // People with attendance records are kept (Decree-Law Art. 13(1): records for two years after the end).
    let (status, err) = ceo.call("DELETE", &format!("{base}/employees/{e_noor}"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("employee_has_attendance")));

    // --- November for Karim: a holiday, a short day, Ramadan, overtime, night, a rest day ------------
    let shifts = [
        ("2026-11-02", "08:00", "17:00", Some(("12:00", "13:00"))),
        ("2026-11-03", "09:00", "13:00", None), // the company holiday
        ("2026-11-04", "08:00", "14:00", None), // the short day: 5 hours after the break
        ("2026-11-05", "08:10", "20:00", Some(("12:00", "13:00"))), // late, 2h50 overtime
        ("2026-11-07", "10:00", "14:00", None), // Saturday, the rest day
        ("2026-11-11", "08:00", "15:00", None), // Ramadan: 6 hours after the break
        ("2026-11-12", "08:00", "23:00", Some(("12:00", "13:00"))), // 8 hours over, one at night
        ("2026-11-13", "08:00", "15:00", Some(("12:00", "12:30"))),
    ];
    for (date, from, to, brk) in shifts {
        ceo.ok(
            "POST",
            &format!("{att}/shifts"),
            Some(json!({ "employee_id": e_karim, "date": date,
            "punches": day(date, from, to, brk), "reason": "From the paper timesheet" })),
        )
        .await;
    }
    // 18 November is still open: the month cannot be approved until it is corrected.
    let open18 = ceo
        .ok(
            "POST",
            &format!("{att}/shifts"),
            Some(json!({ "employee_id": e_karim, "date": "2026-11-18",
            "punches": [{ "kind": "in", "at": at("2026-11-18", "08:00") }], "reason": "Paper timesheet" })),
        )
        .await;
    for (kind, from, to) in [
        ("annual", "2026-11-09", "2026-11-10"),
        ("sick", "2026-11-16", "2026-11-17"),
        ("unpaid", "2026-11-19", "2026-11-19"),
    ] {
        let mut l = leave(kind, from, to);
        l["employee_id"] = json!(e_karim);
        ceo.ok("POST", &format!("{att}/leave"), Some(l)).await;
    }
    let (status, err) =
        ceo.call("POST", &format!("{att}/timesheets/{e_karim}/approve"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("unresolved")));
    ceo.ok("PUT", &format!("{att}/shifts/{}", id(&open18)), Some(json!({ "punches": day("2026-11-18", "08:00", "16:00", Some(("12:00", "13:00"))), "reason": "Left at 16:00" }))).await;
    let sheet = ceo.ok("GET", &format!("{att}/timesheets/{e_karim}?month=2026-11"), None).await;
    let t = sheet["sheet"]["totals"].clone();
    let n = |k: &str| t[k].as_u64().unwrap();
    assert_eq!(
        [n("expected"), n("worked"), n("overtime"), n("night"), n("rest_day"), n("holiday"), n("late"), n("early")],
        [3300, 3920, 620, 60, 240, 240, 10, 60],
        "{t}"
    );
    assert_eq!(
        [n("absent_days"), n("paid_leave_days"), n("half_pay_days"), n("unpaid_leave_days"), n("over_daily_cap")],
        [1, 4, 0, 1, 2],
        "6 November absent; annual and sick leave paid; 19 November unpaid"
    );
    let days = sheet["sheet"]["days"].as_array().unwrap();
    let on = |d: &str| days.iter().find(|x| x["date"] == d).unwrap().clone();
    assert_eq!(
        (
            on("2026-11-03")["kind"].as_str(),
            on("2026-11-04")["expected"].as_u64(),
            on("2026-11-11")["expected"].as_u64()
        ),
        (Some("holiday"), Some(300), Some(360))
    );
    assert!(on("2026-11-06")["absent"].as_bool().unwrap());
    // Sara cannot approve her own month; the owner approves Karim's, which locks it.
    assert_eq!(
        sara.call("POST", &format!("{att}/timesheets/{e_sara}/approve"), Some(json!({ "month": "2026-11" }))).await.1["error"],
        "own_request"
    );
    let (status, err) =
        ceo.call("POST", &format!("{att}/timesheets/{e_karim}/approve"), Some(json!({ "month": "2099-01" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_open")));
    let approved =
        ceo.ok("POST", &format!("{att}/timesheets/{e_karim}/approve"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!(approved["sheet"]["status"], "approved");
    for _ in 0..2 {
        ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    }
    let mut ran = Vec::new();
    for r in &rules {
        let runs = ceo.ok("GET", &format!("{base}/automation-rules/{r}"), None).await["runs"].clone();
        ran.push(runs.as_array().unwrap().iter().filter(|x| x["status"] == "ok").count());
    }
    // Requested by Eva and Noor; approved: their two requests and the three days recorded for Karim.
    assert_eq!(ran, [2, 5, 1]);
    let alerts = ceo.ok("GET", &format!("{base}/notifications"), None).await["alerts"].clone();
    assert!(alerts.as_array().unwrap().iter().any(|a| a["text"] == "timesheet approved: Karim"), "{alerts}");
    // Annual leave stops accruing for the unpaid leave day and the absent day (Arts. 29, 33(2)).
    let service = (time::macros::date!(2026 - 11 - 17) - time::macros::date!(2024 - 01 - 01)).whole_days() + 1;
    let earned = fiscenvo::calc::round2(rust_decimal::Decimal::from(30 * service) / rust_decimal::Decimal::from(365));
    assert_eq!(
        approved["balances"]["annual"]["accrued"].as_str(),
        Some(earned.to_string().as_str()),
        "{}",
        approved["balances"]
    );
    let (status, err) =
        ceo.call("PUT", &format!("{att}/shifts/{}", id(&open18)), Some(json!({ "punches": [], "reason": "x" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("timesheet_approved")));
    let mut late_holiday = ceo.ok("GET", &format!("{att}/settings"), None).await;
    let mut exceptions = late_holiday["exceptions"].as_array().unwrap().clone();
    exceptions.push(json!({ "kind": "day_off", "name": "Bridge day", "from": "2026-11-20", "to": "2026-11-20" }));
    late_holiday["exceptions"] = json!(exceptions);
    let (status, err) = ceo.call("PUT", &format!("{att}/settings"), Some(late_holiday)).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("timesheet_approved")),
        "approved months keep their calendar"
    );

    // --- Payroll: the suggestion, applied once, in the WPS file -----------------------------------
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "330894", "routing_code": "203526101" })),
    )
    .await;
    let run_id = id(&ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-11" }))).await);
    let runp = format!("{base}/payroll/runs/{run_id}");
    let run = ceo.ok("GET", &runp, None).await;
    let suggestions = run["attendance"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1, "only Karim's month is approved: {suggestions:?}");
    // Decree-Law Art. 19 and 28 on a basic of 6,000 (hourly 6,000 / 30 / 8 = 25): 10h20 × 1.25, 1h night ×
    // 1.5, 4h rest day × 1.5 and 4h holiday × 1.5 = 660.42; one unpaid leave day and one absence.
    let s = &suggestions[0]["suggested"];
    let dec = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    assert_eq!(
        (dec(&s["overtime"]), s["unpaid_days"].as_u64(), dec(&s["deductions"])),
        (dec(&json!("660.42")), Some(2), 0.into()),
        "{s}"
    );
    let line = |run: &Value| {
        run["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == e_karim.as_str()).unwrap().clone()
    };
    assert_eq!(dec(&line(&run)["variable"]), 0.into(), "nothing is added unasked");
    let apply = json!({ "employee_ids": [e_karim] });
    ceo.ok("POST", &format!("{runp}/attendance"), Some(apply.clone())).await;
    let run = ceo.ok("POST", &format!("{runp}/attendance"), Some(apply.clone())).await;
    let k = line(&run);
    // 19 days employed less 2 unpaid: 9,000 × 17 / 30 = 5,100.
    assert_eq!(
        (k["variable"].as_str(), k["leave_days"].as_u64(), k["fixed_paid"].as_str(), k["net"].as_str()),
        (Some("660.42"), Some(2), Some("5100.00"), Some("5760.42")),
        "applied twice, counted once"
    );
    let run =
        ceo.ok("POST", &format!("{runp}/attendance"), Some(json!({ "employee_ids": [e_karim], "remove": true }))).await;
    assert_eq!((dec(&line(&run)["variable"]), line(&run)["leave_days"].as_u64()), (0.into(), Some(0)));
    ceo.ok("POST", &format!("{runp}/attendance"), Some(apply)).await;
    let (status, err) =
        ceo.call("POST", &format!("{att}/timesheets/{e_karim}/reopen"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("in_payroll")));
    ceo.ok("POST", &format!("{runp}/approve"), Some(json!({}))).await;
    let sif = ceo.ok("GET", &format!("{runp}/sif"), None).await["content"].as_str().unwrap().to_string();
    assert!(
        sif.contains(
            "EDR,00000000001004,803320101,AE070331234567890123456,2026-11-01,2026-11-19,19,5100.00,660.42,2\r\n"
        ),
        "{sif}"
    );

    // --- The report and its exports -------------------------------------------------------------
    let report = ceo.ok("GET", &format!("{att}/report?from=2026-11&to=2026-11"), None).await;
    let karim = report["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Karim").unwrap();
    assert_eq!((karim["overtime_cost"].as_str(), karim["status"].as_str()), (Some("660.42"), Some("approved")));
    assert_eq!(report["departments"][0]["department"], "Operations");
    let (status, csv) = ceo.call("GET", &format!("{att}/report?from=2026-11&to=2026-11&format=csv"), None).await;
    assert!(status.is_success() && csv.as_str().unwrap().contains("Karim") && csv.as_str().unwrap().contains("660.42"));
    let (status, xlsx) = ceo.call("GET", &format!("{att}/report?from=2026-11&to=2026-11&format=xlsx"), None).await;
    assert!(status.is_success() && xlsx.as_str().unwrap().starts_with("PK"));
    // Without payroll, an admin sees hours but no cost.
    ceo.ok(
        "PUT",
        &format!("{base}/members/{}/access", user("Sara").as_str().unwrap()),
        Some(json!({ "access": { "payroll": "none" } })),
    )
    .await;
    let report = sara.ok("GET", &format!("{att}/report?from=2026-11&to=2026-11"), None).await;
    let karim = report["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Karim").unwrap();
    assert_eq!((report["costs"].as_bool(), karim["overtime_cost"].is_null()), (Some(false), true));
    let (status, csv) = sara.call("GET", &format!("{att}/report?from=2026-11&to=2026-11&format=csv"), None).await;
    assert!(status.is_success() && !csv.as_str().unwrap().contains("Overtime cost"));
    ceo.ok(
        "PUT",
        &format!("{base}/members/{}/access", user("Sara").as_str().unwrap()),
        Some(json!({ "access": { "attendance": "none" } })),
    )
    .await;
    let (status, err) = sara.call("GET", &format!("{att}/team"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    assert_eq!(sara.ok("GET", &format!("{att}/me"), None).await["linked"], true, "her own clock stays");

    // --- Each employee sees only their own time ---------------------------------------------------
    for (method, path) in [
        ("GET", "attendance/team"),
        ("GET", "attendance/settings"),
        ("GET", "attendance/leave"),
        ("GET", "attendance/timesheets?month=2026-11"),
        ("GET", "attendance/report"),
        ("POST", "attendance/shifts"),
        ("GET", "employees"),
        ("GET", "payroll/runs"),
        ("GET", "customers"),
    ] {
        let (status, _) = noor.call(method, &format!("{base}/{path}"), Some(json!({}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    assert_eq!(
        noor.call("GET", &format!("{att}/timesheets/{e_eva}?month=2026-12"), None).await.0,
        StatusCode::FORBIDDEN
    );
    let theirs = noor.ok("GET", &format!("{att}/me?month=2026-12"), None).await;
    assert_eq!(theirs["employee"]["name"], "Noor");
    assert!(
        theirs["shifts"].as_array().unwrap().is_empty()
            && theirs["leave"].as_array().unwrap().iter().all(|l| l["kind"] == "sick")
    );
    // An accountant without a record has no clock and no one else's time.
    assert_eq!(omar.ok("GET", &format!("{att}/me"), None).await["linked"], false);
    assert_eq!(
        omar.call("POST", &format!("{att}/me/punch"), Some(json!({ "action": "in" }))).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(omar.call("GET", &format!("{att}/team"), None).await.0, StatusCode::FORBIDDEN);
}
