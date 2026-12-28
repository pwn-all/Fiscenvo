//! Scenario 10, accounts reserved for a role (docs/LEDGER.md "Accounts reserved for a role"): a Dubai trading company
//! whose own chart, kept from before these codes were reserved, already holds 1450, 1460, 2310, 4150, 6305, 6320 and
//! 7150 pays a supplier advance and applies it to a bill, buys staff uniforms (some kept in stock), lends to an
//! employee, runs payroll with a pension and an instalment, pays the pension fund and books interest. Every posting
//! lands on the role accounts at their own codes, the company's accounts keep their balances, both trial balances
//! balance and Corporate Tax reads net interest from the role accounts only. The same flow in a company without such
//! accounts uses the reserved codes; a company holding all ten codes of a role is refused what would book to it.

use axum::http::StatusCode;
use base64::Engine;
use fiscenvo::crypto;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

/// The company's accounts of its own (`(code, name, type)`) as a release before these codes were reserved left them:
/// written past the API, which never lets an account take a code the chart shows, sealed with the company key the
/// recovery key opens.
async fn own_accounts(co: &Co, accounts: &[(&str, &str, &str)]) {
    let id: uuid::Uuid = co.cid.parse().unwrap();
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(id)
        .fetch_one(&co.db)
        .await
        .unwrap();
    let raw = crypto::parse_recovery_key(&co.recovery_key).unwrap();
    let aad = fiscenvo::company::recovery_aad(id, 1);
    let dek = crypto::open_sealed_key(&crypto::recovery_secret(&raw), &aad, &wrapped).unwrap();
    let accounts: Vec<Value> =
        accounts.iter().map(|(code, name, kind)| json!({ "code": code, "name": name, "type": kind })).collect();
    let data = fiscenvo::company::seal_doc(&dek, "ledger_settings", id, &json!({ "accounts": accounts }));
    sqlx::query(
        "INSERT INTO ledger_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data",
    )
    .bind(id)
    .bind(data)
    .execute(&co.db)
    .await
    .unwrap();
}

const OWN: [(&str, &str, &str); 7] = [
    ("1450", "Rental deposits paid", "asset"),
    ("1460", "Loans to directors", "asset"),
    ("2310", "Retention held", "liability"),
    ("4150", "Consultancy income", "income"),
    ("6305", "Staff uniforms", "expense"),
    ("6320", "Staff housing", "expense"),
    ("7150", "Fuel", "expense"),
];

fn employee(name: &str, person: &str, nationality: &str, basic: &str, pension: Option<Value>) -> Value {
    json!({ "name": name, "person_id": person, "nationality": nationality, "designation": "Officer",
            "joining_date": "2024-03-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
            "basic": basic, "housing": "0", "transport": "0", "other_allowances": "0", "pension": pension })
}

fn purchase(date: &str, category: &str, net: &str, vat: &str, extra: Value) -> Value {
    let mut p = json!({ "date": date, "supplier_name": "Gulf Supplies LLC", "supplier_trn": "100222333444003",
                        "description": category, "category": category, "currency": "AED", "net_amount": net,
                        "vat_amount": vat, "treatment": if vat == "0" { "out_of_scope" } else { "standard" },
                        "payment_method": "bank_transfer" });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

fn journal(date: &str, memo: &str, lines: &[(&str, &str, &str)]) -> Value {
    let lines: Vec<Value> = lines
        .iter()
        .map(|(account, debit, credit)| json!({ "account": account, "debit": debit, "credit": credit }))
        .collect();
    json!({ "date": date, "memo": memo, "lines": lines })
}

/// The company: tax calendar, payroll's WPS details and AED 500,000 in the bank.
async fn start(name: &str, own: bool) -> Option<Co> {
    let mut co = Co::start("Noura Al Mansoori", profile(name, "شركة الخليج للتجارة ذ.م.م", "100123456700003")).await?;
    if own {
        own_accounts(&co, &OWN).await;
    }
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    co.owner.put(&p("tax-settings"), calendar).await;
    co.owner.put(&p("payroll/settings"), json!({ "employer_id": "330894", "routing_code": "203526101" })).await;
    let opening = journal("2026-10-01", "Capital paid in", &[("1010", "500000", "0"), ("3000", "0", "500000")]);
    co.owner.post(&p("ledger/journals"), opening).await;
    Some(co)
}

/// The supplier advance, the staff purchase, the loan, payroll, the pension fund and interest, booked to the role
/// accounts the chart shows at `codes` (reserved code → the company's code).
async fn books_on_role_accounts(own: bool) {
    let name = if own { "Gulf Own Chart Trading LLC" } else { "Gulf Fresh Chart Trading LLC" };
    let Some(mut co) = start(name, own).await else { return };
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let u = &mut co.owner;
    let codes: [(&str, &str); 7] = if own {
        [
            ("1450", "1451"),
            ("1460", "1461"),
            ("2310", "2311"),
            ("4150", "4151"),
            ("6305", "6306"),
            ("6320", "6321"),
            ("7150", "7151"),
        ]
    } else {
        ["1450", "1460", "2310", "4150", "6305", "6320", "7150"].map(|c| (c, c))
    };
    let role = |reserved: &str| codes.iter().find(|(r, _)| *r == reserved).unwrap().1.to_string();

    // --- The chart: every role account at its code, the company's own accounts where they were ------------------
    let chart = u.get(&p("ledger/accounts")).await;
    let at = |code: &str| chart.as_array().unwrap().iter().find(|a| a["code"] == code).cloned();
    for (reserved, code) in codes {
        let a = at(code).unwrap_or_else(|| panic!("no account {code}: {chart}"));
        assert_eq!((a["role"].as_str(), a["custom"].as_bool()), (Some(reserved), Some(false)), "{a}");
        if own {
            let mine = at(reserved).unwrap();
            assert_eq!((mine["custom"].as_bool(), mine["role"].is_null()), (Some(true), true), "{mine}");
        }
    }
    // The role's code is the chart's: no account of the company's own can take it.
    let taken = json!({ "code": role("4150"), "name": "Commission", "type": "income" });
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &p("ledger/accounts"), Some(taken)).await;
    assert_eq!(err["fields"]["code"], "taken");
    if own {
        let balances = journal(
            "2026-10-01",
            "Balances from the previous system",
            &[
                ("1450", "100", "0"),
                ("1460", "200", "0"),
                ("6305", "300", "0"),
                ("6320", "400", "0"),
                ("7150", "500", "0"),
                ("2310", "0", "600"),
                ("4150", "0", "900"),
            ],
        );
        u.post(&p("ledger/journals"), balances).await;
        // An account of its own added after the role's code moves no role account.
        u.post(&p("ledger/accounts"), json!({ "code": "4152", "name": "Commission", "type": "income" })).await;
        let after = u.get(&p("ledger/accounts")).await;
        let interest = after.as_array().unwrap().iter().find(|a| a["role"] == "4150").unwrap();
        assert_eq!(interest["code"], "4151");
    }

    // --- Purchases: an advance applied to a later bill, and staff uniforms -----------------------------------------
    let advance =
        purchase("2026-10-05", "supplier_advance", "5000", "0", json!({ "description": "Advance for the order" }));
    let advance = id(&u.post(&p("expenses"), advance).await);
    let cover = purchase("2026-10-10", "employee_benefits", "1000", "50", json!({ "document_number": "UNI-1" }));
    let cover = id(&u.post(&p("expenses"), cover).await);
    // Uniforms of that purchase kept in stock until issued, and a landed share of it: their cost moves from the role
    // account the purchase booked to into 1200.
    let uniform = json!({ "name": "Work uniform", "item_type": "G", "hs_code": "62034200", "unit_code": "H87",
                          "price": "120", "currency": "AED", "tax_category": "S", "track_stock": true });
    let uniform = id(&u.post(&p("items"), uniform).await);
    let receipt =
        json!({ "kind": "receipt", "date": "2026-10-12", "quantity": "10", "unit_cost": "30", "expense_id": cover });
    u.post(&p(&format!("items/{uniform}/movements")), receipt).await;
    let receipts = u.get(&p("stock/receipts")).await;
    let received = receipts["receipts"].as_array().unwrap().iter().find(|r| r["item_id"] == uniform.as_str()).unwrap();
    let landed = json!({ "expense_id": cover, "charge": "other", "method": "quantity", "amount": "100",
                         "movement_ids": [received["movement_id"]] });
    u.post(&p("stock/landed-costs"), landed).await;
    let order =
        purchase("2026-10-25", "office", "8000", "400", json!({ "document_number": "GS-8", "due_date": "2026-11-25" }));
    let order = id(&u.post(&p("expenses"), order).await);
    let left = u.post(&p(&format!("expenses/{order}/apply-credit")), json!({ "credit_note_id": advance })).await;
    assert_eq!(left["open_balance"], "3400.00");

    // --- Payroll: a loan with the worker's consent, November with a pension and the first instalment -------------
    let gpssa = json!({ "scheme": "gpssa", "registered_on": "2024-03-01", "number": "GP-11" });
    let mariam = id(&u.post(&p("employees"), employee("Mariam", "101", "AE", "10000", Some(gpssa))).await);
    let consent = format!(
        "data:application/pdf;base64,{}",
        base64::engine::general_purpose::STANDARD.encode("%PDF-1.7\nI agree to repay the loan from my salary.\n")
    );
    let file = u
        .post(
            &p("files"),
            json!({ "name": "Loan consent", "filename": "consent.pdf", "file": consent,
                    "links": [{ "kind": "employee", "id": mariam }] }),
        )
        .await;
    let loan = json!({ "employee_id": mariam, "kind": "loan", "date": "2026-10-20", "amount": "3000", "instalment": "1000",
                       "start_month": "2026-11", "consent_file": file["id"] });
    let loan = id(&u.post(&p("payroll/loans"), loan).await);
    let nov = id(&u.post(&p("payroll/runs"), json!({ "month": "2026-11" })).await);
    let instalment = json!({ "kind": "loan", "amount": "1000", "loan_id": loan });
    let take = json!({ "lines": [{ "employee_id": mariam, "deduction_items": [instalment] }] });
    u.put(&p(&format!("payroll/runs/{nov}")), take).await;
    u.b.approve_payroll(&p(&format!("payroll/runs/{nov}"))).await;

    // --- Interest received and paid ------------------------------------------------------------------------------
    let (income, expense) = (role("4150"), role("7150"));
    u.post(
        &p("ledger/journals"),
        journal("2026-11-15", "Deposit interest", &[("1010", "1000", "0"), (&income, "0", "1000")]),
    )
    .await;
    u.post(
        &p("ledger/journals"),
        journal("2026-11-20", "Loan interest", &[(&expense, "2000", "0"), ("1010", "0", "2000")]),
    )
    .await;

    // --- November closes on the role accounts ----------------------------------------------------------------------
    let nov_end = check_books(u, &base, "2026-11-30", "November", Expect::default()).await;
    let pension = role("2310");
    assert_eq!(nov_end.get(&pension), dec("-2350"), "11% of the pay withheld, 12.5% the employer's");
    assert_eq!(nov_end.get(&role("6305")), dec("1250"));
    assert_eq!(nov_end.get(&role("1460")), dec("2000"), "lent 3,000, 1,000 recovered");
    assert_eq!(nov_end.get(&role("6320")), dec("650"), "1,050 with the blocked VAT, 300 + 100 of it in stock");
    assert_eq!(nov_end.get("1200"), dec("400"));
    assert_eq!((nov_end.get(&income), nov_end.get(&expense)), (dec("-1000"), dec("2000")));
    assert_eq!((nov_end.get("6300"), nov_end.get("2200")), (dec("10000"), dec("-7900")));

    // --- December: the pension fund is paid; the books today ----------------------------------------------------
    u.post(
        &p("ledger/journals"),
        journal("2026-12-05", "Pension fund paid", &[(&pension, "2350", "0"), ("1010", "0", "2350")]),
    )
    .await;
    let now = today().to_string();
    let t = check_books(u, &base, &now, "today", Expect::default()).await;
    assert_eq!((t.get(&role("1450")), t.get(&pension)), (Decimal::ZERO, Decimal::ZERO), "the advance went to the bill");
    assert_eq!(t.get("2000"), dec("-3400"));
    let cash = tb_basis(u, &base, &now, "cash").await;
    assert_eq!(cash.get(&role("6305")), dec("2350"), "on the cash basis both shares cost when the fund is paid");
    if own {
        // The company's own accounts kept exactly what it booked there, on either basis.
        for books in [&t, &cash] {
            let kept: Vec<Decimal> = OWN.iter().map(|(code, ..)| books.get(code)).collect();
            assert_eq!(kept, ["100", "200", "-600", "-900", "300", "400", "500"].map(dec), "{}", books.as_of);
        }
    }

    // --- Corporate Tax reads net interest from the role accounts only ---------------------------------------------
    let ct = u.get(&p("filings/ct/2026-01-01")).await;
    let i = &ct["ct"]["interest"];
    assert_eq!(
        (i["expense"].as_str(), i["income"].as_str(), i["net"].as_str()),
        (Some("2000.00"), Some("1000.00"), Some("1000.00")),
        "{i}"
    );
}

#[tokio::test]
async fn roles_with_the_companys_own_accounts_on_the_reserved_codes() {
    books_on_role_accounts(true).await;
}

#[tokio::test]
async fn roles_on_the_reserved_codes() {
    books_on_role_accounts(false).await;
}

/// A company whose own accounts hold all ten codes of supplier advances, employee loans and pensions: what would book
/// there is refused, everything else goes on (a staff purchase, a run without pensions or instalments).
#[tokio::test]
async fn roles_without_a_free_code_refuse_only_what_books_to_them() {
    let Some(co) =
        Co::start("Noura Al Mansoori", profile("Full Chart LLC", "شركة المخطط الكامل ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let full: Vec<(String, String)> =
        (1450..1470).chain(2310..2320).map(|n| (n.to_string(), format!("Own account {n}"))).collect();
    let rows: Vec<(&str, &str, &str)> = full
        .iter()
        .map(|(code, name)| (code.as_str(), name.as_str(), if code.starts_with('1') { "asset" } else { "liability" }))
        .collect();
    own_accounts(&co, &rows).await;
    let mut co = co;
    let base = co.base.clone();
    let p = |t: &str| format!("{base}/{t}");
    let (expenses, accounts, employees, runs) =
        (p("expenses"), p("ledger/accounts"), p("employees"), p("payroll/runs"));
    let u = &mut co.owner;
    let chart = u.get(&accounts).await;
    let roles: Vec<&str> = chart.as_array().unwrap().iter().filter_map(|a| a["role"].as_str()).collect();
    assert_eq!(
        roles,
        [
            "1105", "1120", "1170", "1190", "1250", "1310", "1520", "1592", "2010", "2060", "2320", "2330", "2340",
            "2610", "2620", "2630", "2640", "4150", "6305", "6320", "6330", "6340", "6950", "7150", "7160", "7210",
            "7310", "7370"
        ],
        "1450, 1460 and 2310 have no free code"
    );

    let advance = purchase("2026-10-05", "supplier_advance", "5000", "0", json!({}));
    let err = u.fails(StatusCode::CONFLICT, "POST", &expenses, Some(advance)).await;
    assert_eq!(err["error"], "no_free_code");
    u.post(&expenses, purchase("2026-10-10", "employee_benefits", "1000", "50", json!({}))).await;

    u.put(&p("payroll/settings"), json!({ "employer_id": "330894", "routing_code": "203526101" })).await;
    let ravi = id(&u.post(&employees, employee("Ravi", "104", "IN", "8000", None)).await);
    let loan = json!({ "employee_id": ravi, "kind": "advance", "date": "2026-10-20", "amount": "1000", "instalment": "500",
                       "start_month": "2026-11" });
    let err = u.fails(StatusCode::CONFLICT, "POST", &p("payroll/loans"), Some(loan)).await;
    assert_eq!(err["error"], "no_free_code");
    let oct = id(&u.post(&runs, json!({ "month": "2026-10" })).await);
    u.b.approve_payroll(&p(&format!("payroll/runs/{oct}"))).await;
    let gpssa = json!({ "scheme": "gpssa", "registered_on": "2024-03-01", "number": "GP-12" });
    u.post(&employees, employee("Mariam", "101", "AE", "10000", Some(gpssa))).await;
    let nov = id(&u.post(&runs, json!({ "month": "2026-11" })).await);
    let (status, err) = u.b.try_approve_payroll(&p(&format!("payroll/runs/{nov}"))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"], "no_free_code");
    tb(u, &base, "2026-12-31").await;
}
