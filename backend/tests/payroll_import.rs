//! Importing a payroll register from another payroll system: presets, matching and creating employees,
//! the imported draft run with its postings and WPS file, replacing a draft, refusing an approved run,
//! and roles.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

fn employee(name: &str, person: &str, iban: &str) -> Value {
    json!({
        "name": name, "person_id": person, "nationality": "IN", "designation": "Engineer", "joining_date": "2025-01-01",
        "routing_code": "803320101", "iban": iban, "basic": "8000", "housing": "2000", "transport": "500", "other_allowances": "0"
    })
}

fn account(tb: &Value, code: &str) -> (String, String) {
    let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).cloned().unwrap_or_default();
    (row["debit"].as_str().unwrap_or("0").to_string(), row["credit"].as_str().unwrap_or("0").to_string())
}

#[tokio::test]
async fn payroll_register_import() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pimp-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let omar = ceo
        .ok(
            "POST",
            &format!("{base}/employees"),
            Some(employee("Omar Khan", "12345678901234", "AE070331234567890123456")),
        )
        .await;

    // --- Presets live with the payroll settings and survive saving the WPS details -------------------
    let preset = json!({ "name": "Generic register", "date_format": "DMY",
                         "columns": { "person_id": "Labour Card", "basic": "Basic Salary", "net": "Net Pay" } });
    ceo.ok("PUT", &format!("{base}/payroll/import-presets"), Some(json!({ "presets": [preset] }))).await;
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "330894", "routing_code": "203526101", "reference": "NOV" })),
    )
    .await;
    let settings = ceo.ok("GET", &format!("{base}/payroll/settings"), None).await;
    assert_eq!(settings["import_presets"][0]["columns"]["person_id"], "Labour Card", "{settings}");
    let (status, err) = ceo
        .call(
            "PUT",
            &format!("{base}/payroll/import-presets"),
            Some(json!({ "presets": [{ "name": "", "date_format": "XYZ" }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["presets.0.name"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );

    // --- Dry run: one known employee, one unknown with missing WPS details, one net that does not add up
    let import = format!("{base}/payroll/import");
    let known = json!({ "person_id": "12345678901234", "basic": "8000", "housing": "2000", "transport": "500",
                        "overtime": "450", "deductions": "200", "net": "10750", "employer_costs": "0" });
    let mut sara = json!({ "name": "Sara Ali", "person_id": "98765432109876", "iban": "1234567890123456",
                           "basic": "4000", "housing": "1000", "start": "2026-11-16", "end": "2026-11-30" });
    let wrong = json!({ "name": "Omar Khan", "basic": "1", "net": "5" });
    let dry = ceo
        .ok("POST", &import, Some(json!({ "month": "2026-11", "dry_run": true, "rows": [known, sara, wrong] })))
        .await;
    let rows = dry["rows"].as_array().unwrap();
    assert_eq!((rows[0]["match"].as_str(), rows[0]["employee_id"].clone()), (Some("person_id"), omar["id"].clone()));
    assert_eq!(rows[0]["net"], "10750.00");
    assert_eq!(rows[1]["match"], "unknown");
    assert_eq!(rows[1]["errors"]["employee.routing_code"], "required", "{dry}");
    assert_eq!(rows[2]["errors"]["net"], "net_mismatch");
    assert_eq!(rows[2]["errors"]["employee"], "duplicate", "Omar twice");
    assert_eq!(dry["problems"], 2);

    // The unknown person's WPS details complete it: offered for creation, refused unless asked to.
    sara["routing_code"] = json!("803320101");
    sara["nationality"] = json!("PH");
    sara["joining_date"] = json!("2026-11-16");
    // A half-month row is prorated: a new employee's contract pay comes separately.
    let partial = ceo
        .ok(
            "POST",
            &import,
            Some(json!({ "month": "2026-11", "dry_run": true, "rows": [known.clone(), sara.clone()] })),
        )
        .await;
    assert_eq!(partial["rows"][1]["errors"]["employee.monthly_gross"], "required", "{partial}");
    sara["monthly_gross"] = json!("10000");
    let body = json!({ "month": "2026-11", "rows": [known.clone(), sara.clone()] });
    let mut dry_body = body.clone();
    dry_body["dry_run"] = json!(true);
    assert_eq!(ceo.ok("POST", &import, Some(dry_body)).await["rows"][1]["match"], "new");
    let (status, refused) = ceo.call("POST", &import, Some(body.clone())).await;
    assert_eq!(
        (status, refused["rows"][1]["errors"]["employee"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("unknown"))
    );
    let mut go = body.clone();
    go["create_unknown"] = json!(true);
    let imported = ceo.ok("POST", &import, Some(go.clone())).await;
    assert_eq!((imported["new_employees"].as_i64(), imported["replaced"].as_bool()), (Some(1), Some(false)));
    let r = &imported["run"];
    assert_eq!((r["status"].as_str(), r["source"].as_str()), (Some("draft"), Some("imported")));
    // The register's amounts are kept as paid (no second pro-rata cut for Sara's half month).
    assert_eq!(r["totals"]["gross"], "15950.00", "{r}"); // 10500 + 450 + 5000
    assert_eq!(r["totals"]["net"], "15750.00");
    let staff = ceo.ok("GET", &format!("{base}/employees"), None).await;
    assert_eq!(staff.as_array().unwrap().len(), 2);
    let new = staff.as_array().unwrap().iter().find(|e| e["name"] == "Sara Ali").unwrap();
    assert_eq!(
        (new["basic"].as_str(), new["housing"].as_str()),
        (Some("8000.00"), Some("2000.00")),
        "the contract, in the register's proportions, not the half month: {new}"
    );

    // --- Re-importing the month replaces the draft (with employer costs this time) -------------------
    go["rows"][1]["employer_costs"] = json!("300");
    go["rows"][1]["person_id"] = json!("98765432109876");
    assert_eq!(ceo.call("POST", &import, Some(go.clone())).await.0, StatusCode::CONFLICT);
    go["dry_run"] = json!(true);
    go["expected_run"] = ceo.ok("POST", &import, Some(go.clone())).await["expected_run"].clone();
    assert_eq!(go["expected_run"]["id"], r["id"]);
    assert_eq!(go["expected_run"]["updated_at"], r["updated_at"]);
    go["dry_run"] = json!(false);
    let again = ceo.ok("POST", &import, Some(go.clone())).await;
    assert_eq!(
        (again["replaced"].as_bool(), again["new_employees"].as_i64()),
        (Some(true), Some(0)),
        "Sara is known now"
    );
    let run_id = again["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(ceo.ok("GET", &format!("{base}/payroll/runs"), None).await.as_array().unwrap().len(), 1);

    // --- Approved: the usual WPS file and ledger postings; a further import is refused ---------------
    ceo.approve_payroll(&format!("{base}/payroll/runs/{run_id}")).await;
    let sif = ceo.ok("GET", &format!("{base}/payroll/runs/{run_id}/sif"), None).await;
    let content = sif["content"].as_str().unwrap();
    assert!(
        content.contains(
            "EDR,12345678901234,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,10500.00,250.00,0"
        ),
        "{content}"
    );
    assert!(
        content.contains("EDR,98765432109876,803320101,1234567890123456,2026-11-16,2026-11-30,15,5000.00,0.00,0"),
        "{content}"
    );
    let tb = ceo
        .ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30&to=2026-11-30&basis=accrual"), None)
        .await;
    assert_eq!(account(&tb, "6300").0, "16050.00", "salaries 15950 − 200 deductions + 300 employer costs: {tb}");
    assert_eq!(account(&tb, "2200").1, "15750.00", "net pay owed");
    assert_eq!(account(&tb, "2500").1, "300.00", "employer contributions accrued");
    let (status, err) = ceo.call("POST", &import, Some(go)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("run_locked")));

    // --- Matching never guesses -------------------------------------------------------------------
    ceo.ok("POST", &format!("{base}/employees"), Some(employee("Omar Khan", "11112222333344", "9876543210987654")))
        .await;
    let check = async |b: &mut Browser, month: &str, row: Value| {
        b.ok("POST", &import, Some(json!({ "month": month, "dry_run": true, "rows": [row] }))).await["rows"][0].clone()
    };
    let pay = json!({ "basic": "8000", "housing": "2000", "transport": "500" });
    let with = |extra: Value| {
        let mut r = pay.clone();
        r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        r
    };
    let r = check(&mut ceo, "2026-12", with(json!({ "name": "Omar Khan" }))).await;
    assert_eq!(r["errors"]["employee"], "ambiguous", "two Omar Khans: {r}");
    let r =
        check(&mut ceo, "2026-12", with(json!({ "person_id": "12345678901234", "iban": "1234567890123456" }))).await;
    assert_eq!(r["errors"]["employee"], "conflicting_ids", "Omar's card, Sara's IBAN: {r}");
    let r = check(&mut ceo, "2026-12", with(json!({ "name": "Sara Ali", "person_id": "55555555555555" }))).await;
    assert!(r["match"] != "name" && r["employee_id"].is_null(), "an unknown card is not matched by name: {r}");
    let r = check(&mut ceo, "2024-06", with(json!({ "person_id": "12345678901234" }))).await;
    assert_eq!(r["errors"]["employee"], "not_active", "Omar joined in 2025: {r}");

    // --- Roles: payroll stays with owners and admins -------------------------------------------------
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("acct-{run}@falcon.ae"), "role": "accountant" })),
        )
        .await;
    let mut acct = Browser::new(&app);
    acct.register("Omar Accountant", &format!("acct-{run}@falcon.ae"), PW).await;
    acct.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (status, _) =
        acct.call("POST", &import, Some(json!({ "month": "2026-12", "dry_run": true, "rows": [known] }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = acct.call("PUT", &format!("{base}/payroll/import-presets"), Some(json!({ "presets": [] }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// An imported register books the gratuity provision a run made here would (Executive Regulation Art. 30): Lina is paid
/// 6,000 for 24 of 48 hours since 1 January 2024. November 2026 holds 6,000 / 30 x 21 x 1,065 / 365 = 12,254.79, half of
/// what 12,000 for the whole week would earn; Ravi's temporary contract of six months earns none.
#[tokio::test]
async fn an_imported_register_provides_for_part_time_and_temporary_staff() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pimp-pt-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "330894", "routing_code": "203526101" })),
    )
    .await;
    let mut lina = employee("Lina Haddad", "12345678901234", "AE070331234567890123456");
    (lina["joining_date"], lina["basic"], lina["housing"], lina["transport"]) =
        (json!("2024-01-01"), json!("6000"), json!("0"), json!("0"));
    lina["hours_per_week"] = json!("24");
    ceo.ok("POST", &format!("{base}/employees"), Some(lina)).await;
    let mut ravi = employee("Ravi Kumar", "22345678901234", "9876543210987654");
    (ravi["joining_date"], ravi["end_date"], ravi["basic"], ravi["housing"], ravi["transport"]) =
        (json!("2026-06-01"), json!("2026-11-30"), json!("5000"), json!("0"), json!("0"));
    let ravi = ceo.ok("POST", &format!("{base}/employees"), Some(ravi)).await;
    let people = format!("{base}/people/{}", ravi["id"].as_str().unwrap());
    let mut hr = ceo.ok("GET", &people, None).await;
    (hr["contract_type"], hr["contract_end"]) = (json!("temporary"), json!("2026-11-30"));
    ceo.ok("PUT", &people, Some(hr)).await;
    let rows =
        json!([{ "person_id": "12345678901234", "basic": "6000" }, { "person_id": "22345678901234", "basic": "5000" }]);
    let imported =
        ceo.ok("POST", &format!("{base}/payroll/import"), Some(json!({ "month": "2026-11", "rows": rows }))).await;
    ceo.approve_payroll(&format!("{base}/payroll/runs/{}", imported["run"]["id"].as_str().unwrap())).await;
    let tb = ceo
        .ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-11-30&to=2026-11-30&basis=accrual"), None)
        .await;
    assert_eq!(account(&tb, "2300").1, "12254.79", "{tb}");
}

/// The register paid 6,000 for a month with 15 unpaid days of 30; the contract is 12,000. Ten days of leave encashed on
/// the draft follow the contract (Executive Regulation Art. 19(1)): 12,000 × 10 / 30 = 4,000.
#[tokio::test]
async fn an_imported_line_keeps_the_contracts_wage() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pimp-wage-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let mut omar = employee("Omar Khan", "12345678901234", "AE070331234567890123456");
    (omar["joining_date"], omar["basic"], omar["housing"], omar["transport"]) =
        (json!("2024-01-01"), json!("8000"), json!("4000"), json!("0"));
    let omar = ceo.ok("POST", &format!("{base}/employees"), Some(omar)).await;
    let rows = json!([{ "person_id": "12345678901234", "basic": "4000", "housing": "2000", "leave_days": 15 }]);
    let imported =
        ceo.ok("POST", &format!("{base}/payroll/import"), Some(json!({ "month": "2026-11", "rows": rows }))).await;
    let path = format!("{base}/payroll/runs/{}", imported["run"]["id"].as_str().unwrap());
    let edit = json!({ "lines": [{ "employee_id": omar["id"], "leave_days": 15, "leave_encashment_days": "10" }] });
    let line = ceo.ok("PUT", &path, Some(edit)).await["lines"][0].clone();
    let whole = |k: &str| line[k].as_str().unwrap().split('.').next().unwrap().to_string();
    assert_eq!((whole("fixed"), whole("fixed_paid")), ("12000".into(), "6000".into()), "{line}");
    assert_eq!(line["leave_encashment"]["amount"], "4000.00");

    // The same row of someone new, though it covers the whole month, does not tell the contract: it is asked for.
    let mut hana = json!({ "name": "Hana Said", "person_id": "32345678901234", "iban": "9876543210987654",
                           "routing_code": "803320101", "nationality": "JO", "joining_date": "2024-01-01",
                           "start": "2026-10-01", "end": "2026-10-31", "basic": "4000", "housing": "2000",
                           "leave_days": 15 });
    let mut body = json!({ "month": "2026-10", "rows": [hana], "dry_run": true, "create_unknown": true });
    let import = format!("{base}/payroll/import");
    let dry = ceo.ok("POST", &import, Some(body.clone())).await;
    assert_eq!(dry["rows"][0]["errors"]["employee.monthly_gross"], "required", "{dry}");
    hana["monthly_gross"] = json!("12000");
    (body["rows"], body["dry_run"]) = (json!([hana]), json!(false));
    let run = ceo.ok("POST", &import, Some(body)).await["run"].clone();
    let id = run["lines"][0]["employee_id"].clone();
    let staff = ceo.ok("GET", &format!("{base}/employees/{}", id.as_str().unwrap()), None).await;
    assert_eq!((staff["basic"].as_str(), staff["housing"].as_str()), (Some("8000.00"), Some("4000.00")), "{staff}");
    let edit = json!({ "lines": [{ "employee_id": id, "leave_days": 15, "leave_encashment_days": "10" }] });
    let path = format!("{base}/payroll/runs/{}", run["id"].as_str().unwrap());
    let line = ceo.ok("PUT", &path, Some(edit)).await["lines"][0].clone();
    let amount = |v: &Value| v.as_str().unwrap().parse::<f64>().unwrap();
    assert_eq!((amount(&line["fixed_paid"]), amount(&line["leave_encashment"]["amount"])), (6000.0, 4000.0), "{line}");
    let next = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let line = next["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == id).unwrap();
    assert_eq!(amount(&line["fixed_paid"]), 12000.0, "{line}");
}

/// Asha left on 31 August and is hired again on 1 October under the same labour card: October's register means the new
/// record, by card, name or Emirates ID, also with the IBAN of the old one. Without a record yet, the row's joining date
/// makes her a new employee; without one she is somebody who left.
#[tokio::test]
async fn someone_hired_again_is_matched_by_the_month() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pimp-again-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
    let import = format!("{base}/payroll/import");
    let mut old = employee("Asha R", "55501", "12345678901234");
    (old["emirates_id"], old["end_date"]) = (json!("784199012345671"), json!("2026-08-31"));
    ceo.ok("POST", &format!("{base}/employees"), Some(old.clone())).await;
    let colleague = ceo.ok("POST", &format!("{base}/employees"), Some(employee("Bela", "600", "22345678901234"))).await;
    let mut check = async |month: &str, row: Value| {
        let other = json!({ "person_id": "600", "basic": "8000" });
        let body = json!({ "month": month, "rows": [row, other], "dry_run": true });
        let r = ceo.ok("POST", &import, Some(body)).await;
        assert_eq!(r["rows"][1]["employee_id"], colleague["id"], "{r}");
        (r["rows"][0]["match"].clone(), r["rows"][0]["employee_id"].clone(), r["rows"][0]["errors"].clone())
    };
    let mut row = json!({ "person_id": "55501", "name": "Asha R", "basic": "10000", "nationality": "IN",
                          "routing_code": "803320101", "iban": "98765432109876" });
    assert_eq!(check("2026-10", row.clone()).await.2, json!({ "employee": "not_active" }));
    row["joining_date"] = json!("2026-10-01");
    let (how, _, errors) = check("2026-10", row.clone()).await;
    assert_eq!((how, errors), (json!("new"), json!({})));
    let mut new = old;
    (new["joining_date"], new["end_date"], new["iban"]) = (json!("2026-10-01"), Value::Null, json!("98765432109876"));
    let new = ceo.ok("POST", &format!("{base}/employees"), Some(new)).await;
    let mut check = async |month: &str, row: Value| {
        let r = ceo.ok("POST", &import, Some(json!({ "month": month, "rows": [row], "dry_run": true }))).await;
        (r["rows"][0]["employee_id"].clone(), r["rows"][0]["errors"].clone())
    };
    for row in [
        row,
        json!({ "name": "Asha R", "basic": "10000" }),
        json!({ "emirates_id": "784-1990-1234567-1", "iban": "12345678901234", "basic": "10000" }),
    ] {
        assert_eq!(check("2026-10", row.clone()).await, (new["id"].clone(), json!({})), "{row}");
    }
    // August's register still means the record of August; Asha's card with Bela's account is nobody's.
    assert_ne!(check("2026-08", json!({ "person_id": "55501", "basic": "10000" })).await.0, new["id"]);
    let mixed = json!({ "person_id": "55501", "iban": "22345678901234", "basic": "10000" });
    assert_eq!(check("2026-10", mixed).await.1["employee"], "conflicting_ids");
}
