//! Scenario 4, HR and payroll: a Dubai facilities company hires through its careers page, keeps its people's UAE
//! documents, schedules and clocks their time (overtime, leave, corrections), approves the month's timesheet, runs
//! October and November payroll (attendance suggestions, a joiner and a leaver pro rata), pays through WPS, pays
//! a leaver's end-of-service gratuity from the bank and reconciles the statement. After each phase: the trial
//! balances balance, 2200 Salaries payable clears once paid, 2300 equals the gratuity accrued, the bank equals
//! its statement; every member sees only what their role and areas allow.

use axum::http::StatusCode;
use base64::Engine;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

fn at(day: &str, time: &str) -> String {
    format!("{day}T{time}:00+04:00")
}

/// A day's punches: in, a lunch break, out.
fn shift(date: &str, from: &str, to: &str) -> Value {
    json!([
        { "kind": "in", "at": at(date, from) },
        { "kind": "break_start", "at": at(date, "12:00") },
        { "kind": "break_end", "at": at(date, "13:00") },
        { "kind": "out", "at": at(date, to) },
    ])
}

fn pdf(text: &str) -> String {
    let body = format!("%PDF-1.7\n{text}\n");
    format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(body))
}

/// `n` days from today (UAE), so expiry counts do not depend on the day the test runs.
fn in_days(n: i64) -> String {
    (today() + time::Duration::days(n)).to_string()
}

fn line<'a>(run: &'a Value, employee: &str) -> &'a Value {
    run["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == employee).unwrap()
}

/// A bank statement in the layout Emirates NBD exports (semicolons, running balance).
fn statement(lines: &[(&str, &str, &str, Decimal, Decimal)]) -> String {
    let mut out = "Emirates NBD Account Statement\nAccount;AE070331234567890123456\n\n\
                   Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n"
        .to_string();
    for (date, text, reference, debit, balance) in lines {
        out += &format!("{date};\"{text}\";{reference};{debit:.2};;{balance:.2}\n");
    }
    out
}

/// Gratuity under Decree-Law 33/2021 Art. 51 as docs/PAYROLL.md states it: 21 days' basic wage (basic / 30) a year
/// for five years, 30 after, part-years pro rata (days / 365), unpaid leave not service (Art. 51(4)), capped at
/// 24 months' basic.
fn art51(basic: Decimal, joining: time::Date, last_day: time::Date, unpaid: i64) -> Decimal {
    let years = Decimal::from((last_day - joining).whole_days() + 1 - unpaid) / Decimal::from(365);
    let five = Decimal::from(5);
    let day_wage = basic / Decimal::from(30);
    let amount =
        day_wage * (Decimal::from(21) * years.min(five) + Decimal::from(30) * (years - five).max(Decimal::ZERO));
    amount.min(basic * Decimal::from(24)).round_dp(2)
}

#[tokio::test]
async fn hr_hire_to_leave_with_attendance_payroll_wps_and_gratuity() {
    let Some(mut co) = Co::start(
        "فاطمة الهاشمي",
        profile("Al Noor Facilities Management LLC", "النور لإدارة المرافق ذ.م.م", "100123456700003"),
    )
    .await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let now = today().to_string();
    let att = p("attendance");

    // An HR manager without pay (an admin with payroll closed), an accountant who keeps the books with the payroll
    // totals and may only look at the bank, and a technician who clocks in.
    let mut khalid = co.member("Khalid Al Mazrouei", "admin", Some(json!({ "payroll": "none" }))).await;
    let mut priya = co.member("Priya Nair", "accountant", Some(json!({ "payroll": "totals", "bank": "view" }))).await;
    let mut raj = co.member("Rajesh Kumar", "employee", None).await;
    let mut fatima = co.owner;

    // --- Setup: WPS employer details, the salary account and its opening balance -----------------------------
    fatima
        .put(
            &p("payroll/settings"),
            json!({ "employer_id": "1000000234567", "routing_code": "302620101", "reference": "ALNOOR", "payment_account": "1010" }),
        )
        .await;
    let acc = fatima
        .post(
            &p("bank/accounts"),
            json!({ "name": "Emirates NBD Current", "bank": "Emirates NBD", "iban": "AE070331234567890123456", "opening_balance": "300000" }),
        )
        .await;
    let acc = id(&acc);
    fatima
        .post(
            &p("ledger/journals"),
            json!({ "date": "2026-09-30", "memo": "Opening balance: Emirates NBD current account",
                    "lines": [{ "account": "1010", "debit": "300000" }, { "account": "3000", "credit": "300000" }] }),
        )
        .await;
    check_books(&mut fatima, &base, &now, "setup", Expect::default()).await;

    // --- Employees: pay in Payroll (owner), the HR file in People (HR manager) -------------------------------
    let employee =
        |name: &str, nat: &str, person: &str, eid: &str, joining: &str, basic: &str, housing: &str, title: &str| {
            json!({ "name": name, "nationality": nat, "person_id": person, "emirates_id": eid, "joining_date": joining,
                "designation": title, "department": "Operations", "routing_code": "302620101",
                "iban": "AE070331234567890123456", "basic": basic, "housing": housing, "transport": "500",
                "other_allowances": "0" })
        };
    let aisha = id(&fatima
        .post(
            &p("employees"),
            employee(
                "عائشة السويدي",
                "AE",
                "10000011",
                "784-1988-7654321-2",
                "2019-06-01",
                "15000",
                "4500",
                "Operations Manager",
            ),
        )
        .await);
    let rajesh = id(&fatima
        .post(
            &p("employees"),
            employee(
                "Rajesh Kumar",
                "IN",
                "12345678",
                "784-1990-1234567-1",
                "2022-03-01",
                "6000",
                "2500",
                "HVAC Technician",
            ),
        )
        .await);
    let anil = id(&fatima
        .post(
            &p("employees"),
            employee("Anil Menon", "IN", "10000022", "784-1979-2345678-3", "2020-02-01", "5000", "1500", "Electrician"),
        )
        .await);
    // The HR manager completes the files: managers, contracts, the technician's own login. Never the pay.
    let (status, err) = khalid.call("GET", &p("employees"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")), "HR sees no pay");
    for (who, extra) in [
        (
            &rajesh,
            json!({ "manager_id": aisha, "user_id": raj.id, "work_email": "rajesh@alnoor.ae", "notice_days": 30 }),
        ),
        (&anil, json!({ "manager_id": aisha, "work_email": "anil@alnoor.ae", "notice_days": 30 })),
        (&aisha, json!({ "work_email": "aisha@alnoor.ae", "notice_days": 90 })),
    ] {
        let mut hr = khalid.get(&p(&format!("people/{who}"))).await;
        assert!(hr.get("basic").is_none() && hr.get("iban").is_none(), "People shows no pay: {hr}");
        hr["contract_type"] = json!("full_time");
        hr.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        khalid.put(&p(&format!("people/{who}")), hr).await;
    }
    let chart = khalid.get(&p("people/org-chart")).await;
    let roots = chart["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1, "{chart}");
    assert_eq!((roots[0]["name"].as_str(), roots[0]["reports"].as_array().unwrap().len()), (Some("عائشة السويدي"), 2));

    // UAE documents with their expiries; the technician renews his expired Emirates ID himself.
    let docs = |e: &str| p(&format!("people/{e}/documents"));
    for (kind, number, expires) in [
        ("passport", "Z4471209", in_days(25)),
        ("residence_visa", "201/2024/7781234", in_days(400)),
        ("emirates_id", "784-1990-1234567-1", in_days(-2)),
        ("work_permit", "88112233", in_days(400)),
        ("health_insurance", "DHA-EBP-0099812", in_days(200)),
    ] {
        khalid
            .post(
                &docs(&rajesh),
                json!({ "kind": kind, "number": number, "issued_on": "2024-03-01", "expires_on": expires,
                        "file": pdf(kind), "filename": format!("{kind}.pdf") }),
            )
            .await;
    }
    khalid.post(&docs(&anil), json!({ "kind": "passport", "number": "M8812345", "expires_on": in_days(900) })).await;
    let bell = khalid.get(&p("notifications?notices=true")).await;
    assert_eq!(
        bell["hr_documents"],
        json!({ "expiring": 2, "pending": 0, "certificates": 0, "emiratisation": 0 }),
        "the passport and the expired ID"
    );
    let me = raj.get(&p("people/me")).await;
    assert_eq!((me["name"].as_str(), me["manager_name"].as_str()), (Some("Rajesh Kumar"), Some("عائشة السويدي")));
    assert!(me.get("basic").is_none() && me["documents"].as_array().unwrap().len() == 5, "{me}");
    raj.put(
        &p("people/me"),
        json!({ "phone": "+971501234567", "emergency_name": "Lakshmi Kumar", "emergency_phone": "+919845012345" }),
    )
    .await;
    let renewed = raj
        .post(
            &p("people/me/documents"),
            json!({ "kind": "emirates_id", "number": "784-1990-1234567-1", "expires_on": in_days(730), "file": pdf("new card") }),
        )
        .await;
    assert_eq!(renewed["status"], "pending");
    assert_eq!(khalid.get(&p("notifications?notices=true")).await["hr_documents"]["pending"], 1);
    khalid.post(&p(&format!("people/documents/{}/approve", id(&renewed))), json!({})).await;
    assert_eq!(
        khalid.get(&p("notifications?notices=true")).await["hr_documents"],
        json!({ "expiring": 1, "pending": 0, "certificates": 0, "emiratisation": 0 })
    );
    // The technician reaches only his own record and time; the accountant no HR, attendance or pay.
    for path in ["employees", "people", "payroll/runs", "attendance/team", "customers", "ledger/accounts"] {
        raj.fails(StatusCode::FORBIDDEN, "GET", &p(path), None).await;
    }
    for path in ["employees", "people", "payroll/runs", "payroll/gratuity", "attendance/team", "recruitment/applicants"]
    {
        priya.fails(StatusCode::FORBIDDEN, "GET", &p(path), None).await;
    }
    check_books(&mut fatima, &base, &now, "people", Expect::default()).await;

    // --- October payroll: approved, WPS file, paid ---------------------------------------------------------
    let oct = fatima.post(&p("payroll/runs"), json!({ "month": "2026-10" })).await;
    let oct_id = id(&oct);
    assert_eq!(oct["lines"].as_array().unwrap().len(), 3);
    assert_eq!(d(&oct["totals"]["net"]), dec("36000"), "20,000 + 9,000 + 7,000 fixed pay");
    fatima.b.approve_payroll(&p(&format!("payroll/runs/{oct_id}"))).await;
    let sif = fatima.get(&p(&format!("payroll/runs/{oct_id}/sif"))).await;
    let content = sif["content"].as_str().unwrap();
    assert_eq!(content.lines().filter(|l| l.starts_with("EDR,")).count(), 3, "{content}");
    assert!(content.lines().last().unwrap().ends_with(",102026,3,36000.00,AED,ALNOOR"), "{content}");
    let oct_paid = fatima.post(&p(&format!("payroll/runs/{oct_id}/paid")), json!({ "date": "2026-10-28" })).await;
    assert_eq!(oct_paid["status"], "paid");
    let t = check_books(
        &mut fatima,
        &base,
        &now,
        "October payroll paid",
        Expect { payroll_clear: true, ..Default::default() },
    )
    .await;
    let g = fatima.get(&p("payroll/gratuity?as_of=2026-10-31")).await;
    assert_eq!(
        d(&g["total_provision"]),
        -t.get("2300"),
        "2300 equals the gratuity accrued at the run's month end: {g}"
    );
    let national = g["employees"].as_array().unwrap().iter().find(|e| e["employee_id"] == aisha.as_str()).unwrap();
    assert_eq!(
        (national["national"].as_bool(), d(&national["provision"])),
        (Some(true), Decimal::ZERO),
        "pension instead"
    );

    let profile = p(&format!("people/{rajesh}"));
    let mut original = khalid.get(&profile).await;
    let mut correction = original.clone();
    original.as_object_mut().unwrap().remove("updated_at"); // put back over the correction
    correction["joining_date"] = json!("2023-02-01");
    khalid.put(&profile, correction).await;
    let after = check_books(
        &mut fatima,
        &base,
        &now,
        "HR service correction",
        Expect { payroll_clear: true, ..Default::default() },
    )
    .await;
    assert_eq!(after.get("2300"), t.get("2300"));
    khalid.put(&profile, original).await;

    // The October statement: the WPS transfer is the payment the run recorded, so the line is kept, not posted again.
    let opening = dec("300000");
    let oct_net = dec("36000");
    let csv =
        statement(&[("28/10/2026", "WPS SALARY TRANSFER OCT-2026 ALNOOR", "WPS1028", oct_net, opening - oct_net)]);
    let imported = fatima
        .post(
            &p(&format!("bank/accounts/{acc}/import")),
            json!({ "content": csv, "format": null, "filename": "oct.csv" }),
        )
        .await;
    assert_eq!(imported["imported"], 1, "{imported}");
    let lines = fatima.get(&p(&format!("bank/transactions?account_id={acc}"))).await;
    let wps_oct = lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == "WPS1028").unwrap().clone();
    priya
        .fails(
            StatusCode::FORBIDDEN,
            "POST",
            &p(&format!("bank/transactions/{}/ignore", id(&wps_oct))),
            Some(json!({ "ignored": true })),
        )
        .await;
    fatima.post(&p(&format!("bank/transactions/{}/ignore", id(&wps_oct))), json!({ "ignored": true })).await;
    check_bank(&mut fatima, &base, &acc, &now, opening - oct_net, "October statement").await;

    // --- Recruitment: a position, the careers page, an application, the pipeline, hiring -----------------------
    let job = khalid
        .post(
            &p("recruitment/jobs"),
            json!({ "title": "Facilities Technician", "department": "Operations", "location": "Dubai Investments Park",
                    "contract_type": "full_time", "description": "Chillers, AHUs and BMS. DEWA experience a plus.", "status": "open" }),
        )
        .await;
    let careers = khalid.post(&p("recruitment/careers"), json!({})).await;
    let link = careers["url"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
    let mut visitor = crate::common::Browser::new(&co.app);
    let (status, page) = visitor.call("GET", &format!("/api/careers/{link}"), None).await;
    assert_eq!((status, page["jobs"].as_array().map(Vec::len)), (StatusCode::OK, Some(1)), "{page}");
    let application = json!({ "job_id": id(&job), "name": "Mohammed Rafiq", "email": format!("m.rafiq-{}@example.pk", co.run),
                              "phone": "+971552223344", "message": "Six years on chillers in Sharjah.", "cv": pdf("Mohammed Rafiq CV"),
                              "cv_name": "rafiq-cv.pdf", "consent": true });
    let (status, res) = visitor.call("POST", &format!("/api/careers/{link}/apply"), Some(application)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{res}");
    let list = khalid.get(&p("recruitment/applicants")).await;
    let rafiq = list.as_array().unwrap().iter().find(|a| a["name"] == "Mohammed Rafiq").unwrap().clone();
    assert_eq!((rafiq["stage"].as_str(), rafiq["source"].as_str()), (Some("new"), Some("careers")));
    let a = |t: &str| p(&format!("recruitment/applicants/{}{t}", id(&rafiq)));
    for stage in ["screening", "interview", "offer"] {
        let mut edit = khalid.get(&a("")).await;
        edit["stage"] = json!(stage);
        if stage == "offer" {
            edit["rating"] = json!(4);
            edit["offer"] = json!({ "start_date": "2026-11-09", "salary": "5800", "note": "Basic 4,000, housing 1,500, transport 300" });
        }
        assert_eq!(khalid.put(&a(""), edit).await["stage"], stage);
        if stage == "interview" {
            khalid
                .post(
                    &a("/interviews"),
                    json!({ "at": "2026-10-20T10:00", "minutes": 45, "location": "DIP site office", "interviewers": [khalid.id], "notify": false }),
                )
                .await;
            khalid.post(&a("/notes"), json!({ "text": "Strong on Daikin VRF; trade test passed." })).await;
        }
    }
    let hired = khalid.post(&a("/hire"), json!({ "nationality": "PK" })).await;
    let mohammed = id(&hired["employee"]);
    assert_eq!(
        (
            hired["employee"]["joining_date"].as_str(),
            hired["employee"]["payroll_ready"].as_bool(),
            hired["applicant"]["status"].as_str()
        ),
        (Some("2026-11-09"), Some(false), Some("hired")),
        "{hired}"
    );
    for (kind, number, expires) in [("passport", "AB1234567", in_days(1500)), ("work_permit", "99001122", in_days(700))]
    {
        khalid.post(&docs(&mohammed), json!({ "kind": kind, "number": number, "expires_on": expires })).await;
    }
    check_books(&mut fatima, &base, &now, "recruitment", Expect::default()).await;

    // --- Attendance in November: a schedule, shifts, corrections, overtime, leave, the timesheet ----------------
    let hours = json!({ "start": "08:00", "end": "17:00", "break_minutes": 60 });
    khalid
        .put(
            &format!("{att}/settings"),
            json!({ "version": null,
                    "policy": { "grace_minutes": 5, "annual_leave_days": "calendar", "record_network": false,
                                "rates": { "overtime": "1.25", "night": "1.5", "rest_day": "1.5", "holiday": "1.5", "basis": "basic", "pay_rest_days": true } },
                    "schedules": [{ "name": "Site, Mon-Fri", "days": [hours, hours, hours, hours, hours, null, null] }],
                    "exceptions": [] }),
        )
        .await;
    assert_eq!(raj.get(&base).await["clocks"], true);
    // Today he clocks in and out from his phone (the server's clock).
    for (action, state) in [("in", "in"), ("break_start", "break"), ("break_end", "in"), ("out", "out")] {
        let me = raj.post(&format!("{att}/me/punch"), json!({ "action": action, "note": "DIP chiller plant" })).await;
        assert_eq!(me["state"], state, "{action}");
    }
    // November from the badge reader: every weekday but the 5th and 6th (no badge: he asks), the 23rd and 24th
    // (annual leave), with 3 hours' overtime on the 12th and 2 on the 26th.
    let weekdays = [2, 3, 4, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 25, 26, 27, 30];
    for d in weekdays {
        let date = format!("2026-11-{d:02}");
        let out = match d {
            12 => "20:00",
            26 => "19:00",
            _ => "17:00",
        };
        khalid
            .post(
                &format!("{att}/shifts"),
                json!({ "employee_id": rajesh, "date": date, "punches": shift(&date, "08:00", out), "reason": "Badge reader export" }),
            )
            .await;
    }
    for date in ["2026-11-05", "2026-11-06"] {
        raj.post(
            &format!("{att}/me/requests"),
            json!({ "date": date, "punches": shift(date, "08:00", "17:00"), "reason": "Badge left at home, site log signed" }),
        )
        .await;
    }
    raj.post(
        &format!("{att}/me/leave"),
        json!({ "kind": "annual", "from": "2026-11-23", "to": "2026-11-24", "note": "Family visit" }),
    )
    .await;
    let team = khalid.get(&format!("{att}/team")).await;
    let requests = team["requests"].as_array().unwrap().clone();
    assert_eq!(requests.len(), 2, "{team}");
    for r in &requests {
        khalid.post(&format!("{att}/shifts/{}/approve", id(r)), json!({"request_at":r["request"]["at"]})).await;
    }
    let pending = team["leave"].as_array().unwrap().clone();
    assert_eq!(pending.len(), 1, "{team}");
    khalid.post(&format!("{att}/leave/{}/approve", id(&pending[0])), json!({})).await;
    priya.fails(StatusCode::FORBIDDEN, "GET", &format!("{att}/timesheets?month=2026-11"), None).await;
    let sheet = khalid.get(&format!("{att}/timesheets/{rajesh}?month=2026-11")).await;
    let tot = &sheet["sheet"]["totals"];
    let n = |k: &str| tot[k].as_u64().unwrap_or_else(|| panic!("{k}: {tot}"));
    assert_eq!(
        [n("overtime"), n("night"), n("absent_days"), n("paid_leave_days"), n("unpaid_leave_days"), n("late")],
        [300, 0, 0, 2, 0, 0],
        "{tot}"
    );
    khalid.post(&format!("{att}/timesheets/{rajesh}/approve"), json!({ "month": "2026-11" })).await;
    assert_eq!(raj.get(&format!("{att}/me?month=2026-11")).await["sheet"]["status"], "approved");

    // --- A leaver: the last working day is 20 November; his gratuity under Art. 51 ------------------------------
    let mut hr = khalid.get(&p(&format!("people/{anil}"))).await;
    hr["end_date"] = json!("2026-11-20");
    hr["checklist"] = json!([
        { "kind": "offboarding", "title": "Resignation accepted, 30 days' notice served", "done": true },
        { "kind": "offboarding", "title": "Work permit and visa cancelled", "done": true },
        { "kind": "offboarding", "title": "Final settlement", "settlement": true },
    ]);
    khalid.put(&p(&format!("people/{anil}")), hr).await;

    // --- November payroll: the joiner's pay, attendance suggestions, approval, WPS, payment ---------------------
    let refused =
        fatima.fails(StatusCode::CONFLICT, "POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!(refused["error"], "payroll_details_missing", "the hire has no pay yet");
    let mut pay = fatima.get(&p(&format!("employees/{mohammed}"))).await;
    for (k, v) in [
        ("person_id", "10000033"),
        ("emirates_id", "784-1993-3456789-4"),
        ("routing_code", "302620101"),
        ("iban", "AE070331234567890123456"),
        ("basic", "4000"),
        ("housing", "1500"),
        ("transport", "300"),
        ("other_allowances", "0"),
    ] {
        pay[k] = json!(v);
    }
    assert_eq!(fatima.put(&p(&format!("employees/{mohammed}")), pay).await["payroll_ready"], true);
    let nov = fatima.post(&p("payroll/runs"), json!({ "month": "2026-11" })).await;
    let nov_id = id(&nov);
    assert_eq!(nov["lines"].as_array().unwrap().len(), 4);
    let (m, a_) = (line(&nov, &mohammed), line(&nov, &anil));
    assert_eq!((m["days"].as_u64(), d(&m["fixed_paid"])), (Some(22), dec("4253.33")), "5,800 × 22 / 30");
    assert_eq!((a_["days"].as_u64(), d(&a_["fixed_paid"])), (Some(20), dec("4666.67")), "7,000 × 20 / 30");
    let suggestions = nov["attendance"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1, "only the approved timesheet: {suggestions:?}");
    let s = &suggestions[0]["suggested"];
    // Art. 19(2): hourly wage 6,000 / 30 / 8 = 25, × 1.25, 5 hours.
    assert_eq!(
        (d(&s["overtime"]), s["unpaid_days"].as_u64(), d(&s["deductions"])),
        (dec("156.25"), Some(0), Decimal::ZERO),
        "{s}"
    );
    let nov = fatima.post(&p(&format!("payroll/runs/{nov_id}/attendance")), json!({ "employee_ids": [rajesh] })).await;
    let r = line(&nov, &rajesh);
    assert_eq!((d(&r["variable"]), d(&r["net"])), (dec("156.25"), dec("9156.25")));
    // The leaver took an unpaid day on 3 November; the joiner repays AED 300 of a salary advance.
    let nov = fatima
        .put(
            &p(&format!("payroll/runs/{nov_id}")),
            json!({ "lines": [{ "employee_id": anil, "leave_days": 1 }, { "employee_id": mohammed, "deductions": "300" }] }),
        )
        .await;
    assert_eq!(d(&line(&nov, &anil)["fixed_paid"]), dec("4433.33"), "7,000 × (20 − 1) / 30");
    assert_eq!(d(&line(&nov, &rajesh)["variable"]), dec("156.25"), "the attendance overtime stays");
    let nov_net = d(&nov["totals"]["net"]);
    assert_eq!(nov_net, dec("9156.25") + dec("3953.33") + dec("20000") + dec("4433.33"));
    fatima.b.approve_payroll(&p(&format!("payroll/runs/{nov_id}"))).await;
    let sif = fatima.get(&p(&format!("payroll/runs/{nov_id}/sif"))).await;
    let content = sif["content"].as_str().unwrap().to_string();
    let edr: Vec<Vec<&str>> =
        content.lines().filter(|l| l.starts_with("EDR,")).map(|l| l.split(',').collect()).collect();
    assert_eq!(edr.len(), 4, "{content}");
    let sum: Decimal = edr.iter().map(|f| dec(f[7]) + dec(f[8])).sum();
    assert_eq!(sum, nov_net, "the EDR lines add up to the run's net pay");
    assert!(
        content.contains(
            "EDR,00000012345678,302620101,AE070331234567890123456,2026-11-01,2026-11-30,30,9000.00,156.25,0\r\n"
        ),
        "{content}"
    );
    assert!(
        content.contains(
            "EDR,00000010000022,302620101,AE070331234567890123456,2026-11-01,2026-11-20,20,4433.33,0.00,1\r\n"
        ),
        "{content}"
    );
    // The deduction comes off variable pay first, then fixed: the file carries what is transferred.
    assert!(
        content.contains(
            "EDR,00000010000033,302620101,AE070331234567890123456,2026-11-09,2026-11-30,22,3953.33,0.00,0\r\n"
        ),
        "{content}"
    );
    let scr: Vec<&str> = content.lines().last().unwrap().split(',').collect();
    assert_eq!((scr[0], scr[5], scr[6], dec(scr[7]), scr[8]), ("SCR", "112026", "4", nov_net, "AED"), "{content}");
    assert!(
        sif["name"].as_str().unwrap().starts_with("1000000234567") && sif["name"].as_str().unwrap().ends_with(".SIF")
    );
    fatima.post(&p(&format!("payroll/runs/{nov_id}/paid")), json!({ "date": "2026-11-30" })).await;
    let t = check_books(
        &mut fatima,
        &base,
        &now,
        "November payroll paid",
        Expect { payroll_clear: true, ..Default::default() },
    )
    .await;
    let g = fatima.get(&p("payroll/gratuity?as_of=2026-11-30")).await;
    assert_eq!(
        d(&g["total_provision"]),
        -t.get("2300"),
        "2300 equals the gratuity accrued, the leaver's included: {g}"
    );
    // His final settlement: Art. 51 to the last working day, the unpaid day not counted as service.
    let leaving = fatima.get(&p("payroll/gratuity?as_of=2026-11-20")).await;
    let anil_g =
        leaving["employees"].as_array().unwrap().iter().find(|e| e["employee_id"] == anil.as_str()).unwrap().clone();
    let entitlement = art51(dec("5000"), time::macros::date!(2020 - 02 - 01), time::macros::date!(2026 - 11 - 20), 1);
    assert_eq!((d(&anil_g["entitlement"]), anil_g["unpaid_leave_days"].as_u64()), (entitlement, Some(1)), "{anil_g}");
    let in_2300 =
        g["employees"].as_array().unwrap().iter().find(|e| e["employee_id"] == anil.as_str()).unwrap()["provision"]
            .clone();
    assert_eq!(d(&in_2300), entitlement, "over a year of service: what 2300 holds for him is what he is owed");

    // --- Final settlement from the bank, and the November statement ---------------------------------------------
    let after_settlement = opening - oct_net - entitlement;
    let csv = statement(&[
        ("28/10/2026", "WPS SALARY TRANSFER OCT-2026 ALNOOR", "WPS1028", oct_net, opening - oct_net),
        ("26/11/2026", "FINAL SETTLEMENT EOSB ANIL MENON", "EOSB1126", entitlement, after_settlement),
        ("30/11/2026", "WPS SALARY TRANSFER NOV-2026 ALNOOR", "WPS1130", nov_net, after_settlement - nov_net),
    ]);
    let imported = fatima
        .post(
            &p(&format!("bank/accounts/{acc}/import")),
            json!({ "content": csv, "format": null, "filename": "nov.csv" }),
        )
        .await;
    assert_eq!((imported["imported"].as_u64(), imported["duplicates"].as_u64()), (Some(2), Some(1)), "{imported}");
    let lines = fatima.get(&p(&format!("bank/transactions?account_id={acc}"))).await;
    let by_ref = |r: &str| id(lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == r).unwrap());
    priya
        .fails(
            StatusCode::FORBIDDEN,
            "POST",
            &p(&format!("bank/transactions/{}/categorise", by_ref("EOSB1126"))),
            Some(json!({ "account": "2300" })),
        )
        .await;
    fatima
        .post(
            &p(&format!("bank/transactions/{}/categorise", by_ref("EOSB1126"))),
            json!({ "account": "2300", "note": "Gratuity, Art. 51" }),
        )
        .await;
    fatima.post(&p(&format!("bank/transactions/{}/ignore", by_ref("WPS1130"))), json!({ "ignored": true })).await;
    check_bank(&mut fatima, &base, &acc, &now, after_settlement - nov_net, "November statement").await;
    let t =
        check_books(&mut fatima, &base, &now, "final settlement", Expect { payroll_clear: true, ..Default::default() })
            .await;
    assert_eq!(
        d(&g["total_provision"]) - entitlement,
        -t.get("2300"),
        "the paid gratuity leaves 2300 with the others' accrual"
    );

    // --- What each member sees ------------------------------------------------------------------------------
    // The accountant with payroll totals has the owner's books; without them, no salaries.
    let owner_tb = tb(&mut fatima, &base, &now).await;
    let theirs = tb(&mut priya, &base, &now).await;
    assert_eq!(theirs.bal, owner_tb.bal, "payroll totals in the accountant's trial balance");
    assert!(owner_tb.get("6300") > Decimal::ZERO && owner_tb.get("6310") > Decimal::ZERO);
    fatima
        .put(&p(&format!("members/{}/access", priya.id)), json!({ "access": { "payroll": "none", "bank": "view" } }))
        .await;
    let hidden = tb(&mut priya, &base, &now).await;
    // No pay, provision or salary payments; the gratuity paid from the bank is a bank posting and still shows.
    assert_eq!(
        (hidden.get("6300"), hidden.get("6310"), hidden.get("2200"), hidden.get("2300")),
        (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, entitlement),
        "{:?}",
        hidden.bal
    );
    assert_eq!(hidden.get("1010"), opening - entitlement, "salary payments are payroll postings too");
    fatima
        .put(&p(&format!("members/{}/access", priya.id)), json!({ "access": { "payroll": "totals", "bank": "view" } }))
        .await;
    // Hours for HR, cost only for those who reach payroll.
    let report = fatima.get(&format!("{att}/report?from=2026-11&to=2026-11")).await;
    let row = report["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Rajesh Kumar").unwrap().clone();
    assert_eq!((d(&row["overtime_cost"]), row["status"].as_str()), (dec("156.25"), Some("approved")), "{row}");
    let report = khalid.get(&format!("{att}/report?from=2026-11&to=2026-11")).await;
    let row = report["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Rajesh Kumar").unwrap().clone();
    assert_eq!((report["costs"].as_bool(), row["overtime_cost"].is_null()), (Some(false), true));
    // Records are kept: neither the paid leaver nor the employee with attendance can be deleted.
    for who in [&anil, &rajesh] {
        fatima.fails(StatusCode::CONFLICT, "DELETE", &p(&format!("employees/{who}")), None).await;
    }
}

/// A POST with an API token instead of a browser session.
async fn bearer(app: &axum::Router, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", crate::common::random_ip())
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A statement with signed amounts (money out negative) and the running balance from `opening`.
fn statement_signed(opening: Decimal, lines: &[(&str, &str, &str, Decimal)]) -> String {
    let mut out = "Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n".to_string();
    let mut balance = opening;
    for (date, text, reference, amount) in lines {
        balance += *amount;
        let (debit, credit) = if *amount < Decimal::ZERO {
            (format!("{:.2}", -*amount), String::new())
        } else {
            (String::new(), format!("{amount:.2}"))
        };
        out += &format!("{date};\"{text}\";{reference};{debit};{credit};{balance:.2}\n");
    }
    out
}

/// Scenario 4b, the WPS bank lines (docs/BANK.md "Payroll runs and returned salaries"): the October transfer marks
/// the approved run paid from the account it left (and an undo puts the run back); November's, marked paid on
/// 30/11 from the other account, moves the payment to the line's account and date unless 30/11 is in closed books;
/// a salary the bank returns is owed again in 2200 until it is paid again. After each phase both trial balances
/// balance, 2200 is what is owed and the payroll account equals its statement.
#[tokio::test]
async fn hr_wps_lines_pay_the_runs_and_returned_salaries() {
    let Some(mut co) = Co::start(
        "Fatima Al Hashemi",
        profile("Al Noor Facilities Management LLC", "النور لإدارة المرافق ذ.م.م", "100123456700003"),
    )
    .await
    else {
        return;
    };
    let (base, app) = (co.base.clone(), co.app.clone());
    let p = |t: &str| format!("{base}/{t}");
    let now = today().to_string();
    let mut priya = co.member("Priya Nair", "accountant", Some(json!({ "payroll": "totals", "bank": "view" }))).await;
    let mut raj = co.member("Rajesh Kumar", "employee", None).await;
    let mut fatima = co.owner;
    fatima
        .put(
            &p("payroll/settings"),
            json!({ "employer_id": "1000000234567", "routing_code": "302620101", "payment_account": "1010" }),
        )
        .await;
    fatima
        .post(&p("bank/accounts"), json!({ "name": "ENBD Current", "bank": "Emirates NBD", "iban": "AE070331234567890123456", "opening_balance": "100000" }))
        .await;
    let wps = fatima
        .post(&p("bank/accounts"), json!({ "name": "ENBD Payroll", "bank": "Emirates NBD", "iban": "AE950210000000693123456", "opening_balance": "300000" }))
        .await;
    let (wps_acc, wps_code) = (id(&wps), wps["ledger_code"].as_str().unwrap().to_string());
    assert_eq!(wps_code, "1011", "the second bank account");
    let opening = dec("300000");
    fatima
        .post(&p("ledger/journals"), json!({ "date": "2026-09-30", "memo": "Opening balances",
            "lines": [{ "account": "1010", "debit": "100000" }, { "account": "1011", "debit": "300000" }, { "account": "3000", "credit": "400000" }] }))
        .await;
    let employee = |name: &str, person: &str, basic: &str, housing: &str| {
        json!({ "name": name, "nationality": "IN", "person_id": person, "joining_date": "2022-03-01", "designation": "Technician",
                "routing_code": "302620101", "iban": "AE070331234567890123456", "basic": basic, "housing": housing,
                "transport": "500", "other_allowances": "0" })
    };
    id(&fatima.post(&p("employees"), employee("Aisha Rahman", "10000011", "15000", "4500")).await);
    let rajesh = id(&fatima.post(&p("employees"), employee("Rajesh Kumar", "12345678", "6000", "2500")).await);
    let anil = id(&fatima.post(&p("employees"), employee("Anil Menon", "10000022", "5000", "1500")).await);
    let net = dec("36000");
    let import = |csv: String, name: &str| json!({ "content": csv, "format": null, "filename": name });
    let line_id =
        |lines: &Value, r: &str| id(lines["items"].as_array().unwrap().iter().find(|l| l["reference"] == r).unwrap());

    // --- October: approved, not marked paid; the WPS transfer on the payroll account pays it ---------------------
    let oct = fatima.post(&p("payroll/runs"), json!({ "month": "2026-10" })).await;
    let oct_id = id(&oct);
    assert_eq!(d(&oct["totals"]["net"]), net);
    // Rajesh's taxi claim is paid with the run, outside the WPS file: its own transfer is kept on the statement.
    let claim = id(&raj.post(&p("claims"), json!({ "title": "Site visit taxis" })).await);
    let receipt = json!({ "date": "2026-10-12", "supplier_name": "Dubai Taxi", "amount": "105", "vat_amount": "5",
                          "vat_document": "simplified", "category": "travel" });
    raj.post(&p(&format!("claims/{claim}/receipts")), receipt).await;
    let submitted = raj.post(&p(&format!("claims/{claim}/submit")), json!({})).await;
    crate::common::handed_in(&co.db, &base, &co.recovery_key, &claim, "2026-10-12").await;
    fatima.post(&p(&format!("claims/{claim}/approve")), json!({"updated_at":submitted["updated_at"]})).await;
    fatima.put(&p(&format!("claims/{claim}/payroll")), json!({ "run_id": oct_id, "employee_id": rajesh })).await;
    fatima.b.approve_payroll(&p(&format!("payroll/runs/{oct_id}"))).await;
    let claim_status =
        |c: Value| (c["status"].as_str().map(str::to_string), c["reimbursement"]["date"].as_str().map(str::to_string));
    let oct_lines = [
        ("28/10/2026", "WPS SALARY TRANSFER OCT-2026 ALNOOR", "WPS1028", -net),
        ("28/10/2026", "TRANSFER EXPENSE CLAIMS OCT", "CLM1028", dec("-105")),
        ("29/10/2026", "DEWA BILL", "DEWA1", dec("-1250")),
    ];
    fatima
        .post(&p(&format!("bank/accounts/{wps_acc}/import")), import(statement_signed(opening, &oct_lines), "oct.csv"))
        .await;
    let lines = fatima.get(&p(&format!("bank/transactions?account_id={wps_acc}"))).await;
    let (wps_oct, dewa) = (line_id(&lines, "WPS1028"), line_id(&lines, "DEWA1"));
    let claim_line = line_id(&lines, "CLM1028");
    let suggested = fatima.get(&p(&format!("bank/transactions/{wps_oct}/suggestions"))).await;
    assert_eq!(
        (suggested[0]["kind"].as_str(), suggested[0]["id"].as_str()),
        (Some("payroll_run"), Some(oct_id.as_str())),
        "{suggested}"
    );
    let pay = json!({ "links": [{ "kind": "payroll_run", "id": oct_id }] });
    priya
        .fails(StatusCode::FORBIDDEN, "POST", &p(&format!("bank/transactions/{wps_oct}/match")), Some(pay.clone()))
        .await;
    // Paying salaries is `paid`'s critical step: an API token with the write scope cannot do it through the bank.
    fatima.put(&p("ai/enabled"), json!({ "enabled": true, "consent": true })).await;
    let token = fatima.post(&p("tokens"), json!({ "name": "Books sync", "scope": "write", "expires_days": 30 })).await;
    let (status, err) =
        bearer(&app, token["token"].as_str().unwrap(), &p(&format!("bank/transactions/{wps_oct}/match")), pay.clone())
            .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")));
    let wrong = fatima
        .fails(
            StatusCode::UNPROCESSABLE_ENTITY,
            "POST",
            &p(&format!("bank/transactions/{dewa}/match")),
            Some(pay.clone()),
        )
        .await;
    assert_eq!(wrong["fields"]["links"], "allocations_must_equal_amount");
    fatima.post(&p(&format!("bank/transactions/{dewa}/categorise")), json!({ "account": "6200" })).await;
    fatima.post(&p(&format!("bank/transactions/{wps_oct}/match")), pay.clone()).await;
    let paid = fatima.get(&p(&format!("payroll/runs/{oct_id}"))).await;
    assert_eq!(
        (paid["status"].as_str(), paid["paid_on"].as_str(), paid["paid_from"].as_str()),
        (Some("paid"), Some("2026-10-28"), Some("1011"))
    );
    let after_oct = opening - net - dec("105") - dec("1250");
    let t =
        check_books(&mut fatima, &base, &now, "Only WPS matched", Expect { payroll_clear: true, ..Default::default() })
            .await;
    assert_eq!(t.get("2210"), dec("-105"));
    assert_eq!(t.get("1011"), after_oct + dec("105"));
    fatima
        .post(&p(&format!("bank/transactions/{claim_line}/match")), json!({"links":[{"kind":"claim","id":claim}]}))
        .await;
    let reimbursed = claim_status(fatima.get(&p(&format!("claims/{claim}"))).await);
    assert_eq!(reimbursed, (Some("reimbursed".into()), Some("2026-10-28".into())));
    check_books(&mut fatima, &base, &now, "October matched", Expect { payroll_clear: true, ..Default::default() })
        .await;
    check_bank(&mut fatima, &base, &wps_acc, &now, after_oct, "October payroll account").await;
    // Undone: the run is approved again and its net is owed.
    fatima.post(&p(&format!("bank/transactions/{wps_oct}/reset")), json!({})).await;
    assert_eq!(fatima.get(&p(&format!("payroll/runs/{oct_id}"))).await["status"], "approved");
    let t = check_books(&mut fatima, &base, &now, "October undone", Expect::default()).await;
    assert_eq!(t.get("2200"), -net);
    assert_eq!(
        claim_status(fatima.get(&p(&format!("claims/{claim}"))).await).0.as_deref(),
        Some("reimbursed"),
        "the separate transfer is still matched"
    );
    assert_eq!(t.get("2210"), dec("0"));
    fatima.post(&p(&format!("bank/transactions/{wps_oct}/match")), pay).await;
    check_bank(&mut fatima, &base, &wps_acc, &now, after_oct, "October matched again").await;

    // --- November: marked paid on 30/11 from the current account; the transfer left the payroll account on 01/12 ---
    let nov = fatima.post(&p("payroll/runs"), json!({ "month": "2026-11" })).await;
    let nov_id = id(&nov);
    fatima.b.approve_payroll(&p(&format!("payroll/runs/{nov_id}"))).await;
    fatima.post(&p(&format!("payroll/runs/{nov_id}/paid")), json!({ "date": "2026-11-30" })).await;
    let mut all = oct_lines.to_vec();
    all.push(("01/12/2026", "WPS SALARY TRANSFER NOV-2026 ALNOOR", "WPS1201", -net));
    fatima
        .post(&p(&format!("bank/accounts/{wps_acc}/import")), import(statement_signed(opening, &all), "nov.csv"))
        .await;
    let lines = fatima.get(&p(&format!("bank/transactions?account_id={wps_acc}"))).await;
    let wps_nov = line_id(&lines, "WPS1201");
    let pay = json!({ "links": [{ "kind": "payroll_run", "id": nov_id }] });
    fatima.put(&p("ledger/settings"), json!({ "books_closed_until": "2026-11-30" })).await;
    let locked = fatima
        .fails(StatusCode::CONFLICT, "POST", &p(&format!("bank/transactions/{wps_nov}/match")), Some(pay.clone()))
        .await;
    assert_eq!(locked["error"], "period_locked", "moving the payment changes 30/11");
    fatima
        .put(
            &p("ledger/settings"),
            json!({ "books_closed_until": null, "reason": "Payroll payment to move to its bank line" }),
        )
        .await;
    fatima.post(&p(&format!("bank/transactions/{wps_nov}/match")), pay).await;
    let moved = fatima.get(&p(&format!("payroll/runs/{nov_id}"))).await;
    assert_eq!((moved["paid_on"].as_str(), moved["paid_from"].as_str()), (Some("2026-12-01"), Some("1011")));
    let after_nov = after_oct - net;
    let t =
        check_books(&mut fatima, &base, &now, "November moved", Expect { payroll_clear: true, ..Default::default() })
            .await;
    assert_eq!(t.get("1010"), dec("100000"), "the current account paid no salaries");
    check_bank(&mut fatima, &base, &wps_acc, &now, after_nov, "November payroll account").await;

    // --- A salary returned by Anil's bank and paid again: owed in 2200 meanwhile --------------------------------
    all.push(("03/12/2026", "WPS RETURN ACCOUNT CLOSED ANIL MENON", "RET1203", dec("7000")));
    all.push(("05/12/2026", "SALARY TRANSFER ANIL MENON NEW IBAN", "SAL1205", dec("-7000")));
    all.push(("06/12/2026", "WPS RETURN REPLACEMENT ANIL MENON", "RET1206", dec("7000")));
    all.push(("06/12/2026", "SALARY TRANSFER ANIL MENON CORRECTED", "SAL1206", dec("-7000")));
    fatima
        .post(&p(&format!("bank/accounts/{wps_acc}/import")), import(statement_signed(opening, &all), "dec.csv"))
        .await;
    let lines = fatima.get(&p(&format!("bank/transactions?account_id={wps_acc}"))).await;
    let (back, again) = (line_id(&lines, "RET1203"), line_id(&lines, "SAL1205"));
    let suggested = fatima.get(&p(&format!("bank/transactions/{back}/suggestions"))).await;
    let pick = suggested.as_array().unwrap().iter().find(|c| c["kind"] == "payroll_return").unwrap().clone();
    assert_eq!((pick["id"].as_str(), pick["employee_id"].as_str()), (Some(nov_id.as_str()), Some(anil.as_str())));
    let returned = json!({ "links": [{ "kind": "payroll_return", "id": nov_id, "employee_id": anil }] });
    priya
        .fails(StatusCode::FORBIDDEN, "POST", &p(&format!("bank/transactions/{back}/match")), Some(returned.clone()))
        .await;
    fatima.post(&p(&format!("bank/transactions/{back}/match")), returned.clone()).await;
    let t = check_books(&mut fatima, &base, &now, "salary returned", Expect::default()).await;
    assert_eq!(t.get("2200"), dec("-7000"), "Anil is owed his November salary again");
    fatima.post(&p(&format!("bank/transactions/{again}/match")), returned.clone()).await;
    let t = check_books(
        &mut fatima,
        &base,
        &now,
        "returned salary paid again",
        Expect { payroll_clear: true, ..Default::default() },
    )
    .await;
    assert_eq!(t.get("2200"), Decimal::ZERO);
    fatima.fails(StatusCode::CONFLICT, "POST", &p(&format!("bank/transactions/{back}/reset")), Some(json!({}))).await;
    // A replacement can itself come back. Undoing either earlier leg alone would be invalid.
    let (bounced, final_pay) = (line_id(&lines, "RET1206"), line_id(&lines, "SAL1206"));
    let suggested = fatima.get(&p(&format!("bank/transactions/{bounced}/suggestions"))).await;
    fatima.post(&p(&format!("bank/transactions/{bounced}/match")), returned.clone()).await;
    assert!(
        suggested
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "payroll_return" && c["id"] == nov_id && c["employee_id"] == anil)
    );
    let t = check_books(&mut fatima, &base, &now, "replacement returned", Expect::default()).await;
    assert_eq!(t.get("2200"), dec("-7000"));
    for prior in [&back, &again] {
        fatima
            .fails(StatusCode::CONFLICT, "POST", &p(&format!("bank/transactions/{prior}/reset")), Some(json!({})))
            .await;
    }
    fatima.post(&p(&format!("bank/transactions/{final_pay}/match")), returned).await;
    let t =
        check_books(&mut fatima, &base, &now, "replacement paid", Expect { payroll_clear: true, ..Default::default() })
            .await;
    assert_eq!(t.get("2200"), Decimal::ZERO);
    check_bank(&mut fatima, &base, &wps_acc, &now, after_nov, "December payroll account").await;

    // A run the WPS line paid stays paid while a salary of it is returned: that return is undone first.
    all.push(("07/12/2026", "WPS RETURN OCT ANIL MENON", "RET1207", dec("7000")));
    fatima
        .post(&p(&format!("bank/accounts/{wps_acc}/import")), import(statement_signed(opening, &all), "dec2.csv"))
        .await;
    let back_oct = line_id(&fatima.get(&p(&format!("bank/transactions?account_id={wps_acc}"))).await, "RET1207");
    let oct_return = json!({ "links": [{ "kind": "payroll_return", "id": oct_id, "employee_id": anil }] });
    fatima.post(&p(&format!("bank/transactions/{back_oct}/match")), oct_return).await;
    let refused = fatima
        .fails(StatusCode::CONFLICT, "POST", &p(&format!("bank/transactions/{wps_oct}/reset")), Some(json!({})))
        .await;
    assert_eq!(refused["error"], "salary_returned");
    fatima.post(&p(&format!("bank/transactions/{back_oct}/reset")), json!({})).await;
    fatima.post(&p(&format!("bank/transactions/{wps_oct}/reset")), json!({})).await;
    assert_eq!(fatima.get(&p(&format!("payroll/runs/{oct_id}"))).await["status"], "approved");
    check_books(&mut fatima, &base, &now, "October unpaid again", Expect::default()).await;
    // The accountant with payroll totals sees the same books.
    assert_eq!(tb(&mut priya, &base, &now).await.bal, tb(&mut fatima, &base, &now).await.bal);
}

#[tokio::test]
async fn annual_provision_uses_service_only_through_the_pay_date() {
    let Some(co) = Co::start("Fatima", profile("Al Noor LLC", "النور", "100123456700003")).await else { return };
    let (base, mut u) = (co.base, co.owner);
    let p = |t: &str| format!("{base}/{t}");
    u.put(&p("payroll/settings"), json!({"employer_id":"330894","routing_code":"203526101"})).await;
    let employee = u
        .post(
            &p("employees"),
            json!({"name":"Arun","person_id":"303","nationality":"IN",
        "joining_date":"2025-01-01","routing_code":"803320101","iban":"AE070331234567890123456","basic":"9000"}),
        )
        .await;
    let staff = id(&employee);
    let hours = json!({"start":"08:00","end":"17:00","break_minutes":60});
    u.put(
        &p("attendance/settings"),
        json!({"version":null,"policy":{"annual_leave_days":"calendar"},"exceptions":[],
        "schedules":[{"name":"Office","days":[hours,hours,hours,hours,hours,null,null]}]}),
    )
    .await;
    u.post(&p("attendance/leave"), json!({"employee_id":staff,"kind":"unpaid","from":"2026-01-01","to":"2026-01-01"}))
        .await;
    let sheet = p(&format!("attendance/timesheets/{staff}"));
    let balance = u.get(&format!("{sheet}?month=2025-12")).await;
    assert_eq!(d(&balance["balances"]["annual"]["accrued"]), dec("30"));
    u.post(&format!("{sheet}/approve"), json!({"month":"2026-01"})).await;
    let jan_run = u.post(&p("payroll/runs"), json!({"month":"2026-01"})).await;
    let jan = p(&format!("payroll/runs/{}", id(&jan_run)));
    u.put(&jan, json!({"lines":[{"employee_id":staff,"leave_encashment_days":"1"}]})).await;
    u.b.approve_payroll(&jan).await;
    let dec_run = u.post(&p("payroll/runs"), json!({"month":"2025-12"})).await;
    let run = u.b.approve_payroll(&p(&format!("payroll/runs/{}", id(&dec_run)))).await;
    assert_eq!(d(&run["lines"][0]["provision"]["leave_days"]), dec("30"));
    let t = check_books(&mut u, &base, "2025-12-31", "Annual leave provision", Expect::default()).await;
    assert_eq!(t.get("2330"), dec("-9000"));
}

#[tokio::test]
async fn imported_scheme_costs_preserve_only_pre_enrolment_gratuity() {
    let Some(co) = Co::start(
        "Fatima Al Hashemi",
        profile("Al Noor Facilities Management LLC", "النور لإدارة المرافق ذ.م.م", "100123456700003"),
    )
    .await
    else {
        return;
    };
    let (base, mut u) = (co.base, co.owner);
    let p = |t: &str| format!("{base}/{t}");
    u.put(&p("payroll/settings"), json!({ "employer_id":"330894", "routing_code":"203526101" })).await;
    for (number, country) in [("611", "IN"), ("612", "SA")] {
        let mut emp = json!({
            "name":format!("Member {number}"), "nationality":country, "person_id":number,
            "joining_date":"2025-01-01", "routing_code":"803320101","iban":"AE070331234567890123456","basic":"10000"
        });
        if country == "IN" {
            emp["eos"] = json!({"scheme":"savings","from":"2026-01-01","basic":"9000"});
        } else {
            emp["pension"] = json!({"scheme":"gcc","country":"SA","registered_on":"2025-01-01","employee_rate":"9","employer_rate":"15"});
        }
        u.post(&p("employees"), emp).await;
    }
    let register = u
        .post(
            &p("payroll/import"),
            json!({"month":"2026-04","rows":[
                {"person_id":"611","basic":"10000","employer_costs":"583"},
                {"person_id":"612","basic":"10000","deductions":"900","employer_costs":"1500"}
            ]}),
        )
        .await;
    u.b.approve_payroll(&p(&format!("payroll/runs/{}", id(&register["run"])))).await;
    // The provider includes contributions. Only 2025 is still due, at the pre-scheme wage.
    let g = u.get(&p("payroll/gratuity?as_of=2026-04-30")).await;
    assert_eq!(d(&g["total_entitlement"]), dec("6300"));
    assert_eq!(d(&g["total_provision"]), dec("6300"));
    let t = check_books(&mut u, &base, "2026-04-30", "Imported contributions", Expect::default()).await;
    assert_eq!(t.get("2300"), dec("-6300"));
    assert_eq!(t.get("2500"), dec("-2083"));
    for account in ["2310", "2320"] {
        assert_eq!(t.get(account), Decimal::ZERO);
    }
}

#[tokio::test]
async fn final_salary_carries_its_share_of_the_months_pension() {
    let Some(co) = Co::start(
        "Fatima Al Hashemi",
        profile("Al Noor Facilities Management LLC", "النور لإدارة المرافق ذ.م.م", "100123456700003"),
    )
    .await
    else {
        return;
    };
    let (base, mut u) = (co.base, co.owner);
    let p = |t: &str| format!("{base}/{t}");
    u.put(&p("payroll/settings"), json!({ "employer_id": "330894", "routing_code": "203526101" })).await;
    for (number, days) in [("401", 30), ("402", 11)] {
        let employee = u
            .post(
                &p("employees"),
                json!({
                    "name": format!("Mariam {number}"), "nationality": "AE", "person_id": number,
                    "joining_date": "2024-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
                    "basic": "10000", "pension": { "scheme": "gpssa", "registered_on": "2024-01-01" }
                }),
            )
            .await;
        let s = u
            .post(
                &p("payroll/settlements"),
                json!({
                    "employee_id": id(&employee), "last_day": "2026-04-30", "reason": "resignation",
                    "salary_days": days, "leave_days": "0"
                }),
            )
            .await;
        if days == 30 {
            let t = &s["totals"];
            assert_eq!(d(&t["net"]), dec("8900"));
            assert_eq!((d(&t["pension_employee"]), d(&t["pension_employer"])), (dec("1100"), dec("1250")));
        }
        let run = p(&format!("payroll/runs/{}", id(&s)));
        u.b.approve_payroll(&run).await;
        u.post(&format!("{run}/paid"), json!({ "date": "2026-04-30" })).await;
    }
    let april = u.post(&p("payroll/runs"), json!({ "month": "2026-04" })).await;
    assert_eq!(april["lines"].as_array().unwrap().len(), 1);
    let run = p(&format!("payroll/runs/{}", id(&april)));
    u.b.approve_payroll(&run).await;
    u.post(&format!("{run}/paid"), json!({ "date": "2026-04-30" })).await;
    let t =
        check_books(&mut u, &base, "2026-04-30", "April", Expect { payroll_clear: true, ..Default::default() }).await;
    assert_eq!((t.get("2310"), t.get("6305")), (dec("-4700"), dec("2500")));
    assert_eq!(t.get("1010"), dec("-17800"));

    // Salary earned through mid-month is paid at month end, after the final provisions are released.
    let leaving = u
        .post(
            &p("employees"),
            json!({
                "name":"Manoj", "person_id":"403", "nationality":"IN", "joining_date":"2025-01-01",
                "end_date":"2026-05-15", "basic":"9000", "iban":"AE070331234567890123456","routing_code":"803320101"
            }),
        )
        .await;
    let may = u.post(&p("payroll/runs"), json!({"month":"2026-05"})).await;
    u.b.approve_payroll(&p(&format!("payroll/runs/{}", id(&may)))).await;
    let s = u
        .post(
            &p("payroll/settlements"),
            json!({"employee_id":id(&leaving),"last_day":"2026-05-15",
        "reason":"resignation","leave_days":"0"}),
        )
        .await;
    u.b.approve_payroll(&p(&format!("payroll/runs/{}", id(&s)))).await;
    for day in ["2026-05-15", "2026-05-31"] {
        let t = check_books(&mut u, &base, day, "Released gratuity", Expect::default()).await;
        assert_eq!(t.get("2300"), dec("0"));
        assert_eq!(t.get("6310"), d(&s["settlement"]["gratuity"]));
    }
}
