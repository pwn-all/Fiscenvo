//! Payroll end to end: WPS settings, employees, runs, SIF export, gratuity, permissions, rotation.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    ceo.ok("POST", &format!("{base}/payroll/runs/{rid}/approve"), None).await;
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

    // December pay, paid in January: a cost of December on the accrual basis, of January on the cash
    // basis; the gratuity provision is accrual only.
    let dec = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-12" }))).await;
    let dec_id = dec["id"].as_str().unwrap();
    assert_eq!(dec["totals"]["net"], "20000.00", "8,500 + 11,500 for full months");
    ceo.ok("POST", &format!("{base}/payroll/runs/{dec_id}/approve"), None).await;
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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    ceo.ok("POST", &format!("{base}/payroll/runs/{oct}/approve"), None).await;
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
    let dec = dec["id"].as_str().unwrap().to_string();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("UPDATE payroll_runs SET updated_at = now() WHERE id = $1::uuid")
        .bind(&dec)
        .execute(&mut *tx)
        .await
        .unwrap();
    let (mut tab, url) = (ceo.clone(), format!("{base}/payroll/runs/{dec}/approve"));
    let (approved, _) = tokio::join!(tab.call("POST", &url, None), async move {
        common::wait_blocked(db, 1, "UPDATE payroll_runs").await;
        tx.commit().await.unwrap();
    });
    assert_eq!((approved.0, approved.1["error"].as_str()), (StatusCode::CONFLICT, Some("run_changed")));
    assert_eq!(ceo.ok("POST", &format!("{base}/payroll/runs/{dec}/approve"), None).await["status"], "approved");
}
