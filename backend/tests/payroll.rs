//! Payroll end to end: WPS settings, employees, runs, SIF export, gratuity, permissions, rotation; pensions, loans,
//! final settlements, experience certificates and the WPS payday reminders.
mod common;

use axum::http::StatusCode;
use common::{Browser, decode_mail, fake_smtp, test_config, verify_email};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

async fn company(b: &mut Browser) -> String {
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    format!("/api/companies/{cid}")
}

fn employee(name: &str, person: &str, joining: &str, basic: u32) -> Value {
    json!({
        "name": name, "person_id": person, "nationality": "IN", "designation": "Engineer", "joining_date": joining,
        "routing_code": "803320101", "iban": "AE070331234567890123456",
        "basic": basic.to_string(), "housing": "2000", "transport": "500", "other_allowances": "0"
    })
}

/// Invites a member with this role; returns their browser and user id.
async fn join(app: &axum::Router, ceo: &mut Browser, base: &str, email: &str, role: &str) -> (Browser, String) {
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register(role, email, "correct horse battery staple").await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await["members"].clone();
    let me = members.as_array().unwrap().iter().find(|m| m["email"] == email).unwrap();
    (b, me["user_id"].as_str().unwrap().to_string())
}

/// `join` on a server that sends mail: the invitee confirms their email first.
async fn join_mailed(
    app: &axum::Router,
    ceo: &mut Browser,
    base: &str,
    inbox: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    email: &str,
    role: &str,
) -> (Browser, String) {
    let invite = ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": role }))).await;
    let mut b = Browser::new(app);
    b.register(role, email, "correct horse battery staple").await;
    verify_email(&mut b, inbox, email).await;
    b.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let members = ceo.ok("GET", &format!("{base}/members"), None).await["members"].clone();
    let me = members.as_array().unwrap().iter().find(|m| m["email"] == email).unwrap();
    (b, me["user_id"].as_str().unwrap().to_string())
}

/// The 2026 profit and loss, the balance sheet at its end, the 2026 Corporate Tax figures and the FAF warnings
/// for November and December, as this member sees them.
async fn books(b: &mut Browser, base: &str) -> [Value; 4] {
    [
        b.ok("GET", &format!("{base}/ledger/reports/profit-and-loss?from=2026-01-01&to=2026-12-31"), None).await,
        b.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of=2026-12-31"), None).await,
        b.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await["ct"].clone(),
        b.ok("GET", &format!("{base}/faf/check?from=2026-11-01&to=2026-12-31"), None).await["warnings"].clone(),
    ]
}

fn salaries(pl: &Value) -> Decimal {
    let line = pl["lines"].as_array().unwrap().iter().find(|l| l["code"] == "6300");
    line.map_or(Decimal::ZERO, |l| l["amount"].as_str().unwrap().parse().unwrap())
}

#[tokio::test]
async fn payroll_wps_and_gratuity() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = "correct horse battery staple";
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@payroll.ae"), pw).await;
    let base = company(&mut ceo).await;

    // An accountant never sees employees or pay.
    let (mut acc, acc_id) = join(&app, &mut ceo, &base, &format!("acc-{run}@payroll.ae"), "accountant").await;
    for path in ["employees", "payroll/runs", "payroll/settings", "payroll/gratuity"] {
        assert_eq!(acc.call("GET", &format!("{base}/{path}"), None).await.0, StatusCode::FORBIDDEN, "{path}");
    }

    // Validation.
    let (status, err) = ceo
        .call("PUT", &format!("{base}/payroll/settings"), Some(json!({ "employer_id": "ABC", "routing_code": "12" })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    let mut bad = employee("Bad", "123", "2026-01-01", 5000);
    bad["iban"] = json!("AE070331234567890123450");
    assert_eq!(ceo.call("POST", &format!("{base}/employees"), Some(bad)).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    let ravi = ceo
        .ok("POST", &format!("{base}/employees"), Some(employee("Ravi Kumar", "12345678", "2023-01-01", 6000)))
        .await;
    let lena = ceo
        .ok("POST", &format!("{base}/employees"), Some(employee("Lena Haddad", "10000000000001", "2026-11-16", 9000)))
        .await;
    let mut leaver = employee("Old Timer", "222", "2020-01-01", 5000);
    leaver["end_date"] = json!("2026-10-31");
    ceo.ok("POST", &format!("{base}/employees"), Some(leaver)).await;

    // A run includes everyone employed in the month, pro rata for joiners.
    let r = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let rid = r["id"].as_str().unwrap().to_string();
    assert_eq!(r["lines"].as_array().unwrap().len(), 2, "the leaver is not paid in November");
    let lena_line = r["lines"].as_array().unwrap().iter().find(|l| l["name"] == "Lena Haddad").unwrap();
    assert_eq!((lena_line["days"].as_u64(), lena_line["fixed_paid"].as_str()), (Some(15), Some("5750.00")));
    assert_eq!(
        ceo.call("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-11" }))).await.0,
        StatusCode::CONFLICT
    );

    let edited = ceo
        .ok(
            "PUT",
            &format!("{base}/payroll/runs/{rid}"),
            Some(json!({ "lines": [{ "employee_id": ravi["id"], "variable": "500", "deductions": "100", "leave_days": 1 }] })),
        )
        .await;
    // Ravi: 8,500 fixed × 29/30 = 8,216.67 + 500 − 100 = 8,616.67; Lena 5,750.
    assert_eq!(edited["totals"]["net"], "14366.67");
    let (status, _) = ceo
        .call(
            "PUT",
            &format!("{base}/payroll/runs/{rid}"),
            Some(json!({ "lines": [{ "employee_id": lena["id"], "deductions": "99999" }] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "deductions cannot exceed pay");

    assert_eq!(
        ceo.call("GET", &format!("{base}/payroll/runs/{rid}/sif"), None).await.0,
        StatusCode::CONFLICT,
        "drafts have no SIF"
    );
    ceo.approve_payroll(&format!("{base}/payroll/runs/{rid}")).await;
    assert_eq!(
        ceo.call("GET", &format!("{base}/payroll/runs/{rid}/sif"), None).await.0,
        StatusCode::CONFLICT,
        "settings needed"
    );
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "330894", "routing_code": "203526101", "reference": "NOV" })),
    )
    .await;
    let sif = ceo.ok("GET", &format!("{base}/payroll/runs/{rid}/sif"), None).await;
    assert!(
        sif["name"].as_str().unwrap().starts_with("0000000330894") && sif["name"].as_str().unwrap().ends_with(".SIF")
    );
    // Kept as it left, in Tax archive → Bank files, linked to the run.
    let kept = ceo.ok("GET", &format!("{base}/files?link=payroll_run:{rid}"), None).await;
    assert_eq!(
        (kept[0]["name"].as_str(), kept[0]["folder"].as_str()),
        (sif["name"].as_str(), Some("Tax archive / Bank files / Payroll")),
        "{kept}"
    );
    let sif = sif["content"].as_str().unwrap();
    let lines: Vec<&str> = sif.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(
        lines.contains(
            &"EDR,00000012345678,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,8216.67,400.00,1"
        ),
        "{sif}"
    );
    assert!(
        lines.contains(&"EDR,10000000000001,803320101,AE070331234567890123456,2026-11-16,2026-11-30,15,5750.00,0.00,0"),
        "{sif}"
    );
    assert!(
        lines[2].starts_with("SCR,0000000330894,203526101,") && lines[2].ends_with(",112026,2,14366.67,AED,NOV"),
        "{sif}"
    );
    assert_eq!(
        ceo.call("PUT", &format!("{base}/payroll/runs/{rid}"), Some(json!({ "lines": [] }))).await.0,
        StatusCode::CONFLICT,
        "approved runs are locked"
    );
    let paid = ceo.ok("POST", &format!("{base}/payroll/runs/{rid}/paid"), Some(json!({ "date": "2026-11-28" }))).await;
    assert_eq!(paid["status"], "paid");
    let rid_str = ravi["id"].as_str().unwrap();
    assert_eq!(
        ceo.call("DELETE", &format!("{base}/employees/{rid_str}"), None).await.0,
        StatusCode::CONFLICT,
        "people with payroll history are kept"
    );

    // Gratuity at 31 Dec 2026: Ravi has 1,461 days of service minus 1 unpaid day = exactly 4 years.
    let g = ceo.ok("GET", &format!("{base}/payroll/gratuity?as_of=2026-12-31"), None).await;
    let ravi_g = g["employees"].as_array().unwrap().iter().find(|e| e["name"] == "Ravi Kumar").unwrap().clone();
    assert_eq!(ravi_g["unpaid_leave_days"], 1);
    // 4 years × 21 days × 6,000 / 30.
    assert_eq!(ravi_g["entitlement"], "16800.00");
    let lena_g = g["employees"].as_array().unwrap().iter().find(|e| e["name"] == "Lena Haddad").unwrap().clone();
    assert_eq!(lena_g["entitlement"], "0.00", "no gratuity before one year");
    // Someone not on payroll (a partner) earns none, whatever pay was typed for them, and is not listed without
    // provisions from before.
    let partner = json!({ "name": "Khalid Partner", "nationality": "LB", "joining_date": "2020-01-01",
                          "off_payroll": true, "basic": "20000" });
    let partner = ceo.ok("POST", &format!("{base}/employees"), Some(partner)).await;
    let with = ceo.ok("GET", &format!("{base}/payroll/gratuity?as_of=2026-12-31"), None).await;
    assert_eq!(with["total_entitlement"], g["total_entitlement"], "{with}");
    assert!(with["employees"].as_array().unwrap().iter().all(|e| e["name"] != "Khalid Partner"), "{with}");
    let gone = ceo.call("DELETE", &format!("{base}/employees/{}", partner["id"].as_str().unwrap()), None).await.0;
    assert!(gone.is_success(), "{gone}");

    // December pay, paid in January: a cost of December on the accrual basis, of January on the cash
    // basis; the gratuity provision is accrual only.
    let dec = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let dec_id = dec["id"].as_str().unwrap();
    assert_eq!(dec["totals"]["net"], "20000.00", "8,500 + 11,500 for full months");
    ceo.approve_payroll(&format!("{base}/payroll/runs/{dec_id}")).await;
    ceo.ok("POST", &format!("{base}/payroll/runs/{dec_id}/paid"), Some(json!({ "date": "2027-01-05" }))).await;
    let mut costs = async |from: &str, to: &str, basis: &str| {
        let q = format!("{base}/ledger/reports/profit-and-loss?from={from}&to={to}&basis={basis}");
        let pl = ceo.ok("GET", &q, None).await;
        let amount = |code: &str| {
            let line = pl["lines"].as_array().unwrap().iter().find(|l| l["code"] == code);
            line.map_or(Decimal::ZERO, |l| l["amount"].as_str().unwrap().parse().unwrap())
        };
        (amount("6300"), amount("6310"))
    };
    let (dec_accrual, gratuity) = costs("2026-12-01", "2026-12-31", "accrual").await;
    assert!(dec_accrual == Decimal::from(20000) && gratuity > Decimal::ZERO, "{dec_accrual} {gratuity}");
    assert_eq!(costs("2026-12-01", "2026-12-31", "cash").await, (Decimal::ZERO, Decimal::ZERO));
    assert_eq!(costs("2027-01-01", "2027-01-31", "cash").await, (Decimal::from(20000), Decimal::ZERO));
    assert_eq!(costs("2027-01-01", "2027-01-31", "accrual").await, (Decimal::ZERO, Decimal::ZERO));
    assert_eq!(costs("2026-01-01", "2026-12-31", "cash").await, ("14366.67".parse().unwrap(), Decimal::ZERO));

    // Payroll totals reach an accountant's books only when an owner or admin grants them: without the grant
    // no salaries and the FAF warns; with it the statements and Corporate Tax equal the owner's while
    // employees, runs and payroll reports stay closed; revoking applies to the next request.
    let settings = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(settings)).await;
    let owner = books(&mut ceo, &base).await;
    assert!(salaries(&owner[0]) > Decimal::ZERO && !owner[3].to_string().contains("payroll_not_included"));
    let hidden = books(&mut acc, &base).await;
    assert_eq!(salaries(&hidden[0]), Decimal::ZERO);
    assert_ne!((&hidden[1], &hidden[2]), (&owner[1], &owner[2]), "no gratuity provision or salary cost");
    assert!(hidden[3].as_array().unwrap().contains(&json!("payroll_not_included")), "{}", hidden[3]);
    let grant =
        |id: &str, level: &str| (format!("{base}/members/{id}/access"), json!({ "access": { "payroll": level } }));
    let (path, body) = grant(&acc_id, "totals");
    assert_eq!(ceo.ok("PUT", &path, Some(body)).await["access"], json!({ "payroll": "totals" }));
    assert_eq!(books(&mut acc, &base).await, owner);
    for path in ["employees", "payroll/runs", &format!("payroll/runs/{rid}"), &format!("payroll/runs/{rid}/sif")] {
        assert_eq!(acc.call("GET", &format!("{base}/{path}"), None).await.0, StatusCode::FORBIDDEN, "{path}");
    }
    let by_employee = json!({ "name": "Wages", "source": "payroll", "columns": ["employee", "net"] });
    let preview = acc.call("POST", &format!("{base}/custom-reports/preview"), Some(by_employee)).await;
    assert_eq!(preview.0, StatusCode::FORBIDDEN, "{}", preview.1);
    let (path, body) = grant(&acc_id, "none");
    assert_eq!(ceo.ok("PUT", &path, Some(body)).await["access"], json!({}));
    assert_eq!(books(&mut acc, &base).await, hidden);

    // An admin whose payroll pages are closed keeps the totals: the returns they approve must be complete.
    let (mut sara, sara_id) = join(&app, &mut ceo, &base, &format!("admin-{run}@payroll.ae"), "admin").await;
    let (path, body) = grant(&sara_id, "none");
    ceo.ok("PUT", &path, Some(body)).await;
    assert_eq!(sara.call("GET", &format!("{base}/employees"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(books(&mut sara, &base).await, owner);

    // Key rotation keeps payroll readable.
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/payroll/runs/{rid}"), None).await["totals"]["net"], "14366.67");
    assert_eq!(ceo.ok("GET", &format!("{base}/payroll/settings"), None).await["employer_id"], "330894");
    assert_eq!(ceo.ok("GET", &format!("{base}/employees"), None).await.as_array().unwrap().len(), 3);
}

/// Races and history: a run approved while it is being deleted stays, an approval that read a run before
/// another save landed is refused, settings and import presets saved together both stay, and a paid run
/// keeps the account it was paid from. A bad SIF reference cannot add lines to the file.
#[tokio::test]
async fn payroll_runs_and_settings_survive_concurrent_changes() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("race-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let cid = base.rsplit('/').next().unwrap().to_string();
    let db = &db;
    ceo.ok("POST", &format!("{base}/employees"), Some(employee("Ravi Kumar", "12345678", "2023-01-01", 6000))).await;

    // The SCR record is one line: no line breaks in the reference.
    let wps = json!({ "employer_id": "330894", "routing_code": "203526101", "reference": "NOV\r\nEDR" });
    let (status, err) = ceo.call("PUT", &format!("{base}/payroll/settings"), Some(wps)).await;
    assert_eq!((status, err["fields"]["reference"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    // WPS details and import presets saved at the same time: neither overwrites the other.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM companies WHERE id = $1::uuid FOR NO KEY UPDATE")
        .bind(&cid)
        .execute(&mut *tx)
        .await
        .unwrap();
    let (mut a, mut b) = (ceo.clone(), ceo.clone());
    let wps = json!({ "employer_id": "330895", "routing_code": "203526101" });
    let presets =
        json!({ "presets": [{ "name": "Old system", "columns": { "basic": "Basic" }, "date_format": "DMY" }] });
    let (settings_url, presets_url) = (format!("{base}/payroll/settings"), format!("{base}/payroll/import-presets"));
    let (settings, saved, _) =
        tokio::join!(a.call("PUT", &settings_url, Some(wps)), b.call("PUT", &presets_url, Some(presets)), async move {
            common::wait_blocked(db, 2, "payroll_enc").await;
            tx.commit().await.unwrap();
        });
    assert_eq!((settings.0, saved.0), (StatusCode::OK, StatusCode::OK));
    let s = ceo.ok("GET", &format!("{base}/payroll/settings"), None).await;
    assert_eq!(
        (s["employer_id"].as_str(), s["import_presets"].as_array().map(Vec::len)),
        (Some("330895"), Some(1)),
        "{s}"
    );

    // A payment keeps the account it was made from when the payroll account changes later.
    let oct = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-10" }))).await;
    let oct = oct["id"].as_str().unwrap();
    ceo.approve_payroll(&format!("{base}/payroll/runs/{oct}")).await;
    ceo.ok("POST", &format!("{base}/payroll/runs/{oct}/paid"), Some(json!({ "date": "2026-10-28" }))).await;
    let wps = json!({ "employer_id": "330894", "routing_code": "203526101", "payment_account": "1000" });
    ceo.ok("PUT", &format!("{base}/payroll/settings"), Some(wps)).await;
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-10-31"), None).await;
    let bal = |code: &str| {
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
        row.map_or(Decimal::ZERO, |r| {
            r["debit"].as_str().unwrap().parse::<Decimal>().unwrap()
                - r["credit"].as_str().unwrap().parse::<Decimal>().unwrap()
        })
    };
    assert_eq!((bal("1010"), bal("1000")), (Decimal::from(-8500), Decimal::ZERO), "{tb}");

    // A draft approved while a delete is under way is not deleted.
    let nov = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let nov = nov["id"].as_str().unwrap().to_string();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("UPDATE payroll_runs SET status = 'approved' WHERE id = $1::uuid")
        .bind(&nov)
        .execute(&mut *tx)
        .await
        .unwrap();
    let (mut tab, url) = (ceo.clone(), format!("{base}/payroll/runs/{nov}"));
    let (deleted, _) = tokio::join!(tab.call("DELETE", &url, None), async move {
        common::wait_blocked(db, 1, "DELETE FROM payroll_runs").await;
        tx.commit().await.unwrap();
    });
    assert_eq!((deleted.0, deleted.1["error"].as_str()), (StatusCode::CONFLICT, Some("run_changed")));
    assert_eq!(ceo.ok("GET", &format!("{base}/payroll/runs/{nov}"), None).await["status"], "approved");

    // An approval that read the draft before another save landed would book the old figures: refused.
    let dec = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let reviewed = json!({ "updated_at": dec["updated_at"] });
    let dec = dec["id"].as_str().unwrap().to_string();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("UPDATE payroll_runs SET updated_at = now() WHERE id = $1::uuid")
        .bind(&dec)
        .execute(&mut *tx)
        .await
        .unwrap();
    let (mut tab, url) = (ceo.clone(), format!("{base}/payroll/runs/{dec}/approve"));
    let (approved, _) = tokio::join!(tab.call("POST", &url, Some(reviewed)), async move {
        // Approval now locks this month's runs before checking salary coverage.
        common::wait_blocked(db, 1, "FROM payroll_runs WHERE company_id = $1 AND month = $2 ORDER BY id FOR UPDATE")
            .await;
        tx.commit().await.unwrap();
    });
    assert_eq!((approved.0, approved.1["error"].as_str()), (StatusCode::CONFLICT, Some("run_changed")));
    assert_eq!(ceo.approve_payroll(&format!("{base}/payroll/runs/{dec}")).await["status"], "approved");
}

/// An employee with this nationality, pay and (optionally) pension insurance.
fn person(
    name: &str,
    person: &str,
    nationality: &str,
    joining: &str,
    basic: &str,
    housing: &str,
    pension: Option<Value>,
) -> Value {
    let mut e = json!({
        "name": name, "person_id": person, "nationality": nationality, "designation": "Officer", "joining_date": joining,
        "routing_code": "803320101", "iban": "AE070331234567890123456",
        "basic": basic, "housing": housing, "transport": "0", "other_allowances": "0"
    });
    if let Some(p) = pension {
        e["pension"] = p;
    }
    e
}

fn line_of<'a>(run: &'a Value, employee: &Value) -> (usize, &'a Value) {
    run["lines"].as_array().unwrap().iter().enumerate().find(|(_, l)| l["employee_id"] == employee["id"]).unwrap()
}

fn dec(v: &Value) -> Decimal {
    v.as_str().unwrap_or_else(|| panic!("not a decimal: {v}")).parse().unwrap()
}

async fn tb_of(b: &mut Browser, base: &str, as_of: &str, basis: &str) -> std::collections::HashMap<String, Decimal> {
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}&basis={basis}"), None).await;
    assert_eq!(dec(&tb["total_debit"]), dec(&tb["total_credit"]), "{basis} trial balance balances: {tb}");
    tb["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["code"].as_str().unwrap().to_string(), dec(&r["debit"]) - dec(&r["credit"])))
        .collect()
}

async fn pl_of(b: &mut Browser, base: &str, from: &str, to: &str, basis: &str, code: &str) -> Decimal {
    let pl =
        b.ok("GET", &format!("{base}/ledger/reports/profit-and-loss?from={from}&to={to}&basis={basis}"), None).await;
    pl["lines"].as_array().unwrap().iter().find(|l| l["code"] == code).map_or(Decimal::ZERO, |l| dec(&l["amount"]))
}

/// Pensions of UAE and GCC nationals (Decree-Law 57/2023, Federal Law 7/1999, the GCC extension), the minimum wage
/// for UAE nationals with its audited override, typed deductions, the WPS payday and 85% rule, the pension
/// schedule and the contributions on the cash basis.
#[tokio::test]
async fn pensions_minimum_wage_and_the_wps_calendar() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("pension-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let cid = base.rsplit('/').next().unwrap().to_string();
    let p = |t: &str| format!("{base}/{t}");
    let gpssa = |since: &str| json!({ "scheme": "gpssa", "registered_on": since, "number": "GP-77" });

    // A GCC scheme needs the home country's rates.
    let bad = person(
        "Faisal",
        "301",
        "SA",
        "2024-01-01",
        "10000",
        "0",
        Some(json!({ "scheme": "gcc", "registered_on": "2024-01-01" })),
    );
    let (status, err) = ceo.call("POST", &p("employees"), Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(
        (err["fields"]["pension.country"].as_str(), err["fields"]["pension.employer_rate"].as_str()),
        (Some("required"), Some("required"))
    );

    let mariam = ceo
        .ok(
            "POST",
            &p("employees"),
            Some(person("Mariam", "101", "AE", "2024-03-01", "10000", "0", Some(gpssa("2024-03-01")))),
        )
        .await;
    let saeed = ceo
        .ok(
            "POST",
            &p("employees"),
            Some(person("Saeed", "102", "AE", "2015-05-01", "60000", "0", Some(gpssa("2015-05-01")))),
        )
        .await;
    let gcc = json!({ "scheme": "gcc", "registered_on": "2024-01-01", "country": "SA", "employee_rate": "9", "employer_rate": "16" });
    let faisal = ceo
        .ok("POST", &p("employees"), Some(person("Faisal", "103", "SA", "2024-01-01", "10000", "0", Some(gcc))))
        .await;
    let ravi =
        ceo.ok("POST", &p("employees"), Some(person("Ravi", "104", "IN", "2023-01-01", "6000", "2500", None))).await;
    let mut hamad = person("Hamad", "105", "AE", "2025-01-01", "5500", "1000", Some(gpssa("2025-01-01")));
    hamad["end_date"] = json!("2026-07-31");
    let hamad = ceo.ok("POST", &p("employees"), Some(hamad)).await;
    assert_eq!(mariam["pension"]["scheme"], "gpssa");

    // --- July: an Emirati below AED 6,000 (basic) stops the approval unless overridden with a reason ---------------
    let jul = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-07" }))).await;
    let jul_id = jul["id"].as_str().unwrap().to_string();
    let (i, _) = line_of(&jul, &hamad);
    let (status, err) = ceo.try_approve_payroll(&p(&format!("payroll/runs/{jul_id}"))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(jul["problems"], err["fields"], "the draft says so before anyone approves it");
    assert_eq!(err["fields"].as_object().unwrap().len(), 1, "only Hamad: {err}");
    assert_eq!(err["fields"][format!("lines.{i}")], "below_emirati_minimum_wage");
    let (status, err) = ceo
        .call(
            "POST",
            &p(&format!("payroll/runs/{jul_id}/approve")),
            Some(json!({ "updated_at": jul["updated_at"], "minimum_wage_override": "x" })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["minimum_wage_override"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("too_short"))
    );
    let why = json!({ "updated_at": jul["updated_at"], "minimum_wage_override": "Raised to AED 6,000 from August, signed addendum on file" });
    let approved = ceo.ok("POST", &p(&format!("payroll/runs/{jul_id}/approve")), Some(why)).await;
    assert_eq!(approved["minimum_wage_override"]["employees"], json!([hamad["id"]]));
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = 'payroll.minimum_wage_override' \
         AND details->'employees' ? $2",
    )
    .bind(&cid)
    .bind(hamad["id"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, 1);

    // --- November: contributions by scheme and cohort ---------------------------------------------------------
    let nov = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let nov_id = nov["id"].as_str().unwrap().to_string();
    assert_eq!(nov["lines"].as_array().unwrap().len(), 4, "Hamad left in July");
    let shares =
        |l: &Value| (dec(&l["pension"]["employee"]), dec(&l["pension"]["employer"]), dec(&l["pension"]["government"]));
    // Decree-Law 57/2023: 11% deducted, 15% employer of which the government bears 2.5% below AED 20,000.
    let (_, m) = line_of(&nov, &mariam);
    assert_eq!(
        (m["pension"]["scheme"].as_str(), shares(m)),
        (Some("gpssa_2023"), (Decimal::from(1100), Decimal::from(1250), Decimal::from(250)))
    );
    assert_eq!((dec(&m["deductions"]), dec(&m["net"])), (Decimal::from(1100), Decimal::from(8900)));
    // Federal Law 7/1999: 5% and 12.5% on a contribution salary capped at AED 50,000.
    let (_, s) = line_of(&nov, &saeed);
    assert_eq!(
        (s["pension"]["scheme"].as_str(), dec(&s["pension"]["salary"]), shares(s)),
        (Some("gpssa_1999"), Decimal::from(50000), (Decimal::from(2500), Decimal::from(6250), Decimal::from(1250)))
    );
    // A Saudi national: the employer bears 15% of the home scheme's 16%, he pays his 9% and the excess.
    let (_, f) = line_of(&nov, &faisal);
    assert_eq!(shares(f), (Decimal::from(1000), Decimal::from(1500), Decimal::ZERO));
    assert!(line_of(&nov, &ravi).1.get("pension").is_none_or(Value::is_null), "no pension for an expatriate");
    assert_eq!(
        (
            dec(&nov["totals"]["pension_employee"]),
            dec(&nov["totals"]["pension_employer"]),
            dec(&nov["totals"]["pension_government"])
        ),
        (Decimal::from(4600), Decimal::from(9000), Decimal::from(1500))
    );

    // Typed deductions: an ad-hoc deduction takes Ravi below 85% of his wage (Ministerial Resolution 340/2026).
    let edit = json!({ "lines": [{ "employee_id": ravi["id"], "deduction_items": [{ "kind": "other", "amount": "2000", "note": "Uniform not returned" }] }] });
    let edited = ceo.ok("PUT", &p(&format!("payroll/runs/{nov_id}")), Some(edit)).await;
    assert_eq!(dec(&line_of(&edited, &ravi).1["net"]), Decimal::from(6500));
    assert_eq!(edited["under_85"], json!([ravi["id"]]), "6,500 of 8,500");
    let bad = json!({ "lines": [{ "employee_id": ravi["id"], "deduction_items": [{ "kind": "bonus", "amount": "1" }, { "kind": "loan", "amount": "5" }] }] });
    let (status, err) = ceo.call("PUT", &p(&format!("payroll/runs/{nov_id}")), Some(bad)).await;
    let (i, _) = line_of(&nov, &ravi);
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (
            err["fields"][format!("lines.{i}.deduction_items.0.kind")].as_str(),
            err["fields"][format!("lines.{i}.deduction_items.1.loan_id")].as_str()
        ),
        (Some("invalid"), Some("required"))
    );
    let approved = ceo.approve_payroll(&p(&format!("payroll/runs/{nov_id}"))).await;
    assert_eq!(approved["warnings"], json!([{ "code": "under_85", "employee_id": ravi["id"] }]));
    assert_eq!(approved["due_on"], "2026-12-01", "wages are due on the 1st of the next month");
    // The run itself: 88,500 due less 2,000 and 4,600 of pension shares, 81,900 transferred.
    assert_eq!(dec(&approved["wps_ratio"]), d("92.54"));

    // The SIF carries the net pay (pension shares and deductions off); the pension schedule what 2310 is owed.
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let sif = ceo.ok("GET", &p(&format!("payroll/runs/{nov_id}/sif")), None).await;
    let scr =
        sif["content"].as_str().unwrap().lines().last().unwrap().split(',').map(str::to_string).collect::<Vec<_>>();
    assert_eq!(scr[7].parse::<Decimal>().unwrap(), dec(&approved["totals"]["net"]));
    let csv = ceo.ok("GET", &p(&format!("payroll/runs/{nov_id}/pension")), None).await;
    let csv = csv.as_str().unwrap();
    let payable: Decimal =
        csv.lines().skip(1).map(|r| r.rsplit(',').next().unwrap().trim_matches('"').parse::<Decimal>().unwrap()).sum();
    assert_eq!((csv.lines().count(), payable), (4, Decimal::from(13600)), "{csv}");
    assert!(csv.contains("gpssa_1999") && csv.contains("GP-77"), "{csv}");

    // Ledger: 6300 the gross pay, 6305 the employer's shares, 2310 both shares; a national's gratuity is the pension,
    // the Saudi's provision stays 0 while insured, the expatriate's accrues.
    let t = tb_of(&mut ceo, &base, "2026-11-30", "accrual").await;
    let july: Decimal = approved_pension(&mut ceo, &base, &jul_id).await;
    assert_eq!(t["2310"], -(Decimal::from(13600) + july));
    assert_eq!(pl_of(&mut ceo, &base, "2026-11-01", "2026-11-30", "accrual", "6305").await, Decimal::from(9000));
    // The gross (88,500) less Ravi's ad-hoc deduction; the pension shares are owed to the fund, not a saving.
    assert_eq!(pl_of(&mut ceo, &base, "2026-11-01", "2026-11-30", "accrual", "6300").await, Decimal::from(86500));
    let g = ceo.ok("GET", &p("payroll/gratuity?as_of=2026-11-30"), None).await;
    let prov = |e: &Value| {
        dec(&g["employees"].as_array().unwrap().iter().find(|x| x["employee_id"] == e["id"]).unwrap()["provision"])
    };
    assert_eq!((prov(&mariam), prov(&faisal)), (Decimal::ZERO, Decimal::ZERO));
    assert!(prov(&ravi) > Decimal::ZERO);
    assert_eq!(dec(&g["total_provision"]), -t["2300"], "2300 equals the gratuity accrued");

    // Paid on 3 December: two days late.
    let paid = ceo.ok("POST", &p(&format!("payroll/runs/{nov_id}/paid")), Some(json!({ "date": "2026-12-03" }))).await;
    assert_eq!(paid["late_days"], 2);
    let wps = ceo.ok("GET", &p("payroll/wps-compliance?year=2026"), None).await;
    let month = |m: &str| wps["months"].as_array().unwrap().iter().find(|x| x["month"] == m).unwrap().clone();
    assert_eq!(
        (month("2026-11")["late_days"].as_i64(), month("2026-11")["under_85"].clone()),
        (Some(2), json!([ravi["id"]]))
    );
    assert!(month("2026-07")["overdue_days"].as_i64().unwrap() > 0, "July is approved, never marked paid");

    // The contributions paid to the fund on 10 December: on the cash basis that is when they are a cost.
    let acc = ceo.ok("POST", &p("bank/accounts"), Some(json!({ "name": "ENBD", "bank": "Emirates NBD", "iban": "AE070331234567890123456", "opening_balance": "0" }))).await;
    let acc = acc["id"].as_str().unwrap().to_string();
    let csv = "Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n10/12/2026;\"GPSSA CONTRIBUTIONS NOV\";GP1;13,600.00;;-13,600.00\n";
    ceo.ok(
        "POST",
        &p(&format!("bank/accounts/{acc}/import")),
        Some(json!({ "content": csv, "format": null, "filename": "dec.csv" })),
    )
    .await;
    let line = ceo.ok("GET", &p(&format!("bank/transactions?account_id={acc}")), None).await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &p(&format!("bank/transactions/{line}/categorise")), Some(json!({ "account": "2310" }))).await;
    assert_eq!(pl_of(&mut ceo, &base, "2026-12-01", "2026-12-31", "cash", "6305").await, Decimal::from(13600));
    assert_eq!(pl_of(&mut ceo, &base, "2026-12-01", "2026-12-31", "accrual", "6305").await, Decimal::ZERO);
    let t = tb_of(&mut ceo, &base, "2026-12-31", "accrual").await;
    assert_eq!(t["2310"], -july, "November's contributions are paid");
    tb_of(&mut ceo, &base, "2026-12-31", "cash").await;
}

/// What a run owes its pension fund (the employees' and the employer's shares).
async fn approved_pension(b: &mut Browser, base: &str, run: &str) -> Decimal {
    let r = b.ok("GET", &format!("{base}/payroll/runs/{run}"), None).await;
    dec(&r["totals"]["pension_employee"]) + dec(&r["totals"]["pension_employer"])
}

fn consent_pdf() -> String {
    use base64::Engine;
    let body = "%PDF-1.7\nI agree to repay the salary advance from my salary, without interest.\n";
    format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(body))
}

/// Loans and advances recovered through payroll within the Labour Law (Art. 25), the final settlement (Arts. 13,
/// 29, 43, 51, 53) with its off-cycle WPS file and statement, and the Art. 13(11) experience certificate.
#[tokio::test]
async fn loans_final_settlement_and_experience_certificate() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("settle-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let cid = base.rsplit('/').next().unwrap().to_string();
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let mut lina = person("Lina", "201", "IN", "2023-01-01", "8000", "2000", None);
    lina["transport"] = json!("0");
    let lina = ceo.ok("POST", &p("employees"), Some(lina)).await;
    let mut omar = person("Omar", "202", "EG", "2021-01-01", "10000", "4000", None);
    omar["transport"] = json!("1000");
    let omar = ceo.ok("POST", &p("employees"), Some(omar)).await;
    let (lid, oid) = (lina["id"].as_str().unwrap().to_string(), omar["id"].as_str().unwrap().to_string());

    // --- An advance: without the worker's written consent nothing is deducted (Art. 25(1)(a)) ---------------------
    let advance = json!({ "employee_id": lid, "kind": "advance", "date": "2026-09-25", "amount": "3000", "instalment": "1000",
                          "start_month": "2026-10", "note": "School fees" });
    let (status, err) = ceo
        .call(
            "POST",
            &p("payroll/loans"),
            Some(json!({ "employee_id": lid, "kind": "advance", "date": "2026-09-25",
        "amount": "3000", "instalment": "3000.01", "start_month": "2026-08" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (err["fields"]["instalment"].as_str(), err["fields"]["start_month"].as_str()),
        (Some("out_of_range"), Some("before_loan"))
    );
    let loan = ceo.ok("POST", &p("payroll/loans"), Some(advance.clone())).await;
    let loan_id = loan["id"].as_str().unwrap().to_string();
    assert_eq!((dec(&loan["balance"]), loan["paid_from"].as_str()), (Decimal::from(3000), Some("1010")));
    let oct = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-10" }))).await;
    let oct_id = oct["id"].as_str().unwrap().to_string();
    let (i, l) = line_of(&oct, &lina);
    assert!(
        l.get("deduction_items").is_none_or(|d| d.as_array().unwrap().is_empty()),
        "nothing suggested without consent"
    );
    let take = |amount: &str| json!({ "lines": [{ "employee_id": lid, "deduction_items": [{ "kind": "advance", "amount": amount, "loan_id": loan_id }] }] });
    let (status, err) = ceo.call("PUT", &p(&format!("payroll/runs/{oct_id}")), Some(take("1000"))).await;
    assert_eq!(
        (status, err["fields"][format!("lines.{i}.deduction_items.0.loan_id")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("consent_required"))
    );
    let file = ceo
        .ok(
            "POST",
            &p("files"),
            Some(json!({ "name": "Advance consent", "filename": "consent.pdf", "file": consent_pdf(),
        "links": [{ "kind": "employee", "id": lid }] })),
        )
        .await;
    let mut with_consent = advance.clone();
    with_consent["consent_file"] = file["id"].clone();
    ceo.ok("PUT", &p(&format!("payroll/loans/{loan_id}")), Some(with_consent.clone())).await;
    let oct = ceo.ok("PUT", &p(&format!("payroll/runs/{oct_id}")), Some(take("1000"))).await;
    assert_eq!(dec(&line_of(&oct, &lina).1["net"]), Decimal::from(9000));
    // A rescheduled advance cannot be recovered by a stale draft before disbursement.
    let mut later = with_consent.clone();
    later["date"] = json!("2026-11-01");
    later["start_month"] = json!("2026-11");
    let loan_path = p(&format!("payroll/loans/{loan_id}"));
    ceo.ok("PUT", &loan_path, Some(later)).await;
    let (status, err) = ceo
        .call("POST", &p(&format!("payroll/runs/{oct_id}/approve")), Some(json!({ "updated_at": oct["updated_at"] })))
        .await;
    assert_eq!(
        (status, err["fields"][format!("lines.{i}.deduction_items.0.loan_id")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_due"))
    );
    ceo.ok("PUT", &loan_path, Some(with_consent.clone())).await;
    // More than half the wage in deductions is refused at approval (Art. 25(2)): 50.01% of 10,000.
    ceo.ok(
        "PUT",
        &p(&format!("payroll/runs/{oct_id}")),
        Some(json!({ "lines": [{ "employee_id": lid, "deduction_items": [
        { "kind": "advance", "amount": "1000", "loan_id": loan_id }, { "kind": "other", "amount": "4001" }] }] })),
    )
    .await;
    let (status, err) = ceo.try_approve_payroll(&p(&format!("payroll/runs/{oct_id}"))).await;
    assert_eq!(
        (status, err["fields"][format!("lines.{i}.deductions")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_legal_limit"))
    );
    let draft = ceo.ok("GET", &p(&format!("payroll/runs/{oct_id}")), None).await;
    assert_eq!(draft["problems"], err["fields"]);
    ceo.ok(
        "PUT",
        &p(&format!("payroll/runs/{oct_id}")),
        Some(json!({ "lines": [{ "employee_id": lid, "deduction_items": [
        { "kind": "advance", "amount": "1000", "loan_id": loan_id }, { "kind": "other", "amount": "4000" }] }] })),
    )
    .await;
    ceo.approve_payroll(&p(&format!("payroll/runs/{oct_id}"))).await;
    let (status, err) =
        ceo.call("POST", &p(&format!("payroll/runs/{oct_id}/paid")), Some(json!({"date":"2026-09-24"}))).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("before_loan")));
    // Its terms are fixed once an approved run recovered from it; the note is not.
    let mut changed = with_consent.clone();
    changed["instalment"] = json!("500");
    let (status, err) = ceo.call("PUT", &p(&format!("payroll/loans/{loan_id}")), Some(changed)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("loan_recovered")));
    let mut noted = with_consent.clone();
    noted["note"] = json!("School fees, two children");
    ceo.ok("PUT", &p(&format!("payroll/loans/{loan_id}")), Some(noted)).await;

    // November suggests the next instalment; skipping it extends the schedule into December.
    let nov = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let nov_id = nov["id"].as_str().unwrap().to_string();
    let suggested = line_of(&nov, &lina).1["deduction_items"].clone();
    assert_eq!(
        (suggested[0]["loan_id"].as_str(), dec(&suggested[0]["amount"])),
        (Some(loan_id.as_str()), Decimal::from(1000))
    );
    ceo.ok(
        "PUT",
        &p(&format!("payroll/runs/{nov_id}")),
        Some(json!({ "lines": [{ "employee_id": lid, "deduction_items": [] }] })),
    )
    .await;
    ceo.approve_payroll(&p(&format!("payroll/runs/{nov_id}"))).await;
    // Omar's advance starts in January: nothing before.
    let mut omar_advance = advance.clone();
    for (k, v) in [
        ("employee_id", json!(oid)),
        ("date", json!("2026-12-01")),
        ("start_month", json!("2027-01")),
        ("consent_file", file["id"].clone()),
    ] {
        omar_advance[k] = v;
    }
    let omar_loan = ceo.ok("POST", &p("payroll/loans"), Some(omar_advance)).await;
    let dec_run = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let dec_id = dec_run["id"].as_str().unwrap().to_string();
    assert_eq!(dec(&line_of(&dec_run, &lina).1["deduction_items"][0]["amount"]), Decimal::from(1000));
    assert!(line_of(&dec_run, &omar).1.get("deduction_items").is_none(), "{dec_run}");
    ceo.approve_payroll(&p(&format!("payroll/runs/{dec_id}"))).await;
    let statement = ceo.ok("GET", &p(&format!("payroll/loans?employee_id={lid}")), None).await;
    assert_eq!(
        (dec(&statement[0]["balance"]), statement[0]["recoveries"].as_array().unwrap().len()),
        (Decimal::from(1000), 2)
    );
    // 1460 holds what is lent and not recovered; salary cost stays the gross pay.
    let t = tb_of(&mut ceo, &base, "2026-12-31", "accrual").await;
    assert_eq!(t["1460"], Decimal::from(1000 + 3000));
    assert_eq!(
        pl_of(&mut ceo, &base, "2026-10-01", "2026-10-31", "accrual", "6300").await,
        Decimal::from(25000 - 4000),
        "the ad-hoc deduction lowers the cost, the advance does not"
    );

    // --- Omar's final settlement: 12 days' leave, 30 days' notice paid in lieu, the advance deducted ---------------
    let g = ceo.ok("GET", &p("payroll/gratuity?as_of=2026-12-31"), None).await;
    let entitlement = dec(&g["employees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["employee_id"] == oid.as_str())
        .unwrap()["entitlement"]);
    let mut accountant = Browser::new(&app);
    let invite = ceo
        .ok("POST", &p("invitations"), Some(json!({ "email": format!("acc-{run}@settle.ae"), "role": "accountant" })))
        .await;
    accountant.register("Priya", &format!("acc-{run}@settle.ae"), "correct horse battery staple").await;
    accountant.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let req = json!({ "employee_id": oid, "last_day": "2026-12-31", "reason": "termination", "notice_days": 30, "leave_days": "12" });
    assert_eq!(accountant.call("POST", &p("payroll/settlements"), Some(req.clone())).await.0, StatusCode::FORBIDDEN);
    let mut dismissal = req.clone();
    (dismissal["reason"], dismissal["ticket"], dismissal["notice_days"]) =
        (json!("dismissal"), json!("1500"), json!(0));
    let (status, err) = ceo.call("POST", &p("payroll/settlements"), Some(dismissal)).await;
    assert_eq!(
        (status, err["fields"]["ticket"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_due")),
        "Art. 13(12)"
    );
    let settlement = ceo.ok("POST", &p("payroll/settlements"), Some(req.clone())).await;
    let sid = settlement["id"].as_str().unwrap().to_string();
    let s = &settlement["settlement"];
    assert_eq!(
        (settlement["kind"].as_str(), settlement["due_on"].as_str()),
        (Some("settlement"), Some("2027-01-14")),
        "Art. 53"
    );
    assert_eq!(
        (dec(&s["gratuity"]), dec(&s["leave_pay"]), dec(&s["notice_pay"])),
        (entitlement, Decimal::from(4000), Decimal::from(15000))
    );
    let net = dec(&settlement["totals"]["net"]);
    assert_eq!(net, entitlement + Decimal::from(4000 + 15000 - 3000));
    assert_eq!(
        ceo.call("POST", &p("payroll/settlements"), Some(req.clone())).await.0,
        StatusCode::CONFLICT,
        "one per employee"
    );
    ceo.approve_payroll(&p(&format!("payroll/runs/{sid}"))).await;
    let omar_now = ceo.ok("GET", &p(&format!("employees/{oid}")), None).await;
    assert_eq!(omar_now["end_date"], "2026-12-31", "the settlement ends the employment");
    // 2300 holds only the others' accrual: his provision was used, the difference is in 6310.
    let t = tb_of(&mut ceo, &base, "2026-12-31", "accrual").await;
    let g = ceo.ok("GET", &p("payroll/gratuity?as_of=2026-12-31"), None).await;
    let mine = g["employees"].as_array().unwrap().iter().find(|e| e["employee_id"] == oid.as_str()).unwrap().clone();
    assert_eq!((dec(&mine["provision"]), mine["settlement_id"].as_str()), (Decimal::ZERO, Some(sid.as_str())));
    assert_eq!(dec(&g["total_provision"]), -t["2300"]);
    assert_eq!(t["1460"], Decimal::from(1000), "the settlement took Omar's advance");
    assert_eq!(
        dec(&ceo.ok("GET", &p(&format!("payroll/loans/{}", omar_loan["id"].as_str().unwrap())), None).await["balance"]),
        Decimal::ZERO
    );
    // Its own WPS file, one EDR; December's regular run stands.
    let sif = ceo.ok("GET", &p(&format!("payroll/runs/{sid}/sif")), None).await;
    let content = sif["content"].as_str().unwrap();
    assert_eq!(content.lines().filter(|l| l.starts_with("EDR,")).count(), 1, "{content}");
    assert!(content.lines().last().unwrap().ends_with(&format!(",122026,1,{net},AED,NONE")), "{content}");
    assert_eq!(ceo.ok("GET", &p(&format!("payroll/runs/{dec_id}")), None).await["status"], "approved");
    let pdf = ceo.ok("GET", &p(&format!("payroll/runs/{sid}/statement")), None).await;
    assert!(pdf.as_str().unwrap().starts_with("%PDF"));
    let paid = ceo.ok("POST", &p(&format!("payroll/runs/{sid}/paid")), Some(json!({ "date": "2027-01-10" }))).await;
    assert_eq!(paid["late_days"], 0);
    tb_of(&mut ceo, &base, "2027-01-31", "cash").await;

    // January takes the last instalment of Lina's advance: 1460 is clear, and 6300 stays the gross pay.
    let jan = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2027-01" }))).await;
    let jan_id = jan["id"].as_str().unwrap().to_string();
    assert_eq!(dec(&line_of(&jan, &lina).1["deduction_items"][0]["amount"]), Decimal::from(1000));
    ceo.approve_payroll(&p(&format!("payroll/runs/{jan_id}"))).await;
    let t = tb_of(&mut ceo, &base, "2027-01-31", "accrual").await;
    assert_eq!(t.get("1460").copied().unwrap_or_default(), Decimal::ZERO);
    assert_eq!(
        pl_of(&mut ceo, &base, "2027-01-01", "2027-01-31", "accrual", "6300").await,
        dec(&jan["totals"]["gross"])
    );

    // A resignation before a year of service: no gratuity. Without Attendance the unused leave must be given.
    let nour =
        ceo.ok("POST", &p("employees"), Some(person("Nour", "203", "JO", "2026-03-01", "7000", "0", None))).await;
    let no_leave = json!({ "employee_id": nour["id"], "last_day": "2026-12-15", "reason": "resignation" });
    let (status, err) = ceo.call("POST", &p("payroll/settlements"), Some(no_leave)).await;
    assert_eq!((status, err["fields"]["leave_days"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let short = ceo.ok("POST", &p("payroll/settlements"), Some(json!({ "employee_id": nour["id"], "last_day": "2026-12-15", "reason": "resignation", "leave_days": "0" }))).await;
    assert_eq!(dec(&short["settlement"]["gratuity"]), Decimal::ZERO);
    // A draft settlement is changed by making it again: no lines edited, no attendance taken.
    let short_id = short["id"].as_str().unwrap();
    for (method, path, body) in [
        ("PUT", format!("payroll/runs/{short_id}"), json!({ "lines": [] })),
        ("POST", format!("payroll/runs/{short_id}/attendance"), json!({ "employee_ids": [nour["id"]] })),
    ] {
        let (status, err) = ceo.call(method, &p(&path), Some(body)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("settlement_run")), "{path}");
    }
    // Another employee's loan is never recovered from this one's pay.
    let feb = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2027-02" }))).await;
    let feb_id = feb["id"].as_str().unwrap().to_string();
    let (i, _) = line_of(&feb, &lina);
    let theirs = json!({ "lines": [{ "employee_id": lid, "deduction_items": [{ "kind": "advance", "amount": "100", "loan_id": omar_loan["id"] }] }] });
    let (status, err) = ceo.call("PUT", &p(&format!("payroll/runs/{feb_id}")), Some(theirs)).await;
    assert_eq!(
        (status, err["fields"][format!("lines.{i}.deduction_items.0.loan_id")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("not_found"))
    );
    ceo.ok("DELETE", &p(&format!("payroll/runs/{feb_id}")), None).await;
    // An employee who owes an advance is kept, though no run paid them yet.
    let sara =
        ceo.ok("POST", &p("employees"), Some(person("Sara", "204", "IN", "2027-01-01", "5000", "0", None))).await;
    let lent = json!({ "employee_id": sara["id"], "kind": "advance", "date": "2027-01-05", "amount": "1000", "instalment": "500",
                       "start_month": "2027-02" });
    ceo.ok("POST", &p("payroll/loans"), Some(lent)).await;
    let (status, err) = ceo.call("DELETE", &p(&format!("employees/{}", sara["id"].as_str().unwrap())), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("employee_has_loans")));

    // --- The experience certificate: numbered, audited, for those who reach payroll only (it shows the wage) -------
    let path = p(&format!("people/{oid}/certificates"));
    for n in 1..=2 {
        let pdf = ceo.ok("POST", &path, Some(json!({ "kind": "experience" }))).await;
        assert!(pdf.as_str().unwrap().starts_with("%PDF"));
        assert_eq!(ceo.ok("GET", &path, None).await[0]["number"], n);
    }
    let issued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = 'people.certificate_issued'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(issued, 2);
    let (status, err) =
        ceo.call("POST", &p(&format!("people/{lid}/certificates")), Some(json!({ "kind": "experience" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("no_settlement")));
    let (mut hr, hr_id) = join(&app, &mut ceo, &base, &format!("hr-{run}@settle.ae"), "admin").await;
    ceo.ok("PUT", &p(&format!("members/{hr_id}/access")), Some(json!({ "access": { "payroll": "none" } }))).await;
    assert_eq!(hr.call("POST", &path, Some(json!({ "kind": "experience" }))).await.0, StatusCode::FORBIDDEN);

    // A settlement in closed books is refused.
    ceo.ok("PUT", &p("ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    let (status, err) = ceo
        .call(
            "POST",
            &p("payroll/settlements"),
            Some(json!({ "employee_id": lid, "last_day": "2026-11-20", "reason": "resignation", "leave_days": "0" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// Wages unpaid after payday and a final settlement near its Art. 53 date show in the bell of those who reach
/// payroll and are emailed once per stage, naming no one and no amount.
#[tokio::test]
async fn payroll_due_reminders_name_no_one() {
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
    let email = format!("due-{run}@payroll.ae");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &email, "correct horse battery staple").await;
    verify_email(&mut ceo, &inbox, &email).await;
    let base = company(&mut ceo).await;
    let cid = base.rsplit('/').next().unwrap().to_string();
    let p = |t: &str| format!("{base}/{t}");
    let today = fiscenvo::invoices::today();
    let this = today.replace_day(1).unwrap();
    let prev = (this - time::Duration::days(1)).replace_day(1).unwrap();
    let key = |d: time::Date| format!("{:04}-{:02}", d.year(), u8::from(d.month()));

    // Last month's wages, approved but not paid; a leaver whose settlement is due in two days.
    ceo.ok("POST", &p("employees"), Some(person("Zayed Staff", "301", "IN", "2025-01-01", "7000", "0", None))).await;
    let leaver = ceo
        .ok("POST", &p("employees"), Some(person("Zayed Leaver", "302", "IN", "2025-01-01", "7000", "0", None)))
        .await;
    let last = today - time::Duration::days(12);
    let r = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": key(prev) }))).await;
    ceo.approve_payroll(&p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()))).await;
    let settlement = ceo
        .ok("POST", &p("payroll/settlements"), Some(json!({ "employee_id": leaver["id"], "last_day": last.to_string(), "reason": "resignation", "leave_days": "3" })))
        .await;
    assert_eq!(settlement["due_on"], (last + time::Duration::days(14)).to_string());

    let bell = ceo.ok("GET", &p("notifications?notices=true"), None).await;
    let codes: Vec<&str> = bell["notices"].as_array().unwrap().iter().filter_map(|n| n["code"].as_str()).collect();
    let wages = if today > this { "payroll_late" } else { "payroll_due" };
    assert!(codes.contains(&wages) && codes.contains(&"settlement_due"), "{codes:?}");

    let before = inbox.lock().unwrap().len();
    assert!(fiscenvo::payroll::send_reminders(&state).await.unwrap() >= 1);
    let stages: Vec<String> =
        sqlx::query_scalar("SELECT stage FROM payroll_reminders WHERE company_id = $1::uuid ORDER BY stage")
            .bind(&cid)
            .fetch_all(&db)
            .await
            .unwrap();
    let id = settlement["id"].as_str().unwrap();
    for stage in [format!("payday:{}:0", key(prev)), format!("payday:{}:3", key(prev)), format!("settlement:{id}")] {
        assert!(stages.contains(&stage), "{stage} in {stages:?}");
    }
    fiscenvo::payroll::send_reminders(&state).await.unwrap();
    let mut mail = None;
    for _ in 0..100 {
        mail = inbox.lock().unwrap()[before..].iter().find(|m| m.contains(&email)).cloned();
        if mail.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let text = common::without_ids(&decode_mail(&mail.expect("reminder emailed"))).replace(&run, "");
    assert!(text.contains("Wage Protection System") && text.contains("final settlement"), "{text}");
    assert!(
        !text.contains("Zayed") && !text.contains("7000") && !text.contains("7,000"),
        "no names or amounts: {text}"
    );
    let sent = inbox.lock().unwrap()[before..].iter().filter(|m| m.contains(&email)).count();
    assert_eq!(sent, 1, "once per stage");
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

/// The bytes of a download (PDFs and CSVs), as the browser receives them.
async fn bytes_of(b: &Browser, path: &str) -> (StatusCode, Vec<u8>) {
    use http_body_util::BodyExt;
    let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("GET", path, "", true)).await.unwrap();
    (res.status(), res.into_body().collect().await.unwrap().to_bytes().to_vec())
}

/// Payslips (downloaded, emailed as encrypted links, in self-service), salary certificates employees ask for, the
/// leave-salary and air-ticket provisions with in-service encashment, and the ILOE fine's reference.
#[tokio::test]
async fn payslips_certificates_and_provisions() {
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
    let ceo_email = format!("slip-{run}@payroll.ae");
    ceo.register("Aisha", &ceo_email, "correct horse battery staple").await;
    verify_email(&mut ceo, &inbox, &ceo_email).await;
    let base = company(&mut ceo).await;
    let cid = base.rsplit('/').next().unwrap().to_string();
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok(
        "PUT",
        &p("payroll/settings"),
        Some(json!({ "employer_id": "330894", "routing_code": "203526101", "full_time_hours": "40" })),
    )
    .await;
    // Attendance keeps the leave: its balances measure the leave-salary provision.
    let hours = json!({ "start": "08:00", "end": "17:00", "break_minutes": 60 });
    ceo.ok("PUT", &p("attendance/settings"), Some(json!({ "version": null,
        "policy": { "grace_minutes": 5, "annual_leave_days": "calendar",
                    "rates": { "overtime": "1.25", "night": "1.5", "rest_day": "1.5", "holiday": "1.5", "basis": "basic", "pay_rest_days": true } },
        "schedules": [{ "name": "Office", "days": [hours, hours, hours, hours, hours, null, null] }], "exceptions": [] })))
        .await;
    let mut ravi = person("Ravi", "401", "IN", "2024-01-01", "6000", "2000", None);
    ravi["transport"] = json!("500");
    ravi["air_ticket"] = json!({ "amount": "2400", "every_months": 12 });
    let ravi = ceo.ok("POST", &p("employees"), Some(ravi)).await;
    assert_eq!(ravi["iloe"], json!({ "category": "A", "monthly_premium": "5" }), "basic up to AED 16,000");
    // Lina joined into the alternative end-of-service savings scheme (Cabinet Resolution 96/2023): no gratuity accrues.
    let mut lina = person("Lina", "402", "JO", "2025-03-01", "16000.01", "0", None);
    lina["eos"] = json!({ "scheme": "savings", "from": "2025-03-01" });
    let lina = ceo.ok("POST", &p("employees"), Some(lina)).await;
    assert_eq!(lina["iloe"]["category"], "B");
    let (rid, lid) = (ravi["id"].as_str().unwrap().to_string(), lina["id"].as_str().unwrap().to_string());
    // Ravi signs in as an employee, linked to his record.
    let (mut me, me_id) =
        join_mailed(&app, &mut ceo, &base, &inbox, &format!("ravi-{run}@payroll.ae"), "employee").await;
    let mut profile = ceo.ok("GET", &p(&format!("people/{rid}")), None).await;
    profile["user_id"] = json!(me_id);
    ceo.ok("PUT", &p(&format!("people/{rid}")), Some(profile)).await;

    // --- November: 4 days of leave encashed, the ticket accrues; an ILOE fine needs its reference ---------------
    let nov = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let nov_id = nov["id"].as_str().unwrap().to_string();
    let (i, _) = line_of(&nov, &ravi);
    let edit = |days: &str, note: Option<&str>| {
        json!({ "lines": [{ "employee_id": rid, "leave_encashment_days": days,
                            "deduction_items": [{ "kind": "iloe_fine", "amount": "400", "note": note }] }] })
    };
    let (status, err) = ceo.call("PUT", &p(&format!("payroll/runs/{nov_id}")), Some(edit("365", None))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (
            err["fields"][format!("lines.{i}.deduction_items.0.note")].as_str(),
            err["fields"][format!("lines.{i}.leave_encashment_days")].as_str()
        ),
        (Some("required"), Some("exceeds_leave_balance")),
        "{err}"
    );
    let nov = ceo.ok("PUT", &p(&format!("payroll/runs/{nov_id}")), Some(edit("4", Some("MoHRE ref 77/2026")))).await;
    let (_, l) = line_of(&nov, &ravi);
    // 4 days at the wage (8,500 / 30): 1,133.33, paid with November; the fine comes off net pay only.
    assert_eq!(l["leave_encashment"], json!({ "days": "4", "amount": "1133.33" }));
    assert_eq!(dec(&l["net"]), d("9233.33"), "8,500 + 1,133.33 − 400");
    // Annual leave approved for January is taken from the balance, yet still unused at the end of November.
    let jan = json!({ "kind": "annual", "from": "2027-01-04", "to": "2027-01-05" });
    let jan = me.ok("POST", &p("attendance/me/leave"), Some(jan)).await["leave"][0]["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &p(&format!("attendance/leave/{jan}/approve")), Some(json!({}))).await;
    let leave_before = ceo.ok("GET", &p("attendance/leave"), None).await;
    let balance = |v: &Value| {
        let b = v["balances"].as_array().unwrap().iter().find(|b| b["employee_id"] == rid.as_str()).unwrap().clone();
        (dec(&b["annual"]["balance"]), b["annual"]["encashed"].clone())
    };
    let annual = |v: &Value| {
        v["balances"].as_array().unwrap().iter().find(|b| b["employee_id"] == rid.as_str()).unwrap()["annual"].clone()
    };
    // Still ahead of today until it is taken.
    let ahead = if fiscenvo::filings::today().to_string().as_str() < "2027-01-04" { 2 } else { 0 };
    assert_eq!((&annual(&leave_before)["taken"], &annual(&leave_before)["ahead"]), (&json!("2"), &json!(ahead)));
    let (before, _) = balance(&leave_before);
    // Leave booked since the edit (here an adjustment) leaves less than the encashment: approval refuses it too.
    let adjust = |days: &str| json!({ "user_id": me_id, "overtime_exempt": false, "annual_adjustment": days });
    ceo.ok("PUT", &p(&format!("attendance/people/{rid}")), Some(adjust("-365"))).await;
    let (status, err) = ceo.try_approve_payroll(&p(&format!("payroll/runs/{nov_id}"))).await;
    assert_eq!(
        (status, err["fields"][format!("lines.{i}.leave_encashment_days")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_leave_balance")),
        "{err}"
    );
    ceo.ok("PUT", &p(&format!("attendance/people/{rid}")), Some(adjust("0"))).await;
    // A final settlement drafted before November's approval still includes the four days.
    let leaving = json!({ "employee_id": rid, "last_day": "2026-12-31", "reason": "resignation" });
    let leaving = ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let leaver = p(&format!("payroll/runs/{}", leaving["id"].as_str().unwrap()));
    assert_eq!(dec(&leaving["settlement"]["leave_days"]), d("90.08"));
    let nov = ceo.approve_payroll(&p(&format!("payroll/runs/{nov_id}"))).await;
    let (status, err) = ceo.try_approve_payroll(&leaver).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("leave_balance_changed")));
    assert!(ceo.call("DELETE", &leaver, None).await.0.is_success());
    let (_, l) = line_of(&nov, &ravi);
    let days = dec(&l["provision"]["leave_days"]);
    // 1,065 days of service: 30 × 1,065 / 365 = 87.53 unused at 30 November (January's 2 included), 4 encashed.
    assert_eq!(days, d("83.53"));
    assert_eq!(
        dec(&l["provision"]["leave"]),
        (days * Decimal::from(200)).round_dp(2),
        "a day's basic wage: 6,000 / 30"
    );
    assert_eq!(dec(&l["provision"]["ticket"]), Decimal::from(200), "2,400 every 12 months");
    let (after, encashed) = balance(&ceo.ok("GET", &p("attendance/leave"), None).await);
    assert_eq!((before - after, encashed), (Decimal::from(4), json!("4")), "the encashed days leave the balance");
    // A leaver is paid the leave approved for after the last day, never taken (a draft, deleted again): 30 × 1,096
    // / 365 = 90.08 days at 31 December, less the 4 encashed.
    let draft = json!({ "employee_id": rid, "last_day": "2026-12-31", "reason": "resignation" });
    let draft = ceo.ok("POST", &p("payroll/settlements"), Some(draft)).await;
    assert_eq!(dec(&draft["settlement"]["leave_days"]), d("86.08"), "{draft}");
    let deleted = ceo.call("DELETE", &p(&format!("payroll/runs/{}", draft["id"].as_str().unwrap())), None).await;
    assert!(deleted.0.is_success(), "{deleted:?}");
    let t = tb_of(&mut ceo, &base, "2026-11-30", "accrual").await;
    let leave: Decimal = nov["lines"].as_array().unwrap().iter().map(|l| dec(&l["provision"]["leave"])).sum();
    assert_eq!((t["2330"], t["2340"]), (-leave, Decimal::from(-200)));
    // Salaries are the fixed pay, 8,500 and 16,000.01; the fine is owed to the Ministry, the encashment came out of 2330.
    assert_eq!(pl_of(&mut ceo, &base, "2026-11-01", "2026-11-30", "accrual", "6300").await, d("24500.01"));
    assert_eq!(t["2500"], Decimal::from(-400));
    let report = ceo.ok("GET", &p("payroll/gratuity?as_of=2026-11-30"), None).await;
    assert_eq!(
        (dec(&report["total_leave_provision"]), dec(&report["total_ticket_provision"])),
        (-t["2330"], -t["2340"]),
        "the provisions report equals the ledger"
    );
    // Her 5.83% (less than five years of service) is owed to the scheme, listed in its CSV; her gratuity provision is 0.
    assert_eq!((t["2320"], dec(&report["total_scheme_contributions"])), (d("-932.80"), d("932.80")));
    assert_eq!(dec(&report["total_provision"]), -t["2300"]);
    let mine = report["employees"].as_array().unwrap().iter().find(|e| e["employee_id"] == lid.as_str()).unwrap();
    assert_eq!((dec(&mine["provision"]), mine["scheme"].as_str()), (Decimal::ZERO, Some("savings")));
    let (status, csv) = bytes_of(&ceo, &p(&format!("payroll/runs/{nov_id}/scheme-contributions"))).await;
    let csv = String::from_utf8(csv).unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(
        csv.lines().count() == 2 && csv.contains("savings") && csv.contains("5.83") && csv.contains("932.80"),
        "{csv}"
    );
    tb_of(&mut ceo, &base, "2026-11-30", "cash").await;

    // --- Payslips --------------------------------------------------------------------------------------------------
    let dec_run = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let dec_id = dec_run["id"].as_str().unwrap().to_string();
    let (status, pdf) = bytes_of(&ceo, &p(&format!("payroll/runs/{nov_id}/payslips/{rid}"))).await;
    assert_eq!(status, StatusCode::OK);
    let slot = fiscenvo::pdf::ProbeSlot::take().await.unwrap();
    assert!(fiscenvo::pdf::readable(&pdf, &slot), "a PDF the reader opens");
    drop(slot);
    assert_eq!(bytes_of(&ceo, &p(&format!("payroll/runs/{dec_id}/payslips/{rid}"))).await.0, StatusCode::NOT_FOUND);
    // Self-service: their own payslips of approved runs only, adding up to the run line and the WPS file.
    let mine = me.ok("GET", &p("people/me"), None).await;
    let slips = mine["payslips"].as_array().unwrap();
    assert_eq!(slips.len(), 1, "December is a draft: {mine}");
    assert_eq!(
        (&slips[0]["gross"], &slips[0]["deductions"], &slips[0]["net"]),
        (&l["gross"], &l["deductions"], &l["net"])
    );
    let sif = ceo.ok("GET", &p(&format!("payroll/runs/{nov_id}/sif")), None).await;
    let edr =
        sif["content"].as_str().unwrap().lines().find(|x| x.starts_with("EDR,00000000000401")).unwrap().to_string();
    let f: Vec<&str> = edr.split(',').collect();
    assert_eq!(dec(&json!(f[7])) + dec(&json!(f[8])), dec(&slips[0]["net"]), "{edr}");
    assert_eq!(bytes_of(&me, &p(&format!("people/me/payslips/{nov_id}"))).await.0, StatusCode::OK);
    assert_eq!(bytes_of(&me, &p(&format!("people/me/payslips/{dec_id}"))).await.0, StatusCode::NOT_FOUND);
    let settle = json!({ "employee_id": lid, "last_day": "2026-12-15", "reason": "resignation", "leave_days": "0" });
    let lina_run = ceo.ok("POST", &p("payroll/settlements"), Some(settle)).await;
    let lina_run = lina_run["id"].as_str().unwrap().to_string();
    ceo.approve_payroll(&p(&format!("payroll/runs/{lina_run}"))).await;
    assert_eq!(
        bytes_of(&me, &p(&format!("people/me/payslips/{lina_run}"))).await.0,
        StatusCode::NOT_FOUND,
        "a run that does not pay him"
    );
    assert_eq!(bytes_of(&me, &p(&format!("payroll/runs/{nov_id}/payslips/{rid}"))).await.0, StatusCode::FORBIDDEN);
    // An HR admin whose payroll is closed gets no payslip.
    let (mut hr, hr_id) = join_mailed(&app, &mut ceo, &base, &inbox, &format!("hr-{run}@payroll.ae"), "admin").await;
    ceo.ok("PUT", &p(&format!("members/{hr_id}/access")), Some(json!({ "access": { "payroll": "none" } }))).await;
    let (status, err) = hr.call("GET", &p(&format!("payroll/runs/{nov_id}/payslips/{rid}")), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("area_restricted")));
    // Emailed: one link per employee, encrypted; the audit log counts them.
    let sent = ceo.ok("POST", &p(&format!("payroll/runs/{nov_id}/payslips/send")), None).await;
    assert_eq!(
        (sent["sent"].as_i64(), &sent["skipped"][0]["name"]),
        (Some(1), &json!("Lina")),
        "no address for Lina: {sent}"
    );
    let mail = common::wait_mail(&inbox, "salary slip from Falcon Trading LLC for 2026-11").await;
    // The company has no address of its own: an answer goes to whoever sent the slips.
    let slip = inbox.lock().unwrap().iter().find(|m| decode_mail(m).contains("salary slip from")).unwrap().clone();
    assert!(
        slip.contains("From: \"Falcon Trading LLC\"") && slip.contains(&format!("Reply-To: {ceo_email}")),
        "{slip}"
    );
    let link = mail.split("https://books.test/s/").nth(1).unwrap().split('#').next().unwrap().to_string();
    let share = Browser::new(&app).ok("GET", &format!("/api/share/{link}"), None).await;
    assert_eq!(share["kind"], "payslip");
    let audited = |action: &'static str| {
        let (db, cid) = (db.clone(), cid.clone());
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE company_id = $1::uuid AND action = $2")
                .bind(cid)
                .bind(action)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    assert_eq!(audited("payroll.payslips_sent").await, 1);

    // --- Certificates: Ravi asks for a salary certificate for his bank and an experience certificate ------------
    let asked = me
        .ok("POST", &p("people/me/certificates"), Some(json!({ "kind": "salary", "addressee": "Emirates NBD" })))
        .await;
    let (status, err) = me.call("POST", &p("people/me/certificates"), Some(json!({ "kind": "salary" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("already_requested")));
    let other = me.ok("POST", &p("people/me/certificates"), Some(json!({ "kind": "experience" }))).await;
    let list = ceo.ok("GET", &p("people"), None).await;
    let row = list.as_array().unwrap().iter().find(|x| x["id"] == rid.as_str()).unwrap();
    assert_eq!(row["certificate_requests"], 2);
    let bell = ceo.ok("GET", &p("notifications?notices=true"), None).await;
    assert_eq!(bell["hr_documents"]["certificates"], 2);
    let issue = json!({ "kind": "salary", "request_id": asked["id"] });
    assert_eq!(
        hr.call("POST", &p(&format!("people/{rid}/certificates")), Some(issue.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, pdf) = {
        use http_body_util::BodyExt;
        let req = ceo.request("POST", &p(&format!("people/{rid}/certificates")), &issue.to_string(), true);
        let res = tower::ServiceExt::oneshot(ceo.app.clone(), req).await.unwrap();
        (res.status(), res.into_body().collect().await.unwrap().to_bytes().to_vec())
    };
    assert_eq!(status, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF"));
    let (status, err) = ceo.call("POST", &p(&format!("people/{rid}/certificates")), Some(issue)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_requested")), "answered once");
    // The experience certificate needs the contract's end: HR refuses the request, with a reason he sees.
    let reject = p(&format!("people/{rid}/certificates/{}/reject", other["id"].as_str().unwrap()));
    ceo.ok("POST", &reject, Some(json!({ "note": "Issued at the end of your contract" }))).await;
    let mine = me.ok("GET", &p("people/me"), None).await;
    let certs = mine["certificates"].as_array().unwrap();
    let salary = certs.iter().find(|c| c["kind"] == "salary").unwrap();
    assert_eq!(
        (salary["status"].as_str(), salary["number"].as_i64(), salary["addressee"].as_str()),
        (Some("issued"), Some(1), Some("Emirates NBD"))
    );
    let refused = certs.iter().find(|c| c["kind"] == "experience").unwrap();
    assert_eq!(
        (refused["status"].as_str(), refused["note"].as_str()),
        (Some("rejected"), Some("Issued at the end of your contract"))
    );
    let mine_pdf = p(&format!("people/me/certificates/{}", salary["id"].as_str().unwrap()));
    let (status, again) = bytes_of(&me, &mine_pdf).await;
    assert!(status == StatusCode::OK && again.starts_with(b"%PDF"));
    let refused_pdf = p(&format!("people/me/certificates/{}", refused["id"].as_str().unwrap()));
    assert_eq!(bytes_of(&me, &refused_pdf).await.0, StatusCode::NOT_FOUND);
    let (mut lina_b, lina_user) =
        join_mailed(&app, &mut ceo, &base, &inbox, &format!("lina-{run}@payroll.ae"), "employee").await;
    let mut lina_hr = ceo.ok("GET", &p(&format!("people/{lid}")), None).await;
    lina_hr["user_id"] = json!(lina_user);
    ceo.ok("PUT", &p(&format!("people/{lid}")), Some(lina_hr)).await;
    assert_eq!(bytes_of(&lina_b, &mine_pdf).await.0, StatusCode::NOT_FOUND, "someone else's certificate");
    assert_eq!(lina_b.ok("GET", &p("people/me"), None).await["certificates"], json!([]));
    for (action, n) in
        [("people.certificate_requested", 2), ("people.certificate_issued", 1), ("people.certificate_rejected", 1)]
    {
        assert_eq!(audited(action).await, n, "{action}");
    }
    let mut old = person("Old", "403", "IN", "2020-01-01", "5000", "0", None);
    old["end_date"] = json!("2026-01-31");
    let old = ceo.ok("POST", &p("employees"), Some(old)).await;
    let path = p(&format!("people/{}/certificates", old["id"].as_str().unwrap()));
    let (status, err) = ceo.call("POST", &path, Some(json!({ "kind": "salary" }))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("employee_left")),
        "a leaver's is an experience certificate"
    );
    // Who joins tomorrow is not employed yet: no certificate says so, and no number is used. From the joining day it does.
    let day = |n: i64| (fiscenvo::invoices::today() + time::Duration::days(n)).to_string();
    let coming = person("Coming", "404", "IN", &day(1), "5000", "0", None);
    let mut coming = ceo.ok("POST", &p("employees"), Some(coming)).await;
    let id = coming["id"].as_str().unwrap().to_string();
    let path = p(&format!("people/{id}/certificates"));
    let (status, err) = ceo.call("POST", &path, Some(json!({ "kind": "salary" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("not_joined_yet")));
    assert_eq!(ceo.ok("GET", &path, None).await, json!([]), "nothing is numbered");
    coming["joining_date"] = json!(day(0));
    ceo.ok("PUT", &p(&format!("employees/{id}")), Some(coming)).await;
    let made = ceo.call("POST", &path, Some(json!({ "kind": "salary" }))).await.0;
    assert_eq!(made, StatusCode::OK);
}

// ---------------------------------------------------------------------------------------------------------------------
// Through the bank (docs/PAYROLL.md "Through the bank"), against a fake bank bridge (docs/BANK-CONNECTORS.md)
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct FakeBank {
    calls: Vec<(String, Value)>,
    /// The next answers to `payroll_files` (status, body); `processing` after them.
    sends: std::collections::VecDeque<(u16, Value)>,
    status: Option<Value>,
    wps_refused: bool,
    /// The next status answer comes after the company's key version moved on (a rotation meanwhile).
    rotate: Option<(sqlx::PgPool, String)>,
}

type Bank = std::sync::Arc<std::sync::Mutex<FakeBank>>;

/// A bridge with one sandbox provider offering statements, payroll files, the WPS status and wage verification.
async fn fake_bridge(bank: Bank) -> String {
    use axum::Json;
    use axum::routing::{get, post};
    let answer = |bank: &Bank, path: &'static str| {
        let bank = bank.clone();
        post(move |Json(body): Json<Value>| {
            let mut b = bank.lock().unwrap();
            b.calls.push((path.into(), body));
            let rotate = if path == "status" { b.rotate.take() } else { None };
            let (status, out) = match path {
                "payroll_files" => {
                    b.sends.pop_front().unwrap_or((200, json!({ "status": "processing", "reference": "REF-1" })))
                }
                "status" => (200, b.status.clone().unwrap_or(json!({ "status": "processing", "reference": "REF-1" }))),
                "wps_status" if b.wps_refused => {
                    (501, json!({ "error": "not_supported", "message": "no subscription" }))
                }
                "wps_status" => {
                    (200, json!({ "months": [{ "month": "2026-11", "status": "paid", "date": "2026-12-01" }] }))
                }
                _ => (
                    200,
                    json!({ "employees": [
                    { "emirates_id": "784199012345671", "active": true, "wage": "9000.00" },
                    { "emirates_id": "784199912345679", "unified_number": "61234567", "active": true }] }),
                ),
            };
            async move {
                if let Some((db, cid)) = rotate {
                    sqlx::query("UPDATE companies SET key_version = key_version + 1 WHERE id = $1::uuid")
                        .bind(cid)
                        .execute(&db)
                        .await
                        .unwrap();
                }
                (StatusCode::from_u16(status).unwrap(), Json(out))
            }
        })
    };
    let router = axum::Router::new()
        .route(
            "/v1/providers",
            get(|| async {
                Json(json!({ "providers": [{ "id": "demo", "name": "Demo Bank", "country": "AE", "auth": "credentials",
                    "fields": [], "features": ["statements", "payroll_files", "wps_status", "wage_verification"], "sandbox": true }] }))
            }),
        )
        .route("/v1/connections", post(|| async { Json(json!({ "status": "connected", "connection": "conn-1" })) }))
        .route(
            "/v1/accounts",
            post(|| async {
                Json(json!({ "accounts": [{ "id": "acc-aed", "name": "Current", "currency": "AED" },
                                          { "id": "acc-usd", "name": "Dollar", "currency": "USD" }] }))
            }),
        )
        .route("/v1/connections/revoke", post(|| async { Json(json!({ "ok": true })) }))
        .route("/v1/payroll_files", answer(&bank, "payroll_files"))
        .route("/v1/payroll_files/status", answer(&bank, "status"))
        .route("/v1/wps_status", answer(&bank, "wps_status"))
        .route("/v1/wage_verification", answer(&bank, "wage_verification"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

fn sent(bank: &Bank) -> Vec<Value> {
    bank.lock().unwrap().calls.iter().filter(|c| c.0 == "payroll_files").map(|c| c.1.clone()).collect()
}

/// A company with WPS details, two employees and an approved run for `month`; returns (base, run id).
async fn approved_run(b: &mut Browser, base: &str, month: &str) -> String {
    let r = b.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": month }))).await;
    let id = r["id"].as_str().unwrap().to_string();
    b.approve_payroll(&format!("{base}/payroll/runs/{id}")).await;
    id
}

#[tokio::test]
async fn payroll_through_the_bank() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let bank = Bank::default();
    let mut cfg = test_config(url);
    cfg.bank_bridge = Some(fiscenvo::bankfeeds::Bridge { url: fake_bridge(bank.clone()).await, token: "t".into() });
    let app = app(AppState::new(db.clone(), cfg));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@paybank.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "1234567", "routing_code": "803320101" })),
    )
    .await;
    for (name, person, eid, basic) in
        [("Ravi Kumar", "12345678", "784-1990-1234567-1", 6000), ("Lena Haddad", "12345679", "784199012345672", 9000)]
    {
        let mut e = employee(name, person, "2024-01-01", basic);
        e["emirates_id"] = json!(eid);
        ceo.ok("POST", &format!("{base}/employees"), Some(e)).await;
    }
    let nov = approved_run(&mut ceo, &base, "2026-11").await;

    // Nothing shows before a connection offers it.
    let pb = format!("{base}/payroll/bank");
    let v = ceo.ok("GET", &pb, None).await;
    assert_eq!((v["connections"].as_array().map(Vec::len), v["features"].clone()), (Some(0), json!([])));
    let feed = ceo.ok("POST", &format!("{base}/bank-feeds"), Some(json!({ "provider": "demo" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{base}/bank-feeds/{feed}/accounts"), None).await;
    let v = ceo.ok("GET", &pb, None).await;
    assert_eq!(v["connections"][0]["features"], json!(["payroll_files", "wps_status", "wage_verification"]), "{v}");
    assert_eq!(v["features"], json!([]), "not chosen yet");

    // Settings: an AED account of this connection, the employer at MOHRE.
    let set = |c: Value, account: &str| json!({ "connection": c, "account": account, "registration_number": "c0099900011122233344", "emirates_id": "784-1985-1234567-1" });
    let (s, e) = ceo.call("PUT", &format!("{pb}/settings"), Some(set(json!(feed), "acc-usd"))).await;
    assert_eq!((s, e["fields"]["account"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("other_currency")));
    let (s, e) = ceo.call("PUT", &format!("{pb}/settings"), Some(set(json!(uuid::Uuid::new_v4()), "acc-aed"))).await;
    assert_eq!((s, e["fields"]["connection"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let v = ceo.ok("PUT", &format!("{pb}/settings"), Some(set(json!(feed), "acc-aed"))).await;
    assert_eq!(
        (v["settings"]["registration_number"].as_str(), v["settings"]["emirates_id"].as_str(), v["sandbox"].as_bool()),
        (Some("C0099900011122233344"), Some("784198512345671"), Some(true))
    );
    assert_eq!(v["features"], json!(["payroll_files", "wps_status", "wage_verification"]));
    // Saving the WPS details keeps the bank.
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "1234567", "routing_code": "803320101" })),
    )
    .await;
    assert_eq!(ceo.ok("GET", &pb, None).await["settings"]["account"], "acc-aed");

    // Who may send: owners and admins in a session, or a token with the full scope.
    let submit = |id: &str| format!("{base}/payroll/runs/{id}/bank/submit");
    let body = json!({ "mode": "sandbox" });
    // Sending an unanswered file again names it.
    let resend = |f: &Value| json!({ "mode": "sandbox", "file_id": f["id"] });
    let (mut acc, _) = join(&app, &mut ceo, &base, &format!("acc-{run}@paybank.ae"), "accountant").await;
    let (mut viewer, _) = join(&app, &mut ceo, &base, &format!("view-{run}@paybank.ae"), "viewer").await;
    for b in [&mut acc, &mut viewer] {
        assert_eq!(b.call("POST", &submit(&nov), Some(body.clone())).await.0, StatusCode::FORBIDDEN);
        assert_eq!(b.call("GET", &pb, None).await.0, StatusCode::FORBIDDEN);
    }
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let write = ceo
        .ok("POST", &format!("{base}/tokens"), Some(json!({ "name": "W", "scope": "write", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let mut api = Browser::new(&app);
    for path in [submit(&nov), format!("{pb}/wps-status"), format!("{base}/payroll/runs/{nov}/bank/status")] {
        let mut req = api.request("POST", &path, &body.to_string(), false);
        req.headers_mut().insert("authorization", format!("Bearer {write}").parse().unwrap());
        let (s, e) = api.send(req).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::FORBIDDEN, Some("insufficient_scope")), "{path}");
    }
    // Another company never reaches this run or this connection.
    let mut other = Browser::new(&app);
    other.register("Omar", &format!("other-{run}@paybank.ae"), "correct horse battery staple").await;
    let theirs = company(&mut other).await;
    let (s, _) = other.call("POST", &submit(&nov), Some(body.clone())).await;
    assert!(matches!(s, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND), "{s}");
    let (s, _) = other.call("POST", &format!("{theirs}/payroll/runs/{nov}/bank/submit"), Some(body.clone())).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, e) = other.call("PUT", &format!("{theirs}/payroll/bank/settings"), Some(set(json!(feed), "acc-aed"))).await;
    assert_eq!((s, e["fields"]["connection"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    // The confirmation must name the bank as it is; the date is today or up to 30 days ahead; drafts never go.
    let (s, e) = ceo.call("POST", &submit(&nov), Some(json!({ "mode": "live" }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_mode_changed")));
    let (s, e) = ceo.call("POST", &submit(&nov), Some(json!({ "mode": "sandbox", "value_date": "2020-01-01" }))).await;
    assert_eq!((s, e["fields"]["value_date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    let dec = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-12" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, e) = ceo.call("POST", &submit(&dec), Some(body.clone())).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("not_approved")));
    assert!(sent(&bank).is_empty(), "nothing left yet");

    // Sent once: the file's id is the idempotency key; a second press returns it without a second instruction.
    let f = ceo.ok("POST", &submit(&nov), Some(body.clone())).await;
    assert_eq!(
        (f["status"].as_str(), f["reference"].as_str(), f["sandbox"].as_bool()),
        (Some("processing"), Some("REF-1"), Some(true))
    );
    let again = ceo.ok("POST", &submit(&nov), Some(body.clone())).await;
    assert_eq!(again["id"], f["id"]);
    let calls = sent(&bank);
    assert_eq!(calls.len(), 1, "never a second instruction");
    let c = &calls[0];
    assert_eq!(
        (c["idempotency_key"].clone(), c["account"].as_str(), c["purpose"].as_str()),
        (f["id"].clone(), Some("acc-aed"), Some("salary"))
    );
    assert_eq!(c["connection"], "conn-1");
    let sif = c["content"].as_str().unwrap();
    assert_eq!(sif.lines().filter(|l| l.starts_with("EDR,")).count(), 2);
    assert!(sif.lines().last().unwrap().starts_with("SCR,0000001234567,803320101,"), "{sif}");
    assert!(c["file_name"].as_str().unwrap().ends_with(".SIF"));

    // Followed: row 2 was refused by the bank, named by the run's line.
    bank.lock().unwrap().status = Some(json!({ "status": "partial", "reference": "REF-1", "records": [
        { "row": 1, "status": "completed" }, { "row": 2, "status": "rejected", "code": "INVALID_ACCOUNT" }] }));
    let f = ceo.ok("POST", &format!("{base}/payroll/runs/{nov}/bank/status"), None).await;
    assert_eq!(f["status"], "partial");
    let r = ceo.ok("GET", &format!("{base}/payroll/runs/{nov}"), None).await;
    assert_eq!(r["bank_file"]["records"][1]["name"], r["lines"][1]["name"]);
    assert_eq!(r["bank_file"]["records"][1]["code"], "INVALID_ACCOUNT");
    let n = bank.lock().unwrap().calls.len();
    ceo.ok("POST", &format!("{base}/payroll/runs/{nov}/bank/status"), None).await;
    assert_eq!(bank.lock().unwrap().calls.len(), n, "a final answer is not asked again");
    // The audit log names ids only: no IBAN, amount or name.
    let logged: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_log WHERE company_id = $1::uuid AND action LIKE 'payroll.bank%'",
    )
    .bind(base.trim_start_matches("/api/companies/"))
    .fetch_all(&db)
    .await
    .unwrap();
    let told = common::without_ids(&logged.join(" "));
    assert!(!logged.is_empty() && ["AE07", "8500", "Ravi"].iter().all(|x| !told.contains(x)), "{logged:?}");

    // No answer: sent and unknown. Sending again asks the bank first, which has it: nothing goes a second time.
    let oct = approved_run(&mut ceo, &base, "2026-10").await;
    bank.lock().unwrap().sends.push_back((502, json!({ "error": "provider_unavailable", "message": "timeout" })));
    let f = ceo.ok("POST", &submit(&oct), Some(body.clone())).await;
    assert_eq!(f["status"], "unknown");
    let n = sent(&bank).len();
    bank.lock().unwrap().status = Some(json!({ "status": "processing", "reference": "REF-2" }));
    let f2 = ceo.ok("POST", &submit(&oct), Some(resend(&f))).await;
    assert_eq!((f2["id"].clone(), f2["status"].as_str(), sent(&bank).len()), (f["id"].clone(), Some("processing"), n));
    let asked = bank.lock().unwrap().calls.iter().rev().find(|c| c.0 == "status").unwrap().1.clone();
    assert_eq!(asked["idempotency_key"], f["id"]);

    // Refused: nothing paid, and a new file is a new instruction.
    let sep = approved_run(&mut ceo, &base, "2026-09").await;
    bank.lock().unwrap().sends.push_back((400, json!({ "error": "invalid_request", "message": "content" })));
    let f = ceo.ok("POST", &submit(&sep), Some(body.clone())).await;
    assert_eq!((f["status"].as_str(), f["code"].as_str()), (Some("rejected"), Some("bank_invalid_request")));
    let f2 = ceo.ok("POST", &submit(&sep), Some(body.clone())).await;
    assert_ne!(f2["id"], f["id"]);
    assert_eq!(f2["status"], "processing");

    // The bank has nothing under the key: too soon after it was sent to be sure, then the same file under the same key.
    let jul = approved_run(&mut ceo, &base, "2026-07").await;
    bank.lock().unwrap().sends.push_back((502, json!({ "error": "provider_unavailable", "message": "timeout" })));
    let f = ceo.ok("POST", &submit(&jul), Some(body.clone())).await;
    assert_eq!(f["status"], "unknown");
    bank.lock().unwrap().status = Some(json!({ "status": "not_found", "reference": "REF-3" }));
    let n = sent(&bank).len();
    let (s, e) = ceo.call("POST", &submit(&jul), Some(resend(&f))).await;
    assert_eq!((s, e["error"].as_str(), sent(&bank).len()), (StatusCode::CONFLICT, Some("bank_file_unconfirmed"), n));
    let earlier = "UPDATE payroll_bank_files SET sent_at = now() - interval '20 minutes' WHERE run_id = $1::uuid";
    sqlx::query(earlier).bind(&jul).execute(&db).await.unwrap();
    // A copy the bank refuses leaves the file as it was: the refusal may answer a duplicate of a first one it paid.
    bank.lock().unwrap().sends.push_back((400, json!({ "error": "invalid_request", "message": "duplicate" })));
    let (s, e) = ceo.call("POST", &submit(&jul), Some(resend(&f))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bank_invalid_request")));
    assert_eq!(ceo.ok("GET", &format!("{base}/payroll/runs/{jul}"), None).await["bank_file"]["status"], "unknown");
    let refused: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE action = 'payroll.bank_file_sent' AND details->>'refused' IS NOT NULL \
         AND details->>'run_id' = $1",
    )
    .bind(&jul)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        refused,
        [json!({ "run_id": jul, "file_id": f["id"], "status": "unknown", "refused": "bank_invalid_request" })],
        "the refused copy is audited"
    );
    let (s, e) = ceo.call("POST", &submit(&jul), Some(resend(&f))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_unconfirmed")), "just sent again");
    sqlx::query(earlier).bind(&jul).execute(&db).await.unwrap();
    let f2 = ceo.ok("POST", &submit(&jul), Some(resend(&f))).await;
    assert_eq!((f2["id"].clone(), f2["status"].as_str()), (f["id"].clone(), Some("processing")));
    let copies: Vec<Value> = sent(&bank).into_iter().filter(|c| c["idempotency_key"] == f["id"]).collect();
    assert_eq!(copies.len(), 3, "the first, the refused copy and the one taken");
    assert!(copies.iter().all(|c| c["content"] == copies[0]["content"]), "exactly the same file");

    // Paid by hand while the bank's answer is unknown: never sent again (the bank might pay it twice).
    let aug = approved_run(&mut ceo, &base, "2026-08").await;
    bank.lock().unwrap().sends.push_back((502, json!({ "error": "provider_unavailable", "message": "timeout" })));
    assert_eq!(ceo.ok("POST", &submit(&aug), Some(body.clone())).await["status"], "unknown");
    ceo.ok("POST", &format!("{base}/payroll/runs/{aug}/paid"), Some(json!({ "date": "2026-09-01" }))).await;
    let n = sent(&bank).len();
    let (s, e) = ceo.call("POST", &submit(&aug), Some(body.clone())).await;
    assert_eq!((s, e["error"].as_str(), sent(&bank).len()), (StatusCode::CONFLICT, Some("not_approved"), n));

    // Automation asks about files the bank has not finished with, never sends one.
    sqlx::query("UPDATE payroll_bank_files SET updated_at = now() - interval '20 minutes' WHERE run_id = $1::uuid")
        .bind(&oct)
        .execute(&db)
        .await
        .unwrap();
    bank.lock().unwrap().status = Some(json!({ "status": "completed", "reference": "REF-1" }));
    let before = sent(&bank).len();
    let auto = ceo.ok("POST", &format!("{base}/automation/run"), None).await;
    assert_eq!(auto["payroll_bank"]["checked"], 1, "{auto}");
    assert_eq!(sent(&bank).len(), before);
    assert_eq!(ceo.ok("GET", &format!("{base}/payroll/runs/{oct}"), None).await["bank_file"]["status"], "completed");

    // The ministry: the WPS status in the WPS monitor, its worker list against the employees.
    let v = ceo.ok("POST", &format!("{pb}/wps-status"), None).await;
    assert_eq!(v["wps_status"]["months"][0]["status"], "paid");
    let c = bank.lock().unwrap().calls.iter().rev().find(|c| c.0 == "wps_status").unwrap().1.clone();
    assert_eq!(
        (c["registration_number"].as_str(), c["emirates_id"].as_str()),
        (Some("C0099900011122233344"), Some("784198512345671"))
    );
    let wps = ceo.ok("GET", &format!("{base}/payroll/wps-compliance?year=2026"), None).await;
    assert_eq!(wps["months"][10]["ministry"]["status"], "paid", "{wps}");
    let v = ceo.ok("POST", &format!("{pb}/employees"), None).await;
    let kinds: Vec<(&str, Option<&str>)> = v["wage_check"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["kind"].as_str().unwrap(), i["name"].as_str()))
        .collect();
    assert_eq!(kinds, [("wage", Some("Ravi Kumar")), ("missing", None), ("extra", Some("Lena Haddad"))], "{v}");

    // A bank that turns a service off for this client: refused once, then hidden.
    bank.lock().unwrap().wps_refused = true;
    let (s, e) = ceo.call("POST", &format!("{pb}/wps-status"), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_not_supported")));
    let v = ceo.ok("GET", &pb, None).await;
    assert_eq!(v["features"], json!(["payroll_files", "wage_verification"]));
    let n = bank.lock().unwrap().calls.len();
    let (s, e) = ceo.call("POST", &format!("{pb}/wps-status"), None).await;
    assert_eq!(
        (s, e["error"].as_str(), bank.lock().unwrap().calls.len()),
        (StatusCode::CONFLICT, Some("not_supported"), n)
    );
    // Loading the accounts again asks the bank again.
    ceo.ok("POST", &format!("{base}/bank-feeds/{feed}/accounts"), None).await;
    assert!(ceo.ok("GET", &pb, None).await["features"].as_array().unwrap().contains(&json!("wps_status")));
}

/// A leaver's last month is paid once, whichever is approved first: an AED 6,000 employee leaving on 15 April whose
/// approved settlement pays 15 salary days (AED 3,000) cannot be paid them again by April's run, which leaves them out
/// once created again; days April's approved run already paid cannot be paid again by a settlement.
#[tokio::test]
async fn a_leavers_last_month_is_paid_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("once-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let rami =
        ceo.ok("POST", &p("employees"), Some(person("Rami", "301", "IN", "2024-01-01", "4000", "2000", None))).await;
    let sara =
        ceo.ok("POST", &p("employees"), Some(person("Sara", "302", "IN", "2024-01-01", "4000", "2000", None))).await;
    let settle = |e: &Value, days: u32| json!({ "employee_id": e["id"], "last_day": "2026-04-15", "reason": "resignation", "leave_days": "0", "salary_days": days });
    let april = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-04" }))).await;
    let may = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-05" }))).await;
    // A partial settlement for a mid-month joiner leaves only the earlier five days on payroll.
    let ali =
        ceo.ok("POST", &p("employees"), Some(person("Ali", "303", "IN", "2026-04-06", "4000", "2000", None))).await;
    assert_eq!(
        ceo.call("POST", &p("payroll/settlements"), Some(settle(&ali, 11))).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let partial = ceo.ok("POST", &p("payroll/settlements"), Some(settle(&ali, 5))).await;
    ceo.approve_payroll(&p(&format!("payroll/runs/{}", partial["id"].as_str().unwrap()))).await;
    // Rami's settlement pays his 15 days of April: 6,000 × 15 / 30.
    let rs = ceo.ok("POST", &p("payroll/settlements"), Some(settle(&rami, 15))).await;
    assert_eq!(dec(&rs["settlement"]["salary"]), Decimal::from(3000));
    ceo.approve_payroll(&p(&format!("payroll/runs/{}", rs["id"].as_str().unwrap()))).await;
    let (status, err) = ceo.try_approve_payroll(&p(&format!("payroll/runs/{}", april["id"].as_str().unwrap()))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("salary_paid_by_settlement")), "{err}");
    // A later month's draft is stale too, even though its salary dates never intersect April's.
    let (status, err) = ceo.try_approve_payroll(&p(&format!("payroll/runs/{}", may["id"].as_str().unwrap()))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("salary_paid_by_settlement")));
    // Sara's draft settlement would pay her 15 days too; April's run, made again, leaves Rami out and pays her.
    let ss = ceo.ok("POST", &p("payroll/settlements"), Some(settle(&sara, 15))).await;
    assert!(
        ceo.call("DELETE", &p(&format!("payroll/runs/{}", april["id"].as_str().unwrap())), None).await.0.is_success()
    );
    let april = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-04" }))).await;
    let lines = april["lines"].as_array().unwrap();
    assert!(lines.iter().all(|l| l["employee_id"] != rami["id"]), "{april}");
    assert_eq!(dec(&line_of(&april, &sara).1["fixed_paid"]), Decimal::from(6000));
    assert_eq!(dec(&line_of(&april, &ali).1["fixed_paid"]), Decimal::from(1000));
    ceo.approve_payroll(&p(&format!("payroll/runs/{}", april["id"].as_str().unwrap()))).await;
    let (status, err) = ceo.try_approve_payroll(&p(&format!("payroll/runs/{}", ss["id"].as_str().unwrap()))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("salary_paid_by_run")), "{err}");
    assert!(ceo.call("DELETE", &p(&format!("payroll/runs/{}", ss["id"].as_str().unwrap())), None).await.0.is_success());
    let (status, err) = ceo.call("POST", &p("payroll/settlements"), Some(settle(&sara, 1))).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("salary_paid_by_run")),
        "April's run paid her whole month"
    );
    assert!(err["message"].as_str().unwrap().contains("2026-04-15 to 2026-04-15"), "{err}");
    // April's run paid her 16–30 April, after her last day: the settlement recovers 6,000 × 15 / 30.
    let ss = ceo.ok("POST", &p("payroll/settlements"), Some(settle(&sara, 0))).await;
    let items = &ss["lines"][0]["deduction_items"];
    assert_eq!(
        (items[0]["kind"].as_str(), dec(&items[0]["amount"])),
        (Some("overpayment"), Decimal::from(3000)),
        "{ss}"
    );
    assert_eq!(ss["settlement"]["overpaid_days"], 15);
    assert_eq!(dec(&ss["lines"][0]["net"]), dec(&ss["settlement"]["gratuity"]) - Decimal::from(3000), "{ss}");
    ceo.approve_payroll(&p(&format!("payroll/runs/{}", ss["id"].as_str().unwrap()))).await;
    // Rami's April salary was paid once: by his settlement.
    let runs = ceo.ok("GET", &p("payroll/runs"), None).await;
    assert_eq!(runs.as_array().unwrap().iter().filter(|r| r["status"] == "approved").count(), 4, "{runs}");
}

/// A leaver whose month's run paid 25 of April's 30 days (5 unpaid days typed on the run, so not dated) and who left on
/// 20 April. Had the unpaid days been 26–30 April, 5 of the 25 paid days are overpaid: 5,000 × 5 / 25 = 1,000. Had they
/// been 1–5 April, 10 are: 2,000. Only the 1,000 overpaid either way comes off the settlement (Art. 25(1)(b): a
/// deduction from a leaver's pay needs its basis); the other 1,000 is shown, and the user deducts it by hand when the
/// days fell before the last day.
#[tokio::test]
async fn undated_unpaid_days_are_never_deducted_from_a_leaver() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("leave-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let maya =
        ceo.ok("POST", &p("employees"), Some(person("Maya", "305", "IN", "2024-01-01", "4000", "2000", None))).await;
    let omar =
        ceo.ok("POST", &p("employees"), Some(person("Omar", "306", "IN", "2024-01-01", "4000", "2000", None))).await;
    let april = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-04" }))).await;
    let rid = april["id"].as_str().unwrap();
    let lines = json!({ "lines": [{ "employee_id": maya["id"], "leave_days": 5 }, { "employee_id": omar["id"], "leave_days": 5 }] });
    let april = ceo.ok("PUT", &p(&format!("payroll/runs/{rid}")), Some(lines)).await;
    assert_eq!(dec(&line_of(&april, &maya).1["fixed_paid"]), Decimal::from(5000), "{april}");
    ceo.approve_payroll(&p(&format!("payroll/runs/{rid}"))).await;

    let settle = |e: &Value, deductions: Value| {
        json!({ "employee_id": e["id"], "last_day": "2026-04-20", "reason": "resignation", "leave_days": "0",
                "deductions": deductions })
    };
    let ss = ceo.ok("POST", &p("payroll/settlements"), Some(settle(&maya, json!([])))).await;
    let items = ss["lines"][0]["deduction_items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{ss}");
    assert_eq!((items[0]["kind"].as_str(), dec(&items[0]["amount"])), (Some("overpayment"), Decimal::from(1000)));
    assert_eq!(ss["settlement"]["overpaid_days"], 5);
    assert_eq!(dec(&ss["settlement"]["undated_overpayment"]), Decimal::from(1000), "{ss}");

    // The days fell on 1–5 April: the user deducts the rest, 2,000 in all.
    let rest = json!([{ "kind": "overpayment", "amount": "1000", "note": "Unpaid leave 1–5 April" }]);
    let ss = ceo.ok("POST", &p("payroll/settlements"), Some(settle(&omar, rest))).await;
    let total: Decimal = ss["lines"][0]["deduction_items"].as_array().unwrap().iter().map(|d| dec(&d["amount"])).sum();
    assert_eq!(total, Decimal::from(2000), "{ss}");
}

/// Unpaid days typed on a run beside its approved timesheet have no date either: April's run pays Maya and Omar (6,000
/// a month) 25 of 30 days, Maya's 5 unpaid days all typed (her timesheet has none), Omar's 2 dated in his timesheet (6–7
/// April) and 3 typed. Both leave on 20 April. Maya: only the 5 days paid beyond 20 earned come off, 1,000, and the
/// 1,000 more if her days fell before it is shown. Omar: 18 days earned (20 less his 2 dated), 7 overpaid, 1,400; his 3
/// typed days, 600 more, are shown (Art. 25(1)(b): a deduction from a leaver's pay needs its basis).
#[tokio::test]
async fn undated_unpaid_days_beside_a_timesheet_are_never_deducted_from_a_leaver() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("sheet-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let maya =
        ceo.ok("POST", &p("employees"), Some(person("Maya", "305", "IN", "2024-01-01", "4000", "2000", None))).await;
    let omar =
        ceo.ok("POST", &p("employees"), Some(person("Omar", "306", "IN", "2024-01-01", "4000", "2000", None))).await;
    let leave = json!({ "employee_id": omar["id"], "kind": "unpaid", "from": "2026-04-06", "to": "2026-04-07" });
    ceo.ok("POST", &p("attendance/leave"), Some(leave)).await;
    for e in [&maya, &omar] {
        let id = e["id"].as_str().unwrap();
        ceo.ok("POST", &p(&format!("attendance/timesheets/{id}/approve")), Some(json!({ "month": "2026-04" }))).await;
    }
    let april = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-04" }))).await;
    let rid = april["id"].as_str().unwrap();
    let lines = json!({ "lines": [{ "employee_id": maya["id"], "leave_days": 5 }, { "employee_id": omar["id"], "leave_days": 3 }] });
    ceo.ok("PUT", &p(&format!("payroll/runs/{rid}")), Some(lines)).await;
    let april = ceo
        .ok(
            "POST",
            &p(&format!("payroll/runs/{rid}/attendance")),
            Some(json!({ "employee_ids": [maya["id"], omar["id"]] })),
        )
        .await;
    for e in [&maya, &omar] {
        let l = line_of(&april, e).1;
        assert_eq!((l["leave_days"].as_u64(), dec(&l["fixed_paid"])), (Some(5), Decimal::from(5000)), "{l}");
        assert!(l["attendance"].is_object(), "{l}");
    }
    ceo.approve_payroll(&p(&format!("payroll/runs/{rid}"))).await;

    for (e, deducted, days, shown) in [(&maya, 1000, 5, 1000), (&omar, 1400, 7, 600)] {
        let settle =
            json!({ "employee_id": e["id"], "last_day": "2026-04-20", "reason": "resignation", "leave_days": "0" });
        let ss = ceo.ok("POST", &p("payroll/settlements"), Some(settle)).await;
        let items = ss["lines"][0]["deduction_items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{ss}");
        assert_eq!(
            (items[0]["kind"].as_str(), dec(&items[0]["amount"])),
            (Some("overpayment"), Decimal::from(deducted))
        );
        assert_eq!(ss["settlement"]["overpaid_days"], days, "{ss}");
        assert_eq!(dec(&ss["settlement"]["undated_overpayment"]), Decimal::from(shown), "{ss}");
    }
}

/// A line's unpaid days lowered below its timesheets' leave which of them stay unpaid unknown: only those that cannot have
/// fallen after the last day come off a leaver's pay (Art. 25(1)(b)). April, fixed pay 6,000, last day 20 April. Lina's
/// timesheet has 3 unpaid days on 6–8 April and 2 on 27–28 April, lowered to 2: the run paid 28 days (5,600), and the 2
/// kept may be the 27th and 28th, so 20 are earned, 8 overpaid, 1,600 deducted, and the 400 more if they fell before it
/// is shown. Sara's 5 are on 6–10 April, lowered to 2: those 2 fell before it whichever they are, 18 earned, 2,000.
#[tokio::test]
async fn unpaid_days_lowered_below_the_timesheets_are_deducted_only_where_certain() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("lowered-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let lina =
        ceo.ok("POST", &p("employees"), Some(person("Lina", "307", "IN", "2024-01-01", "4000", "2000", None))).await;
    let sara =
        ceo.ok("POST", &p("employees"), Some(person("Sara", "308", "IN", "2024-01-01", "4000", "2000", None))).await;
    for (e, from, to) in
        [(&lina, "2026-04-06", "2026-04-08"), (&lina, "2026-04-27", "2026-04-28"), (&sara, "2026-04-06", "2026-04-10")]
    {
        let leave = json!({ "employee_id": e["id"], "kind": "unpaid", "from": from, "to": to });
        ceo.ok("POST", &p("attendance/leave"), Some(leave)).await;
    }
    for e in [&lina, &sara] {
        let id = e["id"].as_str().unwrap();
        ceo.ok("POST", &p(&format!("attendance/timesheets/{id}/approve")), Some(json!({ "month": "2026-04" }))).await;
    }
    let april = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-04" }))).await;
    let rid = april["id"].as_str().unwrap();
    let applied = ceo
        .ok(
            "POST",
            &p(&format!("payroll/runs/{rid}/attendance")),
            Some(json!({ "employee_ids": [lina["id"], sara["id"]] })),
        )
        .await;
    for e in [&lina, &sara] {
        assert_eq!(line_of(&applied, e).1["leave_days"].as_u64(), Some(5), "{applied}");
    }
    let lines = json!({ "lines": [{ "employee_id": lina["id"], "leave_days": 2 }, { "employee_id": sara["id"], "leave_days": 2 }] });
    let april = ceo.ok("PUT", &p(&format!("payroll/runs/{rid}")), Some(lines)).await;
    for e in [&lina, &sara] {
        let l = line_of(&april, e).1;
        assert_eq!((l["leave_days"].as_u64(), dec(&l["fixed_paid"])), (Some(2), Decimal::from(5600)), "{l}");
        assert!(l["attendance"].is_object(), "{l}");
    }
    ceo.approve_payroll(&p(&format!("payroll/runs/{rid}"))).await;

    for (e, deducted, days, shown) in [(&lina, 1600, 8, Some(400)), (&sara, 2000, 10, None)] {
        let settle =
            json!({ "employee_id": e["id"], "last_day": "2026-04-20", "reason": "resignation", "leave_days": "0" });
        let ss = ceo.ok("POST", &p("payroll/settlements"), Some(settle)).await;
        let items = ss["lines"][0]["deduction_items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{ss}");
        assert_eq!(
            (items[0]["kind"].as_str(), dec(&items[0]["amount"])),
            (Some("overpayment"), Decimal::from(deducted)),
            "{ss}"
        );
        assert_eq!(ss["settlement"]["overpaid_days"], days, "{ss}");
        let undated = &ss["settlement"]["undated_overpayment"];
        assert_eq!(undated.as_str().map(|_| dec(undated)), shown.map(Decimal::from), "{ss}");
    }
}

/// A temporary contract ending six months in that the worker was kept on past is judged by the service actually given
/// (Art. 51(1)): joined 1 January 2025, contract end 30 June 2025, last day 31 March 2026, basic 10,000: 455 days,
/// 10,000 / 30 × 21 × 455 / 365 = 8,726.03; and the months run since accrue the provision.
#[tokio::test]
async fn a_temporary_contract_kept_on_past_a_year_earns_gratuity() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("temp-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let mut emp = person("Ravi", "304", "IN", "2025-01-01", "10000", "0", None);
    emp["end_date"] = json!("2026-03-31");
    let e = ceo.ok("POST", &p("employees"), Some(emp)).await;
    let mut profile = ceo.ok("GET", &p(&format!("people/{}", e["id"].as_str().unwrap())), None).await;
    profile["contract_type"] = json!("temporary");
    profile["contract_end"] = json!("2025-06-30");
    ceo.ok("PUT", &p(&format!("people/{}", e["id"].as_str().unwrap())), Some(profile)).await;
    let march = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-03" }))).await;
    assert!(line_of(&march, &e).1.get("temporary").is_none(), "{march}");
    let leaving = json!({ "employee_id": e["id"], "last_day": "2026-03-31", "reason": "contract_expiry",
                          "leave_days": "0" });
    let s = ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!(dec(&s["settlement"]["gratuity"]), Decimal::new(872603, 2), "{s}");
}

/// Connects the fake bank (provider `demo`) and chooses it, with its AED account, for salary files; returns the
/// connection's id.
async fn connect_bank(ceo: &mut Browser, base: &str) -> String {
    let feed = ceo.ok("POST", &format!("{base}/bank-feeds"), Some(json!({ "provider": "demo" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{base}/bank-feeds/{feed}/accounts"), None).await;
    let set = json!({ "connection": feed, "account": "acc-aed", "registration_number": "c0099900011122233344",
                      "emirates_id": "784-1985-1234567-1" });
    ceo.ok("PUT", &format!("{base}/payroll/bank/settings"), Some(set)).await;
    feed
}

/// A company paying two employees through the fake bank.
struct Wps {
    db: sqlx::PgPool,
    bank: Bank,
    ceo: Browser,
    base: String,
    cid: String,
    feed: String,
}

const PW: &str = "correct horse battery staple";

impl Wps {
    async fn new() -> Option<Self> {
        let url = std::env::var("DATABASE_URL_TEST").ok()?;
        fiscenvo::db::migrate(&url).await.unwrap();
        let db = fiscenvo::db::connect(&url).await.unwrap();
        let bank = Bank::default();
        let mut cfg = test_config(url);
        cfg.bank_bridge = Some(fiscenvo::bankfeeds::Bridge { url: fake_bridge(bank.clone()).await, token: "t".into() });
        let app = app(AppState::new(db.clone(), cfg));
        let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
        let mut ceo = Browser::new(&app);
        ceo.register("Aisha", &format!("wps-{run}@paybank.ae"), PW).await;
        let base = company(&mut ceo).await;
        let cid = base.rsplit('/').next().unwrap().to_string();
        let wps = json!({ "employer_id": "1234567", "routing_code": "803320101" });
        ceo.ok("PUT", &format!("{base}/payroll/settings"), Some(wps)).await;
        for (name, person, basic) in [("Ravi Kumar", "12345678", 6000), ("Lena Haddad", "12345679", 9000)] {
            ceo.ok("POST", &format!("{base}/employees"), Some(employee(name, person, "2024-01-01", basic))).await;
        }
        let feed = connect_bank(&mut ceo, &base).await;
        Some(Self { db, bank, ceo, base, cid, feed })
    }

    fn runs(&self, rest: &str) -> String {
        format!("{}/payroll/runs/{rest}", self.base)
    }

    /// The last status question to the bank.
    fn asked(&self) -> Value {
        self.bank.lock().unwrap().calls.iter().rev().find(|c| c.0 == "status").unwrap().1.clone()
    }

    /// Sends the run to the bank, whose answer is lost: the file stays `unknown`.
    async fn lost(&mut self, run: &str) -> Value {
        let lost = (502, json!({ "error": "provider_unavailable", "message": "timeout" }));
        self.bank.lock().unwrap().sends.push_back(lost);
        let f = self.ceo.ok("POST", &self.runs(&format!("{run}/bank/submit")), Some(sandbox())).await;
        assert_eq!(f["status"], "unknown");
        f
    }
}

fn sandbox() -> Value {
    json!({ "mode": "sandbox" })
}

/// WPS pays a UAE account (or an exchange house's card): a foreign IBAN, valid as it is, is no WPS account.
#[tokio::test]
async fn wps_pays_uae_accounts_only() {
    let Some(mut w) = Wps::new().await else { return };
    let mut abroad = employee("Hans Weber", "12345680", "2024-01-01", 7000);
    abroad["iban"] = json!("DE89370400440532013000");
    let (s, e) = w.ceo.call("POST", &format!("{}/employees", w.base), Some(abroad.clone())).await;
    assert_eq!((s, e["fields"]["iban"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_iban")));
    abroad["iban"] = json!("1234567890123456");
    w.ceo.ok("POST", &format!("{}/employees", w.base), Some(abroad)).await;
}

/// What goes to the bank is what the member confirmed: a resend confirmed for a file the bank refused meanwhile, or a new
/// file confirmed for an account the settings no longer name, sends nothing.
#[tokio::test]
async fn a_stale_bank_confirmation_sends_nothing_else() {
    let Some(mut w) = Wps::new().await else { return };
    let nov = approved_run(&mut w.ceo, &w.base, "2026-11").await;
    let f = w.lost(&nov).await;
    // The resend dialog is open while another member's check finds the file refused.
    w.bank.lock().unwrap().status = Some(json!({ "status": "rejected", "code": "BAD_FILE" }));
    assert_eq!(w.ceo.ok("POST", &w.runs(&format!("{nov}/bank/status")), None).await["status"], "rejected");
    let n = sent(&w.bank).len();
    let submit = w.runs(&format!("{nov}/bank/submit"));
    let (s, e) = w.ceo.call("POST", &submit, Some(json!({ "mode": "sandbox", "file_id": f["id"] }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_changed")), "{e}");
    // A new file's dialog named the connection, its account and the kind of bank; another member then moved payroll to
    // a second connection whose bank also calls its AED account `acc-aed`. Each part named must still stand.
    let first = w.feed.clone();
    let second = connect_bank(&mut w.ceo, &w.base).await;
    for (confirmed, refused) in [
        (json!({ "mode": "sandbox", "connection": first, "account": "acc-aed" }), "bank_file_changed"),
        (json!({ "mode": "sandbox", "connection": second, "account": "acc-usd" }), "bank_file_changed"),
        (json!({ "mode": "sandbox", "account": "acc-usd" }), "bank_file_changed"),
        (json!({ "mode": "live", "connection": second, "account": "acc-aed" }), "bank_mode_changed"),
    ] {
        let (s, e) = w.ceo.call("POST", &submit, Some(confirmed.clone())).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some(refused)), "{confirmed}: {e}");
    }
    assert_eq!(sent(&w.bank).len(), n, "nothing sent");
    // Confirmed as it stands: a new file, through the second connection.
    let now = json!({ "mode": "sandbox", "connection": second, "account": "acc-aed" });
    let f2 = w.ceo.ok("POST", &submit, Some(now)).await;
    assert_eq!((f2["status"].as_str(), f2["id"] != f["id"]), (Some("processing"), true), "{f2}");

    // A new file's dialog is open while another member's file goes unanswered. Confirmed a day later, the bank having
    // nothing under that file's key: nothing goes, neither a new instruction nor that file of another member's day.
    let oct = approved_run(&mut w.ceo, &w.base, "2026-10").await;
    let other = w.lost(&oct).await;
    sqlx::query("UPDATE payroll_bank_files SET sent_at = now() - interval '1 day' WHERE id = $1::uuid")
        .bind(other["id"].as_str().unwrap())
        .execute(&w.db)
        .await
        .unwrap();
    w.bank.lock().unwrap().status = Some(json!({ "status": "not_found" }));
    let n = sent(&w.bank).len();
    let submit = w.runs(&format!("{oct}/bank/submit"));
    let fresh =
        json!({ "mode": "sandbox", "account": "acc-aed", "value_date": fiscenvo::invoices::today().to_string() });
    let (s, e) = w.ceo.call("POST", &submit, Some(fresh)).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_changed")), "{e}");
    assert_eq!(sent(&w.bank).len(), n, "nothing sent");
    // Confirmed for that file: it goes again, under its key.
    let again = w.ceo.ok("POST", &submit, Some(json!({ "mode": "sandbox", "file_id": other["id"] }))).await;
    assert_eq!((&again["id"], sent(&w.bank).len()), (&other["id"], n + 1), "{again}");
}

/// A WPS file whose archived copy could not be kept never left: nothing records it downloaded, and the run may still go
/// through the bank.
#[tokio::test]
async fn a_failed_wps_download_records_nothing() {
    let Some(mut w) = Wps::new().await else { return };
    let nov = approved_run(&mut w.ceo, &w.base, "2026-11").await;
    let fail = format!("fail_sif_{}", fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>()));
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION {fail}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.company_id = '{}' THEN RAISE EXCEPTION 'storage down'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER {fail} BEFORE INSERT ON files FOR EACH ROW EXECUTE FUNCTION {fail}();",
        w.cid
    )))
    .execute(&w.db)
    .await
    .unwrap();
    let status = w.ceo.call("GET", &w.runs(&format!("{nov}/sif")), None).await.0;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP TRIGGER {fail} ON files; DROP FUNCTION {fail}();")))
        .execute(&w.db)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(w.ceo.ok("GET", &w.runs(&nov), None).await["sif_at"], Value::Null);
    assert_eq!(w.ceo.ok("POST", &w.runs(&format!("{nov}/bank/submit")), Some(sandbox())).await["status"], "processing");
}

/// The WPS file and the bank are two ways of paying a run, never both: a run whose file was downloaded is not sent
/// through the bank (nor one downloaded before runs kept that record), and a run the bank has gives no file.
#[tokio::test]
async fn wps_file_or_bank_never_both() {
    let Some(mut w) = Wps::new().await else { return };
    let nov = approved_run(&mut w.ceo, &w.base, "2026-11").await;
    w.ceo.ok("GET", &w.runs(&format!("{nov}/sif")), None).await;
    assert!(w.ceo.ok("GET", &w.runs(&nov), None).await["sif_at"].is_string());
    let (s, e) = w.ceo.call("POST", &w.runs(&format!("{nov}/bank/submit")), Some(sandbox())).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("sif_downloaded")));
    // Downloaded before runs kept that record: the audit log tells.
    let jun = approved_run(&mut w.ceo, &w.base, "2026-06").await;
    sqlx::query(
        "INSERT INTO audit_log (company_id, action, details) \
         VALUES ($1::uuid, 'payroll.sif_created', jsonb_build_object('run_id', $2::text))",
    )
    .bind(&w.cid)
    .bind(&jun)
    .execute(&w.db)
    .await
    .unwrap();
    let (s, e) = w.ceo.call("POST", &w.runs(&format!("{jun}/bank/submit")), Some(sandbox())).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("sif_downloaded")));
    assert!(sent(&w.bank).is_empty());
    // The bank first: no WPS file.
    let oct = approved_run(&mut w.ceo, &w.base, "2026-10").await;
    assert_eq!(w.ceo.ok("POST", &w.runs(&format!("{oct}/bank/submit")), Some(sandbox())).await["status"], "processing");
    let (s, e) = w.ceo.call("GET", &w.runs(&format!("{oct}/sif")), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_sent")));
    // Partly paid by the bank: still no file.
    w.bank.lock().unwrap().status = Some(json!({ "status": "partial", "reference": "REF-1" }));
    assert_eq!(w.ceo.ok("POST", &w.runs(&format!("{oct}/bank/status")), None).await["status"], "partial");
    let (s, e) = w.ceo.call("GET", &w.runs(&format!("{oct}/sif")), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_sent")));
    // Asked at the same moment: whichever comes second finds the run held by the first (its lease, here held for it)
    // and is refused until the first is done, then refused for good by what the first recorded.
    let sep = approved_run(&mut w.ceo, &w.base, "2026-09").await;
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(format!("payroll-bank:{sep}"))
    .execute(&w.db)
    .await
    .unwrap();
    let (mut other, sif, submit) =
        (w.ceo.clone(), w.runs(&format!("{sep}/sif")), w.runs(&format!("{sep}/bank/submit")));
    let (file, bank) = tokio::join!(other.call("GET", &sif, None), w.ceo.call("POST", &submit, Some(sandbox())));
    for (s, e) in [file, bank] {
        assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_busy")), "{e}");
    }
    sqlx::query("DELETE FROM job_leases WHERE key = $1")
        .bind(format!("payroll-bank:{sep}"))
        .execute(&w.db)
        .await
        .unwrap();
    w.ceo.ok("GET", &w.runs(&format!("{sep}/sif")), None).await;
    let (s, e) = w.ceo.call("POST", &w.runs(&format!("{sep}/bank/submit")), Some(sandbox())).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("sif_downloaded")));
    assert_eq!(sent(&w.bank).len(), 1, "only October's");
}

/// The bank's answers that change a file are audited (ids and status words only): completed, partly paid, rejected;
/// a copy sent again that the bank refuses is audited with the bank's code, the file left as it was.
#[tokio::test]
async fn bank_answers_are_audited() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let mut files = Vec::new();
    for (month, status) in [("2026-03", "completed"), ("2026-02", "partial"), ("2026-01", "rejected")] {
        let run = approved_run(&mut w.ceo, &base, month).await;
        let f = w.lost(&run).await;
        w.bank.lock().unwrap().status = Some(json!({ "status": status, "reference": "REF-9" }));
        assert_eq!(w.ceo.ok("POST", &w.runs(&format!("{run}/bank/status")), None).await["status"], status);
        files.push(json!({ "run_id": run, "file_id": f["id"], "status": status, "from": "unknown" }));
    }
    let (pool, company) = (w.db.clone(), w.cid.clone());
    let logged = move |action: &'static str| {
        let (db, cid) = (pool.clone(), company.clone());
        async move {
            sqlx::query_scalar::<_, Value>(
                "SELECT details FROM audit_log WHERE company_id = $1::uuid AND action = $2 ORDER BY created_at",
            )
            .bind(cid)
            .bind(action)
            .fetch_all(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(logged("payroll.bank_file_status").await, files);
    // Sent again a while after the bank said it had nothing under its key, and refused this time.
    let apr = approved_run(&mut w.ceo, &base, "2026-04").await;
    let f = w.lost(&apr).await;
    sqlx::query("UPDATE payroll_bank_files SET sent_at = now() - interval '1 day' WHERE id = $1::uuid")
        .bind(f["id"].as_str().unwrap())
        .execute(&w.db)
        .await
        .unwrap();
    w.bank.lock().unwrap().status = Some(json!({ "status": "not_found" }));
    w.bank.lock().unwrap().sends.push_back((400, json!({ "error": "invalid_request", "message": "duplicate" })));
    let again = json!({ "mode": "sandbox", "file_id": f["id"] });
    let (s, e) = w.ceo.call("POST", &w.runs(&format!("{apr}/bank/submit")), Some(again)).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("bank_invalid_request")), "{e}");
    let refused = json!({ "run_id": apr, "file_id": f["id"], "status": "unknown", "refused": "bank_invalid_request" });
    assert!(logged("payroll.bank_file_sent").await.contains(&refused), "{refused}");
    assert_eq!(w.ceo.ok("GET", &w.runs(&apr), None).await["bank_file"]["status"], "unknown");
}

/// A leaver's settlement and the month's regular run approved at the same moment, both having read the other as a
/// draft: one is approved and the other refused, so the leaver's days are paid once.
#[tokio::test]
async fn a_settlement_and_the_months_run_approved_at_once() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("race-{run}@payroll.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    ceo.ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" }))).await;
    let rami =
        ceo.ok("POST", &p("employees"), Some(person("Rami", "301", "IN", "2024-01-01", "4000", "2000", None))).await;
    let april = ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-04" }))).await;
    let settle = json!({ "employee_id": rami["id"], "last_day": "2026-04-15", "reason": "resignation", "leave_days": "0",
                         "salary_days": 15 });
    let leaver = ceo.ok("POST", &p("payroll/settlements"), Some(settle)).await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM payroll_runs WHERE company_id = $1::uuid AND month = '2026-04-01' FOR UPDATE")
        .bind(base.rsplit('/').next().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut other = ceo.clone();
    let approve = |r: &Value| p(&format!("payroll/runs/{}/approve", r["id"].as_str().unwrap()));
    let (one, two) = (approve(&april), approve(&leaver));
    let (regular, settled, ()) = tokio::join!(
        ceo.call("POST", &one, Some(json!({ "updated_at": april["updated_at"] }))),
        other.call("POST", &two, Some(json!({ "updated_at": leaver["updated_at"] }))),
        async {
            common::wait_blocked(
                &db,
                2,
                "FROM payroll_runs WHERE company_id = $1 AND month = $2 ORDER BY id FOR UPDATE",
            )
            .await;
            tx.commit().await.unwrap();
        }
    );
    assert!(regular.0.is_success() != settled.0.is_success(), "{regular:?} {settled:?}");
    let refused = if regular.0.is_success() { &settled } else { &regular };
    let code = refused.1["error"].as_str();
    assert!(matches!(code, Some("salary_paid_by_run" | "salary_paid_by_settlement")), "{refused:?}");
    let runs = ceo.ok("GET", &p("payroll/runs"), None).await;
    assert_eq!(runs.as_array().unwrap().iter().filter(|r| r["status"] == "approved").count(), 1, "{runs}");
}

/// A payment recorded, by hand or by a bank line, while a bank call holds the run (its lease) waits for it.
#[tokio::test]
async fn payment_waits_for_a_bank_call() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let sep = approved_run(&mut w.ceo, &base, "2026-09").await;
    let key = format!("payroll-bank:{sep}");
    sqlx::query(
        "INSERT INTO job_leases (key, until, owner) VALUES ($1, now() + interval '1 minute', gen_random_uuid())",
    )
    .bind(&key)
    .execute(&w.db)
    .await
    .unwrap();
    let (s, e) = w.ceo.call("POST", &w.runs(&format!("{sep}/paid")), Some(json!({ "date": "2026-10-01" }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_busy")));
    let acc = w.ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Salaries" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let net = w.ceo.ok("GET", &w.runs(&sep), None).await["totals"]["net"].as_str().unwrap().to_string();
    let csv = format!("Date,Description,Amount\n2026-10-01,WPS SALARIES SEP,-{net}\n");
    let import = json!({ "content": csv, "filename": "s.csv" });
    w.ceo.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(import)).await;
    let line = w.ceo.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (matching, pay) =
        (format!("{base}/bank/transactions/{line}/match"), json!({ "links": [{ "kind": "payroll_run", "id": sep }] }));
    let (s, e) = w.ceo.call("POST", &matching, Some(pay.clone())).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("bank_file_busy")), "{e}");
    sqlx::query("DELETE FROM job_leases WHERE key = $1").bind(&key).execute(&w.db).await.unwrap();
    w.ceo.ok("POST", &matching, Some(pay)).await;
    assert_eq!(w.ceo.ok("GET", &w.runs(&sep), None).await["status"], "paid");
}

/// A key rotation while the bank answers: nothing is written with the old key, the file is asked about again later.
#[tokio::test]
async fn bank_answer_never_written_over_a_key_rotation() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let aug = approved_run(&mut w.ceo, &base, "2026-08").await;
    w.lost(&aug).await;
    let version: i32 = sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1::uuid")
        .bind(&w.cid)
        .fetch_one(&w.db)
        .await
        .unwrap();
    w.bank.lock().unwrap().rotate = Some((w.db.clone(), w.cid.clone()));
    let (s, e) = w.ceo.call("POST", &w.runs(&format!("{aug}/bank/status")), None).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("key_rotated")));
    sqlx::query("UPDATE companies SET key_version = $2 WHERE id = $1::uuid")
        .bind(&w.cid)
        .bind(version)
        .execute(&w.db)
        .await
        .unwrap();
    assert_eq!(w.ceo.ok("GET", &w.runs(&aug), None).await["bank_file"]["status"], "unknown");
}

/// The bank connected again: a file sent before goes on under its own key through the new connection, and the bank's
/// answer that changes its status is audited.
#[tokio::test]
async fn bank_file_through_a_new_connection() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let aug = approved_run(&mut w.ceo, &base, "2026-08").await;
    let first = w.lost(&aug).await;
    let gone = w.ceo.call("DELETE", &format!("{base}/bank-feeds/{}", w.feed), None).await.0;
    assert!(gone.is_success(), "{gone}");
    connect_bank(&mut w.ceo, &base).await;
    w.bank.lock().unwrap().status = Some(json!({ "status": "processing", "reference": "REF-8" }));
    assert_eq!(w.ceo.ok("POST", &w.runs(&format!("{aug}/bank/status")), None).await["status"], "processing");
    assert_eq!(w.asked()["idempotency_key"], first["id"]);
    let logged: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE company_id = $1::uuid AND action = 'payroll.bank_file_status'",
    )
    .bind(&w.cid)
    .fetch_all(&w.db)
    .await
    .unwrap();
    assert_eq!(
        logged,
        [json!({ "run_id": aug, "file_id": first["id"], "status": "processing", "from": "unknown" })],
        "the bank's answer that changed it, ids and status words only"
    );
}

/// Restored from a backup: a file is asked about under the key the bank knows (its old id), and a run the bank does
/// not have counts as downloaded (the record of that stayed on the old server, in its audit log).
#[tokio::test]
async fn restored_bank_files_keep_their_keys() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let jul = approved_run(&mut w.ceo, &base, "2026-07").await;
    let sent_jul = w.lost(&jul).await;
    let may = approved_run(&mut w.ceo, &base, "2026-05").await;
    let copy = company(&mut w.ceo).await;
    common::backup_into(&mut w.ceo, &base, &copy, PW).await;
    connect_bank(&mut w.ceo, &copy).await;
    let list = w.ceo.ok("GET", &format!("{copy}/payroll/runs"), None).await;
    let id_of = |month: &str| {
        list.as_array().unwrap().iter().find(|r| r["month"] == month).unwrap()["id"].as_str().unwrap().to_string()
    };
    let restored = id_of("2026-07");
    assert_ne!(restored, jul);
    w.bank.lock().unwrap().status = Some(json!({ "status": "processing", "reference": "REF-7" }));
    let again = w.ceo.ok("POST", &format!("{copy}/payroll/runs/{restored}/bank/status"), None).await;
    assert_eq!(again["status"], "processing", "{again}");
    assert_eq!(w.asked()["idempotency_key"], sent_jul["id"], "the key the bank knows");
    let (s, e) =
        w.ceo.call("POST", &format!("{copy}/payroll/runs/{}/bank/submit", id_of("2026-05")), Some(sandbox())).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::CONFLICT, Some("sif_downloaded")));
    assert_eq!(w.ceo.ok("POST", &w.runs(&format!("{may}/bank/submit")), Some(sandbox())).await["status"], "processing");
}

/// A salary the bank returned belongs to a paid run and one of its employees and is never more than their net pay;
/// what is paid again never more than came back. A bank line that takes over a payment recorded by hand gives it back
/// when undone, and a run one line paid is not paid by a second. The assistant's payroll tools find the run by its
/// month and the leaver by a name only one employee has.
#[tokio::test]
async fn returned_salaries_and_the_payroll_tools() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    w.ceo.ok("PUT", &p("ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = w
        .ceo
        .ok("POST", &p("tokens"), Some(json!({ "name": "Agent", "scope": "full", "expires_days": 30 })))
        .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let mut api = Browser::new(&w.ceo.app);
    let mut tool = async |name: &str, args: Value| {
        let rpc =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
        let mut req = api.request("POST", "/mcp", &rpc.to_string(), false);
        req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (status, v) = api.send(req).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["result"].clone()
    };

    // --- The tools: October by its month, approved; a leaver by a name only one employee has --------------------
    let oct = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-10" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let summary = tool("get_payroll_summary", json!({ "month": "2026-10" })).await;
    assert_eq!(
        (summary["isError"].as_bool(), summary["structuredContent"]["id"].as_str()),
        (Some(false), Some(oct.as_str())),
        "{summary}"
    );
    assert_eq!(tool("get_payroll_summary", json!({ "month": "2026-01" })).await["isError"], true, "no run that month");
    assert_eq!(
        tool(
            "approve_payroll_run",
            json!({ "month": "2026-10", "updated_at": summary["structuredContent"]["updated_at"] })
        )
        .await["isError"],
        false
    );
    assert_eq!(w.ceo.ok("GET", &w.runs(&oct), None).await["status"], "approved");
    // A draft whose loans changed since: the assistant is told what the page shows.
    let january = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2027-01" }))).await;
    let ravi = january["lines"].as_array().unwrap().iter().find(|l| l["name"] == "Ravi Kumar").unwrap();
    let loan = lend(&mut w.ceo, &base, &json!({ "id": ravi["employee_id"] }), "2026-12-01", "3000", None).await;
    let january = w.runs(january["id"].as_str().unwrap());
    let page = w.ceo.ok("GET", &january, None).await["outdated"].clone();
    assert_eq!(
        (&page[0]["why"], dec(&page[0]["amount"]), page.as_array().unwrap().len()),
        (&json!("loan"), d("1000"), 1)
    );
    let summary = tool("get_payroll_summary", json!({ "month": "2027-01" })).await;
    assert_eq!(summary["structuredContent"]["outdated"], page, "{summary}");
    w.ceo.ok("DELETE", &january, None).await;
    w.ceo.ok("DELETE", &p(&format!("payroll/loans/{loan}")), None).await;

    let both =
        tool("create_final_settlement", json!({ "employee": "a", "last_day": "2026-12-31", "reason": "resignation" }))
            .await;
    assert_eq!(both["isError"], true, "Ravi Kumar and Lena Haddad: {both}");
    let leaver = json!({ "employee": "lena", "last_day": "2026-12-31", "reason": "resignation", "leave_days": "0" });
    let made = tool("create_final_settlement", leaver).await;
    assert_eq!(
        (made["isError"].as_bool(), made["structuredContent"]["kind"].as_str()),
        (Some(false), Some("settlement")),
        "{made}"
    );
    let found = tool("get_final_settlement", json!({ "employee": "Lena Haddad" })).await;
    assert_eq!(found["structuredContent"]["id"], made["structuredContent"]["id"], "{found}");
    // The assistant's settlement is the form's: 15 of 31 days on 20,000 and 821.59 to the savings scheme, with October's
    // timesheet (8 hours on a rest day: 20,000 / 30 / 8 × 8 × 1.5 = 1,000) or without it.
    let mut dana = person("Dana Nasser", "381", "JO", "2019-01-01", "20000", "0", None);
    dana["eos"] = json!({ "scheme": "dews", "from": "2020-02-01" });
    let dana = w.ceo.ok("POST", &p("employees"), Some(dana)).await;
    timesheet(&mut w.ceo, &base, &dana, "2026-10", &["2026-10-03"], ("2026-10-12", "2026-10-12")).await;
    for (without, overtime) in [(false, "1000"), (true, "0")] {
        let ask = json!({ "last_day": "2026-12-15", "reason": "resignation", "leave_days": "0", "salary_days": 15,
                          "without_timesheets": without });
        let (mut said, mut typed) = (ask.clone(), ask);
        (said["employee"], typed["employee_id"]) = (json!("Dana Nasser"), dana["id"].clone());
        let by_tool = tool("create_final_settlement", said).await["structuredContent"].clone();
        w.ceo.ok("DELETE", &w.runs(by_tool["id"].as_str().unwrap()), None).await;
        let by_form = w.ceo.ok("POST", &p("payroll/settlements"), Some(typed)).await;
        w.ceo.ok("DELETE", &w.runs(by_form["id"].as_str().unwrap()), None).await;
        assert_eq!((&by_tool["lines"], &by_tool["settlement"]), (&by_form["lines"], &by_form["settlement"]));
        let (s, l) = (&by_tool["settlement"], &by_tool["lines"][0]);
        assert_eq!((dec(&s["salary"]), dec(&l["scheme"]["amount"])), (d("9677.42"), d("821.59")));
        assert_eq!(s.get("overtime").map_or(Decimal::ZERO, dec), d(overtime), "{s}");
        assert_eq!(l["attendance"].is_object(), !without, "{l}");
    }
    // An estimate of one employee totals that one: 1,096 days on 9,000, 6,300 × 1,096 / 365. Nobody found, nothing.
    let mut estimate = async |who: &str| {
        let asked = json!({ "employee": who, "as_of": "2026-12-31" });
        let g = tool("get_gratuity_estimate", asked).await["structuredContent"].clone();
        (g["employees"].as_array().unwrap().len(), dec(&g["total_entitlement"]))
    };
    let (one, none) = (estimate("Lena Haddad").await, estimate("Nobody").await);
    assert_eq!((one, none), ((1, d("18917.26")), (0, Decimal::ZERO)));
    let unclear = json!({ "employee": "Dana Nasser", "last_day": "2026-12-15", "reason": "resignation",
                          "leave_days": "0", "salary_days": "about 15" });
    assert_eq!(tool("create_final_settlement", unclear).await["isError"], true, "never read as 0");

    // --- October paid by hand on 30 October; September approved, not paid ----------------------------------------
    w.ceo.ok("POST", &w.runs(&format!("{oct}/paid")), Some(json!({ "date": "2026-10-30" }))).await;
    let sep = approved_run(&mut w.ceo, &base, "2026-09").await;
    let run = w.ceo.ok("GET", &w.runs(&oct), None).await;
    let net: Decimal = dec(&run["totals"]["net"]);
    let ravi = run["lines"].as_array().unwrap().iter().find(|l| l["name"] == "Ravi Kumar").unwrap().clone();
    let (ravi_id, ravi_net) = (ravi["employee_id"].as_str().unwrap().to_string(), dec(&ravi["net"]));
    let more = ravi_net + Decimal::ONE;
    let acc = w.ceo.ok("POST", &p("bank/accounts"), Some(json!({ "name": "Salaries" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let csv = format!(
        "Date,Description,Amount\n2026-10-31,WPS OCT,-{net}\n2026-11-01,WPS OCT AGAIN,-{net}\n2026-11-02,RETURN SEP,{ravi_net}\n\
         2026-11-03,RETURN TOO MUCH,{more}\n2026-11-04,RETURN OCT,{ravi_net}\n2026-11-05,PAID AGAIN TOO MUCH,-{more}\n\
         2026-10-29,EARLY RETURN,{ravi_net}\n2026-11-02,EARLY REPLACEMENT,-{ravi_net}\n"
    );
    w.ceo
        .ok("POST", &p(&format!("bank/accounts/{acc}/import")), Some(json!({ "content": csv, "filename": "s.csv" })))
        .await;
    let lines = w.ceo.ok("GET", &p(&format!("bank/transactions?account_id={acc}")), None).await;
    let line = |text: &str| {
        let l = lines["items"].as_array().unwrap().iter().find(|t| t["description"] == text);
        l.unwrap_or_else(|| panic!("{text}: {lines}"))["id"].as_str().unwrap().to_string()
    };
    let matching = |text: &str| p(&format!("bank/transactions/{}/match", line(text)));
    let run_link = |id: &str| json!({ "links": [{ "kind": "payroll_run", "id": id }] });
    let back = |id: &str, employee: &str| json!({ "links": [{ "kind": "payroll_return", "id": id, "employee_id": employee }] });
    let refused = async |b: &mut Browser, path: String, body: Value| {
        let (status, err) = b.call("POST", &path, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        err["fields"]["links"].as_str().unwrap_or_default().to_string()
    };

    // The WPS line takes over the payment by hand; a second line cannot pay the run again; undone, the hand's is back.
    w.ceo.ok("POST", &matching("WPS OCT"), Some(run_link(&oct))).await;
    let paid = w.ceo.ok("GET", &w.runs(&oct), None).await;
    assert_eq!((paid["status"].as_str(), paid["paid_on"].as_str()), (Some("paid"), Some("2026-10-31")));
    assert_eq!(refused(&mut w.ceo, matching("WPS OCT AGAIN"), run_link(&oct)).await, "run_not_payable");
    w.ceo.ok("POST", &p(&format!("bank/transactions/{}/reset", line("WPS OCT"))), Some(json!({}))).await;
    let undone = w.ceo.ok("GET", &w.runs(&oct), None).await;
    assert_eq!((undone["status"].as_str(), undone["paid_on"].as_str()), (Some("paid"), Some("2026-10-30")), "{undone}");

    // Returned salaries: of a paid run, of one of its employees, at most what was paid; paid again at most what came back.
    assert_eq!(refused(&mut w.ceo, matching("RETURN SEP"), back(&sep, &ravi_id)).await, "run_not_paid");
    let stranger = uuid::Uuid::new_v4().to_string();
    assert_eq!(refused(&mut w.ceo, matching("RETURN OCT"), back(&oct, &stranger)).await, "not_in_run");
    assert_eq!(
        refused(&mut w.ceo, matching("RETURN TOO MUCH"), back(&oct, &ravi_id)).await,
        "allocations_must_equal_amount"
    );
    w.ceo.ok("POST", &matching("RETURN OCT"), Some(back(&oct, &ravi_id))).await;
    // Ravi's 8,500 of 20,000 came back: he is unpaid, 57.5% was transferred and the month is overdue.
    let year = p("payroll/wps-compliance?year=2026");
    let october = w.ceo.ok("GET", &year, None).await["months"][9].clone();
    assert_eq!((&october["under_85"], dec(&october["wps_ratio"])), (&json!([ravi_id]), d("57.5")));
    assert_eq!((dec(&october["outstanding"]), &october["late_days"]), (ravi_net, &Value::Null));
    assert!(october["overdue_days"].as_i64().unwrap() > 0, "{october}");
    assert_eq!(
        refused(&mut w.ceo, matching("PAID AGAIN TOO MUCH"), back(&oct, &ravi_id)).await,
        "allocations_must_equal_amount"
    );
    assert_eq!(
        refused(&mut w.ceo, matching("EARLY REPLACEMENT"), back(&oct, &ravi_id)).await,
        "allocations_must_equal_amount"
    );
    w.ceo.ok("POST", &p(&format!("bank/transactions/{}/reset", line("RETURN OCT"))), Some(json!({}))).await;
    assert_eq!(
        refused(&mut w.ceo, matching("EARLY RETURN"), back(&oct, &ravi_id)).await,
        "allocations_must_equal_amount"
    );
}

/// The cash forecast's payroll, late payers and moved documents: an approved run not paid yet goes out on its due
/// day and every month after at its net (an estimate); with `delay` an open invoice comes in as late as its customer
/// paid before; a document's date moved twice keeps the latest, and an item names only a document of the company.
#[tokio::test]
async fn the_cash_forecast_counts_payroll_and_late_payers() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let day = |n: i64| (today + time::Duration::days(n)).to_string();
    let month = format!("{}-{:02}", today.year(), u8::from(today.month()));
    let run = approved_run(&mut w.ceo, &base, &month).await;
    let net = dec(&w.ceo.ok("GET", &w.runs(&run), None).await["totals"]["net"]);
    let url = p("ledger/reports/cash-forecast?months=3");
    let f = w.ceo.ok("GET", &url, None).await;
    let payroll: Vec<(String, Decimal)> = f["flows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["source"] == "payroll")
        .map(|x| (x["label"].as_str().unwrap().to_string(), dec(&x["amount"])))
        .collect();
    assert_eq!(payroll.len(), 2, "{f}");
    assert_eq!(payroll[0], (format!("Payroll {month}"), -net));
    assert!(payroll[1].0.ends_with("(estimate)") && payroll[1].1 == -net, "{payroll:?}");

    // A recorded payment replaces the approved amount on its actual future date.
    w.ceo.ok("POST", &w.runs(&format!("{run}/paid")), Some(json!({"date":day(1)}))).await;
    let f = w.ceo.ok("GET", &p("ledger/reports/cash-forecast?weeks=1"), None).await;
    let paid: Vec<_> = f["flows"].as_array().unwrap().iter().filter(|x| x["source"] == "payroll").collect();
    assert_eq!(paid.len(), 1, "{f}");
    assert_eq!(paid[0]["date"], day(1));
    assert_eq!(dec(&paid[0]["amount"]), Decimal::from(-20000));
    assert_eq!(dec(&f["periods"][0]["closing"]), dec(&f["opening"]) - Decimal::from(20000));

    // Oasis paid its last invoice 10 days late: with `delay`, the open one is expected 10 days after its due date.
    let customer = json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                           "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let customer = w.ceo.ok("POST", &p("customers"), Some(customer)).await["id"].as_str().unwrap().to_string();
    let mut issue = async |issued: String, due: String| {
        let body = json!({ "kind": "invoice", "customer_id": customer, "issue_date": issued, "due_date": due, "currency": "AED",
            "payment_means": "10", "transaction_flags": "00000000", "lines": [{ "description": "Work", "item_type": "S",
            "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] });
        let id = w.ceo.ok("POST", &p("invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
        w.ceo.ok("POST", &p(&format!("invoices/{id}/issue")), None).await;
        id
    };
    let paid = issue(day(-30), day(-20)).await;
    issue(day(0), day(5)).await;
    let payment = json!({ "date": day(-10), "amount": "1050", "method": "30" });
    w.ceo.ok("POST", &p(&format!("invoices/{paid}/payments")), Some(payment)).await;
    let receivable = |f: &Value| {
        let r = f["flows"].as_array().unwrap().iter().find(|x| x["source"] == "receivable").cloned();
        r.unwrap_or_else(|| panic!("{f}"))["date"].as_str().unwrap().to_string()
    };
    assert_eq!(receivable(&w.ceo.ok("GET", &url, None).await), day(5));
    assert_eq!(receivable(&w.ceo.ok("GET", &format!("{url}&delay=true"), None).await), day(15));

    // A bill's date moved twice: one item, the latest date; an item never names another company's document.
    let bill = json!({ "date": day(0), "supplier_name": "Gulf Office Supplies", "supplier_country": "AE", "document_number": "GOS-1",
                       "description": "Desks", "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "50",
                       "treatment": "standard", "recoverable_percent": "100", "due_date": day(10) });
    let bill = w.ceo.ok("POST", &p("expenses"), Some(bill)).await["id"].as_str().unwrap().to_string();
    for date in [day(20), day(25)] {
        let moved = json!({ "document_id": bill, "date": date, "description": "Agreed with the supplier" });
        w.ceo.ok("POST", &p("ledger/forecast-items"), Some(moved)).await;
    }
    let items = w.ceo.ok("GET", &p("ledger/forecast-items"), None).await;
    let mine: Vec<&Value> = items.as_array().unwrap().iter().filter(|i| i["document_id"] == bill.as_str()).collect();
    assert_eq!((mine.len(), mine[0]["date"].as_str()), (1, Some(day(25).as_str())), "{items}");
    let stranger = json!({ "document_id": uuid::Uuid::new_v4(), "date": day(25), "description": "Someone else's" });
    let (status, err) = w
        .ceo
        .call("PUT", &p(&format!("ledger/forecast-items/{}", mine[0]["id"].as_str().unwrap())), Some(stranger))
        .await;
    assert_eq!((status, err["fields"]["document_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let f = w.ceo.ok("GET", &url, None).await;
    let payable = f["flows"].as_array().unwrap().iter().find(|x| x["source"] == "payable").unwrap().clone();
    assert_eq!((payable["date"].as_str(), dec(&payable["amount"])), (Some(day(25).as_str()), Decimal::from(-1050)));
}

#[tokio::test]
async fn payroll_approval_requires_the_saved_preview() {
    let Some(mut w) = Wps::new().await else { return };
    let draft = w.ceo.ok("POST", w.runs("").trim_end_matches('/'), Some(json!({ "month": "2026-04" }))).await;
    let url = w.runs(draft["id"].as_str().unwrap());
    let review = json!({ "updated_at": draft["updated_at"] });
    let changes = json!({ "updated_at": draft["updated_at"], "lines": [
        { "employee_id": draft["lines"][0]["employee_id"], "variable": "500" }
    ] });
    let changed = w.ceo.ok("PUT", &url, Some(changes.clone())).await;
    let approve = format!("{url}/approve");
    let (status, err) = w.ceo.call("POST", &approve, Some(review)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("run_changed")));
    assert!(!w.ceo.call("POST", &approve, None).await.0.is_success());
    assert_eq!(w.ceo.call("PUT", &url, Some(changes)).await.0, StatusCode::CONFLICT);
    let ok = w.ceo.ok("POST", &approve, Some(json!({ "updated_at": changed["updated_at"] }))).await;
    assert_eq!(ok["totals"]["net"], changed["totals"]["net"]);
    assert_eq!(dec(&ok["totals"]["net"]) - dec(&draft["totals"]["net"]), Decimal::from(500));
}

#[tokio::test]
async fn imported_deductions_survive_editing_without_another_pension() {
    let Some(mut w) = Wps::new().await else { return };
    let insurance = json!({ "scheme": "gpssa", "registered_on": "2024-01-01" });
    let employee = person("Mariam", "311", "AE", "2024-01-01", "10000", "0", Some(insurance));
    let employee = w.ceo.ok("POST", &format!("{}/employees", w.base), Some(employee)).await;
    let register = json!({ "month": "2026-04", "rows": [
        { "person_id": "311", "basic": "10000", "deductions": "1100", "employer_costs": "1250", "net": "8900" }
    ] });
    let imported = w.ceo.ok("POST", &format!("{}/payroll/import", w.base), Some(register)).await;
    let draft = &imported["run"];
    let edit = json!({ "updated_at": draft["updated_at"], "lines": [
        { "employee_id": employee["id"], "deduction_items": [{ "kind": "other", "amount": "1100" }] }
    ] });
    let saved = w.ceo.ok("PUT", &w.runs(draft["id"].as_str().unwrap()), Some(edit)).await;
    assert_eq!(dec(&saved["totals"]["net"]), Decimal::from(8900));
    for key in ["pension_employee", "pension_employer", "deductions", "gross"] {
        assert_eq!(saved["totals"][key], draft["totals"][key]);
    }
    assert_eq!(saved["employer_costs"], draft["employer_costs"]);
}

#[tokio::test]
async fn employee_deletion_waits_for_a_new_advance() {
    let Some(mut w) = Wps::new().await else { return };
    let employees = w.ceo.ok("GET", &format!("{}/employees", w.base), None).await;
    let employee = employees[0]["id"].as_str().unwrap();
    let advance = json!({ "employee_id": employees[1]["id"], "kind": "advance", "date": "2026-04-10",
        "amount": "5000", "instalment": "500", "start_month": "2026-04" });
    let loan = w.ceo.ok("POST", &format!("{}/payroll/loans", w.base), Some(advance)).await;
    // Keep an uncommitted loan on this employee. Its foreign key holds the employee until commit.
    let mut tx = w.db.begin().await.unwrap();
    sqlx::query("UPDATE employee_loans SET employee_id = $1::uuid WHERE id = $2::uuid")
        .bind(employee)
        .bind(loan["id"].as_str().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    let url = format!("{}/employees/{employee}", w.base);
    let ((status, err), ()) = tokio::join!(w.ceo.call("DELETE", &url, None), async {
        common::wait_blocked(&w.db, 1, "FROM employees WHERE id = $1 AND company_id = $2").await;
        tx.commit().await.unwrap();
    });
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("employee_has_loans")));
    assert_eq!(tb_of(&mut w.ceo, &w.base, "2026-04-30", "accrual").await["1460"], Decimal::from(5000));
}

#[tokio::test]
async fn payroll_import_replaces_only_the_previewed_draft() {
    let Some(mut w) = Wps::new().await else { return };
    let import = format!("{}/payroll/import", w.base);
    let mut body =
        json!({ "month": "2026-04", "dry_run": true, "rows": [{ "person_id": "12345678", "basic": "6000" }] });
    let preview = w.ceo.ok("POST", &import, Some(body.clone())).await;
    let draft = w.ceo.ok("POST", &format!("{}/payroll/runs", w.base), Some(json!({ "month": "2026-04" }))).await;
    let url = w.runs(draft["id"].as_str().unwrap());
    body["dry_run"] = json!(false);
    body["expected_run"] = preview["expected_run"].clone();
    assert_eq!(w.ceo.call("POST", &import, Some(body.clone())).await.0, StatusCode::CONFLICT);
    body["dry_run"] = json!(true);
    let preview = w.ceo.ok("POST", &import, Some(body.clone())).await;
    body["dry_run"] = json!(false);
    body["expected_run"] = preview["expected_run"].clone();
    let edit = json!({ "updated_at": draft["updated_at"], "lines": [
        { "employee_id": draft["lines"][0]["employee_id"], "variable": "300" }
    ] });
    let changed = w.ceo.ok("PUT", &url, Some(edit)).await;
    assert_eq!(w.ceo.call("POST", &import, Some(body.clone())).await.0, StatusCode::CONFLICT);
    body["month"] = json!("2026-05");
    assert_eq!(w.ceo.call("POST", &import, Some(body)).await.0, StatusCode::CONFLICT);
    assert_eq!(w.ceo.ok("GET", &url, None).await["totals"], changed["totals"]);
}

#[tokio::test]
async fn gratuity_corrections_start_in_the_next_open_run() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let mut emp = person("Ravi", "331", "IN", "2025-01-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &format!("{base}/employees"), Some(emp.clone())).await;
    approved_run(&mut w.ceo, &base, "2025-12").await;
    w.ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2025-12-31" }))).await;
    emp["joining_date"] = json!("2025-02-01");
    w.ceo.ok("PUT", &format!("{base}/employees/{}", e["id"].as_str().unwrap()), Some(emp)).await;
    assert_eq!(tb_of(&mut w.ceo, &base, "2025-12-31", "accrual").await["2300"], Decimal::from(-6300));
    approved_run(&mut w.ceo, &base, "2026-01").await;
    assert_eq!(tb_of(&mut w.ceo, &base, "2026-01-31", "accrual").await["2300"], Decimal::from(-6300));
    let g = w.ceo.ok("GET", &format!("{base}/payroll/gratuity?as_of=2025-12-31"), None).await;
    assert_eq!(dec(&g["total_provision"]), Decimal::from(6300));
}

#[tokio::test]
async fn wps_omits_salary_covered_by_the_final_settlement() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let this = fiscenvo::invoices::today().replace_day(1).unwrap();
    let prev = this.previous_day().unwrap().replace_day(1).unwrap();
    let earlier = prev.previous_day().unwrap().replace_day(1).unwrap();
    let month = &prev.to_string()[..7];
    let last = prev.replace_day(15).unwrap().to_string();
    let e = w.ceo.ok("POST", &p("employees"), Some(person("Riya", "331", "IN", "2024-01-01", "9000", "0", None))).await;
    approved_run(&mut w.ceo, &base, &earlier.to_string()[..7]).await;
    let salary = json!({ "employee_id": e["id"], "last_day": last, "reason": "resignation", "leave_days": "0", "salary_days":15 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(salary)).await;
    let path = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&path).await;
    w.ceo.ok("POST", &format!("{path}/paid"), Some(json!({"date":last}))).await;
    let report = p(&format!("payroll/wps-compliance?year={}", prev.year()));
    let calendar = w.ceo.ok("GET", &report, None).await;
    let i = u8::from(prev.month()) as usize - 1;
    assert_eq!(calendar["months"][i]["overdue_days"], 0);
    assert_eq!(calendar["months"][i]["employees"], 0);
    assert_eq!(calendar["settlements"][0]["status"], "paid");
    let wages = |bell: &Value| {
        bell["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"].as_str().is_some_and(|k| k.starts_with(&format!("payroll:{month}:"))))
    };
    assert!(!wages(&w.ceo.ok("GET", &p("notifications?notices=true"), None).await));

    // Another employee with one day remaining still needs a regular run.
    let x =
        w.ceo.ok("POST", &p("employees"), Some(person("Raj", "332", "IN", &prev.to_string(), "9000", "0", None))).await;
    let salary =
        json!({"employee_id":x["id"],"last_day":last,"reason":"resignation","leave_days":"0","salary_days":14});
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(salary)).await;
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    assert_eq!(w.ceo.ok("GET", &report, None).await["months"][i]["employees"], 1);
    assert!(wages(&w.ceo.ok("GET", &p("notifications?notices=true"), None).await));
}

#[tokio::test]
async fn settlement_releases_only_provisions_already_posted() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let mut emp = person("Ravi", "332", "IN", "2025-01-01", "9000", "0", None);
    emp["end_date"] = json!("2026-04-15");
    let e = w.ceo.ok("POST", &format!("{base}/employees"), Some(emp)).await;
    approved_run(&mut w.ceo, &base, "2026-03").await;
    approved_run(&mut w.ceo, &base, "2026-04").await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-04-15", "reason": "resignation", "leave_days": "0" });
    let s = w.ceo.ok("POST", &format!("{base}/payroll/settlements"), Some(leaving)).await;
    w.ceo
        .ok(
            "POST",
            &format!("{base}/payroll/runs/{}/approve", s["id"].as_str().unwrap()),
            Some(json!({ "updated_at": s["updated_at"] })),
        )
        .await;
    for day in ["2026-04-15", "2026-04-30"] {
        let t = tb_of(&mut w.ceo, &base, day, "accrual").await;
        assert_eq!(t.get("2300").copied().unwrap_or_default(), Decimal::ZERO, "{day}");
        assert_eq!(t["6310"], dec(&s["settlement"]["gratuity"]));
    }
}

/// Records what a timesheet is made of (eight hours on each of `worked`, rest days as no schedule is set, and unpaid
/// leave from `unpaid.0` to `unpaid.1`) and approves the month.
async fn timesheet(b: &mut Browser, base: &str, employee: &Value, month: &str, worked: &[&str], unpaid: (&str, &str)) {
    let id = employee["id"].as_str().unwrap();
    for day in worked {
        let punches = json!([{ "kind": "in", "at": format!("{day}T08:00:00+04:00") },
                             { "kind": "out", "at": format!("{day}T16:00:00+04:00") }]);
        let shift = json!({ "employee_id": id, "date": day, "punches": punches, "reason": "Paper timesheet" });
        b.ok("POST", &format!("{base}/attendance/shifts"), Some(shift)).await;
    }
    let leave = json!({ "employee_id": id, "kind": "unpaid", "from": unpaid.0, "to": unpaid.1 });
    b.ok("POST", &format!("{base}/attendance/leave"), Some(leave)).await;
    let path = format!("{base}/attendance/timesheets/{id}/approve");
    b.ok("POST", &path, Some(json!({ "month": month }))).await;
}

/// Eight hours on a rest day and 5 unpaid days of May (31 days), added to June's run, count at May's pay: Omar was
/// raised from 10,000 to 12,000 since: 10,000 / 30 / 8 × 8 × 1.5 = 500.00 and 10,000 × 5 / 31 = 1,612.90. Sara, not
/// raised, gives back the same though June has 30 days. Rana's 10 days are 3,225.81: 20% of her wage, 2,000, comes back
/// now (Art. 25(1)(b)), the rest is shown.
#[tokio::test]
async fn earlier_months_timesheets_count_at_their_own_pay() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    w.ceo
        .ok("PUT", &p("payroll/settings"), Some(json!({ "employer_id": "330894", "routing_code": "203526101" })))
        .await;
    let staff = |name: &str, number: &str| person(name, number, "IN", "2024-01-01", "10000", "0", None);
    let mut omar = staff("Omar", "341");
    let o = w.ceo.ok("POST", &p("employees"), Some(omar.clone())).await;
    let s = w.ceo.ok("POST", &p("employees"), Some(staff("Sara", "342"))).await;
    let r = w.ceo.ok("POST", &p("employees"), Some(staff("Rana", "343"))).await;
    approved_run(&mut w.ceo, &base, "2026-05").await;
    omar["basic"] = json!("12000");
    w.ceo.ok("PUT", &p(&format!("employees/{}", o["id"].as_str().unwrap())), Some(omar)).await;
    timesheet(&mut w.ceo, &base, &o, "2026-05", &["2026-05-02"], ("2026-05-11", "2026-05-15")).await;
    timesheet(&mut w.ceo, &base, &s, "2026-05", &[], ("2026-05-11", "2026-05-15")).await;
    timesheet(&mut w.ceo, &base, &r, "2026-05", &[], ("2026-05-11", "2026-05-20")).await;
    let june = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-06" }))).await;
    let run = p(&format!("payroll/runs/{}", june["id"].as_str().unwrap()));
    let all = |remove: bool| json!({ "employee_ids": [o["id"], s["id"], r["id"]], "remove": remove });
    w.ceo.ok("POST", &format!("{run}/attendance"), Some(all(false))).await;
    let out = w.ceo.ok("POST", &format!("{run}/attendance"), Some(all(true))).await;
    assert_eq!(dec(&out["totals"]["net"]), Decimal::from(32_000), "taken out exactly: {out}");
    let june = w.ceo.ok("POST", &format!("{run}/attendance"), Some(all(false))).await;
    let of = |e: &Value| {
        let l = line_of(&june, e).1;
        assert_eq!(l["leave_days"], 0, "June itself was worked in full: {l}");
        (dec(&l["attendance"]["overtime"]), dec(&l["attendance"]["overpaid"]), dec(&l["net"]))
    };
    assert_eq!(of(&o), (d("500.00"), d("1612.90"), d("10887.10")));
    assert_eq!(of(&s), (d("0.00"), d("1612.90"), d("8387.10")));
    assert_eq!(of(&r), (d("0.00"), d("2000.00"), d("8000.00")));
    assert_eq!(dec(&line_of(&june, &r).1["attendance"]["unrecovered"]), d("1225.81"));
    let june = w.ceo.approve_payroll(&run).await;
    assert_eq!(june["under_85"], json!([r["id"], s["id"]]), "8,000 and 8,387.10 of 10,000: {june}");
    let sif = w.ceo.ok("GET", &format!("{run}/sif"), None).await["content"].as_str().unwrap().to_string();
    assert!(sif.contains(",2026-06-01,2026-06-30,30,10887.10,0.00,0\r\n"), "{sif}");
    // The days are out of the service for gratuity all the same.
    let g = w.ceo.ok("GET", &p("payroll/gratuity?as_of=2026-06-30"), None).await;
    let unpaid = |e: &Value| {
        g["employees"].as_array().unwrap().iter().find(|x| x["employee_id"] == e["id"]).unwrap()["unpaid_leave_days"]
            .clone()
    };
    assert_eq!((unpaid(&o), unpaid(&r)), (json!(5), json!(10)));
}

fn gpssa(since: &str) -> Option<Value> {
    Some(json!({ "scheme": "gpssa", "registered_on": since }))
}

/// A UAE national insured and joining on 28 October is paid 4 of 31 days, 1,290.32, and owes the fund a full month's
/// 1,100 (Decree-Law 57/2023 Art. 11(3)): half the pay, 645.16, comes off (Art. 25(2)), the company pays the other
/// 454.84 for him, and everyone is paid. November takes it back beside its own share.
#[tokio::test]
async fn a_pension_share_beyond_the_pay_is_carried_forward() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let new = person("Khalid", "351", "AE", "2026-10-28", "10000", "0", gpssa("2026-10-28"));
    let khalid = w.ceo.ok("POST", &p("employees"), Some(new)).await;
    w.ceo.ok("POST", &p("employees"), Some(person("Ravi", "352", "IN", "2024-01-01", "6000", "0", None))).await;
    let october = approved_run(&mut w.ceo, &base, "2026-10").await;
    let run = w.ceo.ok("GET", &p(&format!("payroll/runs/{october}")), None).await;
    let l = line_of(&run, &khalid).1;
    assert_eq!((dec(&l["gross"]), dec(&l["deductions"]), dec(&l["net"])), (d("1290.32"), d("645.16"), d("645.16")));
    assert_eq!((dec(&l["pension"]["employee"]), dec(&l["pension_carried"])), (Decimal::from(1100), d("454.84")));
    let t = tb_of(&mut w.ceo, &base, "2026-10-31", "accrual").await;
    assert_eq!((t["2310"], t["1460"]), (Decimal::from(-2350), d("454.84")));
    let november = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    // Drafted before November's approval, December would take the same amount back again.
    let december = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let l = line_of(&november, &khalid).1;
    assert_eq!((dec(&l["deductions"]), dec(&l["pension_carried"])), (d("1554.84"), d("-454.84")));
    let path = |r: &Value| p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&path(&november)).await;
    w.ceo.ok("POST", &format!("{}/paid", path(&november)), Some(json!({ "date": "2026-12-01" }))).await;
    let t = tb_of(&mut w.ceo, &base, "2026-12-01", "accrual").await;
    assert_eq!((t["2310"], t.get("1460").copied().unwrap_or_default()), (Decimal::from(-4700), Decimal::ZERO));
    tb_of(&mut w.ceo, &base, "2026-12-01", "cash").await;
    let (i, _) = line_of(&december, &khalid);
    let (status, err) = w.ceo.try_approve_payroll(&path(&december)).await;
    assert_eq!(
        (status, err["fields"][format!("lines.{i}.deductions")].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_balance")),
        "{err}"
    );
    let saved = w.ceo.ok("PUT", &path(&december), Some(json!({ "lines": [{ "employee_id": khalid["id"] }] }))).await;
    assert_eq!(dec(&line_of(&saved, &khalid).1["deductions"]), Decimal::from(1100));
    w.ceo.approve_payroll(&path(&december)).await;
}

/// A whole month of unpaid leave is no contribution time (Decree-Law 33/2021 Art. 33): nothing is owed to the fund. With
/// 25 of November's 30 days unpaid the pay is 1,666.67: 833.33 of the 1,100 comes off, 266.67 is carried forward.
#[tokio::test]
async fn a_month_of_unpaid_leave_owes_no_pension() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let new = person("Mariam", "353", "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01"));
    let mariam = w.ceo.ok("POST", &p("employees"), Some(new)).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let days = |n: u32| json!({ "lines": [{ "employee_id": mariam["id"], "leave_days": n }] });
    // What the screen shows of unsaved edits is what saving them gives, and saves nothing.
    for (n, net) in [(25, "833.34"), (30, "0"), (0, "8900"), (25, "833.34")] {
        let mut body = days(n);
        body["preview"] = json!(true);
        let before = w.ceo.ok("GET", &run, None).await;
        let shown = w.ceo.ok("PUT", &run, Some(body)).await;
        assert_eq!(w.ceo.ok("GET", &run, None).await["updated_at"], before["updated_at"], "nothing saved");
        let saved = w.ceo.ok("PUT", &run, Some(days(n))).await;
        assert_eq!(shown["lines"], saved["lines"]);
        assert_eq!((dec(&saved["lines"][0]["net"]), dec(&shown["totals"]["net"])), (d(net), d(net)), "{n} unpaid days");
    }
    let l = w.ceo.ok("GET", &run, None).await["lines"][0].clone();
    assert_eq!((dec(&l["deductions"]), dec(&l["pension_carried"])), (d("833.33"), d("266.67")));
    let l = w.ceo.ok("PUT", &run, Some(days(30))).await["lines"][0].clone();
    assert!(l.get("pension").is_none() && dec(&l["net"]).is_zero(), "{l}");
    w.ceo.approve_payroll(&run).await;
    let t = tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await;
    assert_eq!(t.get("2310").copied().unwrap_or_default(), Decimal::ZERO);
}

/// New Year's Day inside three months of unpaid leave is unpaid leave too: January has 31 unpaid days, no pay and no
/// contribution (Decree-Law 33/2021 Art. 33(2)).
#[tokio::test]
async fn a_public_holiday_inside_unpaid_leave_owes_no_pension() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let calendar = json!({ "version": null, "policy": { "annual_leave_days": "calendar" }, "schedules": [],
        "exceptions": [{ "kind": "holiday", "name": "New Year", "from": "2026-01-01", "to": "2026-01-01" }] });
    w.ceo.ok("PUT", &p("attendance/settings"), Some(calendar)).await;
    let new = person("Mariam", "354", "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01"));
    let mariam = w.ceo.ok("POST", &p("employees"), Some(new)).await;
    timesheet(&mut w.ceo, &base, &mariam, "2026-01", &[], ("2025-12-01", "2026-02-28")).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-01" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let added = w.ceo.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": [mariam["id"]] }))).await;
    let l = &added["lines"][0];
    assert_eq!((l["leave_days"].as_u64(), dec(&l["gross"]), dec(&l["net"])), (Some(31), d("0"), d("0")), "{l}");
    assert!(l.get("pension").is_none() && l.get("pension_carried").is_none(), "{l}");
    w.ceo.approve_payroll(&run).await;
    let t = tb_of(&mut w.ceo, &base, "2026-01-31", "accrual").await;
    let held = |code: &str| t.get(code).copied().unwrap_or_default();
    assert_eq!((held("2310"), held("1460")), (Decimal::ZERO, Decimal::ZERO));
}

/// The one-year minimum looks at the whole service, the amount at the days before the scheme or the pension: 245, 334
/// and 273 days at 7,000 a year. 364 days in all, scheme included, earn nothing.
#[tokio::test]
async fn less_than_a_year_before_a_scheme_earns_its_gratuity() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let insured = json!({ "scheme": "gcc", "country": "SA", "registered_on": "2025-03-01", "employee_rate": "9.75",
                          "employer_rate": "11.75" });
    let savings = |from: &str| json!({ "scheme": "savings", "from": from, "basic": "10000" });
    let mut staff = Vec::new();
    for (number, country, joined, eos, pension, owed) in [
        ("451", "IN", "2019-06-01", json!({ "scheme": "dews", "from": "2020-02-01" }), None, "4698.63"),
        ("452", "IN", "2025-02-01", savings("2026-01-01"), None, "6405.48"),
        ("453", "SA", "2024-06-01", Value::Null, Some(insured), "5235.62"),
        ("454", "IN", "2025-12-02", savings("2026-07-01"), None, "0"),
    ] {
        let mut e = person(&format!("Worker {number}"), number, country, joined, "10000", "0", pension);
        e["eos"] = eos;
        staff.push((w.ceo.ok("POST", &p("employees"), Some(e)).await, owed));
    }
    let g = w.ceo.ok("GET", &p("payroll/gratuity?as_of=2026-11-30"), None).await;
    for (e, owed) in &staff {
        let row = g["employees"].as_array().unwrap().iter().find(|x| x["employee_id"] == e["id"]).unwrap();
        assert_eq!(dec(&row["entitlement"]), d(owed), "{row}");
        let leaving = json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation",
                              "leave_days": "0" });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        assert_eq!(dec(&s["settlement"]["gratuity"]), d(owed), "{s}");
    }
}

/// Half the hours for half the pay, 1,095 days. The gratuity, provided, owed and settled, is half of the full-timer's
/// 16,800 (Executive Regulation Art. 30(1)). A year's leave is half the days (Art. 18), each worth the worker's own basic
/// salary / 30 (Art. 19(2)): 15 × 4,000 / 30 = 2,000 of the full-timer's 8,000. Of three
/// years' 45 days ten are paid in cash by agreement, at the wage with 1,000 of allowances, 10 × 5,000 / 30 (Art. 19(1)),
/// and 35 are provided for, 35 × 4,000 / 30; the full-timer's 90 at 24,000.
#[tokio::test]
async fn a_part_timer_earns_the_share_of_the_hours() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let wps = json!({ "employer_id": "330894", "routing_code": "203526101", "full_time_hours": "40" });
    w.ceo.ok("PUT", &p("payroll/settings"), Some(wps)).await;
    let time =
        json!({ "version": null, "policy": { "annual_leave_days": "calendar" }, "schedules": [], "exceptions": [] });
    w.ceo.ok("PUT", &p("attendance/settings"), Some(time)).await;
    let full = person("Full", "461", "IN", "2023-12-02", "8000", "0", None);
    let mut part = person("Part", "462", "IN", "2023-12-02", "4000", "1000", None);
    part["hours_per_week"] = json!("20");
    let staff = [
        (w.ceo.ok("POST", &p("employees"), Some(full)).await, "16800", "30", "8000"),
        (w.ceo.ok("POST", &p("employees"), Some(part)).await, "8400", "15", "2000"),
    ];
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let edit = json!({ "lines": [{ "employee_id": staff[1].0["id"], "leave_encashment_days": "10" }] });
    let edited = w.ceo.ok("PUT", &run, Some(edit)).await;
    let encashed = line_of(&edited, &staff[1].0).1["leave_encashment"].clone();
    assert_eq!(dec(&encashed["amount"]), d("1666.67"), "{encashed}");
    let approved = w.ceo.approve_payroll(&run).await;
    let provided = [0, 1].map(|k| {
        let l = line_of(&approved, &staff[k].0).1;
        (dec(&l["provision"]["leave_days"]), dec(&l["provision"]["leave"]))
    });
    assert_eq!(provided, [(d("90"), d("24000")), (d("35"), d("4666.67"))]);
    let g = w.ceo.ok("GET", &p("payroll/gratuity?as_of=2026-11-30"), None).await;
    for (e, gratuity, days, leave) in &staff {
        let row = g["employees"].as_array().unwrap().iter().find(|x| x["employee_id"] == e["id"]).unwrap();
        assert_eq!((dec(&row["entitlement"]), dec(&row["provision"])), (d(gratuity), d(gratuity)), "{row}");
        let leaving = json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation",
                              "leave_days": days });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await["settlement"].clone();
        assert_eq!((dec(&s["gratuity"]), dec(&s["leave_pay"])), (d(gratuity), d(leave)), "{s}");
    }
    assert_eq!(tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await["2300"], d("-25200"));
}

/// Leave is provided for from the first month: joined 1 July on 10,000, 10 days are owed at 30 November, 3,333.33, though
/// none can be taken yet. September to November unpaid (91 days) leave 1,096 − 91 = 1,005 days of service at 31 December,
/// 30 × 1,005 / 365 = 82.60 days of leave, whether typed on the runs or recorded in Time. A timesheet's five days and
/// three typed beyond them leave 1,065 − 8 at 30 November: 86.88.
#[tokio::test]
async fn unpaid_days_typed_on_a_run_earn_no_annual_leave() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let time =
        json!({ "version": null, "policy": { "annual_leave_days": "calendar" }, "schedules": [], "exceptions": [] });
    w.ceo.ok("PUT", &p("attendance/settings"), Some(time)).await;
    let mut staff = Vec::new();
    for (name, number, joined) in [
        ("New", "471", "2026-07-01"),
        ("Typed", "472", "2024-01-01"),
        ("Recorded", "473", "2024-01-01"),
        ("Sheet", "474", "2024-01-01"),
        ("Late", "475", "2026-06-01"),
    ] {
        let e = person(name, number, "IN", joined, "10000", "0", None);
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    let [new, typed, recorded, sheet, late] = &staff[..] else { unreachable!() };
    let unpaid = json!({ "employee_id": recorded["id"], "kind": "unpaid", "from": "2026-09-01", "to": "2026-11-30" });
    w.ceo.ok("POST", &p("attendance/leave"), Some(unpaid)).await;
    timesheet(&mut w.ceo, &base, sheet, "2026-11", &[], ("2026-11-09", "2026-11-13")).await;
    let mut provided = Vec::new();
    for (month, days) in [("2026-09", 30), ("2026-10", 31), ("2026-11", 30), ("2026-12", 0)] {
        let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
        let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
        let mut lines = vec![
            json!({ "employee_id": typed["id"], "leave_days": days }),
            json!({ "employee_id": recorded["id"], "leave_days": days }),
        ];
        if month == "2026-11" {
            w.ceo.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": [sheet["id"]] }))).await;
            lines.push(json!({ "employee_id": sheet["id"], "leave_days": 8 }));
            lines.push(json!({ "employee_id": late["id"], "leave_days": 30 }));
        }
        w.ceo.ok("PUT", &run, Some(json!({ "lines": lines }))).await;
        let run = w.ceo.approve_payroll(&run).await;
        let of = |e: &Value| {
            let l = line_of(&run, e).1;
            (dec(&l["provision"]["leave_days"]), dec(&l["provision"]["leave"]))
        };
        assert_eq!(of(typed), of(recorded), "{month}");
        // Six months in on 30 November, but one of them all unpaid: its slip shows no balance, as Time has none.
        let waiting = |e: &Value| line_of(&run, e).1["provision"]["waiting"] == true;
        if month == "2026-11" {
            assert_eq!((of(late).0, waiting(late), waiting(typed)), (d("10"), true, false));
        }
        provided.push((of(new), of(typed), of(sheet).0));
    }
    let new: Vec<_> = provided.iter().map(|x| x.0).collect();
    assert_eq!(
        new,
        [(d("6"), d("2000")), (d("8"), d("2666.67")), (d("10"), d("3333.33")), (d("12"), d("4000"))],
        "two days a month"
    );
    assert_eq!(provided[0].1, (d("80.05"), d("26683.33")), "1,004 − 30 days of service at 30 September");
    assert_eq!((provided[2].2, provided[3].1), (d("86.88"), (d("82.60"), d("27533.33"))));
    for e in [typed, recorded] {
        let leaving = json!({ "employee_id": e["id"], "last_day": "2026-12-31", "reason": "resignation" });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await["settlement"].clone();
        let figures = [&s["gratuity"], &s["leave_days"], &s["leave_pay"]].map(dec);
        assert_eq!(figures, [d("19273.97"), d("82.60"), d("27533.33")], "{s}");
    }
}

/// GPSSA counts January's pay for the whole calendar year (Decree-Law 57/2023 Art. 10(2)): a raise from 15,000 to 17,000
/// leaves July's share at 1,650 (11%), and January 2027 counts 1,870.
#[tokio::test]
async fn a_raise_changes_the_gpssa_contribution_in_january() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut emp = person("Mariam", "354", "AE", "2024-03-01", "15000", "0", gpssa("2024-03-01"));
    let e = w.ceo.ok("POST", &p("employees"), Some(emp.clone())).await;
    approved_run(&mut w.ceo, &base, "2026-01").await;
    emp["basic"] = json!("17000");
    let path = p(&format!("employees/{}", e["id"].as_str().unwrap()));
    w.ceo.ok("PUT", &path, Some(emp.clone())).await;
    let mut share = async |month: &str| {
        let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
        let l = &run["lines"][0];
        (dec(&l["pension"]["salary"]), dec(&l["pension"]["employee"]), dec(&l["fixed_paid"]))
    };
    assert_eq!(share("2026-07").await, (Decimal::from(15_000), Decimal::from(1650), Decimal::from(17_000)));
    assert_eq!(share("2027-01").await, (Decimal::from(17_000), Decimal::from(1870), Decimal::from(17_000)));
    // A raise backdated to January: the contribution salary is typed.
    emp["pension"]["salary"] = json!("17000");
    w.ceo.ok("PUT", &path, Some(emp)).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-08" }))).await;
    assert_eq!(dec(&run["lines"][0]["pension"]["employee"]), Decimal::from(1870));
}

/// A settlement that pays salary days owes the savings scheme for them (DIFC Employment Law Art. 66(7), (8)(c)): basic
/// 20,000, 15 days of December at 240,000 / 365, 9,863.01 × 8.33% = 821.59.
#[tokio::test]
async fn a_settlements_salary_days_contribute_to_the_savings_scheme() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut emp = person("Lina", "361", "JO", "2019-01-01", "20000", "0", None);
    emp["eos"] = json!({ "scheme": "dews", "from": "2020-02-01" });
    let e = w.ceo.ok("POST", &p("employees"), Some(emp)).await;
    let leaving = json!({ "employee_id": e["id"], "last_day": "2026-12-15", "reason": "resignation", "leave_days": "0",
                          "salary_days": 15 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!(dec(&s["lines"][0]["scheme"]["amount"]), d("821.59"), "{s}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    assert_eq!(tb_of(&mut w.ceo, &base, "2026-12-15", "accrual").await["2320"], d("-821.59"));

    // Five days by the settlement, the first ten by December's run: each schedule and salary file states its own days,
    // 273.86 and 547.73 of contributions.
    let wps = json!({ "employer_id": "330894", "routing_code": "203526101" });
    w.ceo.ok("PUT", &p("payroll/settings"), Some(wps)).await;
    let mut emp = person("Dina", "367", "JO", "2019-01-01", "20000", "0", None);
    emp["eos"] = json!({ "scheme": "dews", "from": "2020-02-01" });
    let e = w.ceo.ok("POST", &p("employees"), Some(emp)).await;
    let leaving = json!({ "employee_id": e["id"], "last_day": "2026-12-15", "reason": "resignation", "leave_days": "0",
                          "salary_days": 5 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let settled = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&settled).await;
    let regular = p(&format!("payroll/runs/{}", approved_run(&mut w.ceo, &base, "2026-12").await));
    for (run, period, amount, pay) in [
        (&settled, ["2026-12-11", "2026-12-15"], "273.86", ",5,3225.81,"),
        (&regular, ["2026-12-01", "2026-12-10"], "547.73", ",10,6451.61,"),
    ] {
        let csv = w.ceo.ok("GET", &format!("{run}/scheme-contributions"), None).await;
        let csv = csv.as_str().unwrap();
        assert!(csv.contains(period[0]) && csv.contains(period[1]) && csv.contains(amount), "{csv}");
        let sif = w.ceo.ok("GET", &format!("{run}/sif"), None).await["content"].as_str().unwrap().to_string();
        assert!(sif.contains(&format!(",{},{}{pay}", period[0], period[1])), "{sif}");
    }
}

/// A leaver who owes more than the settlement pays is settled all the same (Arts. 51(7), 53): 18 days' leave on 10,000
/// is 6,000, all of it repays the 20,000 loan, 14,000 stays owed. Notice not served likewise: 15,000 against 4,000.
#[tokio::test]
async fn a_leaver_who_owes_more_than_the_settlement_pays() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let emp = person("Omar", "362", "EG", "2026-03-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(emp)).await;
    let consent = json!({ "name": "Loan consent", "filename": "consent.pdf", "file": consent_pdf(),
                          "links": [{ "kind": "employee", "id": e["id"] }] });
    let consent = w.ceo.ok("POST", &p("files"), Some(consent)).await;
    let loan = json!({ "employee_id": e["id"], "kind": "loan", "date": "2026-04-01", "amount": "20000",
                       "instalment": "1000", "start_month": "2027-01", "consent_file": consent["id"] });
    let loan = w.ceo.ok("POST", &p("payroll/loans"), Some(loan)).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "18" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!((dec(&s["totals"]["gross"]), dec(&s["totals"]["net"])), (Decimal::from(6000), Decimal::ZERO));
    assert_eq!(dec(&s["settlement"]["unrecovered"]), Decimal::from(14_000), "{s}");
    let run = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&run).await;
    let loan = w.ceo.ok("GET", &p(&format!("payroll/loans/{}", loan["id"].as_str().unwrap())), None).await;
    assert_eq!(dec(&loan["balance"]), Decimal::from(14_000));
    assert_eq!(tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await["1460"], Decimal::from(14_000));
    assert!(w.ceo.ok("GET", &format!("{run}/statement"), None).await.as_str().unwrap().starts_with("%PDF"));

    let emp = person("Nour", "363", "JO", "2026-03-01", "10000", "5000", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(emp)).await;
    let leaving = json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "12",
                          "notice_days": 30, "notice_by_worker": true });
    let mut more = leaving.clone();
    more["deductions"] = json!([{ "kind": "other", "amount": "4000.01" }]);
    let (status, err) = w.ceo.call("POST", &p("payroll/settlements"), Some(more)).await;
    assert_eq!(
        (status, err["fields"]["deductions"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_pay")),
        "an amount typed is never lowered"
    );
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!((dec(&s["totals"]["net"]), dec(&s["settlement"]["unrecovered"])), (Decimal::ZERO, d("11000.00")));
}

/// A settlement drafted before December's run left 15 days unpaid is out of date: 2,922 days of service on 12,000 are
/// 78,065.75, the 2,907 left are 77,572.60 (Art. 51(4)). So is one drafted before the pay of its last days changed.
#[tokio::test]
async fn a_drafted_settlement_is_rechecked_at_approval() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut emp = person("Ravi", "364", "IN", "2019-01-01", "12000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(emp.clone())).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-12-31", "reason": "resignation", "leave_days": "0" });
    let settle = p("payroll/settlements");
    let s = w.ceo.ok("POST", &settle, Some(leaving.clone())).await;
    assert_eq!(dec(&s["settlement"]["gratuity"]), d("78065.75"));
    let december = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let december = p(&format!("payroll/runs/{}", december["id"].as_str().unwrap()));
    let unpaid = json!({ "lines": [{ "employee_id": e["id"], "leave_days": 15 }] });
    w.ceo.ok("PUT", &december, Some(unpaid)).await;
    w.ceo.approve_payroll(&december).await;
    let path = |s: &Value| p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    let changed = (StatusCode::CONFLICT, Some("settlement_changed".to_string()));
    let (status, err) = w.ceo.try_approve_payroll(&path(&s)).await;
    assert_eq!((status, err["error"].as_str().map(str::to_string)), changed, "{err}");
    assert!(w.ceo.call("DELETE", &path(&s), None).await.0.is_success());
    let s = w.ceo.ok("POST", &settle, Some(leaving.clone())).await;
    assert_eq!(dec(&s["settlement"]["gratuity"]), d("77572.60"));
    (emp["basic"], emp["pay_from"]) = (json!("13000"), json!("2026-12-01"));
    w.ceo.ok("PUT", &p(&format!("employees/{}", e["id"].as_str().unwrap())), Some(emp)).await;
    let (status, err) = w.ceo.try_approve_payroll(&path(&s)).await;
    assert_eq!((status, err["error"].as_str().map(str::to_string)), changed, "{err}");
    assert!(w.ceo.call("DELETE", &path(&s), None).await.0.is_success());
    let s = w.ceo.ok("POST", &settle, Some(leaving)).await;
    w.ceo.approve_payroll(&path(&s)).await;
}

/// The last month's timesheet, approved after its run paid the month in full, reaches the leaver through the
/// settlement: 16 hours on rest days (10,000 / 30 / 8 × 16 × 1.5 = 1,000.00); 5 unpaid days given back (10,000 × 5 / 31 =
/// 1,612.90) and out of the 1,826 days of service (34,923.29 instead of 35,027.40).
#[tokio::test]
async fn a_settlement_takes_the_timesheets_no_run_took() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let settle = p("payroll/settlements");
    let e =
        w.ceo.ok("POST", &p("employees"), Some(person("Ravi", "365", "IN", "2021-11-01", "10000", "0", None))).await;
    approved_run(&mut w.ceo, &base, "2026-10").await;
    let leaving = |e: &Value, days: u32| {
        json!({ "employee_id": e["id"], "last_day": "2026-10-31", "reason": "resignation",
                                                "leave_days": "0", "salary_days": days })
    };
    let path = |s: &Value| p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    let early = w.ceo.ok("POST", &settle, Some(leaving(&e, 0))).await;
    let unpaid = ("2026-10-12", "2026-10-16");
    timesheet(&mut w.ceo, &base, &e, "2026-10", &["2026-10-03", "2026-10-04"], unpaid).await;
    let (status, err) = w.ceo.try_approve_payroll(&path(&early)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("settlement_changed")), "{err}");
    assert!(w.ceo.call("DELETE", &path(&early), None).await.0.is_success());
    // Left out on purpose (time off given instead).
    let mut without = leaving(&e, 0);
    without["without_timesheets"] = json!(true);
    let s = w.ceo.ok("POST", &settle, Some(without)).await;
    assert_eq!((dec(&s["settlement"]["gratuity"]), dec(&s["totals"]["net"])), (d("35027.40"), d("35027.40")));
    assert!(w.ceo.call("DELETE", &path(&s), None).await.0.is_success());

    let s = w.ceo.ok("POST", &settle, Some(leaving(&e, 0))).await;
    assert_eq!((dec(&s["settlement"]["gratuity"]), dec(&s["settlement"]["overtime"])), (d("34923.29"), d("1000.00")));
    let items = &s["lines"][0]["deduction_items"];
    assert_eq!((items[0]["kind"].as_str(), dec(&items[0]["amount"])), (Some("overpayment"), d("1612.90")), "{s}");
    assert_eq!(dec(&s["totals"]["net"]), d("34310.39"));
    let reopen = p(&format!("attendance/timesheets/{}/reopen", e["id"].as_str().unwrap()));
    let (status, err) = w.ceo.call("POST", &reopen, Some(json!({ "month": "2026-10" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("in_payroll")));
    w.ceo.approve_payroll(&path(&s)).await;
    w.ceo.ok("POST", &format!("{}/paid", path(&s)), Some(json!({ "date": "2026-11-05" }))).await;
    for basis in ["accrual", "cash"] {
        tb_of(&mut w.ceo, &base, "2026-11-30", basis).await;
    }

    // No run paid October: the settlement pays the 26 days worked, never the 5 unpaid ones.
    let e =
        w.ceo.ok("POST", &p("employees"), Some(person("Nadia", "366", "IN", "2024-01-01", "10000", "0", None))).await;
    timesheet(&mut w.ceo, &base, &e, "2026-10", &[], unpaid).await;
    let (status, err) = w.ceo.call("POST", &settle, Some(leaving(&e, 27))).await;
    assert_eq!(
        (status, err["fields"]["salary_days"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_days_worked")),
        "{err}"
    );
    let s = w.ceo.ok("POST", &settle, Some(leaving(&e, 26))).await;
    assert_eq!(dec(&s["settlement"]["salary"]), d("8387.10"));
}

/// A loan the worker agreed in writing to repay, from January 2027 unless `from` says otherwise.
async fn lend(b: &mut Browser, base: &str, e: &Value, date: &str, amount: &str, from: Option<&str>) -> String {
    let consent = json!({ "name": "Loan consent", "filename": "consent.pdf", "file": consent_pdf(),
                          "links": [{ "kind": "employee", "id": e["id"] }] });
    let consent = b.ok("POST", &format!("{base}/files"), Some(consent)).await;
    let loan = json!({ "employee_id": e["id"], "kind": "loan", "date": date, "amount": amount, "instalment": "1000",
                       "start_month": from.unwrap_or("2027-01"), "consent_file": consent["id"] });
    b.ok("POST", &format!("{base}/payroll/loans"), Some(loan)).await["id"].as_str().unwrap().to_string()
}

/// October on 10,000 with five unpaid days, 12 to 16 October, dated by the timesheet each settlement takes: 26 paid days,
/// 10,000 × 26 / 31 = 8,387.10, whoever pays them and whichever is approved first.
#[tokio::test]
async fn unpaid_days_a_settlement_dated_are_paid_by_no_run() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let wps = json!({ "employer_id": "330894", "routing_code": "203526101" });
    w.ceo.ok("PUT", &p("payroll/settings"), Some(wps)).await;
    let mut settled = Vec::new();
    // The salary days each settlement pays.
    for (name, number, days) in [("Nadia", "401", 26), ("Omar", "402", 10), ("Rana", "403", 0), ("Sara", "404", 26)] {
        let e = person(name, number, "IN", "2024-01-01", "10000", "0", None);
        let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
        timesheet(&mut w.ceo, &base, &e, "2026-10", &[], ("2026-10-12", "2026-10-16")).await;
        let leaving = json!({ "employee_id": e["id"], "last_day": "2026-10-31", "reason": "resignation",
                              "leave_days": "0", "salary_days": days });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving.clone())).await;
        settled.push((e, p(&format!("payroll/runs/{}", s["id"].as_str().unwrap())), leaving));
    }
    let make = Some(json!({ "month": "2026-10" }));
    let early = w.ceo.ok("POST", &p("payroll/runs"), make.clone()).await;
    let early = p(&format!("payroll/runs/{}", early["id"].as_str().unwrap()));
    for (_, path, _) in &settled[..3] {
        w.ceo.approve_payroll(path).await;
    }
    let (status, err) = w.ceo.try_approve_payroll(&early).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("salary_paid_by_settlement")), "{err}");
    assert!(w.ceo.call("DELETE", &early, None).await.0.is_success());

    // Nadia's settlement left nothing. Omar's paid his last ten days, 22 to 31 October (3,225.81): the run has 1 to 21,
    // of them 16 paid (5,161.29). Rana's paid no salary: the run has all 26 days.
    let run = w.ceo.ok("POST", &p("payroll/runs"), make).await;
    assert!(run["lines"].as_array().unwrap().iter().all(|l| l["employee_id"] != settled[0].0["id"]), "{run}");
    let of = |k: usize| {
        let l = line_of(&run, &settled[k].0).1;
        (l["end"].as_str().unwrap().to_string(), l["leave_days"].as_u64().unwrap(), dec(&l["net"]))
    };
    assert_eq!(of(1), ("2026-10-21".into(), 5, d("5161.29")));
    assert_eq!(of(2), ("2026-10-31".into(), 5, d("8387.10")));
    let sif = w.ceo.ok("GET", &format!("{}/sif", settled[0].1), None).await["content"].as_str().unwrap().to_string();
    assert!(sif.contains(",2026-10-01,2026-10-31,31,8387.10,"), "{sif}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()))).await;

    // The other order: the run paid Sara 31 days, so her settlement pays none and takes five back.
    let (_, path, leaving) = &settled[3];
    let (status, err) = w.ceo.try_approve_payroll(path).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("salary_paid_by_run")), "{err}");
    assert!(w.ceo.call("DELETE", path, None).await.0.is_success());
    let mut again = leaving.clone();
    again["salary_days"] = json!(0);
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(again)).await;
    let items = s["lines"][0]["deduction_items"].as_array().unwrap();
    assert_eq!((items.len(), dec(&items[0]["amount"])), (1, d("1612.90")), "{s}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
}

/// Overtime of a leaver's last days is paid within 14 days (Decree-Law 33/2021 Art. 53), not at the month end: the
/// timesheet can be approved the day after the last working day. Eight hours on a rest day on 10,000 are 500.
#[tokio::test]
async fn a_leavers_last_timesheet_closes_on_the_last_working_day() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let today = fiscenvo::invoices::today();
    let last = today.previous_day().unwrap();
    let month = last.to_string()[..7].to_string();
    let mut emp = person("Ravi", "411", "IN", "2024-01-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(emp.clone())).await;
    let id = e["id"].as_str().unwrap().to_string();
    let punches = json!([{ "kind": "in", "at": format!("{last}T08:00:00+04:00") },
                         { "kind": "out", "at": format!("{last}T16:00:00+04:00") }]);
    let shift = json!({ "employee_id": id, "date": last.to_string(), "punches": punches, "reason": "Paper timesheet" });
    w.ceo.ok("POST", &p("attendance/shifts"), Some(shift)).await;
    let approve = p(&format!("attendance/timesheets/{id}/approve"));
    let body = Some(json!({ "month": month }));
    if last.month() == today.month() {
        let (status, err) = w.ceo.call("POST", &approve, body.clone()).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_open")), "still employed");
    }
    emp["end_date"] = json!(last.to_string());
    w.ceo.ok("PUT", &p(&format!("employees/{id}")), Some(emp)).await;
    let sheet = w.ceo.ok("GET", &p(&format!("attendance/timesheets/{id}?month={month}")), None).await;
    assert_eq!(sheet["closed"], true);
    w.ceo.ok("POST", &approve, body).await;
    let leaving = json!({ "employee_id": id, "last_day": last.to_string(), "reason": "resignation", "leave_days": "0",
                          "salary_days": last.day() });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!(dec(&s["settlement"]["overtime"]), Decimal::from(500), "{s}");
    let path = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&path).await;
    let paid = w.ceo.ok("POST", &format!("{path}/paid"), Some(json!({ "date": today.to_string() }))).await;
    assert_eq!(paid["late_days"], 0);
    // No later run pays it again.
    let (status, err) = w.ceo.call("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("no_employees")), "{err}");
}

/// What a leaver owes comes off the last wages only within Art. 25's limits; the end-of-service benefits carry it in full
/// (Art. 51(7)). Ten days of October on 9,300 are 3,000 of wages.
#[tokio::test]
async fn a_settlements_wages_keep_the_limits_on_deductions() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number, joined) in
        [("Amal", "421", "2026-03-01"), ("Basil", "422", "2026-03-01"), ("Carla", "423", "2025-10-11")]
    {
        let e = person(name, number, "IN", joined, "9300", "0", None);
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    approved_run(&mut w.ceo, &base, "2026-09").await;
    let settle = p("payroll/settlements");
    let leaving = |e: &Value| {
        json!({ "employee_id": e["id"], "last_day": "2026-10-10", "reason": "resignation", "leave_days": "0",
                "salary_days": 10 })
    };
    let figures = |s: &Value| (dec(&s["totals"]["net"]), dec(&s["settlement"]["unrecovered"]));
    // September's five unpaid days, paid then: 9,300 × 5 / 30 = 1,550, of which 20% of the wage, 600, comes back.
    timesheet(&mut w.ceo, &base, &staff[0], "2026-09", &[], ("2026-09-07", "2026-09-11")).await;
    let mut fined = leaving(&staff[0]);
    fined["deductions"] = json!([{ "kind": "penalty", "amount": "150.01" }]);
    let (status, err) = w.ceo.call("POST", &settle, Some(fined)).await;
    assert_eq!(
        (status, err["fields"]["deductions"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_legal_limit")),
        "5% of 3,000 is 150: {err}"
    );
    let s = w.ceo.ok("POST", &settle, Some(leaving(&staff[0]))).await;
    assert_eq!(figures(&s), (Decimal::from(2400), Decimal::from(950)), "{s}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    // A loan with consent: half the wage.
    lend(&mut w.ceo, &base, &staff[1], "2026-09-15", "2000", None).await;
    let s = w.ceo.ok("POST", &settle, Some(leaving(&staff[1]))).await;
    assert_eq!(figures(&s), (Decimal::from(1500), Decimal::from(500)), "{s}");
    // 365 days of service, 21 × 310 = 6,510 of gratuity: all of it and half the wage repay 8,010 of 20,000.
    lend(&mut w.ceo, &base, &staff[2], "2026-09-15", "20000", None).await;
    let s = w.ceo.ok("POST", &settle, Some(leaving(&staff[2]))).await;
    assert_eq!(dec(&s["settlement"]["gratuity"]), Decimal::from(6510));
    assert_eq!(figures(&s), (Decimal::from(1500), Decimal::from(11_990)), "{s}");
}

/// December all on unpaid leave, first in its run and then in the timesheet: 396 days less 31 are 365 days of service,
/// 21 days' wage on 10,000 are 7,000 (Art. 51), and no salary is taken back.
#[tokio::test]
async fn a_fully_unpaid_month_leaves_the_service_once() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e =
        w.ceo.ok("POST", &p("employees"), Some(person("Ravi", "431", "IN", "2024-12-01", "10000", "0", None))).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2025-12" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let unpaid = json!({ "lines": [{ "employee_id": e["id"], "leave_days": 31 }] });
    w.ceo.ok("PUT", &run, Some(unpaid)).await;
    w.ceo.approve_payroll(&run).await;
    timesheet(&mut w.ceo, &base, &e, "2025-12", &[], ("2025-12-01", "2025-12-31")).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2025-12-31", "reason": "resignation", "leave_days": "0" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!((dec(&s["settlement"]["gratuity"]), dec(&s["totals"]["net"])), (d("7000"), d("7000")), "{s}");
    assert!(s["lines"][0].get("deduction_items").is_none(), "{s}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
}

/// A savings scheme from 1 January 2026 freezes the gratuity of 2025: 365 days on 10,000 are 7,000. An unpaid day of
/// December leaves 364 of them, 6,980.82, also when January takes its timesheet; one of January changes nothing.
#[tokio::test]
async fn unpaid_days_count_on_their_own_side_of_a_savings_scheme() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number) in [("Amal", "441"), ("Basil", "442"), ("Carla", "443"), ("Dina", "444")] {
        let mut e = person(name, number, "IN", "2025-01-01", "10000", "0", None);
        e["eos"] = json!({ "scheme": "savings", "from": "2026-01-01", "basic": "10000" });
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    approved_run(&mut w.ceo, &base, "2025-12").await;
    for (k, month, day) in [
        (0, "2025-12", "2025-12-10"),
        (1, "2025-12", "2025-12-10"),
        (2, "2026-01", "2026-01-01"),
        (3, "2026-01", "2026-01-01"),
    ] {
        timesheet(&mut w.ceo, &base, &staff[k], month, &[], (day, day)).await;
    }
    let run = async |b: &mut Browser, month: &str, take: &Value| {
        let r = b.ok("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
        let r = p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()));
        b.ok("POST", &format!("{r}/attendance"), Some(json!({ "employee_ids": [take["id"]] }))).await;
        b.approve_payroll(&r).await;
    };
    let gratuity = async |b: &mut Browser, day: &str, e: &Value| {
        let g = b.ok("GET", &p(&format!("payroll/gratuity?as_of={day}")), None).await;
        let row = g["employees"].as_array().unwrap().iter().find(|x| x["employee_id"] == e["id"]).unwrap().clone();
        (dec(&row["entitlement"]), dec(&row["provision"]))
    };
    // Taken by January's run: the provision is 7,000 × 364 / 365.
    run(&mut w.ceo, "2026-01", &staff[0]).await;
    assert_eq!(gratuity(&mut w.ceo, "2026-01-31", &staff[0]).await, (d("6980.82"), d("6980.82")));
    // Taken by a settlement in January.
    for (k, owed) in [(1, "6980.82"), (2, "7000")] {
        let leaving = json!({ "employee_id": staff[k]["id"], "last_day": "2026-01-31", "reason": "resignation",
                              "leave_days": "0" });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        assert_eq!(dec(&s["settlement"]["gratuity"]), d(owed), "{s}");
        w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    }
    // January's day, taken by February's run.
    run(&mut w.ceo, "2026-02", &staff[3]).await;
    assert_eq!(gratuity(&mut w.ceo, "2026-02-28", &staff[3]).await, (d("7000"), d("7000")));
}

/// December's five unpaid days, added to January before December's run was approved, count at January's 12,000 for want of
/// December's pay: 1,935.48. Approved at 10,000 they are 1,612.90: January is not approved until that figure is taken.
#[tokio::test]
async fn attendance_added_at_another_pay_is_reviewed_before_approval() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut emp = person("Omar", "451", "IN", "2024-01-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(emp.clone())).await;
    let december = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2025-12" }))).await;
    emp["basic"] = json!("12000");
    w.ceo.ok("PUT", &p(&format!("employees/{}", e["id"].as_str().unwrap())), Some(emp)).await;
    timesheet(&mut w.ceo, &base, &e, "2025-12", &[], ("2025-12-08", "2025-12-12")).await;
    let january = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-01" }))).await;
    assert_eq!(january["attendance"][0]["changed"], true, "not added yet");
    let path = |r: &Value| p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()));
    let add = Some(json!({ "employee_ids": [e["id"]] }));
    let january_run = path(&january);
    let taken = w.ceo.ok("POST", &format!("{january_run}/attendance"), add.clone()).await;
    assert_eq!((dec(&taken["totals"]["net"]), &taken["attendance"][0]["changed"]), (d("10064.52"), &json!(false)));
    w.ceo.approve_payroll(&path(&december)).await;
    let seen = w.ceo.ok("GET", &january_run, None).await;
    assert_eq!(seen["attendance"][0]["changed"], true, "{seen}");
    assert_eq!(seen["problems"]["lines.0.attendance"], "attendance_changed", "{seen}");
    let (status, err) = w.ceo.try_approve_payroll(&january_run).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("attendance_changed")), "{err}");
    let taken = w.ceo.ok("POST", &format!("{january_run}/attendance"), add).await;
    assert_eq!((dec(&taken["totals"]["net"]), &taken["problems"]), (d("10387.10"), &json!({})));
    w.ceo.approve_payroll(&january_run).await;
}

/// The contribution salary of the year is the one January's run counted (Decree-Law 57/2023 Art. 10(2)): Mariam's basic
/// and housing, 11,000, though the year before the same 12,000 of pay had 2,000 of housing; and Sara's 15,000, though she
/// was raised before January's draft was saved again.
#[tokio::test]
async fn the_years_contribution_salary_is_the_one_january_counted() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let insurance = json!({ "scheme": "gpssa", "registered_on": "2024-03-01", "components": ["basic", "housing"] });
    let mut mariam = person("Mariam", "461", "AE", "2024-03-01", "10000", "2000", Some(insurance));
    let m = w.ceo.ok("POST", &p("employees"), Some(mariam.clone())).await;
    let mut sara = person("Sara", "462", "AE", "2024-03-01", "15000", "0", gpssa("2024-03-01"));
    let s = w.ceo.ok("POST", &p("employees"), Some(sara.clone())).await;
    approved_run(&mut w.ceo, &base, "2025-12").await;
    (mariam["housing"], mariam["transport"]) = (json!("1000"), json!("1000"));
    w.ceo.ok("PUT", &p(&format!("employees/{}", m["id"].as_str().unwrap())), Some(mariam)).await;
    let january = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-01" }))).await;
    sara["basic"] = json!("17000");
    w.ceo.ok("PUT", &p(&format!("employees/{}", s["id"].as_str().unwrap())), Some(sara)).await;
    let january = p(&format!("payroll/runs/{}", january["id"].as_str().unwrap()));
    let edit = json!({ "lines": [{ "employee_id": m["id"], "variable": "100" }, { "employee_id": s["id"] }] });
    let share = |run: &Value, e: &Value| {
        let c = &line_of(run, e).1["pension"];
        (dec(&c["salary"]), dec(&c["employee"]))
    };
    let (hers, saras) = ((d("11000"), d("1210")), (d("15000"), d("1650")));
    let saved = w.ceo.ok("PUT", &january, Some(edit)).await;
    assert_eq!((share(&saved, &m), share(&saved, &s)), (hers, saras));
    timesheet(&mut w.ceo, &base, &s, "2026-01", &[], ("2026-01-12", "2026-01-12")).await;
    let add = json!({ "employee_ids": [s["id"]] });
    let added = w.ceo.ok("POST", &format!("{january}/attendance"), Some(add)).await;
    assert_eq!(line_of(&added, &s).1["leave_days"], 1);
    assert_eq!((share(&added, &m), share(&added, &s)), (hers, saras));
    w.ceo.approve_payroll(&january).await;
    let february = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-02" }))).await;
    assert_eq!((share(&february, &m), share(&february, &s)), (hers, saras));
}

/// Cash books: the 454.84 of Khalid's pension share his October pay could not carry is a claim on him once the fund is
/// paid, not a cost; November's pay clears it. Both bases end at 11,290.32 of pay and 2,500 of employer contributions.
#[tokio::test]
async fn cash_books_hold_an_advanced_pension_share_as_a_claim() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let new = person("Khalid", "471", "AE", "2026-10-28", "10000", "0", gpssa("2026-10-28"));
    w.ceo.ok("POST", &p("employees"), Some(new)).await;
    let fund = |date: &str| {
        json!({ "date": date, "memo": "GPSSA", "lines": [{ "account": "2310", "debit": "2350", "credit": "0" },
                                                         { "account": "1010", "debit": "0", "credit": "2350" }] })
    };
    let october = approved_run(&mut w.ceo, &base, "2026-10").await;
    w.ceo.ok("POST", &p(&format!("payroll/runs/{october}/paid")), Some(json!({ "date": "2026-11-01" }))).await;
    w.ceo.ok("POST", &p("ledger/journals"), Some(fund("2026-11-10"))).await;
    let november = approved_run(&mut w.ceo, &base, "2026-11").await;
    w.ceo.ok("POST", &p(&format!("payroll/runs/{november}/paid")), Some(json!({ "date": "2026-12-01" }))).await;
    w.ceo.ok("POST", &p("ledger/journals"), Some(fund("2026-12-10"))).await;
    for (day, basis, salaries, employer, claim) in [
        ("2026-11-05", "cash", "645.16", "0", "0"),
        ("2026-11-29", "cash", "645.16", "1895.16", "454.84"),
        ("2026-11-29", "accrual", "1290.32", "1250", "454.84"),
        ("2026-12-01", "cash", "9545.16", "1895.16", "0"),
        ("2026-12-10", "cash", "9545.16", "4245.16", "0"),
        ("2026-12-10", "accrual", "11290.32", "2500", "0"),
    ] {
        let t = tb_of(&mut w.ceo, &base, day, basis).await;
        let of = |code: &str| t.get(code).copied().unwrap_or_default();
        assert_eq!((of("6300"), of("6305"), of("1460")), (d(salaries), d(employer), d(claim)), "{day} {basis}");
    }
}

/// 25 unpaid days of November and one of October on 10,000: 1,666.67 of pay gives at most half, 833.33, for the pension
/// share and October's 322.58 together. The pension takes it, 266.67 is carried, and the 322.58 stays to be taken later.
#[tokio::test]
async fn pension_and_overpaid_wages_share_one_limit() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let new = person("Mariam", "481", "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01"));
    let e = w.ceo.ok("POST", &p("employees"), Some(new)).await;
    approved_run(&mut w.ceo, &base, "2026-10").await;
    timesheet(&mut w.ceo, &base, &e, "2026-10", &[], ("2026-10-12", "2026-10-12")).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let days = |n: u32| Some(json!({ "lines": [{ "employee_id": e["id"], "leave_days": n }] }));
    w.ceo.ok("PUT", &run, days(25)).await;
    let short = w.ceo.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": [e["id"]] }))).await;
    // Worked in full, the pay carries both; the days changed back, the split is as before.
    let full = w.ceo.ok("PUT", &run, days(0)).await;
    assert_eq!(dec(&full["totals"]["deductions"]), d("1422.58"), "1,100 and 322.58");
    let again = w.ceo.ok("PUT", &run, days(25)).await;
    for r in [&short, &again] {
        let l = &r["lines"][0];
        assert_eq!((dec(&l["deductions"]), dec(&l["pension_carried"])), (d("833.33"), d("266.67")), "{l}");
        assert_eq!(dec(&l["attendance"]["unrecovered"]), d("322.58"), "{l}");
        assert_eq!(r["problems"], json!({}));
    }
    w.ceo.approve_payroll(&run).await;
}

/// The settlement states what is left of a loan at its approval: 18 days' leave on 10,000, 6,000, repays part of 20,000,
/// and the month's run took 1,000 since it was drafted.
#[tokio::test]
async fn a_settlement_states_the_loan_left_at_approval() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let emp = person("Omar", "491", "EG", "2026-03-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(emp)).await;
    let loan = lend(&mut w.ceo, &base, &e, "2026-10-05", "20000", Some("2026-11")).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!(dec(&run["lines"][0]["deduction_items"][0]["amount"]), Decimal::from(1000), "{run}");
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "18" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving.clone())).await;
    assert_eq!(dec(&s["settlement"]["unrecovered"]), Decimal::from(14_000));
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()))).await;
    let path = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    let (status, err) = w.ceo.try_approve_payroll(&path).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("settlement_changed")), "{err}");
    assert!(w.ceo.call("DELETE", &path, None).await.0.is_success());
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!(dec(&s["settlement"]["unrecovered"]), Decimal::from(13_000));
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    let loan = w.ceo.ok("GET", &p(&format!("payroll/loans/{loan}")), None).await;
    assert_eq!(dec(&loan["balance"]), Decimal::from(13_000));
}

/// December approved before November: its 25 unpaid days on 10,000 carry 132.26 of the pension share. November, an
/// earlier month, has nothing to give back; January does.
#[tokio::test]
async fn an_earlier_run_gives_back_nothing_of_a_later_one() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let new = person("Mariam", "501", "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01"));
    let e = w.ceo.ok("POST", &p("employees"), Some(new)).await;
    let december = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let december = p(&format!("payroll/runs/{}", december["id"].as_str().unwrap()));
    let unpaid = json!({ "lines": [{ "employee_id": e["id"], "leave_days": 25 }] });
    let l = w.ceo.ok("PUT", &december, Some(unpaid)).await["lines"][0].clone();
    assert_eq!((dec(&l["deductions"]), dec(&l["pension_carried"])), (d("967.74"), d("132.26")));
    w.ceo.approve_payroll(&december).await;
    let november = approved_run(&mut w.ceo, &base, "2026-11").await;
    let november = w.ceo.ok("GET", &p(&format!("payroll/runs/{november}")), None).await;
    assert_eq!(dec(&november["totals"]["deductions"]), Decimal::from(1100));
    for (day, claim) in [("2026-11-30", "0"), ("2026-12-31", "132.26")] {
        let t = tb_of(&mut w.ceo, &base, day, "accrual").await;
        assert_eq!(t.get("1460").copied().unwrap_or_default(), d(claim), "{day}");
    }
    let january = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2027-01" }))).await;
    assert_eq!(dec(&january["totals"]["deductions"]), d("1232.26"));
}

/// November's draft, saved again or given its timesheets once the pay is higher, owes the contributions of the pay it was
/// made with: DEWS after five years 20,000 × 8.33% = 1,666.00, ADPF 10,000 × 11% = 1,100, GPSSA on a typed salary of
/// 15,000 × 11% = 1,650. December's counts the new pay: 24,000, 12,000 and 18,000.
#[tokio::test]
async fn a_drafts_contributions_keep_the_pay_it_was_made_with() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let adpf = json!({ "scheme": "adpf", "registered_on": "2024-03-01" });
    let typed = json!({ "scheme": "gpssa", "registered_on": "2024-03-01", "salary": "15000" });
    let mut staff = [
        (person("Lina", "511", "JO", "2019-01-01", "20000", "0", None), "24000"),
        (person("Hessa", "512", "AE", "2024-03-01", "10000", "0", Some(adpf)), "12000"),
        (person("Sara", "513", "AE", "2024-03-01", "15000", "0", Some(typed)), "18000"),
    ];
    staff[0].0["eos"] = json!({ "scheme": "dews", "from": "2020-02-01" });
    let mut made = Vec::new();
    for (e, _) in &staff {
        made.push(w.ceo.ok("POST", &p("employees"), Some(e.clone())).await);
    }
    let november = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    staff[2].0["pension"]["salary"] = json!("18000");
    for ((mut data, raised), e) in staff.into_iter().zip(&made) {
        data["basic"] = json!(raised);
        w.ceo.ok("PUT", &p(&format!("employees/{}", e["id"].as_str().unwrap())), Some(data)).await;
        timesheet(&mut w.ceo, &base, e, "2026-11", &[], ("2026-11-10", "2026-11-10")).await;
    }
    let shares = |run: &Value| {
        let of = |k: usize| line_of(run, &made[k]).1.clone();
        [dec(&of(0)["scheme"]["amount"]), dec(&of(1)["pension"]["employee"]), dec(&of(2)["pension"]["employee"])]
    };
    let kept = [d("1666.00"), d("1100"), d("1650")];
    assert_eq!(shares(&november), kept);
    let run = p(&format!("payroll/runs/{}", november["id"].as_str().unwrap()));
    let lines: Vec<Value> = made.iter().map(|e| json!({ "employee_id": e["id"], "variable": "100" })).collect();
    let saved = w.ceo.ok("PUT", &run, Some(json!({ "lines": lines }))).await;
    assert_eq!(shares(&saved), kept);
    let ids: Vec<&Value> = made.iter().map(|e| &e["id"]).collect();
    let added = w.ceo.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": ids }))).await;
    assert_eq!(shares(&added), kept);
    w.ceo.approve_payroll(&run).await;
    let december = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    assert_eq!(shares(&december), [d("1999.20"), d("1320"), d("1980")]);
}

/// December's run, booked on the 31st, pays 6 of 31 days on 10,000, 1,935.48: half, 967.74, goes to the pension share of
/// 1,100 and 132.26 is carried. The settlement of 28 December takes it off 12 days' leave, 4,000.
#[tokio::test]
async fn a_settlement_takes_back_the_share_its_own_month_advanced() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let new = person("Mariam", "521", "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01"));
    let e = w.ceo.ok("POST", &p("employees"), Some(new)).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let unpaid = json!({ "lines": [{ "employee_id": e["id"], "leave_days": 25 }] });
    w.ceo.ok("PUT", &run, Some(unpaid)).await;
    w.ceo.approve_payroll(&run).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-12-28", "reason": "resignation", "leave_days": "12" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!((dec(&s["settlement"]["pension_owed"]), dec(&s["totals"]["net"])), (d("132.26"), d("3867.74")), "{s}");
    let settled = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&settled).await;
    let t = tb_of(&mut w.ceo, &base, "2026-12-31", "accrual").await;
    assert_eq!(t.get("1460").copied().unwrap_or_default(), Decimal::ZERO);
    // Paid on 29 December, two days before the run is booked, and the fund on 5 January: 1,100 and 1,250 are the cost, and he
    // owes nothing any more.
    w.ceo.ok("POST", &format!("{settled}/paid"), Some(json!({ "date": "2026-12-29" }))).await;
    let fund = json!({ "date": "2027-01-05", "memo": "GPSSA",
                       "lines": [{ "account": "2310", "debit": "2350", "credit": "0" },
                                 { "account": "1010", "debit": "0", "credit": "2350" }] });
    w.ceo.ok("POST", &p("ledger/journals"), Some(fund)).await;
    let t = tb_of(&mut w.ceo, &base, "2027-01-05", "cash").await;
    let of = |code: &str| t.get(code).copied().unwrap_or_default();
    assert_eq!((of("6305"), of("1460"), of("2310")), (Decimal::from(2350), Decimal::ZERO, Decimal::ZERO));
}

/// 1 November 2025 to 31 October 2026 are 365 days: 21 days' wage on 10,000, 7,000. The five unpaid days October's draft
/// holds leave 360, under the year Art. 51 asks for: nothing. So the settlement waits for that run.
#[tokio::test]
async fn a_settlement_waits_for_the_unpaid_days_of_a_draft_run() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let new = person("Ravi", "531", "IN", "2025-11-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(new)).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-10-31", "reason": "resignation", "leave_days": "0" });
    let settle = p("payroll/settlements");
    let path = |r: &Value| p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()));
    let early = w.ceo.ok("POST", &settle, Some(leaving.clone())).await;
    assert_eq!(dec(&early["settlement"]["gratuity"]), d("7000"));
    timesheet(&mut w.ceo, &base, &e, "2026-10", &[], ("2026-10-12", "2026-10-16")).await;
    let run = path(&w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-10" }))).await);
    w.ceo.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": [e["id"]] }))).await;
    let waits = (StatusCode::CONFLICT, Some("unpaid_days_in_draft"));
    let (status, err) = w.ceo.try_approve_payroll(&path(&early)).await;
    assert_eq!((status, err["error"].as_str()), waits, "{err}");
    assert!(w.ceo.call("DELETE", &path(&early), None).await.0.is_success());
    let (status, err) = w.ceo.call("POST", &settle, Some(leaving.clone())).await;
    assert_eq!((status, err["error"].as_str()), waits, "{err}");
    w.ceo.approve_payroll(&run).await;
    let s = w.ceo.ok("POST", &settle, Some(leaving)).await;
    assert_eq!((dec(&s["settlement"]["gratuity"]), dec(&s["totals"]["net"])), (Decimal::ZERO, Decimal::ZERO), "{s}");
    w.ceo.approve_payroll(&path(&s)).await;
}

/// One MOHRE person number is one person: Priya Nair entered twice would be paid AED 27,000.00 instead of 13,500.00, and
/// the WPS file would carry both salaries. Someone hired again after leaving is a new employment.
#[tokio::test]
async fn one_person_is_employed_once() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let settings = json!({ "employer_id": "1234567890123", "routing_code": "803320101" });
    w.ceo.ok("PUT", &p("payroll/settings"), Some(settings)).await;
    let mut priya = person("Priya Nair", "10000011", "IN", "2024-01-01", "10000", "3500", None);
    priya["emirates_id"] = json!("784-1990-1234567-1");
    // Two people save her at the same moment.
    let (path, mut tab) = (p("employees"), w.ceo.clone());
    let (a, b) =
        tokio::join!(w.ceo.call("POST", &path, Some(priya.clone())), tab.call("POST", &path, Some(priya.clone())));
    let (saved, refused) = if a.0 == StatusCode::CREATED { (a, b) } else { (b, a) };
    let taken = |r: &(StatusCode, Value), field: &str| {
        assert_eq!((r.0, r.1["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("taken")), "{}", r.1);
    };
    assert_eq!(saved.0, StatusCode::CREATED, "{}", saved.1);
    taken(&refused, "person_id");
    let zeros = person("P. Nair", "00000010000011", "IN", "2025-01-01", "10000", "3500", None);
    taken(&w.ceo.call("POST", &path, Some(zeros)).await, "person_id");
    let mut other_card = person("Priya N", "10000012", "IN", "2025-01-01", "10000", "3500", None);
    other_card["emirates_id"] = json!("784199012345671");
    taken(&w.ceo.call("POST", &path, Some(other_card)).await, "emirates_id");
    let hr =
        json!({ "name": "Priya Nair", "nationality": "IN", "joining_date": "2025-01-01", "person_id": "10000011" });
    taken(&w.ceo.call("POST", &p("people"), Some(hr)).await, "person_id");

    // An edit cannot take her number either.
    let omar = person("Omar Haddad", "10000013", "JO", "2024-01-01", "8000", "0", None);
    let mut omar = w.ceo.ok("POST", &path, Some(omar)).await;
    let omar_path = p(&format!("employees/{}", omar["id"].as_str().unwrap()));
    let mut edit = omar.clone();
    edit["person_id"] = json!("10000011");
    taken(&w.ceo.call("PUT", &omar_path, Some(edit)).await, "person_id");
    // He leaves in June and is hired again in September under his number.
    omar["end_date"] = json!("2026-06-30");
    w.ceo.ok("PUT", &omar_path, Some(omar)).await;
    let back = person("Omar Haddad", "10000013", "JO", "2026-09-01", "9000", "0", None);
    w.ceo.ok("POST", &path, Some(back)).await;

    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-10" }))).await;
    assert_eq!(run["lines"].as_array().unwrap().len(), 2);
    assert_eq!(dec(&run["totals"]["net"]), d("22500"), "13,500 and 9,000");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()))).await;
}

/// Mariam leaves on 10 November and is hired again on the 20th at 10,000. Her month owes the fund 1,100 and 1,250 once: on
/// the first record while it has pay; with its ten days unpaid, on the new one, whose eleven days, 3,666.67, then pay
/// 2,566.67; and back again. The approved run books it once.
#[tokio::test]
async fn a_month_hired_again_in_owes_its_pension_on_the_paid_record() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut before = person("Mariam", "621", "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01"));
    before["end_date"] = json!("2026-11-10");
    let before = w.ceo.ok("POST", &p("employees"), Some(before)).await;
    let back = person("Mariam", "621", "AE", "2026-11-20", "10000", "0", gpssa("2024-03-01"));
    let back = w.ceo.ok("POST", &p("employees"), Some(back)).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let whole = Some((d("1100"), d("1250")));
    for (unpaid, right, net) in [
        (0, [whole, None], "3666.67"),
        (10, [None, whole], "2566.67"),
        (9, [whole, None], "3666.67"),
        (10, [None, whole], "2566.67"),
    ] {
        // Only the first record is sent: the other one follows.
        let edit = json!({ "lines": [{ "employee_id": before["id"], "leave_days": unpaid }] });
        let saved = w.ceo.ok("PUT", &run, Some(edit)).await;
        let share = |e: &Value| {
            let c = line_of(&saved, e).1["pension"].clone();
            (!c.is_null()).then(|| (dec(&c["employee"]), dec(&c["employer"])))
        };
        assert_eq!([share(&before), share(&back)], right, "{unpaid} unpaid days: {saved}");
        assert_eq!(dec(&line_of(&saved, &back).1["net"]), d(net), "{unpaid} unpaid days");
    }
    w.ceo.approve_payroll(&run).await;
    let books = tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await;
    assert_eq!((books["2310"], books["6305"]), (d("-2350"), d("1250")));
}

/// Mariam's two services in November, to the 10th and from the 20th to the 30th, are settled for ten and eleven days: the
/// first owes the month's contribution, 1,100 and 1,250, the second none, so 3,666.67. That rests on the first, which is
/// taken back only after the second; its ten days unpaid after all, the second then owes it and pays 2,566.67.
#[tokio::test]
async fn a_settlement_another_record_of_the_month_counts_on_stays() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut records = Vec::new();
    for (joined, end, days) in [("2024-03-01", "2026-11-10", 10), ("2026-11-20", "2026-11-30", 11)] {
        let mut e = person("Mariam", "622", "AE", joined, "10000", "0", gpssa("2024-03-01"));
        e["end_date"] = json!(end);
        records.push((w.ceo.ok("POST", &p("employees"), Some(e)).await, end, days));
    }
    let settle = async |b: &mut Browser, (e, end, days): &(Value, &str, u32)| {
        let leaving = json!({ "employee_id": e["id"], "last_day": end, "reason": "resignation", "leave_days": "0",
                              "salary_days": days });
        let s = b.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        let path = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
        (path.clone(), b.approve_payroll(&path).await)
    };
    let (first, made) = settle(&mut w.ceo, &records[0]).await;
    let c = &made["lines"][0]["pension"];
    assert_eq!((dec(&c["employee"]), dec(&c["employer"])), (d("1100"), d("1250")), "{made}");
    let (second, made) = settle(&mut w.ceo, &records[1]).await;
    assert_eq!(dec(&made["totals"]["net"]), d("3666.67"), "{made}");
    let why = || Some(json!({ "reason": "Ten days were unpaid" }));
    let (status, err) = w.ceo.call("POST", &format!("{first}/reopen"), why()).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("later_run")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("Mariam (2026-11)"), "{err}");
    assert!(!w.ceo.ok("GET", &first, None).await["later_run"].is_null());
    for s in [&second, &first] {
        w.ceo.ok("POST", &format!("{s}/reopen"), why()).await;
        w.ceo.ok("DELETE", s, None).await;
    }
    timesheet(&mut w.ceo, &base, &records[0].0, "2026-11", &[], ("2026-11-01", "2026-11-10")).await;
    records[0].2 = 0;
    for (k, net) in [(0, "0"), (1, "2566.67")] {
        let (_, made) = settle(&mut w.ceo, &records[k]).await;
        assert_eq!(dec(&made["totals"]["net"]), d(net), "{made}");
    }
}

/// The books brought in hold 34,438.36 of gratuity for Ravi, who joined on 1 December 2021 on a basic of 10,000 and has
/// earned 35,027.40 on 30 November 2026: the first run books the 589.04 between them, and his settlement on 10 December
/// (35,301.37) empties the account.
#[tokio::test]
async fn a_provision_brought_in_is_taken_over() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let ravi = person("Ravi", "601", "IN", "2021-12-01", "10000", "0", None);
    let ravi = w.ceo.ok("POST", &p("employees"), Some(ravi)).await;
    let opening = json!({ "date": "2026-10-31", "memo": "Opening balances", "lines": [
        { "account": "1010", "debit": "34438.36", "credit": "0" },
        { "account": "2300", "debit": "0", "credit": "34438.36" }] });
    w.ceo.ok("POST", &p("ledger/journals"), Some(opening)).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()))).await;
    assert_eq!((dec(&run["taken_over"]["gratuity"]), &run["left_over"]), (d("34438.36"), &Value::Null), "{run}");
    let books = tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await;
    assert_eq!((books["2300"], books["6310"]), (d("-35027.40"), d("589.04")));
    let report = w.ceo.ok("GET", &p("payroll/gratuity?as_of=2026-11-30"), None).await;
    assert_eq!(dec(&report["total_provision"]), d("35027.40"));
    let leaving = json!({ "employee_id": ravi["id"], "last_day": "2026-12-10", "reason": "resignation",
                          "leave_days": "0", "salary_days": 10 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    let books = tb_of(&mut w.ceo, &base, "2026-12-31", "accrual").await;
    assert_eq!((books.get("2300").copied().unwrap_or_default(), books["6310"]), (d("0"), d("863.01")));
}

/// Omar's basic is 16,000 instead of 10,000 from 16 December: November is paid 10,000.00, December 10,000 × 15 / 31 +
/// 16,000 × 16 / 31 = 13,096.77. The settlement of 20 December pays its last ten days on five days of each, 130,000 / 31 =
/// 4,193.55, and the leave of three days on the last basic, 1,600.
#[tokio::test]
async fn a_change_of_pay_counts_from_its_first_day() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut omar = person("Omar", "611", "IN", "2024-01-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(omar.clone())).await;
    assert_eq!(e["next_pay_from"], "2024-01-01", "nothing paid yet: {e}");
    approved_run(&mut w.ceo, &base, "2026-10").await;
    let path = p(&format!("employees/{}", e["id"].as_str().unwrap()));
    omar["basic"] = json!("16000");
    omar["pay_from"] = json!("2026-12-32");
    let (status, err) = w.ceo.call("PUT", &path, Some(omar.clone())).await;
    assert_eq!((status, &err["fields"]["pay_from"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid_date")));
    omar["pay_from"] = json!("2026-12-16");
    let saved = w.ceo.ok("PUT", &path, Some(omar.clone())).await;
    assert_eq!((&saved["next_pay_from"], &saved["pay_from"]), (&json!("2026-11-01"), &json!("2026-12-16")));
    assert_eq!(dec(&saved["pay_before"][0]["basic"]), d("10000"));
    let mut paid = async |month: &str| {
        let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
        let l = run["lines"][0].clone();
        (run["id"].as_str().unwrap().to_string(), dec(&l["fixed_paid"]), dec(&l["basic"]))
    };
    assert_eq!(paid("2026-11").await.1, d("10000.00"));
    let (december, fixed, basic) = paid("2026-12").await;
    assert_eq!((fixed, basic), (d("13096.77"), d("16000")));
    w.ceo.ok("DELETE", &p(&format!("payroll/runs/{december}")), None).await;
    let leaving = json!({ "employee_id": e["id"], "last_day": "2026-12-20", "reason": "resignation", "leave_days": "3",
                          "salary_days": 10 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!((dec(&s["settlement"]["salary"]), dec(&s["settlement"]["leave_pay"])), (d("4193.55"), d("1600.00")));
    // Saved without a day, the pay counts from the month being prepared, as if nobody had asked.
    let lina = person("Lina", "612", "IN", "2024-01-01", "10000", "0", None);
    let l = w.ceo.ok("POST", &p("employees"), Some(lina.clone())).await;
    let mut raised = lina;
    raised["basic"] = json!("12000");
    let l = w.ceo.ok("PUT", &p(&format!("employees/{}", l["id"].as_str().unwrap())), Some(raised.clone())).await;
    assert_eq!((dec(&l["fixed_monthly"]), l.get("pay_from")), (d("12000"), None), "{l}");
    // A change still to come: today's pay in the lists, and its day in People, without an amount.
    let later = (fiscenvo::invoices::today() + time::Duration::days(40)).to_string();
    (raised["basic"], raised["pay_from"]) = (json!("15000"), json!(later));
    let id = l["id"].as_str().unwrap();
    let l = w.ceo.ok("PUT", &p(&format!("employees/{id}")), Some(raised)).await;
    assert_eq!((dec(&l["fixed_monthly"]), &l["coming_pay"]["from"]), (d("12000"), &json!(later)), "{l}");
    assert_eq!(dec(&l["coming_pay"]["fixed_monthly"]), d("15000"));
    let profile = w.ceo.ok("GET", &p(&format!("people/{id}")), None).await;
    assert_eq!((&profile["pay_changes_on"], profile.get("coming_pay")), (&json!(later), None));
}

/// A service an approved settlement paid out does not go on: clearing the last working day, or a new joining day after it,
/// is refused in Payroll and in People. Everything else of the record can still be edited, and the person comes back as a
/// new employee.
#[tokio::test]
async fn a_settled_service_does_not_go_on() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let back = person("Back", "621", "IN", "2023-01-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(back.clone())).await;
    let leaving = json!({ "employee_id": e["id"], "last_day": "2026-09-30", "reason": "resignation", "leave_days": "0",
                          "salary_days": 30 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    let id = e["id"].as_str().unwrap().to_string();
    for path in [p(&format!("employees/{id}")), p(&format!("people/{id}"))] {
        let saved = w.ceo.ok("GET", &path, None).await;
        assert_eq!(saved["end_date"], "2026-09-30");
        for (joining, end) in [
            ("2023-01-01", None),
            ("2023-01-01", Some("2026-10-31")),
            ("2026-10-15", None),
            ("2026-10-15", Some("2027-01-31")),
        ] {
            let mut changed = saved.clone();
            (changed["joining_date"], changed["end_date"]) = (json!(joining), json!(end));
            let (status, err) = w.ceo.call("PUT", &path, Some(changed)).await;
            assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("employee_settled")), "{path}: {err}");
        }
        let mut other = saved.clone();
        other["designation"] = json!("Senior officer");
        assert_eq!(w.ceo.ok("PUT", &path, Some(other)).await["designation"], "Senior officer");
    }
    let mut again = back;
    again["joining_date"] = json!("2026-10-15");
    w.ceo.ok("POST", &p("employees"), Some(again)).await;
    let october = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-10" }))).await;
    assert_eq!((&october["lines"][0]["start"], &october["left_out"]), (&json!("2026-10-15"), &json!([])));
}

/// A wrong routing code found after approval: the run takes the employee's details of today and nothing else changes, the
/// earlier file stays in the archive. Never once the run is paid or with the bank.
#[tokio::test]
async fn an_approved_run_takes_corrected_bank_details() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let nov = approved_run(&mut w.ceo, &base, "2026-11").await;
    let sif = |v: Value| v["content"].as_str().unwrap().to_string();
    let first = sif(w.ceo.ok("GET", &w.runs(&format!("{nov}/sif")), None).await);
    let staff = w.ceo.ok("GET", &format!("{base}/employees"), None).await;
    let mut ravi = staff.as_array().unwrap().iter().find(|e| e["name"] == "Ravi Kumar").unwrap().clone();
    let (id, path) = (ravi["id"].clone(), format!("{base}/employees/{}", ravi["id"].as_str().unwrap()));
    (ravi["routing_code"], ravi["iban"], ravi["person_id"]) =
        (json!("302620122"), json!("AE850261234567890123456"), json!("12345670"));
    ravi.as_object_mut().unwrap().remove("updated_at"); // saved twice
    ravi["basic"] = json!("9999"); // a raise is no bank detail: the run keeps the pay it approved
    w.ceo.ok("PUT", &path, Some(ravi.clone())).await;
    let before = w.ceo.ok("GET", &w.runs(&nov), None).await;
    assert_eq!(before["details_changed"], json!([id]));
    let renew = w.runs(&format!("{nov}/bank-details"));
    let (status, err) = w.ceo.call("POST", &renew, Some(json!({ "updated_at": "2026-01-01T00:00:00Z" }))).await;
    assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("run_changed")));
    let after = w.ceo.ok("POST", &renew, Some(json!({ "updated_at": before["updated_at"] }))).await;
    assert_eq!(
        (&after["totals"], &after["approved_at"], &after["details_changed"]),
        (&before["totals"], &before["approved_at"], &json!([]))
    );
    let second = sif(w.ceo.ok("GET", &w.runs(&format!("{nov}/sif")), None).await);
    assert!(first.contains("EDR,00000012345678,803320101,AE070331234567890123456,"), "{first}");
    assert!(second.contains("EDR,00000012345670,302620122,AE850261234567890123456,"), "{second}");
    let total = |s: &str| s.lines().last().unwrap().split(',').nth(7).unwrap().to_string();
    assert_eq!(total(&first), total(&second));
    // Two files, or two versions of one when both were made in the same second (it names them).
    let kept = "SELECT count(*) FROM file_versions v JOIN files f ON f.id = v.file_id WHERE f.company_id = $1::uuid";
    let kept: i64 = sqlx::query_scalar(kept).bind(&w.cid).fetch_one(&w.db).await.unwrap();
    assert_eq!(kept, 2, "both files are in the archive");
    let logged: Value = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE company_id = $1::uuid AND action = 'payroll.bank_details_renewed'",
    )
    .bind(&w.cid)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(logged, json!({ "run_id": nov, "employees": [id] }));
    // Paid: no more.
    let paid = json!({ "date": "2026-11-30" });
    let run = w.ceo.ok("POST", &w.runs(&format!("{nov}/paid")), Some(paid)).await;
    let (_, err) = w.ceo.call("POST", &renew, Some(json!({ "updated_at": run["updated_at"] }))).await;
    assert_eq!(err["error"], "not_approved");
    // With the bank, or perhaps: no more; refused by the bank, the correction goes into the next file.
    let december = approved_run(&mut w.ceo, &base, "2026-12").await;
    w.lost(&december).await;
    ravi["routing_code"] = json!("803320101");
    w.ceo.ok("PUT", &path, Some(ravi)).await;
    let renew = w.runs(&format!("{december}/bank-details"));
    let run = w.ceo.ok("GET", &w.runs(&december), None).await;
    let revision = Some(json!({ "updated_at": run["updated_at"] }));
    let (_, err) = w.ceo.call("POST", &renew, revision.clone()).await;
    assert_eq!((&err["error"], run.get("details_changed")), (&json!("details_with_bank"), None));
    w.bank.lock().unwrap().status = Some(json!({ "status": "rejected", "code": "BAD_FILE" }));
    w.ceo.ok("POST", &w.runs(&format!("{december}/bank/status")), None).await;
    w.ceo.ok("POST", &renew, revision).await;
    w.ceo.ok("POST", &w.runs(&format!("{december}/bank/submit")), Some(sandbox())).await;
    let file = sent(&w.bank).last().unwrap().to_string();
    assert!(file.contains("00000012345670,803320101,AE850261234567890123456"), "{file}");
}

/// In the DIFC unused leave is paid by the work day at the annual wage / 260: ten days of 20,000 a month are 9,230.77. Two
/// years of Time's balance are 60 calendar days, 42.857 work days: a provision of 39,560.44, and 42.86 days in the
/// settlement, 39,563.08.
#[tokio::test]
async fn difc_leave_is_worth_the_daily_wage() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let time =
        json!({ "version": null, "policy": { "annual_leave_days": "calendar" }, "schedules": [], "exceptions": [] });
    w.ceo.ok("PUT", &p("attendance/settings"), Some(time)).await;
    let mut dina = person("Dina", "631", "IN", "2025-01-01", "10000", "10000", None);
    dina["eos"] = json!({ "scheme": "dews", "from": "2025-01-01" });
    let e = w.ceo.ok("POST", &p("employees"), Some(dina)).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let run = w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()))).await;
    let provision = &run["lines"][0]["provision"];
    assert_eq!((dec(&provision["leave_days"]), dec(&provision["leave"])), (d("60.00"), d("39560.44")), "{provision}");
    for (typed, days, pay) in [(Some("10"), "10.00", "9230.77"), (None, "42.86", "39563.08")] {
        let leaving =
            json!({ "employee_id": e["id"], "last_day": "2026-12-31", "reason": "resignation", "leave_days": typed });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        assert_eq!((dec(&s["settlement"]["leave_days"]), dec(&s["settlement"]["leave_pay"])), (d(days), d(pay)));
        w.ceo.ok("DELETE", &p(&format!("payroll/runs/{}", s["id"].as_str().unwrap())), None).await;
    }
}

/// `v` without what differs between two companies that did the same: ids, who and when.
fn strip(v: &Value) -> Value {
    const OWN: [&str; 19] = [
        "id",
        "employee_id",
        "claim_id",
        "loan_id",
        "run_id",
        "settlement_id",
        "source_id",
        "timesheets",
        "consent_file",
        "created_at",
        "updated_at",
        "approved_at",
        "taken_back",
        "number",
        "expense_id",
        "payroll_run_id",
        "submitted_at",
        "at",
        "under_85",
    ];
    match v {
        Value::Object(o) => {
            o.iter().filter(|(k, _)| !OWN.contains(&k.as_str())).map(|(k, v)| (k.clone(), strip(v))).collect()
        }
        Value::Array(a) => a.iter().map(strip).collect(),
        other => other.clone(),
    }
}

/// Everything payroll left in a company: both books at two dates, the provisions, loans, leave balances and claims, and
/// these runs.
async fn all_of_payroll(b: &mut Browser, base: &str, runs: &[&str], days: [&str; 2]) -> Vec<Value> {
    let mut out = Vec::new();
    for (day, basis) in [(days[0], "accrual"), (days[0], "cash"), (days[1], "accrual"), (days[1], "cash")] {
        let books: std::collections::BTreeMap<_, _> = tb_of(b, base, day, basis).await.into_iter().collect();
        out.push(json!({ "day": day, "basis": basis, "books": books }));
    }
    let provisions = format!("payroll/gratuity?as_of={}", days[1]);
    for path in [provisions.as_str(), "payroll/loans", "attendance/leave", "claims", "employees"] {
        out.push(strip(&b.ok("GET", &format!("{base}/{path}"), None).await));
    }
    for run in runs {
        out.push(strip(&b.ok("GET", &format!("{base}/payroll/runs/{run}"), None).await));
    }
    out
}

/// An approved run made from a wrong pay (100,000 typed for 10,000), taken back, corrected, made again and approved leaves
/// exactly what the same run leaves in a company that had it right at once: the entries on both bases with the opening
/// provision taken over, the provisions, slips, the advance, the claim, the leave encashed, the timesheet and the pension
/// share carried forward, and the same again after the next month.
#[tokio::test]
async fn an_approval_taken_back_leaves_what_the_right_one_would_have() {
    let Some(mut w) = Wps::new().await else { return };
    let mut left = Vec::new();
    for basic in ["10000", "100000"] {
        let wrong = basic != "10000";
        let base = company(&mut w.ceo).await;
        let p = |t: &str| format!("{base}/{t}");
        let wps = json!({ "employer_id": "330894", "routing_code": "203526101" });
        w.ceo.ok("PUT", &p("payroll/settings"), Some(wps)).await;
        let time = json!({ "version": null, "policy": { "annual_leave_days": "calendar" }, "schedules": [], "exceptions": [] });
        w.ceo.ok("PUT", &p("attendance/settings"), Some(time)).await;
        let mut data = person("Omar", "701", "IN", "2024-01-01", basic, "0", None);
        data["air_ticket"] = json!({ "amount": "2400", "every_months": 12 });
        let omar = w.ceo.ok("POST", &p("employees"), Some(data.clone())).await;
        let khalid = person("Khalid", "702", "AE", "2026-10-28", "10000", "0", gpssa("2026-10-28"));
        w.ceo.ok("POST", &p("employees"), Some(khalid)).await;
        let opening = json!({ "date": "2026-09-30", "memo": "Opening balances", "lines": [
            { "account": "1010", "debit": "5000", "credit": "0" },
            { "account": "2300", "debit": "0", "credit": "5000" }] });
        w.ceo.ok("POST", &p("ledger/journals"), Some(opening)).await;
        lend(&mut w.ceo, &base, &omar, "2026-10-05", "3000", Some("2026-10")).await;
        timesheet(&mut w.ceo, &base, &omar, "2026-10", &["2026-10-03"], ("2026-10-12", "2026-10-12")).await;
        let claim = w.ceo.ok("POST", &p("claims"), Some(json!({ "title": "Site visit taxis" }))).await;
        let claim = claim["id"].as_str().unwrap().to_string();
        let receipt = json!({ "date": "2026-10-12", "supplier_name": "Dubai Taxi", "amount": "105", "vat_amount": "5",
                              "vat_document": "simplified", "category": "travel" });
        w.ceo.ok("POST", &p(&format!("claims/{claim}/receipts")), Some(receipt)).await;
        let sent = w.ceo.ok("POST", &p(&format!("claims/{claim}/submit")), None).await;
        let review = json!({ "updated_at": sent["updated_at"] });
        w.ceo.ok("POST", &p(&format!("claims/{claim}/approve")), Some(review)).await;

        // October: the timesheet's overtime and unpaid day, 300 of commission, the instalment, a deduction, two days of
        // leave paid in cash, a ticket and the claim.
        let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-10" }))).await;
        let id = run["id"].as_str().unwrap().to_string();
        let october = p(&format!("payroll/runs/{id}"));
        let add = json!({ "employee_ids": [omar["id"]] });
        let run = w.ceo.ok("POST", &format!("{october}/attendance"), Some(add)).await;
        let l = line_of(&run, &omar).1;
        let mut items = l["deduction_items"].as_array().unwrap().clone();
        items.push(json!({ "kind": "other", "amount": "50" }));
        let edit = json!({ "lines": [{ "employee_id": omar["id"], "variable": (dec(&l["variable"]) + d("300")).to_string(),
            "leave_days": l["leave_days"], "deduction_items": items, "leave_encashment_days": "2", "air_ticket": "100" }] });
        w.ceo.ok("PUT", &october, Some(edit)).await;
        let to_run = json!({ "run_id": id, "employee_id": omar["id"] });
        w.ceo.ok("PUT", &p(&format!("claims/{claim}/payroll")), Some(to_run)).await;
        w.ceo.approve_payroll(&october).await;
        let paid = Some(json!({ "date": "2026-10-30" }));
        if wrong {
            w.ceo.ok("GET", &format!("{october}/sif"), None).await;
            w.ceo.ok("POST", &format!("{october}/paid"), Some(json!({ "date": "2026-10-29" }))).await;
            let reopen = format!("{october}/reopen");
            let why = json!({ "reason": "Basic pay typed 100,000 instead of 10,000" });
            let (_, err) = w.ceo.call("POST", &reopen, Some(why.clone())).await;
            assert_eq!(err["error"], "run_paid", "{err}");
            // The payment first: the run is owed again, and so is the claim it paid.
            let back = w.ceo.ok("DELETE", &format!("{october}/paid"), None).await;
            assert_eq!((&back["status"], &back["paid_on"]), (&json!("approved"), &Value::Null), "{back}");
            assert_eq!(back["reimbursements"][0]["status"], "approved");
            let (_, err) = w.ceo.call("DELETE", &format!("{october}/paid"), None).await;
            assert_eq!(err["error"], "not_paid");
            let (status, err) = w.ceo.call("POST", &reopen, Some(json!({ "reason": " " }))).await;
            assert_eq!((status, &err["fields"]["reason"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("required")));
            let (_, err) = w.ceo.call("POST", &reopen, Some(why.clone())).await;
            assert_eq!(err["error"], "file_downloaded", "{err}");
            let mut sure = why;
            sure["confirm"] = json!(true);
            let draft = w.ceo.ok("POST", &reopen, Some(sure)).await;
            assert_eq!((&draft["status"], &draft["sif_at"]), (&json!("draft"), &Value::Null), "{draft}");
            let back = &draft["taken_back"][0];
            assert_eq!(back["reason"], "Basic pay typed 100,000 instead of 10,000");
            assert!(back["sif_at"].is_string() && back["approved_by"] == "Aisha", "{back}");
            // Nothing of it is left in the books, and the advance is whole again.
            let t = tb_of(&mut w.ceo, &base, "2026-10-31", "accrual").await;
            let held = |code: &str| t.get(code).copied().unwrap_or_default();
            assert_eq!((held("6300"), held("2200"), held("2300")), (d("0"), d("0"), d("-5000")));
            assert_eq!(dec(&w.ceo.ok("GET", &p("payroll/loans"), None).await[0]["balance"]), d("3000"));
            // Corrected, the draft still has the pay it was made with, says so, and is made again.
            data["basic"] = json!("10000");
            w.ceo.ok("PUT", &p(&format!("employees/{}", omar["id"].as_str().unwrap())), Some(data)).await;
            let draft = w.ceo.ok("GET", &october, None).await;
            assert_eq!((draft["outdated"].as_array().unwrap().len(), &draft["outdated"][0]["why"]), (1, &json!("pay")));
            let again = Some(json!({ "updated_at": draft["updated_at"] }));
            w.ceo.ok("POST", &format!("{october}/redraft"), again).await;
            w.ceo.approve_payroll(&october).await;
        }
        // Eight hours on a rest day are 10,000 / 30 / 8 × 8 × 1.5 = 500; the ticket and two days of leave (10,000 × 2 / 30)
        // are paid too; one of 31 days is not: 9,677.42 + 500 + 300 + 666.67 + 100, less 1,000 and 50.
        let run = w.ceo.ok("GET", &october, None).await;
        assert_eq!(dec(&line_of(&run, &omar).1["net"]), d("10194.09"), "{run}");
        w.ceo.ok("POST", &format!("{october}/paid"), paid).await;
        let november = approved_run(&mut w.ceo, &base, "2026-11").await;
        left.push(all_of_payroll(&mut w.ceo, &base, &[&id, &november], ["2026-10-31", "2026-11-30"]).await);
    }
    let (right, corrected) = (&left[0], &left[1]);
    for (a, b) in right.iter().zip(corrected) {
        assert_eq!(a, b);
    }
}

/// A final settlement approved for the wrong last day (20 instead of 30 November), taken back, made again and approved
/// leaves what the right one alone leaves, the loan, the timesheet and the provisions included. The last day it had set is
/// open again in between; one that stood before stays; and a run approved since goes first.
#[tokio::test]
async fn a_settlement_taken_back_leaves_what_the_right_one_would_have() {
    let Some(mut w) = Wps::new().await else { return };
    let mut left = Vec::new();
    for wrong in [false, true] {
        let base = company(&mut w.ceo).await;
        let p = |t: &str| format!("{base}/{t}");
        let path = |r: &Value| p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()));
        let ali = person("Ali", "711", "IN", "2020-01-01", "10000", "0", None);
        let ali = w.ceo.ok("POST", &p("employees"), Some(ali)).await;
        w.ceo.ok("POST", &p("employees"), Some(person("Sara", "712", "IN", "2024-01-01", "6000", "0", None))).await;
        approved_run(&mut w.ceo, &base, "2026-10").await;
        lend(&mut w.ceo, &base, &ali, "2026-10-05", "3000", None).await;
        timesheet(&mut w.ceo, &base, &ali, "2026-10", &["2026-10-03"], ("2026-10-12", "2026-10-12")).await;
        let leaving = |last: &str, days: u32| {
            json!({ "employee_id": ali["id"], "last_day": last, "reason": "resignation", "leave_days": "5",
                    "salary_days": days })
        };
        let employee = p(&format!("employees/{}", ali["id"].as_str().unwrap()));
        if wrong {
            let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving("2026-11-20", 20))).await;
            w.ceo.approve_payroll(&path(&s)).await;
            assert_eq!(w.ceo.ok("GET", &employee, None).await["end_date"], "2026-11-20");
            let november = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
            assert_eq!(november["lines"].as_array().unwrap().len(), 1, "without him: {november}");
            w.ceo.approve_payroll(&path(&november)).await;
            let why = Some(json!({ "reason": "He works until the 30th" }));
            let (status, err) = w.ceo.call("POST", &format!("{}/reopen", path(&s)), why.clone()).await;
            assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("later_run")), "{err}");
            assert!(err["message"].as_str().unwrap().contains("The pay run of 2026-11"), "{err}");
            assert_eq!(w.ceo.ok("GET", &path(&s), None).await["later_run"]["id"], november["id"]);
            w.ceo.ok("POST", &format!("{}/reopen", path(&november)), why.clone()).await;
            let draft = w.ceo.ok("POST", &format!("{}/reopen", path(&s)), why).await;
            assert_eq!((&draft["status"], &draft["later_run"]), (&json!("draft"), &Value::Null));
            assert_eq!(w.ceo.ok("GET", &employee, None).await["end_date"], Value::Null);
            // November's draft, made without him, is refused now, by his name.
            let (status, err) = w.ceo.try_approve_payroll(&path(&november)).await;
            assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("draft_outdated")), "{err}");
            assert!(err["message"].as_str().unwrap().contains("Ali"), "{err}");
            for r in [&s, &november] {
                w.ceo.ok("DELETE", &path(r), None).await;
            }
        }
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving("2026-11-30", 30))).await;
        w.ceo.approve_payroll(&path(&s)).await;
        let november = approved_run(&mut w.ceo, &base, "2026-11").await;
        let runs = [s["id"].as_str().unwrap(), november.as_str()];
        left.push(all_of_payroll(&mut w.ceo, &base, &runs, ["2026-11-30", "2026-12-31"]).await);
    }
    for (a, b) in left[0].iter().zip(&left[1]) {
        assert_eq!(a, b);
    }

    // The last working day was entered before the settlement: it stays.
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut noor = person("Noor", "713", "IN", "2020-01-01", "10000", "0", None);
    noor["end_date"] = json!("2026-10-31");
    let noor = w.ceo.ok("POST", &p("employees"), Some(noor)).await;
    let leaving =
        json!({ "employee_id": noor["id"], "last_day": "2026-10-31", "reason": "resignation", "leave_days": "0" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let s = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&s).await;
    w.ceo.ok("POST", &format!("{s}/reopen"), Some(json!({ "reason": "Wrong reason of leaving" }))).await;
    let noor = p(&format!("employees/{}", noor["id"].as_str().unwrap()));
    assert_eq!(w.ceo.ok("GET", &noor, None).await["end_date"], "2026-10-31");
}

/// An approval stays while the bank has, or may have, its file, while a bank line pays it, once its month is closed and
/// once a Corporate Tax return was approved with it; rejected by the bank, it can go.
#[tokio::test]
async fn an_approval_others_count_on_is_not_taken_back() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let run = |rest: String| format!("{base}/payroll/runs/{rest}");
    let why = Some(json!({ "reason": "Wrong commission" }));
    let refused = async |b: &mut Browser, method: &str, path: String, code: &str| {
        let body = (method == "POST").then(|| json!({ "reason": "Wrong commission", "confirm": true }));
        let (status, err) = b.call(method, &path, body).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some(code)), "{path}: {err}");
    };
    let september = approved_run(&mut w.ceo, &base, "2026-09").await;
    w.lost(&september).await;
    let reopen = run(format!("{september}/reopen"));
    refused(&mut w.ceo, "POST", reopen.clone(), "run_with_bank").await;
    w.bank.lock().unwrap().status = Some(json!({ "status": "rejected", "code": "BAD_FILE" }));
    w.ceo.ok("POST", &run(format!("{september}/bank/status")), None).await;
    let draft = w.ceo.ok("POST", &reopen, why.clone()).await;
    assert_eq!(draft["status"], "draft");
    refused(&mut w.ceo, "POST", reopen.clone(), "not_approved").await;
    // Approved again, it goes to the bank as any other.
    w.ceo.approve_payroll(&run(september.clone())).await;
    let sent = w.ceo.ok("POST", &run(format!("{september}/bank/submit")), Some(sandbox())).await;
    assert_eq!(sent["status"], "processing");

    // Paid by a bank line: undone at that line.
    let october = approved_run(&mut w.ceo, &base, "2026-10").await;
    let acc = w.ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Salaries" }))).await;
    let acc = acc["id"].as_str().unwrap().to_string();
    let csv = "Date,Description,Amount\n2026-10-31,WPS SALARIES OCT,-20000.00\n";
    let import = json!({ "content": csv, "filename": "s.csv" });
    w.ceo.ok("POST", &format!("{base}/bank/accounts/{acc}/import"), Some(import)).await;
    let lines = w.ceo.ok("GET", &format!("{base}/bank/transactions?account_id={acc}"), None).await;
    let line = format!("{base}/bank/transactions/{}", lines["items"][0]["id"].as_str().unwrap());
    let link = json!({ "links": [{ "kind": "payroll_run", "id": october }] });
    w.ceo.ok("POST", &format!("{line}/match"), Some(link)).await;
    refused(&mut w.ceo, "DELETE", run(format!("{october}/paid")), "paid_by_bank").await;
    refused(&mut w.ceo, "POST", run(format!("{october}/reopen")), "paid_by_bank").await;
    w.ceo.ok("POST", &format!("{line}/reset"), Some(json!({}))).await;

    // A Corporate Tax return approved with it, then closed books: neither the approval nor a payment goes.
    let reopen = run(format!("{october}/reopen"));
    let filed = "INSERT INTO filings (company_id, kind, period_start, period_end, due_date, status, data) \
                 VALUES ($1::uuid, 'ct', '2026-01-01', '2026-12-31', '2027-09-30', 'approved', '\\x')";
    sqlx::query(filed).bind(&w.cid).execute(&w.db).await.unwrap();
    refused(&mut w.ceo, "POST", reopen.clone(), "ct_return_approved").await;
    sqlx::query("DELETE FROM filings WHERE company_id = $1::uuid").bind(&w.cid).execute(&w.db).await.unwrap();
    let paid = run(format!("{october}/paid"));
    w.ceo.ok("POST", &paid, Some(json!({ "date": "2026-10-30" }))).await;
    let close = |day: &str| Some(json!({ "books_closed_until": day }));
    w.ceo.ok("PUT", &format!("{base}/ledger/settings"), close("2026-10-30")).await;
    refused(&mut w.ceo, "DELETE", paid, "period_locked").await;
    let november = approved_run(&mut w.ceo, &base, "2026-11").await;
    w.ceo.ok("PUT", &format!("{base}/ledger/settings"), close("2026-11-30")).await;
    refused(&mut w.ceo, "POST", run(format!("{november}/reopen")), "period_locked").await;
}

/// Who is employed in the month and how they are insured is checked again at approval. Lena joined on 1 November on 9,000
/// after the draft was made: 15,000 of wages, not 6,000. Ravi's savings scheme from 1 November owes 12,000 × 5.83% =
/// 699.60. Made again, the draft keeps the commission typed for him.
#[tokio::test]
async fn a_draft_the_staff_outgrew_is_not_approved() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut ravi = person("Ravi", "721", "IN", "2024-01-01", "12000", "0", None);
    let r = w.ceo.ok("POST", &p("employees"), Some(ravi.clone())).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let edit = json!({ "lines": [{ "employee_id": r["id"], "variable": "700" }] });
    let drafted = w.ceo.ok("PUT", &run, Some(edit)).await;
    assert_eq!(drafted["outdated"], json!([]));
    let named = async |b: &mut Browser, name: &str, why: &str| {
        let (status, err) = b.try_approve_payroll(&run).await;
        assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("draft_outdated")), "{err}");
        assert!(err["message"].as_str().unwrap().contains(name), "{err}");
        let seen = b.ok("GET", &run, None).await["outdated"].clone();
        assert_eq!((seen.as_array().unwrap().len(), &seen[0]["name"], &seen[0]["why"]), (1, &json!(name), &json!(why)));
        b.ok("POST", &format!("{run}/redraft"), Some(json!({}))).await
    };
    let lena = person("Lena", "722", "IN", "2026-11-01", "9000", "0", None);
    let l = w.ceo.ok("POST", &p("employees"), Some(lena)).await;
    let made = named(&mut w.ceo, "Lena", "added").await;
    assert_eq!((dec(&made["totals"]["net"]), made["lines"].as_array().unwrap().len()), (d("21700"), 2));
    ravi["eos"] = json!({ "scheme": "savings", "from": "2026-11-01", "basic": "12000" });
    w.ceo.ok("PUT", &p(&format!("employees/{}", r["id"].as_str().unwrap())), Some(ravi)).await;
    let made = named(&mut w.ceo, "Ravi", "coverage").await;
    assert_eq!(dec(&line_of(&made, &r).1["scheme"]["amount"]), d("699.60"));
    let mut lena = w.ceo.ok("GET", &p(&format!("employees/{}", l["id"].as_str().unwrap())), None).await;
    lena["end_date"] = json!("2026-11-20");
    w.ceo.ok("PUT", &p(&format!("employees/{}", l["id"].as_str().unwrap())), Some(lena)).await;
    let made = named(&mut w.ceo, "Lena", "left").await;
    assert_eq!((dec(&line_of(&made, &l).1["net"]), dec(&line_of(&made, &r).1["net"])), (d("6000"), d("12700")));

    // Someone else's save since the draft was read: the deletion that did not see it is refused.
    let edit = json!({ "lines": [{ "employee_id": r["id"], "variable": "900" }] });
    let saved = w.ceo.ok("PUT", &run, Some(edit)).await;
    let delete = |v: &Value| format!("{run}?updated_at={}", v["updated_at"].as_str().unwrap());
    let (status, err) = w.ceo.call("DELETE", &delete(&made), None).await;
    assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("run_changed")), "{err}");
    assert!(w.ceo.call("DELETE", &delete(&saved), None).await.0.is_success());
}

/// One unpaid day of September, typed on its draft and dated by the timesheet October takes: October, approved first,
/// takes 9,000 × 1 / 30 = 300 back, so September pays the day: 17,700 for both, not 17,400.
#[tokio::test]
async fn an_absence_is_taken_off_once_whichever_run_is_approved_first() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = w.ceo.ok("POST", &p("employees"), Some(person("Omar", "731", "IN", "2024-01-01", "9000", "0", None))).await;
    let make = async |b: &mut Browser, month: &str| {
        let r = b.ok("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
        p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()))
    };
    let days = |n: u32| Some(json!({ "lines": [{ "employee_id": e["id"], "leave_days": n }] }));
    let september = make(&mut w.ceo, "2026-09").await;
    w.ceo.ok("PUT", &september, days(1)).await;
    timesheet(&mut w.ceo, &base, &e, "2026-09", &[], ("2026-09-10", "2026-09-10")).await;
    let october = make(&mut w.ceo, "2026-10").await;
    w.ceo.ok("POST", &format!("{october}/attendance"), Some(json!({ "employee_ids": [e["id"]] }))).await;
    let october = w.ceo.approve_payroll(&october).await;
    let (status, err) = w.ceo.try_approve_payroll(&september).await;
    assert_eq!(
        (status, &err["fields"]["lines.0.leave_days"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("taken_by_later_run")),
        "{err}"
    );
    w.ceo.ok("PUT", &september, days(0)).await;
    let september = w.ceo.approve_payroll(&september).await;
    assert_eq!(dec(&september["totals"]["net"]) + dec(&october["totals"]["net"]), d("17700"));
}

/// October's 15 sick days are paid in full, 9,000, until 15 of September are recorded: they are then the 16th to 30th of
/// the service year, at half pay (Decree-Law 33/2021 Art. 31(3)), 2,250 less. Said when recorded, and proposed by the next
/// run: 1,800 of it, 20% of the wage (Art. 25(1)(b)), the other 450 shown. No run after proposes it again.
#[tokio::test]
async fn sickness_recorded_late_is_settled_by_the_next_run() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = w.ceo.ok("POST", &p("employees"), Some(person("Omar", "741", "IN", "2026-01-01", "9000", "0", None))).await;
    let id = e["id"].as_str().unwrap();
    let sick = |from: &str, to: &str| Some(json!({ "employee_id": id, "kind": "sick", "from": from, "to": to }));
    let first = w.ceo.ok("POST", &p("attendance/leave"), sick("2026-10-01", "2026-10-15")).await;
    assert_eq!(first["moved"], json!([]));
    let month = Some(json!({ "month": "2026-10" }));
    w.ceo.ok("POST", &p(&format!("attendance/timesheets/{id}/approve")), month).await;
    let make =
        async |b: &mut Browser, month: &str| b.ok("POST", &p("payroll/runs"), Some(json!({ "month": month }))).await;
    let path = |r: &Value| p(&format!("payroll/runs/{}", r["id"].as_str().unwrap()));
    let add = Some(json!({ "employee_ids": [id] }));
    let october = make(&mut w.ceo, "2026-10").await;
    w.ceo.ok("POST", &format!("{}/attendance", path(&october)), add.clone()).await;
    assert_eq!(dec(&w.ceo.approve_payroll(&path(&october)).await["totals"]["net"]), d("9000"));

    let late = w.ceo.ok("POST", &p("attendance/leave"), sick("2026-09-16", "2026-09-30")).await;
    assert_eq!(late["moved"], json!([{ "month": "2026-10", "days": 15 }]), "{late}");
    let november = make(&mut w.ceo, "2026-11").await;
    let s = &november["attendance"][0]["suggested"];
    let figures = |s: &Value| (dec(&s["overpaid"]), dec(&s["unrecovered"]), s["half_pay_days"].as_u64());
    assert_eq!(figures(s), (d("1800"), d("450"), Some(15)), "{november}");
    w.ceo.ok("POST", &format!("{}/attendance", path(&november)), add).await;
    let november = w.ceo.approve_payroll(&path(&november)).await;
    assert_eq!(dec(&november["totals"]["net"]), d("7200"));
    let december = make(&mut w.ceo, "2026-12").await;
    assert_eq!(december["attendance"], json!([]), "once: {december}");
}

/// The bank gets no salaries on a day the books would refuse the payment: the advance the run recovers is lent in two
/// days, and the run says from when it can be paid.
#[tokio::test]
async fn the_bank_pays_no_earlier_than_the_books_take_it() {
    let Some(mut w) = Wps::new().await else { return };
    let base = w.base.clone();
    let lent = (fiscenvo::invoices::today() + time::Duration::days(2)).to_string();
    let month = &lent[..7];
    let staff = w.ceo.ok("GET", &format!("{base}/employees"), None).await;
    let ravi = staff.as_array().unwrap().iter().find(|e| e["name"] == "Ravi Kumar").unwrap().clone();
    lend(&mut w.ceo, &base, &ravi, &lent, "1000", Some(month)).await;
    let run = approved_run(&mut w.ceo, &base, month).await;
    let shown = w.ceo.ok("GET", &w.runs(&run), None).await;
    assert_eq!((dec(&shown["totals"]["net"]), &shown["payable_from"]), (d("19000"), &json!(lent)));
    let submit = w.runs(&format!("{run}/bank/submit"));
    let (status, err) = w.ceo.call("POST", &submit, Some(sandbox())).await;
    assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("pays_too_early")), "{err}");
    assert!(err["message"].as_str().unwrap().contains(&lent), "{err}");
    assert!(sent(&w.bank).is_empty());
    let then = json!({ "mode": "sandbox", "value_date": lent });
    assert_eq!(w.ceo.ok("POST", &submit, Some(then)).await["status"], "processing");
    assert_eq!(sent(&w.bank).len(), 1);
}

/// A person's leave of `kind`, recorded by an admin, and the approved timesheet of `month`.
async fn on_leave(b: &mut Browser, base: &str, employee: &Value, kind: &str, days: (&str, &str), month: &str) {
    let id = employee["id"].as_str().unwrap();
    let leave = json!({ "employee_id": id, "kind": kind, "from": days.0, "to": days.1 });
    b.ok("POST", &format!("{base}/attendance/leave"), Some(leave)).await;
    let path = format!("{base}/attendance/timesheets/{id}/approve");
    b.ok("POST", &path, Some(json!({ "month": month }))).await;
}

/// The month's draft run with the timesheets of `take` added: its path.
async fn run_with(b: &mut Browser, base: &str, month: &str, take: &[&Value]) -> String {
    let run = b.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": month }))).await;
    let run = format!("{base}/payroll/runs/{}", run["id"].as_str().unwrap());
    let ids: Vec<&Value> = take.iter().map(|e| &e["id"]).collect();
    b.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": ids }))).await;
    run
}

/// November on 9,000 with two unpaid days, 19 and 20 November: its run counted all 30 days, 28 of them paid (8,400). A
/// settlement of 30 November pays none of them again, and says which it was asked for.
#[tokio::test]
async fn a_settlement_never_pays_a_day_a_run_counted() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Ravi", "701", "IN", "2026-03-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    timesheet(&mut w.ceo, &base, &e, "2026-11", &[], ("2026-11-19", "2026-11-20")).await;
    let run = run_with(&mut w.ceo, &base, "2026-11", &[&e]).await;
    assert_eq!(dec(&w.ceo.approve_payroll(&run).await["totals"]["net"]), d("8400"));
    let leaving = |days: u32| {
        Some(json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "0",
                     "salary_days": days }))
    };
    let (status, err) = w.ceo.call("POST", &p("payroll/settlements"), leaving(2)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("salary_paid_by_run")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("2026-11-29 to 2026-11-30"), "{err}");
    let s = w.ceo.ok("POST", &p("payroll/settlements"), leaving(0)).await;
    assert_eq!(dec(&s["totals"]["net"]), Decimal::ZERO, "{s}");
}

/// Joined on 1 August on 9,000, sick from 1 to 16 November: fifteen days in full and one at half, 9,000 / 60 = 150. November
/// is worth 8,850 whether the settlement of 30 November or the month's run is approved first, and also when the settlement
/// pays the month.
#[tokio::test]
async fn half_pay_days_cost_the_same_in_either_order() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number) in [("Amal", "711"), ("Basil", "712"), ("Carla", "713")] {
        let e = person(name, number, "IN", "2026-08-01", "9000", "0", None);
        let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
        on_leave(&mut w.ceo, &base, &e, "sick", ("2026-11-01", "2026-11-16"), "2026-11").await;
        staff.push(e);
    }
    let settle = async |b: &mut Browser, e: &Value, days: u32| {
        let leaving = json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation",
                              "leave_days": "0", "salary_days": days });
        let s = b.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        assert!(s["settlement"].get("unrecovered").is_none(), "{s}");
        b.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
        dec(&s["totals"]["net"])
    };
    assert_eq!(settle(&mut w.ceo, &staff[0], 0).await, Decimal::ZERO);
    assert_eq!(settle(&mut w.ceo, &staff[2], 30).await, d("8850"));
    let run = run_with(&mut w.ceo, &base, "2026-11", &[&staff[1]]).await;
    let made = w.ceo.ok("GET", &run, None).await;
    assert_eq!(made["lines"].as_array().unwrap().len(), 2, "Carla's settlement paid her month: {made}");
    for e in &staff[..2] {
        assert_eq!(dec(&line_of(&made, e).1["net"]), d("8850"), "{made}");
    }
    // The half day taken off the draft again is paid by nobody.
    let without = json!({ "lines": [{ "employee_id": staff[0]["id"] }] });
    w.ceo.ok("PUT", &run, Some(without)).await;
    let (status, err) = w.ceo.try_approve_payroll(&run).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("salary_paid_by_settlement")), "{err}");
    let with = json!({ "lines": [{ "employee_id": staff[0]["id"],
                                   "deduction_items": [{ "kind": "absence", "amount": "150" }] }] });
    w.ceo.ok("PUT", &run, Some(with)).await;
    w.ceo.approve_payroll(&run).await;
    assert_eq!(settle(&mut w.ceo, &staff[1], 0).await, Decimal::ZERO);
}

/// November's draft holds the timesheet of 16 sick days, one at half pay: the settlement that pays the month asks for it
/// first, then pays 9,000 - 150 = 8,850, and the draft made again pays the others.
#[tokio::test]
async fn a_settlement_waits_for_the_timesheets_of_a_draft_run() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Amal", "714", "IN", "2026-08-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    w.ceo.ok("POST", &p("employees"), Some(person("Basil", "715", "IN", "2026-08-01", "7000", "0", None))).await;
    on_leave(&mut w.ceo, &base, &e, "sick", ("2026-11-01", "2026-11-16"), "2026-11").await;
    let run = run_with(&mut w.ceo, &base, "2026-11", &[&e]).await;
    let leaving = json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "0",
                          "salary_days": 30 });
    let settle = p("payroll/settlements");
    let (status, err) = w.ceo.call("POST", &settle, Some(leaving.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("timesheet_in_draft")), "{err}");
    assert!(err["message"].as_str().unwrap().contains("2026-11"), "{err}");
    let out = json!({ "employee_ids": [e["id"]], "remove": true });
    w.ceo.ok("POST", &format!("{run}/attendance"), Some(out)).await;
    let s = w.ceo.ok("POST", &settle, Some(leaving)).await;
    assert_eq!(dec(&s["totals"]["net"]), d("8850"), "{s}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    let again = w.ceo.ok("POST", &format!("{run}/redraft"), Some(json!({}))).await;
    assert_eq!((again["lines"].as_array().unwrap().len(), dec(&again["totals"]["net"])), (1, d("7000")), "{again}");
    w.ceo.approve_payroll(&run).await;
}

/// October's 15 sick days were paid in full; its approval is taken back, and 30 September turns out to be a sick day too,
/// so 15 October is the 16th, at half pay. October's draft holds that timesheet and counts it again: November takes nothing
/// back, and the two months are 18,000 - 150 = 17,850.
#[tokio::test]
async fn days_a_draft_holds_are_corrected_by_it_alone() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Omar", "742", "IN", "2026-01-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    on_leave(&mut w.ceo, &base, &e, "sick", ("2026-10-01", "2026-10-15"), "2026-10").await;
    let october = run_with(&mut w.ceo, &base, "2026-10", &[&e]).await;
    assert_eq!(dec(&w.ceo.approve_payroll(&october).await["totals"]["net"]), d("9000"));
    w.ceo.ok("POST", &format!("{october}/reopen"), Some(json!({ "reason": "Sickness still to come" }))).await;
    let late = json!({ "employee_id": e["id"], "kind": "sick", "from": "2026-09-30", "to": "2026-09-30" });
    w.ceo.ok("POST", &p("attendance/leave"), Some(late)).await;
    let november = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!(november["attendance"], json!([]), "{november}");
    let november = p(&format!("payroll/runs/{}", november["id"].as_str().unwrap()));
    let november = w.ceo.approve_payroll(&november).await;
    let (status, err) = w.ceo.try_approve_payroll(&october).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("attendance_changed")), "{err}");
    w.ceo.ok("POST", &format!("{october}/redraft"), Some(json!({}))).await;
    let october = w.ceo.approve_payroll(&october).await;
    assert_eq!((dec(&october["totals"]["net"]), dec(&november["totals"]["net"])), (d("8850"), d("9000")));
}

/// Two unpaid days, 19 and 20 November, that a settlement had dated and left to the month's run, 8,400. Both approvals taken
/// back and the settlement deleted, the days are on their timesheet again: the draft is made again before it is approved,
/// and leaves them out once.
#[tokio::test]
async fn unpaid_days_of_a_settlement_taken_back_count_once() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Ravi", "722", "IN", "2026-03-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    timesheet(&mut w.ceo, &base, &e, "2026-11", &[], ("2026-11-19", "2026-11-20")).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "0" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let s = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&s).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    assert_eq!(dec(&w.ceo.approve_payroll(&run).await["totals"]["net"]), d("8400"));
    for path in [&run, &s] {
        w.ceo.ok("POST", &format!("{path}/reopen"), Some(json!({ "reason": "He stays" }))).await;
    }
    w.ceo.ok("DELETE", &s, None).await;
    w.ceo.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": [e["id"]] }))).await;
    let (status, err) = w.ceo.try_approve_payroll(&run).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("draft_outdated")), "{err}");
    let again = w.ceo.ok("POST", &format!("{run}/redraft"), Some(json!({}))).await;
    let l = &again["lines"][0];
    assert_eq!((l["leave_days"].as_u64(), dec(&l["net"])), (Some(2), d("8400")), "{again}");
    w.ceo.approve_payroll(&run).await;
}

/// Sick from 1 to 25 November on 9,000: ten days at half pay, so the run paid 7,500. Leaving on the 20th, he earned 6,000 less
/// five of them, 5,250: the settlement takes back 2,250, not the 3,000 of ten whole days.
#[tokio::test]
async fn a_settlement_takes_back_what_the_days_after_it_were_paid() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Khalil", "716", "IN", "2020-01-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    on_leave(&mut w.ceo, &base, &e, "sick", ("2026-11-01", "2026-11-25"), "2026-11").await;
    let run = run_with(&mut w.ceo, &base, "2026-11", &[&e]).await;
    assert_eq!(dec(&w.ceo.approve_payroll(&run).await["totals"]["net"]), d("7500"));
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-20", "reason": "resignation", "leave_days": "0" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let items = s["lines"][0]["deduction_items"].as_array().unwrap();
    assert_eq!((items.len(), items[0]["kind"].as_str(), dec(&items[0]["amount"])), (1, Some("overpayment"), d("2250")));
    assert_eq!(s["settlement"]["overpaid_days"], 10, "{s}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
}

/// Sick from 2 October to 20 November on 9,000, then also from 26 to 30 September: the days without pay (Decree-Law 33/2021
/// Art. 31(3)) move from 16-20 to 11-20 November. The run counts ten at half pay and ten without: 4,500. Leaving on the
/// 15th, he earned the ten half days, 1,500: 3,000 come back.
#[tokio::test]
async fn a_settlement_takes_the_days_as_the_run_counted_them() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Khalil", "717", "IN", "2020-01-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    on_leave(&mut w.ceo, &base, &e, "sick", ("2026-10-02", "2026-11-20"), "2026-11").await;
    let late = json!({ "employee_id": e["id"], "kind": "sick", "from": "2026-09-26", "to": "2026-09-30" });
    w.ceo.ok("POST", &p("attendance/leave"), Some(late)).await;
    let run = run_with(&mut w.ceo, &base, "2026-11", &[&e]).await;
    assert_eq!(dec(&w.ceo.approve_payroll(&run).await["totals"]["net"]), d("4500"));
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-15", "reason": "resignation", "leave_days": "0" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let items = s["lines"][0]["deduction_items"].as_array().unwrap();
    assert_eq!((items.len(), items[0]["kind"].as_str(), dec(&items[0]["amount"])), (1, Some("overpayment"), d("3000")));
    assert_eq!(s["settlement"]["overpaid_days"], 10, "{s}");
}

/// Three unpaid days of October, whose run was not made when the settlement of 30 November was approved: the settlement pays
/// November, 9,000, and takes nothing back; October's run leaves them out, 9,000 × 28 / 31 = 8,129.03, with the dates the
/// settlement kept: a savings scheme from 16 October asks for no others.
#[tokio::test]
async fn unpaid_days_of_a_month_not_paid_yet_are_its_runs() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let ravi = person("Ravi", "721", "IN", "2026-03-01", "9000", "0", None);
    let mut dina = person("Dina", "723", "JO", "2026-03-01", "9000", "0", None);
    dina["eos"] = json!({ "scheme": "savings", "from": "2026-10-16", "basic": "9000" });
    for e in [ravi, dina] {
        let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
        timesheet(&mut w.ceo, &base, &e, "2026-10", &[], ("2026-10-05", "2026-10-07")).await;
        let leaving = json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation",
                              "leave_days": "0", "salary_days": 30 });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        assert_eq!(dec(&s["totals"]["net"]), d("9000"), "{s}");
        w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    }
    let october = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-10" }))).await;
    assert_eq!(october["problems"], json!({}), "{october}");
    for l in october["lines"].as_array().unwrap() {
        assert_eq!((l["leave_days"].as_u64(), dec(&l["net"])), (Some(3), d("8129.03")), "{l}");
    }
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", october["id"].as_str().unwrap()))).await;
}

/// 21 April 2025 to 20 April 2026 are 365 days: 21 days' wage on 10,000, 7,000 (Art. 51). The unpaid 27 and 28 April,
/// after the last day, change nothing; the 6th and 7th leave 363 days and no gratuity. The estimate counts alike.
#[tokio::test]
async fn unpaid_days_after_the_last_one_are_no_loss_of_service() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number, from, to) in
        [("Amal", "731", "2026-04-27", "2026-04-28"), ("Basil", "732", "2026-04-06", "2026-04-07")]
    {
        let e = person(name, number, "IN", "2025-04-21", "10000", "0", None);
        let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
        timesheet(&mut w.ceo, &base, &e, "2026-04", &[], (from, to)).await;
        staff.push(e);
    }
    let run = run_with(&mut w.ceo, &base, "2026-04", &[&staff[0], &staff[1]]).await;
    w.ceo.approve_payroll(&run).await;
    let g = w.ceo.ok("GET", &p("payroll/gratuity?as_of=2026-04-20"), None).await;
    for (e, owed) in staff.iter().zip([d("7000"), Decimal::ZERO]) {
        let row = g["employees"].as_array().unwrap().iter().find(|x| x["employee_id"] == e["id"]).unwrap();
        assert_eq!(dec(&row["entitlement"]), owed, "{row}");
        let leaving =
            json!({ "employee_id": e["id"], "last_day": "2026-04-20", "reason": "resignation", "leave_days": "0" });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        assert_eq!(dec(&s["settlement"]["gratuity"]), owed, "{s}");
    }
}

/// Sick from 17 September to 30 November: November is days 46 to 75, without pay (Decree-Law 33/2021 Art. 31(3)), and still
/// contribution time (Decree-Law 57/2023 Art. 6(1)): 1,100 and 1,250 on 10,000, his share paid ahead by the company. A month
/// of agreed unpaid leave is not (Art. 33(2)).
#[tokio::test]
async fn sick_months_without_pay_owe_the_pension() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number, kind, from) in
        [("Khalid", "741", "sick", "2026-09-17"), ("Mariam", "742", "unpaid", "2026-11-01")]
    {
        let e = person(name, number, "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01"));
        let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
        on_leave(&mut w.ceo, &base, &e, kind, (from, "2026-11-30"), "2026-11").await;
        staff.push(e);
    }
    let run = run_with(&mut w.ceo, &base, "2026-11", &[&staff[0], &staff[1]]).await;
    let made = w.ceo.approve_payroll(&run).await;
    let (sick, away) = (line_of(&made, &staff[0]).1, line_of(&made, &staff[1]).1);
    assert_eq!((sick["leave_days"].as_u64(), away["leave_days"].as_u64()), (Some(30), Some(30)), "{made}");
    let share = |k: &str| dec(&sick["pension"][k]);
    assert_eq!((share("employee"), share("employer"), share("government")), (d("1100"), d("1250"), d("250")));
    assert_eq!((dec(&sick["pension_carried"]), dec(&sick["net"])), (d("1100"), Decimal::ZERO));
    assert!(away.get("pension").is_none(), "{away}");
    let t = tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await;
    assert_eq!((t["2310"], t["6305"], t["1460"]), (d("-2350"), d("1250"), d("1100")));
}

/// November's run paid the whole month on 10,000, then the last day is the 20th: ten days, 3,333.33, are overpaid, and 12
/// days' leave are 4,000. Under Law 7/1999 Art. 10(b) the month does not count: 500 comes back to the worker, 1,250 to the
/// employer. Under Decree-Law 57/2023 Art. 11(3) it counts in full. The ADPF counts 20 of 30 days: 166.67 and 500 come back.
/// DEWS on 12,000 owes 144,000 × 20 / 365 × 5.83% = 460.01 of the 699.60 booked.
#[tokio::test]
async fn a_settlement_takes_back_contributions_not_owed() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let adpf = Some(json!({ "scheme": "adpf", "registered_on": "2020-03-01" }));
    let mut dews = person("Dina", "754", "JO", "2024-03-01", "12000", "0", None);
    dews["eos"] = json!({ "scheme": "dews", "from": "2024-03-01" });
    let mut staff = Vec::new();
    for e in [
        person("Amna", "751", "AE", "2024-03-01", "10000", "0", gpssa("2020-03-01")),
        person("Badr", "752", "AE", "2024-03-01", "10000", "0", gpssa("2024-03-01")),
        person("Hessa", "753", "AE", "2024-03-01", "10000", "0", adpf),
        dews,
    ] {
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    approved_run(&mut w.ceo, &base, "2026-11").await;
    let mut settled = Vec::new();
    for (e, leave) in staff.iter().zip(["12", "12", "12", "0"]) {
        let leaving =
            json!({ "employee_id": e["id"], "last_day": "2026-11-20", "reason": "resignation", "leave_days": leave });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
        settled.push(s);
    }
    let shares = |k: usize| {
        let c = &settled[k]["lines"][0]["pension"];
        (dec(&c["employee"]), dec(&c["employer"]), dec(&settled[k]["totals"]["net"]))
    };
    assert_eq!(shares(0), (d("-500"), d("-1250"), d("1166.67")), "4,000 + 500 − 3,333.33");
    assert!(settled[1]["lines"][0].get("pension").is_none(), "{}", settled[1]);
    assert_eq!(dec(&settled[1]["totals"]["net"]), d("666.67"));
    assert_eq!(shares(2), (d("-166.67"), d("-500"), d("833.34")));
    assert_eq!(dec(&settled[3]["lines"][0]["scheme"]["amount"]), d("-239.59"), "{}", settled[3]);
    let t = tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await;
    // Badr's 2,350 and Hessa's 333.33 + 1,000; the employer's 1,250 and 1,000.
    assert_eq!((t["2310"], t["6305"], t["2320"]), (d("-3683.33"), d("2250"), d("-460.01")));
}

/// Leaving within a month whose run paid all of it on 20,000, with no leave left: the pension share given back was withheld
/// from the wages overpaid, so it repays them and nothing is paid. Three days, 2,000, against 1,000 given back leave 1,000
/// owed; for a new member of the ADPF twenty days, 13,333.33, against 2,200 × 20 / 30 = 1,466.67 leave 11,866.66. A loan of
/// 2,000 goes first: it takes the 1,000, and 1,000 of it and one day, 666.67, stay owed.
#[tokio::test]
async fn a_share_given_back_repays_what_the_leaver_owes() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let adpf = Some(json!({ "scheme": "adpf", "registered_on": "2024-03-01" }));
    let mut staff = Vec::new();
    for (name, number, pension) in
        [("Amna", "761", gpssa("2015-03-01")), ("Hessa", "762", adpf), ("Khalid", "763", gpssa("2015-03-01"))]
    {
        let e = person(name, number, "AE", "2024-03-01", "20000", "0", pension);
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    approved_run(&mut w.ceo, &base, "2026-11").await;
    lend(&mut w.ceo, &base, &staff[2], "2026-10-05", "2000", None).await;
    for (e, last, share, owed) in [
        (&staff[0], "2026-11-27", "-1000", "1000"),
        (&staff[1], "2026-11-10", "-1466.67", "11866.66"),
        (&staff[2], "2026-11-29", "-1000", "1666.67"),
    ] {
        let leaving = json!({ "employee_id": e["id"], "last_day": last, "reason": "resignation", "leave_days": "0" });
        let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        assert_eq!(dec(&s["lines"][0]["pension"]["employee"]), d(share), "{s}");
        assert_eq!((dec(&s["totals"]["net"]), dec(&s["settlement"]["unrecovered"])), (d("0"), d(owed)), "{s}");
        w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
    }
    // November's net pay stays owed, nothing more: 19,000 + 17,800 + 19,000. Of the loan 1,000 is left.
    let t = tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await;
    assert_eq!((t["2200"], t["1460"]), (d("-55800"), d("1000")));
}

/// Two people open one record. The raise of the first is not undone by the second, who read it before, in Payroll or in
/// People; read again, both edits stand: December pays 15 of 31 days on 12,000, 5,806.45. Without a version the last write
/// wins. Linking the login in Time is a change of the profile too, and an old copy there undoes no link made in People; nor
/// does the employee's own page, opened before, undo the address HR corrected.
#[tokio::test]
async fn an_employee_is_not_overwritten_from_an_old_copy() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let made = person("Ravi", "801", "IN", "2024-01-01", "10000", "0", None);
    let made = w.ceo.ok("POST", &p("employees"), Some(made)).await;
    let id = made["id"].as_str().unwrap().to_string();
    let (pay, hr) = (p(&format!("employees/{id}")), p(&format!("people/{id}")));
    let (read, profile) = (w.ceo.ok("GET", &pay, None).await, w.ceo.ok("GET", &hr, None).await);
    assert!(read["updated_at"].is_string() && read["updated_at"] == made["updated_at"], "{read}");
    assert_eq!(read["updated_at"], profile["updated_at"], "one record");
    let with = |v: &Value, k: &str, x: Value| {
        let mut v = v.clone();
        v[k] = x;
        v
    };
    let mut raised = with(&read, "basic", json!("12000"));
    raised["pay_from"] = json!("2026-12-01");
    let raised = w.ceo.ok("PUT", &pay, Some(raised)).await;
    assert_ne!(raised["updated_at"], read["updated_at"]);
    let leaving = json!("2026-12-15");
    let changed = |(status, err): (StatusCode, Value)| {
        assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("employee_changed")), "{err}");
    };
    changed(w.ceo.call("PUT", &hr, Some(with(&profile, "end_date", leaving.clone()))).await);
    let profile = w.ceo.ok("GET", &hr, None).await;
    let left = w.ceo.ok("PUT", &hr, Some(with(&profile, "end_date", leaving))).await;
    for old in [&read, &raised] {
        changed(w.ceo.call("PUT", &pay, Some(with(old, "routing_code", json!("302620122")))).await);
    }
    let now = w.ceo.ok("GET", &pay, None).await;
    assert_eq!((&now["updated_at"], dec(&now["basic"])), (&left["updated_at"], d("12000")));
    assert_eq!((&now["end_date"], &now["routing_code"]), (&json!("2026-12-15"), &json!("803320101")));
    w.ceo.ok("PUT", &pay, Some(with(&now, "routing_code", json!("302620122")))).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    assert_eq!(dec(&run["totals"]["net"]), d("5806.45"));

    let (status, err) = w.ceo.call("PUT", &pay, Some(with(&now, "updated_at", json!("yesterday")))).await;
    assert_eq!((status, &err["fields"]["updated_at"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid")));
    w.ceo.ok("PUT", &pay, Some(with(&now, "updated_at", Value::Null))).await;
    let me = w.ceo.ok("GET", &p("members"), None).await["members"][0]["user_id"].clone();
    let time = p(&format!("attendance/people/{id}"));
    let in_time = async |b: &mut Browser| {
        let all = b.ok("GET", &p("attendance/settings"), None).await;
        all["people"].as_array().unwrap().iter().find(|x| x["employee_id"] == id.as_str()).unwrap().clone()
    };
    let old = in_time(&mut w.ceo).await;
    let profile = w.ceo.ok("GET", &hr, None).await;
    w.ceo.ok("PUT", &hr, Some(with(&profile, "user_id", me.clone()))).await;
    changed(w.ceo.call("PUT", &time, Some(with(&old, "annual_adjustment", json!("2")))).await);
    let now = in_time(&mut w.ceo).await;
    assert_eq!((&now["user_id"], dec(&now["annual_adjustment"])), (&me, d("0")), "nothing of it is saved");
    w.ceo.ok("PUT", &time, Some(with(&now, "annual_adjustment", json!("2")))).await;

    let own = p("people/me");
    let opened = w.ceo.ok("GET", &own, None).await;
    let contact = |of: &Value| json!({ "email": of["personal"]["email"], "phone": "+971501234567", "updated_at": of["updated_at"] });
    let mut profile = w.ceo.ok("GET", &hr, None).await;
    profile["personal"]["email"] = json!("ravi.new@falcon.ae");
    w.ceo.ok("PUT", &hr, Some(profile)).await;
    changed(w.ceo.call("PUT", &own, Some(contact(&opened))).await);
    let opened = w.ceo.ok("GET", &own, None).await;
    let saved = w.ceo.ok("PUT", &own, Some(contact(&opened))).await;
    assert_eq!(saved["personal"]["phone"], "+971501234567");
    assert_eq!(w.ceo.ok("GET", &hr, None).await["personal"]["email"], "ravi.new@falcon.ae");

    // The hours of a person whose login stays need no version of the profile, but the two days of leave another admin added
    // are not undone from a page opened before.
    changed(w.ceo.call("PUT", &time, Some(with(&old, "user_id", me.clone()))).await);
    let now = in_time(&mut w.ceo).await;
    assert_eq!(dec(&now["annual_adjustment"]), d("2"));
    w.ceo.ok("PUT", &time, Some(with(&now, "overtime_exempt", json!(true)))).await;
    let now = in_time(&mut w.ceo).await;
    w.ceo.ok("PUT", &time, Some(with(&now, "user_id", Value::Null))).await;
    let profile = w.ceo.ok("GET", &hr, None).await;
    let link = json!({ "user_id": me, "overtime_exempt": false, "annual_adjustment": "0" });
    for _ in 0..2 {
        w.ceo.ok("PUT", &p(&format!("attendance/people/{id}")), Some(link.clone())).await;
    }
    changed(w.ceo.call("PUT", &hr, Some(profile)).await);
}

/// November taken back because Badr's loan was forgotten and Asha's instalment was 1,000 for 500. The draft names both, and
/// Carl's, changed by hand to 700, and Dina's, taken out to skip the month; made again it takes the loans of now and leaves
/// those two as they were typed. Naming stops no approval.
#[tokio::test]
async fn a_draft_made_again_takes_the_loans_of_now() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number) in [("Asha", "811"), ("Badr", "812"), ("Carl", "813"), ("Dina", "814")] {
        let e = person(name, number, "IN", "2024-01-01", "10000", "0", None);
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    let mut loans = Vec::new();
    for k in [0, 2, 3] {
        loans.push(lend(&mut w.ceo, &base, &staff[k], "2026-11-05", "3000", Some("2026-11")).await);
    }
    let named = |run: &Value| -> Vec<(String, String, Decimal)> {
        let row =
            |x: &Value| (x["name"].as_str().unwrap().into(), x["why"].as_str().unwrap().into(), dec(&x["amount"]));
        run["outdated"].as_array().unwrap().iter().map(row).collect()
    };
    let nets =
        |run: &Value| -> Vec<Decimal> { run["lines"].as_array().unwrap().iter().map(|l| dec(&l["net"])).collect() };
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!((nets(&run), named(&run)), (vec![d("9000"), d("10000"), d("9000"), d("9000")], vec![]));
    let path = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let edit = json!({ "lines": [
        { "employee_id": staff[2]["id"], "deduction_items": [{ "kind": "loan", "amount": "700", "loan_id": loans[1] }] },
        { "employee_id": staff[3]["id"], "deduction_items": [] }] });
    let saved = w.ceo.ok("PUT", &path, Some(edit)).await;
    let row = |name: &str, why: &str, due: &str| (name.to_string(), why.to_string(), d(due));
    let typed = [row("Carl", "loan_amount", "1000"), row("Dina", "loan", "1000")];
    assert_eq!(named(&saved), typed);
    w.ceo.approve_payroll(&path).await;
    w.ceo.ok("POST", &format!("{path}/reopen"), Some(json!({ "reason": "A loan was forgotten" }))).await;

    let first = p(&format!("payroll/loans/{}", loans[0]));
    let mut loan = w.ceo.ok("GET", &first, None).await;
    loan["instalment"] = json!("500");
    w.ceo.ok("PUT", &first, Some(loan)).await;
    lend(&mut w.ceo, &base, &staff[1], "2026-11-05", "3000", Some("2026-11")).await;
    let draft = w.ceo.ok("GET", &path, None).await;
    let [carl, dina] = typed.clone();
    assert_eq!(named(&draft), [row("Asha", "loan_amount", "500"), row("Badr", "loan", "1000"), carl, dina]);
    let made = w.ceo.ok("POST", &format!("{path}/redraft"), Some(json!({ "updated_at": draft["updated_at"] }))).await;
    assert_eq!(nets(&made), [d("9500"), d("9000"), d("9300"), d("10000")]);
    assert_eq!(named(&made), typed);
    w.ceo.approve_payroll(&path).await;
    assert_eq!(dec(&w.ceo.ok("GET", &first, None).await["balance"]), d("2500"));
}

/// November skips the only instalment of 1,000, which December's draft then has. Made again, once with that draft and once
/// after it is deleted, November pays 10,000 both times, until the instalment is put back: 9,000. So does a loan recorded
/// after the draft, entered by hand and taken off again.
#[tokio::test]
async fn an_instalment_taken_off_stays_off() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number) in [("Asha", "816"), ("Badr", "817")] {
        let e = person(name, number, "IN", "2024-01-01", "10000", "0", None);
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    let first = lend(&mut w.ceo, &base, &staff[0], "2026-11-05", "1000", Some("2026-11")).await;
    let nets =
        |run: &Value| -> Vec<Decimal> { run["lines"].as_array().unwrap().iter().map(|l| dec(&l["net"])).collect() };
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    assert_eq!(nets(&run), [d("9000"), d("10000")]);
    let path = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let items = |k: usize, loans: &[&str]| {
        let taken = loans.iter().map(|id| json!({ "kind": "loan", "amount": "1000", "loan_id": id }));
        json!({ "lines": [{ "employee_id": staff[k]["id"], "deduction_items": taken.collect::<Vec<_>>() }] })
    };
    w.ceo.ok("PUT", &path, Some(items(0, &[]))).await;
    let second = lend(&mut w.ceo, &base, &staff[1], "2026-11-06", "1000", Some("2026-11")).await;
    w.ceo.ok("PUT", &path, Some(items(1, &[&second]))).await;
    assert_eq!(nets(&w.ceo.ok("PUT", &path, Some(items(1, &[]))).await), [d("10000"), d("10000")]);

    let december = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    assert_eq!(nets(&december), [d("9000"), d("9000")]);
    let redraft = format!("{path}/redraft");
    assert_eq!(nets(&w.ceo.ok("POST", &redraft, Some(json!({}))).await), [d("10000"), d("10000")]);
    w.ceo.ok("DELETE", &p(&format!("payroll/runs/{}", december["id"].as_str().unwrap())), None).await;
    for _ in 0..2 {
        assert_eq!(nets(&w.ceo.ok("POST", &redraft, Some(json!({}))).await), [d("10000"), d("10000")]);
    }
    w.ceo.ok("PUT", &path, Some(items(0, &[&first]))).await;
    assert_eq!(nets(&w.ceo.ok("POST", &redraft, Some(json!({}))).await), [d("9000"), d("10000")]);
}

/// Two years on a basic of 9,000 to 30 November 2026: 9,000 / 30 x 21 x 2 = 12,600. The joining date corrected to a year
/// later once the statement is signed, and the name, change nothing on it, also printed again.
#[tokio::test]
async fn a_signed_settlement_is_printed_as_signed() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Omar", "822", "EG", "2024-12-01", "9000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "0" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!((dec(&s["settlement"]["gratuity"]), dec(&s["settlement"]["years"])), (d("12600"), d("2")), "{s}");
    let path = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&path).await;
    let statement = format!("{path}/statement");
    let signed = bytes_of(&w.ceo, &statement).await;
    assert_eq!(signed.0, StatusCode::OK);
    let employee = p(&format!("employees/{}", e["id"].as_str().unwrap()));
    let mut now = w.ceo.ok("GET", &employee, None).await;
    (now["joining_date"], now["name"]) = (json!("2025-12-01"), json!("Omar Said"));
    w.ceo.ok("PUT", &employee, Some(now)).await;
    let kept =
        json!({ "employer": "Falcon Trading LLC", "name": "Omar", "person_id": "822", "joining_date": "2024-12-01" });
    assert_eq!(w.ceo.ok("GET", &path, None).await["settlement"]["particulars"], kept);
    assert!(bytes_of(&w.ceo, &statement).await == signed, "the same file");
    // Taken back, the draft follows the record again.
    w.ceo.ok("POST", &format!("{path}/reopen"), Some(json!({ "reason": "The joining date was wrong" }))).await;
    assert_eq!(w.ceo.ok("GET", &path, None).await["settlement"].get("particulars"), None);
}

/// An advance of 5,000 without the worker's signed consent is not deducted by itself (Art. 25(1)(a)): 18 days' leave on
/// 10,000, 6,000, is paid in full, and the settlement names the advance. With the consent the draft is out of date; made
/// again it pays 1,000.
#[tokio::test]
async fn a_settlement_names_an_advance_without_consent() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let e = person("Omar", "821", "EG", "2026-03-01", "10000", "0", None);
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    let mut advance = json!({ "employee_id": e["id"], "kind": "advance", "date": "2026-10-05", "amount": "5000",
                              "instalment": "1000", "start_month": "2027-01" });
    let loan = w.ceo.ok("POST", &p("payroll/loans"), Some(advance.clone())).await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "18" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving.clone())).await;
    let named = &s["settlement"]["without_consent"];
    assert_eq!((named[0]["kind"].as_str(), &named[0]["loan_id"]), (Some("advance"), &loan["id"]), "{s}");
    assert_eq!((dec(&named[0]["amount"]), dec(&s["totals"]["net"])), (d("5000"), d("6000")));
    let run = |s: &Value| p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    let statement = w.ceo.ok("GET", &format!("{}/statement", run(&s)), None).await;
    assert!(statement.as_str().unwrap().starts_with("%PDF"));

    let consent = json!({ "name": "Consent", "filename": "consent.pdf", "file": consent_pdf(),
                          "links": [{ "kind": "employee", "id": e["id"] }] });
    advance["consent_file"] = w.ceo.ok("POST", &p("files"), Some(consent)).await["id"].clone();
    w.ceo.ok("PUT", &p(&format!("payroll/loans/{}", loan["id"].as_str().unwrap())), Some(advance)).await;
    let (status, err) = w.ceo.try_approve_payroll(&run(&s)).await;
    assert_eq!((status, &err["error"]), (StatusCode::CONFLICT, &json!("settlement_changed")), "{err}");
    w.ceo.ok("DELETE", &run(&s), None).await;
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!((dec(&s["totals"]["net"]), s["settlement"].get("without_consent")), (d("1000"), None), "{s}");
}

/// Raised from 10,000 to 16,000 on 16 November, a new member of the ADPF: the run books 11% and 15% of 13,000. Leaving on
/// the 20th, he owes them on (15 x 10,000 + 5 x 16,000) / 20 = 11,500 for 20 of 30 days, 843.33 and 1,150: 586.67 and 800
/// come back. With 12 days' leave, 6,400, less the ten days paid too much on 16,000, 5,333.33: 1,653.34.
#[tokio::test]
async fn contributions_of_an_early_departure_follow_the_pay_of_its_days() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let adpf = Some(json!({ "scheme": "adpf", "registered_on": "2024-03-01" }));
    let mut saif = person("Saif", "755", "AE", "2024-03-01", "10000", "0", adpf);
    let e = w.ceo.ok("POST", &p("employees"), Some(saif.clone())).await;
    approved_run(&mut w.ceo, &base, "2026-10").await;
    (saif["basic"], saif["pay_from"]) = (json!("16000"), json!("2026-11-16"));
    w.ceo.ok("PUT", &p(&format!("employees/{}", e["id"].as_str().unwrap())), Some(saif)).await;
    approved_run(&mut w.ceo, &base, "2026-11").await;
    let leaving =
        json!({ "employee_id": e["id"], "last_day": "2026-11-20", "reason": "resignation", "leave_days": "12" });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let c = &s["lines"][0]["pension"];
    assert_eq!((dec(&c["employee"]), dec(&c["employer"])), (d("-586.67"), d("-800")), "{s}");
    assert_eq!(dec(&s["totals"]["net"]), d("1653.34"), "{s}");
}

/// DEWS on 12,000 in the first five years is owed for a month all on unpaid leave (DIFC Employment Law Art. 66(8)(a)(iii)):
/// 12,000 × 5.83% = 699.60, once, whether the settlement or the month's run is approved first.
#[tokio::test]
async fn an_unpaid_last_month_owes_the_savings_scheme() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number) in [("Dina", "761"), ("Lina", "762")] {
        let mut e = person(name, number, "JO", "2024-03-01", "12000", "0", None);
        e["eos"] = json!({ "scheme": "dews", "from": "2024-03-01" });
        let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
        timesheet(&mut w.ceo, &base, &e, "2026-11", &[], ("2026-11-01", "2026-11-30")).await;
        staff.push(e);
    }
    let settle = async |b: &mut Browser, e: &Value| {
        let leaving =
            json!({ "employee_id": e["id"], "last_day": "2026-11-30", "reason": "resignation", "leave_days": "0" });
        let s = b.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
        b.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
        s["lines"][0].clone()
    };
    let first = settle(&mut w.ceo, &staff[0]).await;
    assert_eq!((dec(&first["scheme"]["amount"]), dec(&first["net"])), (d("699.60"), Decimal::ZERO), "{first}");
    let run = run_with(&mut w.ceo, &base, "2026-11", &[&staff[1]]).await;
    let made = w.ceo.approve_payroll(&run).await;
    assert_eq!(made["lines"].as_array().unwrap().len(), 1, "the settled one is in no run of the month: {made}");
    assert_eq!(dec(&made["lines"][0]["scheme"]["amount"]), d("699.60"));
    let second = settle(&mut w.ceo, &staff[1]).await;
    assert!(second.get("scheme").is_none(), "{second}");
    assert_eq!(tb_of(&mut w.ceo, &base, "2026-11-30", "accrual").await["2320"], d("-1399.20"));
}

/// Joined on 1 November 2025 on 9,000, in a savings scheme from 30 November 2026: ten unpaid days typed on November's run
/// can lie on either side of it, so the run asks for their dates. 1 to 10 November leave 384 of the 394 days before the
/// scheme: 6,300 × 384 / 365 = 6,627.95.
#[tokio::test]
async fn unpaid_days_beside_an_enrolment_need_their_dates() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut e = person("Ravi", "771", "IN", "2025-11-01", "9000", "0", None);
    e["eos"] = json!({ "scheme": "savings", "from": "2026-11-30", "basic": "9000" });
    let e = w.ceo.ok("POST", &p("employees"), Some(e)).await;
    let run = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-11" }))).await;
    let run = p(&format!("payroll/runs/{}", run["id"].as_str().unwrap()));
    let days = |n: u32| Some(json!({ "lines": [{ "employee_id": e["id"], "leave_days": n }] }));
    let typed = w.ceo.ok("PUT", &run, days(10)).await;
    assert_eq!(typed["problems"]["lines.0.leave_days"], "unpaid_days_need_dates", "{typed}");
    let (status, err) = w.ceo.try_approve_payroll(&run).await;
    assert_eq!(
        (status, err["fields"]["lines.0.leave_days"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("unpaid_days_need_dates")),
        "{err}"
    );
    assert_eq!(w.ceo.ok("PUT", &run, days(0)).await["problems"], json!({}));
    timesheet(&mut w.ceo, &base, &e, "2026-11", &[], ("2026-11-01", "2026-11-10")).await;
    let dated = w.ceo.ok("POST", &format!("{run}/attendance"), Some(json!({ "employee_ids": [e["id"]] }))).await;
    assert_eq!((dated["lines"][0]["leave_days"].as_u64(), &dated["problems"]), (Some(10), &json!({})), "{dated}");
    w.ceo.approve_payroll(&run).await;
    let g = w.ceo.ok("GET", &p("payroll/gratuity?as_of=2026-11-30"), None).await;
    let row = &g["employees"][0];
    assert_eq!((dec(&row["entitlement"]), dec(&row["provision"])), (d("6627.95"), d("6627.95")), "{row}");
}

/// What a worker who died was owed is due within ten days of the employer learning of it (Decree-Law 33/2021 Art. 15(1)),
/// not fourteen: known on 1 November, paid on the 13th, two days late.
#[tokio::test]
async fn a_death_settlement_is_due_in_ten_days() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let mut staff = Vec::new();
    for (name, number) in [("Amal", "781"), ("Basil", "782")] {
        let e = person(name, number, "IN", "2026-03-01", "9000", "0", None);
        staff.push(w.ceo.ok("POST", &p("employees"), Some(e)).await);
    }
    let death = |e: &Value, last: &str, known: Option<&str>| {
        Some(
            json!({ "employee_id": e["id"], "last_day": last, "reason": "death", "leave_days": "5", "known_on": known }),
        )
    };
    let settle = p("payroll/settlements");
    let s = w.ceo.ok("POST", &settle, death(&staff[0], "2026-11-01", None)).await;
    assert_eq!(s["due_on"], "2026-11-11", "{s}");
    let run = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&run).await;
    let paid = w.ceo.ok("POST", &format!("{run}/paid"), Some(json!({ "date": "2026-11-13" }))).await;
    assert_eq!(paid["late_days"], 2);
    // Two days before anybody told the employer.
    let (status, err) = w.ceo.call("POST", &settle, death(&staff[1], "2026-10-30", Some("2026-10-29"))).await;
    assert_eq!(
        (status, err["fields"]["known_on"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "{err}"
    );
    let s = w.ceo.ok("POST", &settle, death(&staff[1], "2026-10-30", Some("2026-11-01"))).await;
    assert_eq!(s["due_on"], "2026-11-11", "{s}");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;
}

/// November's run is approved and paid, then HR registers Lina, who has worked since 16 November: 15 of 30 days of 6,000 are
/// 3,000. The run and the calendar name her, November is not paid on time, the bell counts it, and December's draft offers
/// the 3,000, which her line takes only when asked. Approved with it, November is settled. Sara, registered before the
/// approval but off payroll then, is owed nothing.
#[tokio::test]
async fn a_joiner_registered_after_the_run_is_owed_the_month() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let this = fiscenvo::invoices::today().replace_day(1).unwrap();
    let last = this.previous_day().unwrap();
    let month = |d: time::Date| d.to_string()[..7].to_string();
    let staff = |name: &str, number: &str, from: &str, pay: &str| person(name, number, "IN", from, pay, "0", None);
    w.ceo.ok("POST", &p("employees"), Some(staff("Omar", "351", "2024-01-01", "10000"))).await;
    let mut sara = staff("Sara", "352", "2024-01-01", "8000");
    sara["off_payroll"] = json!(true);
    let s = w.ceo.ok("POST", &p("employees"), Some(sara.clone())).await;
    let first = approved_run(&mut w.ceo, &base, &month(last)).await;
    let first = p(&format!("payroll/runs/{first}"));
    w.ceo.ok("POST", &format!("{first}/paid"), Some(json!({ "date": last.to_string() }))).await;
    sara["off_payroll"] = json!(false);
    w.ceo.ok("PUT", &p(&format!("employees/{}", s["id"].as_str().unwrap())), Some(sara)).await;
    let joined = last.replace_day(16).unwrap();
    let lina = w.ceo.ok("POST", &p("employees"), Some(staff("Lina", "353", &joined.to_string(), "6000"))).await;
    let days = i64::from(last.day()) - 15;
    let wage = (Decimal::from(6000 * days) / Decimal::from(last.day())).round_dp(2);

    let run = w.ceo.ok("GET", &first, None).await;
    let owed = |rows: &Value| {
        let rows = rows.as_array().unwrap().iter();
        rows.map(|x| (x["name"].as_str().unwrap().to_string(), dec(&x["amount"]))).collect::<Vec<_>>()
    };
    assert_eq!(owed(&run["left_unpaid"]), [("Lina".to_string(), wage)], "{run}");
    let calendar = async |b: &mut Browser| {
        let all = b.ok("GET", &p(&format!("payroll/wps-compliance?year={}", last.year())), None).await;
        all["months"].as_array().unwrap().iter().find(|m| m["month"] == json!(month(last))).unwrap().clone()
    };
    let m = calendar(&mut w.ceo).await;
    assert_eq!((&m["employees"], &m["missing"], &m["late_days"]), (&json!(2), &json!(1), &Value::Null), "{m}");
    assert_eq!((dec(&m["outstanding"]), m["under_85"].clone()), (wage, json!([lina["id"]])));
    let bell = async |b: &mut Browser| {
        let all = b.ok("GET", &p("notifications?notices=true"), None).await;
        all["notices"].as_array().unwrap().iter().find(|n| n["code"] == "wages_unpaid").map(|n| n["n"].clone())
    };
    assert_eq!(bell(&mut w.ceo).await, Some(json!(1)));

    let draft = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": month(this) }))).await;
    let next = p(&format!("payroll/runs/{}", draft["id"].as_str().unwrap()));
    assert_eq!(owed(&draft["arrears"]), [("Lina".to_string(), wage)], "{draft}");
    assert_eq!(dec(&line_of(&draft, &lina).1["net"]), d("6000"), "nothing is added by itself");
    let line = |months: Value, amount: Decimal| json!({ "lines": [{ "employee_id": lina["id"], "variable": amount, "arrears": months }] });
    let (status, err) = w.ceo.call("PUT", &next, Some(line(json!(["2020-01"]), wage))).await;
    let field = format!("lines.{}.arrears", line_of(&draft, &lina).0);
    assert_eq!((status, &err["fields"][&field]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid")), "{err}");
    let taken = w.ceo.ok("PUT", &next, Some(line(json!([month(last)]), wage))).await;
    let (_, l) = line_of(&taken, &lina);
    assert_eq!((dec(&l["net"]), &l["arrears"][0]["month"]), (d("6000") + wage, &json!(month(last))), "{l}");
    assert_eq!(taken["arrears"], json!([]));
    let again = w.ceo.ok("POST", &format!("{next}/redraft"), Some(json!({}))).await;
    let kept = line_of(&again, &lina).1;
    assert_eq!((&kept["arrears"], &kept["net"], &again["outdated"]), (&l["arrears"], &l["net"], &json!([])), "{again}");
    w.ceo.approve_payroll(&next).await;
    assert_eq!(w.ceo.ok("GET", &first, None).await["left_unpaid"], json!([]));
    assert_eq!(bell(&mut w.ceo).await, None);
    // The month stays open until the run that took its wage is paid, and shows how late that was.
    let m = calendar(&mut w.ceo).await;
    assert_eq!((&m["employees"], &m["missing"], &m["late_days"]), (&json!(2), &json!(1), &Value::Null), "{m}");
    let today = fiscenvo::invoices::today();
    w.ceo.ok("POST", &format!("{next}/paid"), Some(json!({ "date": today.to_string() }))).await;
    let m = calendar(&mut w.ceo).await;
    let late = (today - this).whole_days();
    assert_eq!((&m["employees"], &m["missing"], &m["late_days"]), (&json!(2), &json!(0), &json!(late)), "{m}");
    assert_eq!(dec(&m["outstanding"]), Decimal::ZERO);
}

/// November paid late owes what November's own run would have: Khalid, a UAE national insured from 1 November and registered
/// after its approval, has both months' shares in December's run (2 × 1,100 and 2 × 1,250), a row of the schedule each. Sara,
/// who joined on 16 November and leaves on 10 December, gets November's 3,000 with her settlement.
#[tokio::test]
async fn arrears_carry_their_months_contributions_and_a_leaver_is_paid_them() {
    let Some(mut w) = Wps::new().await else { return };
    let base = company(&mut w.ceo).await;
    let p = |t: &str| format!("{base}/{t}");
    let omar = person("Omar", "371", "IN", "2024-01-01", "10000", "0", None);
    w.ceo.ok("POST", &p("employees"), Some(omar)).await;
    let november = p(&format!("payroll/runs/{}", approved_run(&mut w.ceo, &base, "2026-11").await));
    let khalid = person("Khalid", "372", "AE", "2026-11-01", "10000", "0", gpssa("2026-11-01"));
    let khalid = w.ceo.ok("POST", &p("employees"), Some(khalid)).await;
    let sara =
        w.ceo.ok("POST", &p("employees"), Some(person("Sara", "373", "IN", "2026-11-16", "6000", "0", None))).await;
    // Dana's unpaid day of November comes off with it; Rana joined before payroll ran here, so she was paid another way.
    let dana = person("Dana", "374", "IN", "2026-11-16", "6000", "0", None);
    let dana = w.ceo.ok("POST", &p("employees"), Some(dana)).await;
    timesheet(&mut w.ceo, &base, &dana, "2026-11", &[], ("2026-11-23", "2026-11-23")).await;
    let rana = person("Rana", "375", "IN", "2019-01-01", "6000", "0", None);
    w.ceo.ok("POST", &p("employees"), Some(rana)).await;
    let leaving = json!({ "employee_id": dana["id"], "last_day": "2026-12-10", "reason": "resignation", "leave_days": "0",
                          "salary_days": 10 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    assert_eq!(dec(&s["lines"][0]["net"]), d("4735.48"), "14 days of November and 10 of December: {s}");
    let settled = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&settled).await;

    // Five of fifteen days unpaid and two days of December: 2,000 and 387.10. Pay not earned is no debt of hers.
    let noor = person("Noor", "376", "IN", "2026-11-16", "6000", "0", None);
    let noor = w.ceo.ok("POST", &p("employees"), Some(noor)).await;
    timesheet(&mut w.ceo, &base, &noor, "2026-11", &[], ("2026-11-23", "2026-11-27")).await;
    let leaving = json!({ "employee_id": noor["id"], "last_day": "2026-12-02", "reason": "resignation", "leave_days": "0",
                          "salary_days": 2 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let owed = s["settlement"]["unrecovered"].as_str().map_or(d("0"), d);
    assert_eq!((dec(&s["lines"][0]["net"]), owed), (d("2387.10"), d("0")), "{s}");
    assert_eq!(dec(&s["lines"][0]["arrears"][0]["amount"]), d("2000"), "what November owes, also in the calendar");
    w.ceo.approve_payroll(&p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()))).await;

    let leaving = json!({ "employee_id": sara["id"], "last_day": "2026-12-10", "reason": "resignation", "leave_days": "0",
                          "salary_days": 10 });
    let s = w.ceo.ok("POST", &p("payroll/settlements"), Some(leaving)).await;
    let l = &s["lines"][0];
    assert_eq!((dec(&l["arrears"][0]["amount"]), dec(&l["net"])), (d("3000"), d("4935.48")), "{s}");
    let settled = p(&format!("payroll/runs/{}", s["id"].as_str().unwrap()));
    w.ceo.approve_payroll(&settled).await;
    let left = w.ceo.ok("GET", &november, None).await["left_unpaid"].clone();
    assert_eq!((left.as_array().unwrap().len(), left[0]["name"].as_str()), (1, Some("Khalid")), "{left}");

    let draft = w.ceo.ok("POST", &p("payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let run = p(&format!("payroll/runs/{}", draft["id"].as_str().unwrap()));
    let take = json!({ "lines": [{ "employee_id": khalid["id"], "variable": "10000", "arrears": ["2026-11"] }] });
    let taken = w.ceo.ok("PUT", &run, Some(take)).await;
    assert_eq!(dec(&line_of(&taken, &khalid).1["net"]), d("17800"), "{taken}");
    let totals = &taken["totals"];
    assert_eq!((dec(&totals["pension_employee"]), dec(&totals["pension_employer"])), (d("2200"), d("2500")));
    w.ceo.approve_payroll(&run).await;
    let books = tb_of(&mut w.ceo, &base, "2026-12-31", "accrual").await;
    assert_eq!((books["2310"], books["6305"]), (d("-4700"), d("2500")));
    // Omar's two months, Khalid's two, Sara's 3,000 and 1,935.48, Dana's 200 less, Noor's 2,387.10, Rana's December.
    assert_eq!(books["6300"], d("58058.06"));
    let csv = w.ceo.ok("GET", &format!("{run}/pension"), None).await;
    let csv = csv.as_str().unwrap();
    assert_eq!(csv.lines().count(), 3, "{csv}");
    assert!(csv.contains("2026-11-30") && csv.contains("2026-12-31"), "{csv}");
}
