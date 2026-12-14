//! Corporate Tax end to end, from documents to the return: the accrual vs cash timing of a prepaid
//! rent, automatic add-backs from expense tags, the loss pool carried from an earlier Tax Period, and
//! Small Business Relief. Rules: docs/CORPORATE-TAX.md.
mod common;

use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

#[tokio::test]
async fn corporate_tax_from_the_books() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ct-{run}@falcon.ae"), "correct horse battery staple").await;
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
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let mut sell = async |date: &str, net: &str| {
        let d = ceo
            .ok(
                "POST",
                &format!("{base}/invoices"),
                Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED",
                             "payment_means": "30", "transaction_flags": "00000000",
                             "lines": [{ "description": "Goods", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                         "unit_price": net, "tax_category": "S" }] })),
            )
            .await;
        let id = d["id"].as_str().unwrap().to_string();
        let issued = ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        let total = issued["totals"]["tax_inclusive"].as_str().unwrap().to_string();
        ceo.ok(
            "POST",
            &format!("{base}/invoices/{id}/payments"),
            Some(json!({ "date": date, "amount": total, "method": "30" })),
        )
        .await;
    };
    sell("2025-06-15", "100000").await;
    sell("2026-03-15", "2000000").await;

    let expense = |date: &str, net: &str, category: &str, extra: Value| {
        let mut e = json!({ "date": date, "supplier_name": "Supplier", "supplier_country": "AE", "description": "Cost",
                            "category": category, "currency": "AED", "net_amount": net, "vat_amount": "0",
                            "treatment": "zero", "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        e
    };
    // 2025: a loss of 200,000.
    ceo.ok("POST", &format!("{base}/expenses"), Some(expense("2025-06-20", "300000", "professional_fees", json!({}))))
        .await;
    // 2026: rent for 2027 paid on 20 Dec 2026, client entertainment and a fine.
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense(
            "2026-12-20",
            "120000",
            "rent",
            json!({ "service_start": "2027-01-01", "service_end": "2027-12-31" }),
        )),
    )
    .await;
    ceo.ok("POST", &format!("{base}/expenses"), Some(expense("2026-05-10", "10000", "entertainment", json!({})))).await;
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense("2026-08-01", "2000", "other", json!({ "deductibility": "fine_penalty" }))),
    )
    .await;

    // 2025 creates the loss that 2026 must use.
    let y25 = ceo.ok("GET", &format!("{base}/filings/ct/2025-01-01"), None).await;
    assert_eq!(y25["ct"]["losses"]["created"], "200000.00", "{}", y25["ct"]);
    assert_eq!(y25["ct"]["taxable_income"], "0.00");

    // 2026 on the accrual basis: the prepaid rent belongs to 2027.
    let ct = format!("{base}/filings/ct/2026-01-01");
    let c = ceo.ok("GET", &ct, None).await["ct"].clone();
    assert_eq!(c["basis"], "accrual");
    assert_eq!(c["accounting_profit"], "1988000.00", "{c}"); // 2,000,000 − 10,000 − 2,000
    assert_eq!(c["add_backs"]["client_entertainment_addback"], "5000.00");
    assert_eq!(c["add_backs"]["fines"], "2000.00");
    assert_eq!(c["income_before_losses"], "1995000.00");
    assert_eq!(
        (c["losses"]["available"].as_str(), c["losses"]["used"].as_str()),
        (Some("200000.00"), Some("200000.00"))
    );
    assert_eq!(c["taxable_income"], "1795000.00");
    assert_eq!(c["tax_due"], "127800.00"); // 9% × (1,795,000 − 375,000)
    assert_eq!(c["sbr_eligible"], true);
    assert!(c["warnings"].as_array().unwrap().contains(&json!("sbr_available")));

    // The cash basis (revenue ≤ AED 3m) deducts the rent when paid.
    let c = ceo.ok("PUT", &ct, Some(json!({ "ct": { "basis": "cash" }, "adjustments": {} }))).await["ct"].clone();
    assert_eq!(c["basis"], "cash");
    assert_eq!(c["accounting_profit"], "1868000.00", "{c}");
    assert_eq!(c["taxable_income"], "1675000.00");
    assert_eq!(c["tax_due"], "117000.00");

    // Small Business Relief: nil tax, the loss pool is neither used nor lost.
    let c = ceo
        .ok("PUT", &ct, Some(json!({ "ct": { "basis": "cash" }, "sbr_elected": true, "adjustments": {} })))
        .await["ct"]
        .clone();
    assert_eq!((c["tax_due"].as_str(), c["tax_without_sbr"].as_str()), (Some("0.00"), Some("117000.00")));
    assert_eq!(
        (c["losses"]["used"].as_str(), c["losses"]["carried_forward"].as_str()),
        (Some("0.00"), Some("200000.00"))
    );

    // A company profile excluding the relief (qualifying free zone person) blocks it.
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "qualifying_free_zone": true }))).await;
    let c = ceo.ok("GET", &ct, None).await["ct"].clone();
    assert_eq!(c["sbr_elected"], false);
    assert!(c["sbr_blockers"].as_array().unwrap().contains(&json!("qualifying_free_zone_person")));

    // Opening losses and revenue history are plain dates both ways.
    let profile = json!({ "qualifying_free_zone": true,
                          "opening_losses": [{ "origin_end": "2023-12-31", "amount": "1000" }],
                          "history": [{ "start": "2023-01-01", "end": "2023-12-31", "revenue": "500000" }] });
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(profile)).await;
    let p = ceo.ok("GET", &format!("{base}/ct-profile"), None).await;
    assert_eq!(
        (p["opening_losses"][0]["origin_end"].as_str(), p["history"][0]["end"].as_str()),
        (Some("2023-12-31"), Some("2023-12-31")),
        "{p}"
    );

    // The full backup carries the module data too (here the CT profile).
    let backup =
        ceo.ok("POST", &format!("{base}/export"), Some(json!({ "password": "correct horse battery staple" }))).await;
    assert_eq!(backup["modules"]["ct_profiles"][0]["data"]["qualifying_free_zone"], true, "{}", backup["modules"]);

    // A first Tax Period must be 6 to 18 months and end at the financial year end.
    let (status, err) = ceo
        .call(
            "PUT",
            &format!("{base}/tax-settings"),
            Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
                         "ct_first_period_start": "2024-01-01", "ct_first_period_end": "2025-12-31" })),
        )
        .await;
    assert_eq!((status.as_u16(), err["fields"]["ct_first_period_end"].as_str()), (422, Some("first_period_length")));
}

/// The profile, the related parties and the QFZP rules are saved on separate routes: saved at the same
/// time, none of them overwrites the others.
#[tokio::test]
async fn ct_profile_parts_saved_together_all_stay() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ctrace-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}/ct-profile");
    ceo.ok("PUT", &base, Some(json!({ "resident": true }))).await;

    // Hold the stored profile while three saves start, so each reads it before any of them writes.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM ct_profiles WHERE company_id = $1::uuid FOR UPDATE")
        .bind(&cid)
        .execute(&mut *tx)
        .await
        .unwrap();
    let (mut a, mut b, mut c) = (ceo.clone(), ceo.clone(), ceo.clone());
    let parties = json!({ "parties": [{ "name": "Omar Al Falasi", "country": "AE", "connected_person": true, "basis": "director" }] });
    let rules = json!({ "rules": [{ "by": "item_type", "key": "S", "class": "qualifying" }] });
    let (parties_url, rules_url) = (format!("{base}/related-parties"), format!("{base}/qfzp-rules"));
    let db = &db;
    let (p, r, s, _) = tokio::join!(
        a.call("PUT", &parties_url, Some(parties)),
        b.call("PUT", &rules_url, Some(rules)),
        c.call("PUT", &base, Some(json!({ "resident": true, "mne_member": true }))),
        async move {
            common::wait_blocked(db, 3, "").await;
            tx.commit().await.unwrap();
        }
    );
    assert_eq!((p.0.as_u16(), r.0.as_u16(), s.0.as_u16()), (200, 200, 200));
    let saved = ceo.ok("GET", &base, None).await;
    assert_eq!(
        (
            saved["related_parties"].as_array().map(Vec::len),
            saved["qfzp_rules"].as_array().map(Vec::len),
            &saved["mne_member"]
        ),
        (Some(1), Some(1), &json!(true)),
        "{saved}"
    );
}

const PW: &str = "correct horse battery staple";

/// A registered owner on a fresh database connection, or `None` without `DATABASE_URL_TEST`.
async fn owner(prefix: &str) -> Option<Browser> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("{prefix}-{run}@falcon.ae"), PW).await;
    Some(b)
}

/// A company with its tax calendar; returns its API base path.
async fn company(b: &mut Browser, name: &str, calendar: Value) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    base
}

async fn customer(b: &mut Browser, base: &str, name: &str) -> String {
    b.ok(
        "POST",
        &format!("{base}/customers"),
        Some(json!({ "kind": "business", "name": name, "legal_name": name, "trn": "100765432100003",
                     "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Issues a one-line services invoice of `net` AED.
async fn sell(b: &mut Browser, base: &str, customer: &str, date: &str, net: &str) {
    let d = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer, "issue_date": date, "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Services", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": net, "tax_category": "S" }] })),
        )
        .await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
}

fn has_check(f: &Value, code: &str) -> bool {
    f["checks"].as_array().unwrap().iter().any(|c| c["code"] == code)
}

/// A Qualifying Free Zone Person whose short first Tax Period fails the de minimis is taxed at the normal rates in it
/// and in the next four Tax Periods, even when one of them meets the test; the fifth qualifies again. Another
/// condition answered "not met" loses it the same way, and an approved return keeps what it said (CT Law Art. 18(2);
/// MD 229/2025 Art. 5).
#[tokio::test]
async fn qfzp_status_lost_for_the_failing_period_and_the_next_four() {
    let Some(mut ceo) = owner("qfzp").await else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2024-07-01", "ct_year_end_month": 12,
                           "ct_first_period_start": "2024-07-01", "ct_first_period_end": "2024-12-31" });
    let base = company(&mut ceo, "Falcon FZE", calendar).await;
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true, "qualifying_free_zone": true }))).await;
    let (fz, mainland) =
        (customer(&mut ceo, &base, "Jafza Trading FZE").await, customer(&mut ceo, &base, "Mainland LLC").await);
    let rules = |mainland_class: &str| {
        json!({ "rules": [{ "by": "customer", "key": fz, "class": "qualifying" },
                          { "by": "customer", "key": mainland, "class": mainland_class }] })
    };
    ceo.ok("PUT", &format!("{base}/ct-profile/qfzp-rules"), Some(rules("non_qualifying"))).await;
    // July to December 2024: 100,000 of 1,100,000 is above 5%. 2025 alone passes: 20,000 of 1,020,000.
    sell(&mut ceo, &base, &fz, "2024-08-01", "1000000").await;
    sell(&mut ceo, &base, &mainland, "2024-09-01", "100000").await;
    sell(&mut ceo, &base, &fz, "2025-03-01", "1000000").await;
    sell(&mut ceo, &base, &mainland, "2025-04-01", "20000").await;
    let ct = |start: &str| format!("{base}/filings/ct/{start}");

    let f = ceo.ok("GET", &ct("2024-07-01"), None).await;
    let q = &f["ct"]["qfzp"];
    assert_eq!(q["de_minimis_met"], false, "{q}");
    assert_eq!(
        (q["status_lost_from"].as_str(), q["status_lost_until"].as_str()),
        (Some("2024-07-01"), Some("2028-12-31"))
    );
    assert!(has_check(&f, "ct_qfzp_de_minimis_breached") && has_check(&f, "ct_qfzp_status_lost"));

    // 2025 meets the de minimis and is still taxed like anyone else: 9% × (1,020,000 − 375,000).
    let f = ceo.ok("GET", &ct("2025-01-01"), None).await;
    let q = &f["ct"]["qfzp"];
    assert_eq!((q["de_minimis_met"].as_bool(), &q["tax"]), (Some(true), &Value::Null), "{q}");
    assert_eq!(
        (q["status_lost_from"].as_str(), q["status_lost_reason"].as_str()),
        (Some("2024-07-01"), Some("de_minimis"))
    );
    assert_eq!(f["ct"]["tax_due"], "58050.00");
    assert!(has_check(&f, "ct_qfzp_status_lost") && !has_check(&f, "ct_qfzp_de_minimis_breached"));
    assert!(!has_check(&f, "ct_qfzp_conditions_unanswered"), "nothing to answer while the status is lost");
    // The short first period counts as one of the five: 2028 is the last without the status, 2029 qualifies again.
    assert_eq!(ceo.ok("GET", &ct("2028-01-01"), None).await["ct"]["qfzp"]["status_lost_from"], "2024-07-01");
    let f = ceo.ok("GET", &ct("2029-01-01"), None).await;
    assert_eq!((&f["ct"]["qfzp"]["status_lost_from"], f["ct"]["qfzp"]["tax"].as_str()), (&Value::Null, Some("0.00")));
    assert!(has_check(&f, "ct_qfzp_conditions_unanswered"));

    // No audited financial statements in 2029 (MD 229/2025 Art. 5(1)(b)): lost from 2029 to 2033.
    let answers =
        json!({ "substance": true, "audited_accounts": false, "no_election": true, "transfer_pricing": true });
    let f = ceo
        .ok("PUT", &ct("2029-01-01"), Some(json!({ "adjustments": {}, "ct": { "qfzp_conditions": answers } })))
        .await;
    let q = &f["ct"]["qfzp"];
    assert_eq!(
        (q["status_lost_from"].as_str(), q["status_lost_reason"].as_str(), q["status_lost_until"].as_str()),
        (Some("2029-01-01"), Some("audited_accounts"), Some("2033-12-31"))
    );
    assert!(!has_check(&f, "ct_qfzp_conditions_unanswered"));
    let (status, err) = ceo
        .call(
            "PUT",
            &ct("2030-01-01"),
            Some(json!({ "adjustments": {}, "ct": { "qfzp_conditions": { "luck": true } } })),
        )
        .await;
    assert_eq!((status.as_u16(), err["fields"]["ct.qfzp_conditions"].as_str()), (422, Some("invalid")));

    // Approved, 2024's return keeps its failure: classifying the mainland revenue as qualifying afterwards changes
    // what 2024 would compute, not what it filed, so 2025 stays taxed at the normal rates.
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{}/confirm", ct("2024-07-01")), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{}/approve", ct("2024-07-01")), None).await;
    ceo.ok("PUT", &format!("{base}/ct-profile/qfzp-rules"), Some(rules("qualifying"))).await;
    let f = ceo.ok("GET", &ct("2025-01-01"), None).await;
    assert_eq!(f["ct"]["qfzp"]["status_lost_from"], "2024-07-01", "{}", f["ct"]["qfzp"]);
}

/// Within the de minimis, other revenue is Qualifying Income (CD 100/2023 Art. 3(1)(d)): 980,000 qualifying and 20,000
/// other revenue with 300,000 of taxable income owe nothing; a permanent establishment's revenue (excluded) is taxed.
#[tokio::test]
async fn qfzp_de_minimis_revenue_is_qualifying_income() {
    let Some(mut ceo) = owner("qfzp-dm").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Free Zone FZCO", calendar).await;
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true, "qualifying_free_zone": true }))).await;
    let (fz, other, pe) = (
        customer(&mut ceo, &base, "Jafza Trading FZE").await,
        customer(&mut ceo, &base, "Mainland LLC").await,
        customer(&mut ceo, &base, "Branch Client LLC").await,
    );
    let rules = json!({ "rules": [{ "by": "customer", "key": fz, "class": "qualifying" },
                                  { "by": "customer", "key": other, "class": "non_qualifying" },
                                  { "by": "customer", "key": pe, "class": "excluded" }] });
    ceo.ok("PUT", &format!("{base}/ct-profile/qfzp-rules"), Some(rules)).await;
    sell(&mut ceo, &base, &fz, "2026-02-01", "980000").await;
    sell(&mut ceo, &base, &other, "2026-02-02", "20000").await;
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(
            json!({ "date": "2026-02-03", "supplier_name": "Landlord", "supplier_country": "AE", "description": "Rent",
                     "category": "rent", "currency": "AED", "net_amount": "700000", "vat_amount": "0",
                     "treatment": "zero", "recoverable_percent": "100" }),
        ),
    )
    .await;
    let ct = format!("{base}/filings/ct/2026-01-01");
    let f = ceo.ok("GET", &ct, None).await;
    let q = &f["ct"]["qfzp"];
    assert_eq!((q["taxable_income"].as_str(), q["de_minimis_met"].as_bool()), (Some("300000.00"), Some(true)), "{q}");
    assert_eq!((q["tax"].as_str(), f["ct"]["tax_due"].as_str()), (Some("0.00"), Some("0.00")));
    // 7,000,000 through a permanent establishment: its share of taxable income is taxed at 9% from the first dirham.
    sell(&mut ceo, &base, &pe, "2026-03-01", "7000000").await;
    let f = ceo.ok("GET", &ct, None).await;
    let q = &f["ct"]["qfzp"];
    // 7,300,000 × 7/8 = 6,387,500 at 9%.
    assert_eq!(
        (q["de_minimis_met"].as_bool(), q["taxable_non_qualifying"].as_str(), f["ct"]["tax_due"].as_str()),
        (Some(true), Some("6387500.00"), Some("574875.00")),
        "{q}"
    );
}

/// An Exempt Person approved from the start of the Tax Period owes nothing and is offered no relief; before the FTA
/// dates the exemption the tax is computed as for anyone (CT Law Art. 4(3)-(4)). Net interest comes from the interest
/// accounts and the tagged ones; above AED 12m the limitation warning fires, and the Art. 31 add-back is taken out of
/// it (Art. 30(5)); banks are outside the rule (Art. 30(6)).
#[tokio::test]
async fn exempt_person_and_net_interest() {
    let Some(mut ceo) = owner("exempt").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Investment Fund", calendar).await;
    let c = customer(&mut ceo, &base, "Oasis LLC").await;
    sell(&mut ceo, &base, &c, "2026-03-15", "600000").await;
    let ct = format!("{base}/filings/ct/2026-01-01");
    let profile = format!("{base}/ct-profile");

    let approved = json!({ "category": "f", "applied_on": "2027-02-10", "effective_from": "2026-01-01", "approved_ref": "EX-778" });
    let p = ceo.ok("PUT", &profile, Some(json!({ "resident": true, "exempt": true, "exemption": approved }))).await;
    assert_eq!(p["exemption"]["approved_ref"], "EX-778");
    let f = ceo.ok("GET", &ct, None).await;
    let r = &f["ct"];
    assert_eq!(
        (r["taxable_person"].as_bool(), r["tax_due"].as_str(), r["sbr_eligible"].as_bool()),
        (Some(false), Some("0.00"), Some(false)),
        "{r}"
    );
    assert_eq!(r["warnings"], json!(["exempt_person"]));
    assert!(has_check(&f, "ct_exempt_person") && !has_check(&f, "ct_sbr_available"));
    // Applied for, not yet approved: computed as before, 9% × (600,000 − 375,000), with the relief on offer.
    let pending = json!({ "category": "f", "applied_on": "2027-02-10" });
    ceo.ok("PUT", &profile, Some(json!({ "resident": true, "exempt": true, "exemption": pending }))).await;
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!((f["ct"]["taxable_person"].as_bool(), f["ct"]["tax_due"].as_str()), (Some(true), Some("20250.00")));
    let pending = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_exemption_pending").cloned();
    assert_eq!(pending.map(|c| c["severity"].clone()), Some(json!("info")));
    let wrong = json!({ "exempt": true, "exemption": { "category": "z", "effective_from": "2026-13-01" } });
    let (status, err) = ceo.call("PUT", &profile, Some(wrong)).await;
    assert_eq!(
        (
            status.as_u16(),
            err["fields"]["exemption.category"].as_str(),
            err["fields"]["exemption.effective_from"].as_str()
        ),
        (422, Some("invalid"), Some("invalid_date"))
    );
    ceo.ok("PUT", &profile, Some(json!({ "resident": true }))).await;

    // Interest: 7150 is kept for interest expense (no account of the company's own can take it).
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/ledger/accounts"),
            Some(json!({ "code": "7150", "name": "Fuel", "type": "expense" })),
        )
        .await;
    assert_eq!((status.as_u16(), err["fields"]["code"].as_str()), (422, Some("taken")));
    let accounts = ceo.ok("GET", &format!("{base}/ledger/accounts"), None).await;
    let role = |code: &str| accounts.as_array().unwrap().iter().find(|a| a["code"] == code).map(|a| a["role"].clone());
    assert_eq!((role("4150"), role("7150")), (Some(json!("interest_income")), Some(json!("interest_expense"))));
    let journal = |date: &str, debit: &str, credit: &str, amount: &str| json!({ "date": date, "memo": "Interest", "lines": [{ "account": debit, "debit": amount }, { "account": credit, "credit": amount }] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-06-30", "7150", "1010", "12000000"))).await;
    let limited = |f: &Value| has_check(f, "ct_interest_limitation_applies");
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!(
        (f["ct"]["interest"]["expense"].as_str(), f["ct"]["interest"]["net"].as_str()),
        (Some("12000000.00"), Some("12000000.00"))
    );
    assert!(!limited(&f), "exactly AED 12m is within the de minimis");
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-07-31", "7150", "1010", "0.01"))).await;
    assert!(limited(&ceo.ok("GET", &ct, None).await), "one fils more");
    // Interest income nets it; an account of the company's own counts once the profile names it.
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-08-31", "1010", "4150", "1000"))).await;
    ceo.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({ "code": "7400", "name": "Loan interest", "type": "expense" })),
    )
    .await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-09-30", "7400", "1010", "1000"))).await;
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!((f["ct"]["interest"]["income"].as_str(), limited(&f)), (Some("1000.00"), false));
    ceo.ok("PUT", &profile, Some(json!({ "resident": true, "interest_accounts": ["7400"] }))).await;
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!((f["ct"]["interest"]["net"].as_str(), limited(&f)), (Some("12000000.01"), true));
    // Related-party interest Art. 31 disallows (9.2.6) is added back and leaves net interest (Art. 30(5)).
    let f = ceo.ok("PUT", &ct, Some(json!({ "adjustments": { "interest_specific": "1000" } }))).await;
    assert_eq!(
        (f["ct"]["add_backs"]["interest_specific"].as_str(), f["ct"]["interest"]["net"].as_str(), limited(&f)),
        (Some("1000.00"), Some("11999000.01"), false)
    );
    ceo.ok("PUT", &ct, Some(json!({ "adjustments": {} }))).await;
    // A bank is outside the rule.
    ceo.ok("PUT", &profile, Some(json!({ "resident": true, "interest_accounts": ["7400"], "bank_or_insurer": true })))
        .await;
    let f = ceo.ok("GET", &ct, None).await;
    assert_eq!((f["ct"]["interest"]["excluded"].as_bool(), limited(&f)), (Some(true), false));
}
