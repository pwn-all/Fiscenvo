//! Corporate Tax end to end, from documents to the return: the accrual vs cash timing of a prepaid
//! rent, automatic add-backs from expense tags, the loss pool carried from an earlier Tax Period, and
//! Small Business Relief. Rules: docs/CORPORATE-TAX.md.
mod common;

use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

#[tokio::test]
async fn corporate_tax_from_the_books() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    let rules = json!({"rules":[{"by":"account","key":"4000","class":"qualifying"}]});
    ceo.ok("PUT", &format!("{base}/ct-profile/qfzp-rules"), Some(rules)).await;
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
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
        Some(json!({ "kind": "business", "name": name, "legal_name": name, "trn": "100765432100003", "allow_duplicate": true,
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

async fn free_zone(b: &mut Browser) -> (String, String, String) {
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2024-01-01", "ct_year_end_month": 12 });
    let base = company(b, "Falcon Free Zone FZCO", calendar).await;
    b.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true, "qualifying_free_zone": true }))).await;
    let fz = customer(b, &base, "Jafza Trading FZE").await;
    let pe = customer(b, &base, "Branch Client LLC").await;
    let rules = json!({ "rules": [{ "by": "customer", "key": fz, "class": "qualifying" },
                                  { "by": "customer", "key": pe, "class": "excluded" }] });
    b.ok("PUT", &format!("{base}/ct-profile/qfzp-rules"), Some(rules)).await;
    (base, fz, pe)
}

#[tokio::test]
async fn qfzp_losses_only_belong_to_taxable_operations() {
    let Some(mut b) = owner("fz-loss").await else { return };
    let (base, fz, pe) = free_zone(&mut b).await;
    // CTGFZP1 Example 19. The manufacturing loss cannot reduce the branch profit or enter the pool.
    sell(&mut b, &base, &fz, "2024-03-01", "1000000").await;
    sell(&mut b, &base, &pe, "2024-04-01", "5000000").await;
    let ct = |y| format!("{base}/filings/ct/{y}-01-01");
    let allocation =
        |income: &str| json!({"adjustments": {"qfzp_non_qualifying_income": income, "other_deductions":"3000000"}});
    let f = b.ok("PUT", &ct(2024), Some(allocation("5000000"))).await;
    let r = &f["ct"];
    assert_eq!(r["accounting_profit"], "6000000.00");
    assert_eq!(r["tax_due"], "450000.00");
    assert_eq!(r["qfzp"]["qualifying_income"], "-2000000.00");
    // Other deductions of 3m less the qualifying loss of 2m leave a net 1m deduction on line 18.
    assert_eq!(r["tax_summary"][17]["amount"], "-1000000.00");
    assert_eq!(r["tax_summary"][18]["amount"], "5000000.00");
    assert_eq!(r["losses"]["created"], "0.00");
    // In the reverse case only the branch's loss passes to next year, capped against its own income.
    sell(&mut b, &base, &fz, "2025-03-01", "5000000").await;
    sell(&mut b, &base, &pe, "2025-04-01", "1000000").await;
    let f = b.ok("PUT", &ct(2025), Some(allocation("-2000000"))).await;
    assert_eq!(f["ct"]["losses"]["created"], "2000000.00");
    sell(&mut b, &base, &fz, "2026-03-01", "5000000").await;
    sell(&mut b, &base, &pe, "2026-04-01", "1000000").await;
    let f = b.ok("GET", &ct(2026), None).await;
    assert_eq!(f["ct"]["losses"]["used"], "750000.00");
    assert_eq!(f["ct"]["losses"]["carried_forward"], "1250000.00");
    assert_eq!(f["ct"]["tax_due"], "22500.00");
}

#[tokio::test]
async fn qfzp_interest_only_on_the_taxable_operation() {
    let Some(mut b) = owner("fz-interest").await else { return };
    let (base, fz, pe) = free_zone(&mut b).await;
    sell(&mut b, &base, &fz, "2025-03-01", "18000000").await;
    sell(&mut b, &base, &pe, "2025-04-01", "18000000").await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2025-06-30", "7150", "1010", "18000000"))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    let f = b.ok("GET", &ct, None).await;
    assert!(!has_check(&f, "ct_interest_limitation_applies"));
    // CTGFZP1 Example 18. The adviser allocates EBITDA 20m and net interest 9m to the branch.
    let adj = json!({"qfzp_non_qualifying_income":"11000000", "qfzp_interest_expense":"9000000"});
    let f = b.ok("PUT", &ct, Some(json!({"adjustments":adj}))).await;
    assert_eq!(f["ct"]["tax_due"], "990000.00");
    assert!(f["ct"]["ct_result"]["interest_after"].is_null());
    let f = b.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    assert_eq!(f["ct"]["losses"]["carried_forward"], "0.00");
    assert!(f["ct"]["interest_cap"].is_null());
}

#[tokio::test]
async fn qfzp_credit_is_limited_by_tax_on_foreign_taxable_income() {
    let Some(mut b) = owner("fz-credit").await else { return };
    let (base, fz, pe) = free_zone(&mut b).await;
    sell(&mut b, &base, &fz, "2025-03-01", "900000").await;
    sell(&mut b, &base, &pe, "2025-04-01", "100000").await;
    let src = json!({"country":"GB","income":"100000","tax_paid":"10000","evidence":"Tax certificate"});
    let f = b.ok("PUT", &format!("{base}/filings/ct/2025-01-01"), Some(json!({"ct":{"foreign_tax":[src]}}))).await;
    assert_eq!(f["ct"]["tax_due"], "9000.00");
    assert_eq!(f["ct"]["foreign_tax_credit"], "9000.00");
    assert_eq!(f["ct"]["payable"], "0.00");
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
    let relieved = ceo.ok("PUT", &ct("2025-01-01"), Some(json!({"sbr_elected":true}))).await;
    assert_eq!(relieved["ct"]["sbr_elected"], true);
    assert_eq!(relieved["ct"]["tax_due"], "0.00");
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
    assert_eq!((role("4150"), role("7150")), (Some(json!("4150")), Some(json!("7150"))));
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

/// Approves a CT return: every checklist item confirmed, then approved.
async fn approve(b: &mut Browser, ct: &str) {
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{ct}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{ct}/approve"), None).await;
}

fn journal(date: &str, debit: &str, credit: &str, amount: &str) -> Value {
    json!({ "date": date, "memo": "Entry", "lines": [{ "account": debit, "debit": amount }, { "account": credit, "credit": amount }] })
}

/// The foreign tax credit per source (Art. 47(2)), participations (Art. 22-23), the costs of exempt income (Art.
/// 28(2)(b)) and the realisation basis election (Art. 20(3); MD 134/2023), from the return and the books.
#[tokio::test]
async fn foreign_credit_participations_and_realisation() {
    let Some(mut ceo) = owner("ct-more").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Holdings LLC", calendar).await;
    let c = customer(&mut ceo, &base, "Oasis LLC").await;
    sell(&mut ceo, &base, &c, "2026-03-15", "575000").await;
    let ct = format!("{base}/filings/ct/2026-01-01");

    // Tax 9% x 200,000 = 18,000. Source A's 20,000 is credited only up to the UAE tax on its 100,000:
    // 18,000 x 100,000 / 575,000 = 3,130.43; source B paid nothing, and A's excess does not use B's share.
    let src = |c: &str, income: &str, paid: &str| json!({ "country": c, "income": income, "tax_paid": paid, "evidence": "Tax certificate" });
    let f = ceo
        .ok("PUT", &ct, Some(json!({ "adjustments": {}, "ct": { "foreign_tax": [src("gb", "100000", "20000"), src("IN", "100000", "0")] } })))
        .await;
    let r = &f["ct"];
    assert_eq!(
        (r["tax_due"].as_str(), r["foreign_tax_credit"].as_str(), r["payable"].as_str()),
        (Some("18000.00"), Some("3130.43"), Some("14869.57")),
        "{r}"
    );
    assert_eq!(
        (r["foreign_credits"][0]["country"].as_str(), r["foreign_credits"][1]["credit"].as_str()),
        (Some("GB"), Some("0.00"))
    );
    let capped = ceo
        .ok("PUT", &ct, Some(json!({"ct":{"foreign_tax":[src("GB","575000","20000"),src("IN","575000","20000")]}})))
        .await;
    assert_eq!(capped["ct"]["foreign_tax_credit"], "18000.00");
    for i in 0..2 {
        assert_eq!(capped["ct"]["foreign_credits"][i]["credit"], "9000.00");
        assert_eq!(capped["ct"]["foreign_credits"][i]["unused"], "11000.00");
    }
    let (status, err) = ceo.call("PUT", &ct, Some(json!({ "ct": { "foreign_tax": [src("ZZ", "1", "1")] } }))).await;
    assert_eq!((status.as_u16(), err["fields"]["ct.foreign_tax.0.country"].as_str()), (422, Some("invalid")));
    // Every new claim must give its source income.
    let (status, err) = ceo
        .call("PUT", &ct, Some(json!({ "ct": { "foreign_tax": [{ "country": "GB", "tax_paid": "20000" }] } })))
        .await;
    assert_eq!((status.as_u16(), err["fields"]["ct.foreign_tax.0.income"].as_str()), (422, Some("required")));
    // Participations: a 5% holding bought 13 months before the dividend in a country taxing at 20% is exempt; a 4%
    // holding is not, and the return says why. What earning exempt income cost is added back.
    let p = ceo
        .ok(
            "PUT",
            &format!("{base}/ct-profile/participations"),
            Some(json!({ "participations": [
                { "name": "Gulf Logistics SA", "country": "sa", "percent": "5", "acquired_on": "2025-05-15", "tax_rate": "20",
                  "rights_5": true, "asset_test": true },
                { "name": "Small Stake Ltd", "country": "GB", "percent": "4", "acquired_on": "2024-01-01", "tax_rate": "25",
                  "rights_5": true, "asset_test": true } ] })),
        )
        .await;
    assert_eq!(p["participations"][0]["country"], "SA");
    let (gulf, small) = (p["participations"][0]["id"].clone(), p["participations"][1]["id"].clone());
    let (status, err) = ceo
        .call("PUT", &format!("{base}/ct-profile/participations"), Some(json!({ "participations": [{ "name": "X", "country": "AE", "percent": "101", "acquired_on": "soon" }] })))
        .await;
    assert_eq!(
        (
            status.as_u16(),
            err["fields"]["participations.0.percent"].as_str(),
            err["fields"]["participations.0.acquired_on"].as_str()
        ),
        (422, Some("out_of_range"), Some("invalid_date"))
    );
    // An admin saving the rest of the profile keeps the register.
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true }))).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-06-30", "1010", "4100", "100000"))).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-07-31", "1010", "4100", "50000"))).await;
    let income = |p: &Value, date: &str, amount: &str| json!({ "participation": p, "kind": "dividend", "date": date, "amount": amount });
    let f = ceo
        .ok(
            "PUT",
            &ct,
            Some(json!({ "adjustments": { "exempt_income_costs": "5000" },
                         "ct": { "participation_income": [income(&gulf, "2026-06-30", "100000"), income(&small, "2026-07-31", "50000")] } })),
        )
        .await;
    let r = &f["ct"];
    // 575,000 + 150,000 of dividends, 5,000 added back, the 100,000 exempt taken out.
    assert_eq!(
        (r["accounting_profit"].as_str(), r["income_before_losses"].as_str()),
        (Some("725000.00"), Some("630000.00")),
        "{r}"
    );
    let lines = &r["participations"]["lines"];
    assert_eq!((lines[0]["exempt"].as_bool(), lines[0]["reason"].as_str()), (Some(true), Some("art_23")));
    assert_eq!((lines[1]["exempt"].as_bool(), lines[1]["reason"].as_str()), (Some(false), Some("ownership_below_5")));
    assert_eq!(r["add_backs"]["exempt_income_costs"], "5000.00");
    assert!(has_check(&f, "ct_participation_not_exempt"));
    let (status, err) = ceo
        .call("PUT", &ct, Some(json!({ "ct": { "participation_income": [{ "participation": gulf, "kind": "luck", "date": "2026-06-30", "amount": "1" }] } })))
        .await;
    assert_eq!((status.as_u16(), err["fields"]["ct.participation_income.0.kind"].as_str()), (422, Some("invalid")));
    ceo.ok("PUT", &ct, Some(json!({ "adjustments": {}, "ct": {} }))).await;

    // Realisation basis: an unrealised gain of 3,000 on a loan is taxed without the election and out with it.
    ceo.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({ "code": "7410", "name": "Unrealised FX on loans", "type": "expense" })),
    )
    .await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-12-31", "2610", "7410", "3000"))).await;
    let before = ceo.ok("GET", &ct, None).await["ct"]["income_before_losses"].as_str().unwrap().parse::<f64>().unwrap();
    let election = |from: &str| json!({ "resident": true, "realisation": { "option": "capital_account", "from": from, "accounts": ["7410"] } });
    let (status, err) = ceo.call("PUT", &format!("{base}/ct-profile"), Some(election("2026-02-01"))).await;
    assert_eq!((status.as_u16(), err["fields"]["realisation.from"].as_str()), (422, Some("not_period_start")));
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(election("2026-01-01"))).await;
    let f = ceo.ok("GET", &ct, None).await;
    let after = f["ct"]["income_before_losses"].as_str().unwrap().parse::<f64>().unwrap();
    assert_eq!(
        (before - after, f["ct"]["realisation"]["unrealised"].as_str()),
        (3000.0, Some("3000.00")),
        "{}",
        f["ct"]
    );
    // Irrevocable once a return under it is approved (MD 134/2023 Art. 8(3)).
    approve(&mut ceo, &ct).await;
    let (status, err) = ceo.call("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true }))).await;
    assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("election_irrevocable")));
    let (status, _) = ceo.call("PUT", &format!("{base}/ct-profile"), Some(election("2027-01-01"))).await;
    assert_eq!(status.as_u16(), 409, "nor its start");
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(election("2026-01-01"))).await;
    // The accounts it covers may grow: a later acquisition's account joins the election.
    let mut more = election("2026-01-01");
    more["realisation"]["accounts"] = json!(["7410", "7420"]);
    assert_eq!(
        ceo.ok("PUT", &format!("{base}/ct-profile"), Some(more)).await["realisation"]["accounts"],
        json!(["7410", "7420"])
    );
}

/// A Qualifying Free Zone Person's schedule (CTGTXR1 §12.1): revenue by Free Zone Person, Qualifying IP by the nexus
/// fraction (MD 229/2025 Art. 4), employees in a Free Zone, an outsourcing provider, the confirmations, salaries per
/// emirate, and a Designated Zone distributor's agreed-upon procedures date and evidence (FTA Decision 6/2026).
#[tokio::test]
async fn qfzp_free_zone_schedule() {
    let Some(mut ceo) = owner("qfzp-sch").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Distribution FZE", calendar).await;
    let profile =
        json!({ "resident": true, "qualifying_free_zone": true, "qfzp_activities": ["distribution", "logistics"] });
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(profile)).await;
    let (status, err) =
        ceo.call("PUT", &format!("{base}/ct-profile"), Some(json!({ "qfzp_activities": ["piracy"] }))).await;
    assert_eq!((status.as_u16(), err["fields"]["qfzp_activities"].as_str()), (422, Some("invalid")));
    let fz = customer(&mut ceo, &base, "Jafza Trading FZE").await;
    let mut c = ceo.ok("GET", &format!("{base}/customers/{fz}"), None).await;
    (c["free_zone_person"], c["beneficial_recipient"], c["reseller_evidence"]) =
        (json!(true), json!(true), json!("Trade licence and resale declaration 2026"));
    ceo.ok("PUT", &format!("{base}/customers/{fz}"), Some(c)).await;
    let (mainland, licensee) =
        (customer(&mut ceo, &base, "Mainland LLC").await, customer(&mut ceo, &base, "Licensee LLC").await);
    let rules = json!({ "rules": [{ "by": "customer", "key": fz, "class": "qualifying" },
                                  { "by": "customer", "key": mainland, "class": "qualifying" },
                                  { "by": "customer", "key": licensee, "class": "qualifying_ip" }] });
    ceo.ok("PUT", &format!("{base}/ct-profile/qfzp-rules"), Some(rules)).await;
    let zone = ceo
        .ok(
            "POST",
            &format!("{base}/stock/locations"),
            Some(json!({ "name": "Jebel Ali", "code": "JA", "designated_zone": "Jebel Ali Free Zone" })),
        )
        .await["id"]
        .clone();
    let goods = json!({ "kind": "invoice", "customer_id": fz, "issue_date": "2026-02-01", "currency": "AED", "location_id": zone,
                        "payment_means": "30", "transaction_flags": "00000000",
                        "lines": [{ "description": "Pallet racks", "item_type": "G", "hs_code": "940320", "quantity": "10",
                                    "unit_code": "H87", "unit_price": "50000", "tax_category": "S" }] });
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(goods)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
    sell(&mut ceo, &base, &mainland, "2026-02-02", "300000").await;
    sell(&mut ceo, &base, &licensee, "2026-02-03", "100000").await;
    // Outsourced logistics: 120,000 of purchases from a provider in a Free Zone.
    let provider = json!({ "name": "Jafza Logistics FZE", "trn": "100444555600003", "country": "AE",
                           "outsourcing": { "ct_trn": "100444555600003", "fte": "2.5", "supervised": true } });
    ceo.ok("POST", &format!("{base}/suppliers"), Some(provider)).await;
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(json!({ "date": "2026-03-01", "supplier_name": "Jafza Logistics FZE", "supplier_trn": "100444555600003",
                     "supplier_country": "AE", "description": "Warehousing", "category": "other", "currency": "AED",
                     "net_amount": "120000", "vat_amount": "0", "treatment": "zero", "recoverable_percent": "100" })),
    )
    .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/suppliers"),
            Some(json!({ "name": "Bad", "country": "AE", "outsourcing": { "ct_trn": "12" } })),
        )
        .await;
    assert_eq!((status.as_u16(), err["fields"]["outsourcing.ct_trn"].as_str()), (422, Some("invalid_trn")));

    // Ten employees on both days; six in a Free Zone on 1 January, two more from 1 June: on average 10, of which 7.
    ceo.ok(
        "PUT",
        &format!("{base}/payroll/settings"),
        Some(json!({ "employer_id": "1234567", "routing_code": "803320101" })),
    )
    .await;
    for i in 0..10 {
        let e = ceo
            .ok(
                "POST",
                &format!("{base}/employees"),
                Some(json!({ "name": format!("Employee {i}"), "person_id": format!("1234567{i}"), "nationality": "EG",
                             "joining_date": "2025-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
                             "basic": "6000", "housing": "0", "transport": "0", "other_allowances": "0" })),
            )
            .await;
        let id = e["id"].as_str().unwrap().to_string();
        let mut p = ceo.ok("GET", &format!("{base}/people/{id}"), None).await;
        let emirate = if i < 8 { "DXB" } else { "AUH" };
        let mut places = vec![json!({ "from": "2025-01-01", "emirate": emirate, "free_zone": i < 6 })];
        if (6..8).contains(&i) {
            places.push(json!({ "from": "2026-06-01", "emirate": emirate, "free_zone": true }));
        }
        p["work_locations"] = json!(places);
        ceo.ok("PUT", &format!("{base}/people/{id}"), Some(p)).await;
    }
    let run = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2026-03" }))).await;
    ceo.approve_payroll(&format!("{base}/payroll/runs/{}", run["id"].as_str().unwrap())).await;

    // Qualifying IP: 70 of 100 of research spent by itself, 100,000 of royalties: 91,000 is Qualifying Income.
    let ct = format!("{base}/filings/ct/2026-01-01");
    let ip = json!([{ "name": "Patent AE-123", "overall_income": "100000", "qualifying_expenditure": "70",
                      "overall_expenditure": "100", "records_kept": true }]);
    let answers = json!({ "adequate_assets": true, "adequate_employees": true, "adequate_opex": true, "no_election": true,
                          "transfer_pricing": true, "tp_documentation": true });
    let f = ceo.ok("PUT", &ct, Some(json!({ "ct": { "ip_assets": ip, "qfzp_conditions": answers, "audited": true, "audit_opinion": "unmodified", "auditor": "Gulf Audit LLC" } }))).await;
    let q = &f["ct"]["qfzp"];
    assert_eq!((q["ip_revenue"].as_str(), q["ip_qualifying"].as_str()), (Some("100000.00"), Some("91000.00")), "{q}");
    assert_eq!(q["ip_assets"][0]["uplift"], "21.00");
    let s = &f["ct"]["qfzp_schedule"];
    assert_eq!(
        (s["fzp_revenue"].as_str(), s["non_fzp_qualifying"].as_str()),
        (Some("500000.00"), Some("300000.00")),
        "{s}"
    );
    assert_eq!(
        (s["qualifying_ip"].as_str(), s["activities"].clone()),
        (Some("91000.00"), json!(["distribution", "logistics"]))
    );
    assert_eq!(
        (s["fte"].as_str(), s["fte_free_zone"].as_str(), s["all_in_free_zone"].as_bool()),
        (Some("10"), Some("7"), Some(false))
    );
    let o = &s["outsourcing"][0];
    assert_eq!(
        (o["name"].as_str(), o["ct_trn"].as_str(), o["spend"].as_str(), o["fte"].as_str()),
        (Some("Jafza Logistics FZE"), Some("100444555600003"), Some("120000.00"), Some("2.5"))
    );
    // The audit answer stands for the audited statements; every confirmation is answered.
    assert_eq!(s["confirmations"]["audited_accounts"], true);
    assert!(!has_check(&f, "ct_qfzp_conditions_unanswered"), "{}", f["checks"]);
    let emirates = s["emirates"].as_array().unwrap();
    let pay = |e: &str| emirates.iter().find(|r| r["emirate"] == e).map(|r| r["salaries"].clone());
    assert_eq!((pay("DXB"), pay("AUH")), (Some(json!("48000.00")), Some(json!("12000.00"))), "{s}");
    let ebitda: f64 = emirates.iter().map(|r| r["ebitda"].as_str().unwrap().parse::<f64>().unwrap()).sum();
    assert!(
        (ebitda - f["ct"]["accounting_profit"].as_str().unwrap().parse::<f64>().unwrap()).abs() < 0.005,
        "no interest or depreciation"
    );
    // Tax Periods from 2026: the AUP report is due 30 days after the return (due 30 Sep 2027).
    assert_eq!(s["aup_due"], "2027-10-30");
    let aup = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_qfzp_aup_due").cloned().unwrap();
    assert_eq!(aup["refs"], json!(["2027-10-30"]));
    let (status, csv) = ceo.call("GET", &format!("{ct}/qfzp-evidence?format=csv"), None).await;
    let csv = csv.as_str().unwrap();
    assert!(
        status.is_success()
            && csv.contains("Trade licence and resale declaration 2026")
            && csv.contains("Jebel Ali Free Zone"),
        "{csv}"
    );
    assert!(csv.contains("Pallet racks") && !csv.contains("Licensee"), "only the goods sold from the zone");

    // Answered before the three adequacy questions existed: "substance" still answers them.
    let f = ceo.ok("PUT", &ct, Some(json!({ "ct": { "qfzp_conditions": { "substance": false } } }))).await;
    assert_eq!(f["ct"]["qfzp"]["status_lost_reason"], "adequate_assets");
    let (status, err) = ceo.call("PUT", &ct, Some(json!({ "ct": { "audit_opinion": "glowing" } }))).await;
    assert_eq!((status.as_u16(), err["fields"]["ct.audit_opinion"].as_str()), (422, Some("invalid")));

    // Salaries per emirate are payroll totals: once approved, an accountant without them does not see them either.
    approve(&mut ceo, &ct).await;
    let email = format!("acc-{}@falcon.ae", fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>()));
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": email, "role": "accountant" }))).await;
    let mut acc = Browser::new(&ceo.app);
    acc.register("Omar", &email, PW).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let salaries = |f: &Value| -> Vec<Value> {
        f["ct"]["qfzp_schedule"]["emirates"].as_array().unwrap().iter().map(|r| r["salaries"].clone()).collect()
    };
    let (mine, theirs) = (ceo.ok("GET", &ct, None).await, acc.ok("GET", &ct, None).await);
    assert!(salaries(&mine).contains(&json!("48000.00")));
    let seen = salaries(&theirs);
    assert!(!seen.is_empty() && seen.iter().all(Value::is_null), "{seen:?}");
    // So is the salaries line of the return as EmaraTax shows it (B117).
    let line = |f: &Value| {
        let lines = f["ct"]["accounting_schedule"]["profit_or_loss"].as_array().unwrap().clone();
        lines.into_iter().find(|l| l["key"] == "salaries").unwrap()
    };
    assert!(line(&mine)["amount"].is_string() && line(&theirs)["amount"].is_null(), "{}", line(&theirs));
}

/// A loss stays until it is used, however old (Art. 37; B133). The return replays every earlier Tax Period back to the
/// first, and an approved one hands its pool on: a 2024 loss still reaches the 2034 return, ten periods on, with or
/// without a return approved in between.
#[tokio::test]
async fn loss_from_ten_periods_back_still_available() {
    let Some(mut ceo) = owner("ct-old").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2024-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Ventures LLC", calendar).await;
    let cost = json!({ "date": "2024-06-20", "supplier_name": "Supplier", "supplier_country": "AE", "description": "Cost",
                       "category": "professional_fees", "currency": "AED", "net_amount": "1000000", "vat_amount": "0",
                       "treatment": "zero", "recoverable_percent": "100" });
    ceo.ok("POST", &format!("{base}/expenses"), Some(cost)).await;
    for approved in [false, true] {
        if approved {
            approve(&mut ceo, &format!("{base}/filings/ct/2026-01-01")).await;
        }
        let y34 = ceo.ok("GET", &format!("{base}/filings/ct/2034-01-01"), None).await;
        assert_eq!(
            (y34["ct"]["losses"]["available"].as_str(), y34["ct"]["losses"]["carried_forward"].as_str()),
            (Some("1000000.00"), Some("1000000.00")),
            "approved 2026: {approved}: {}",
            y34["ct"]
        );
    }
}

/// The R&D Tax Credit (Cabinet Decision 215/2025; Ministerial Decision 24/2026) from a pre-approved project: what the
/// books hold for it, the claim and its credit, the unused credit used the next year first (from a return worked out
/// again and from an approved one), a project whose approval is withdrawn, and the checks.
#[tokio::test]
async fn rd_tax_credit_from_projects_to_the_return() {
    let Some(mut ceo) = owner("ct-rd").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Labs LLC", calendar).await;
    let c = customer(&mut ceo, &base, "Oasis LLC").await;
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = |name: &str, rd: Value| json!({ "name": name, "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }], "rd": rd });
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/projects"),
            Some(project("Cells", json!({ "council_ref": " ", "approved_on": "2030-01-01" }))),
        )
        .await;
    assert_eq!(
        (status.as_u16(), err["fields"]["rd.council_ref"].as_str(), err["fields"]["rd.approved_on"].as_str()),
        (422, Some("required"), Some("out_of_range"))
    );
    let approval = json!({ "council_ref": "ERDC-2026-0042", "approved_on": "2026-02-01" });
    let cells = ceo.ok("POST", &format!("{base}/projects"), Some(project("Solid-state cells", approval.clone()))).await;
    let pid = cells["id"].as_str().unwrap().to_string();
    assert_eq!(cells["rd"]["council_ref"], "ERDC-2026-0042");
    let website = ceo.ok("POST", &format!("{base}/projects"), Some(project("Website", Value::Null))).await;

    // 2026: 3,500,000 of sales, 2,950,000 of salaries and 50,000 of purchases for the project: taxable income 500,000.
    sell(&mut ceo, &base, &c, "2026-03-15", "3500000").await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-06-30", "6300", "1010", "2950000"))).await;
    ceo.ok(
        "POST",
        &format!("{base}/time-entries"),
        Some(json!({ "project_id": pid, "date": "2026-04-01", "minutes": 600 })),
    )
    .await;
    for (category, net) in [("cost_of_sales", "20000"), ("professional_fees", "30000")] {
        let vat = (net.parse::<u32>().unwrap() / 20).to_string();
        ceo.ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-04-02", "supplier_name": "Lab Supplies LLC", "supplier_country": "AE",
                         "description": "Electrolyte trials", "category": category, "currency": "AED", "net_amount": net,
                         "vat_amount": vat, "treatment": "standard", "recoverable_percent": "100", "project_id": pid })),
        )
        .await;
    }
    let ct26 = format!("{base}/filings/ct/2026-01-01");
    let f = ceo.ok("GET", &ct26, None).await;
    let projects = f["ct"]["rd"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1, "only the pre-approved project");
    assert_eq!(
        projects[0]["books"],
        json!({ "staff_costs": "5000.00", "consumables": "20000.00", "subcontracting": "30000.00", "other": "0" })
    );

    // The adviser's claim: 400,000 of staff costs (520,000 with the uplift) and 200,000 of consumables, 2 R&D Staff:
    // 15% of 720,000 = 108,000, of which the tax of 11,250 takes its share; 96,750 is carried.
    let spend = |p: &str, staff: &str, consumables: &str| json!({ "project_id": p, "staff_costs": staff, "consumables": consumables });
    // Run after a return's due date, its claim is late (CD 215/2025 Art. 9(3)): the FTA's acceptance keeps the figures.
    let today = fiscenvo::invoices::today().to_string();
    let (late26, late27) = (today.as_str() > "2027-09-30", today.as_str() > "2028-09-30");
    let claim = |projects: Value, late: bool| json!({ "adjustments": {}, "ct": { "rd": { "staff": "2", "projects": projects, "accepted_late": late } } });
    let f = ceo.ok("PUT", &ct26, Some(claim(json!([spend(&pid, "400000", "200000")]), late26))).await;
    let r = &f["ct"];
    assert_eq!(
        (r["tax_due"].as_str(), r["rd"]["credit"].as_str(), r["rd"]["used"].as_str(), r["payable"].as_str()),
        (Some("11250.00"), Some("108000.00"), Some("11250.00"), Some("0.00")),
        "{r}"
    );
    assert_eq!(
        (r["rd"]["expenditure"].as_str(), r["rd"]["carried_forward"].as_str()),
        (Some("720000.00"), Some("96750.00"))
    );
    assert!(has_check(&f, "ct_rd_claim_documents") && has_check(&f, "ct_rd_audit_required"));
    assert_eq!(f["ct"]["accounting_schedule"]["audit"]["required"], json!(["rd_claim"]));
    let mut unaudited = claim(json!([spend(&pid, "400000", "200000")]), late26);
    unaudited["ct"]["audited"] = json!(false);
    ceo.ok("PUT", &ct26, Some(unaudited)).await;
    for item in fiscenvo::filings::CT_CHECKLIST {
        ceo.ok("POST", &format!("{ct26}/confirm"), Some(json!({"item":item}))).await;
    }
    let (status, error) = ceo.call("POST", &format!("{ct26}/approve"), None).await;
    assert_eq!(status.as_u16(), 409);
    assert_eq!(error["error"], "ct_rd_audit_required");
    // Only the company's pre-approved projects, each once, and no negative amounts.
    let wid = website["id"].as_str().unwrap();
    let (status, err) = ceo.call("PUT", &ct26, Some(claim(json!([spend(wid, "0", "600000")]), late26))).await;
    assert_eq!((status.as_u16(), err["fields"]["ct.rd.projects.0.project_id"].as_str()), (422, Some("invalid")));
    let (status, err) =
        ceo.call("PUT", &ct26, Some(claim(json!([spend(&pid, "0", "600000"), spend(&pid, "0", "-1")]), late26))).await;
    assert_eq!(
        (
            status.as_u16(),
            err["fields"]["ct.rd.projects.1.project_id"].as_str(),
            err["fields"]["ct.rd.projects.1.consumables"].as_str()
        ),
        (422, Some("duplicate"), Some("out_of_range"))
    );

    // 2027: tax 281,250, no claim; 2026's 96,750 is used first, with 2026 worked out again and once it is approved.
    sell(&mut ceo, &base, &c, "2027-03-15", "3500000").await;
    let ct27 = format!("{base}/filings/ct/2027-01-01");
    let used = |f: &Value| {
        let r = &f["ct"];
        (
            r["rd"]["brought_forward"].as_str().map(String::from),
            r["rd"]["used"].as_str().map(String::from),
            r["payable"].as_str().map(String::from),
        )
    };
    let expected = (Some("96750.00".to_string()), Some("96750.00".to_string()), Some("184500.00".to_string()));
    assert_eq!(used(&ceo.ok("GET", &ct27, None).await), expected);
    let rd = json!({ "staff": "2", "projects": [spend(&pid, "400000", "200000")], "accepted_late": late26 });
    ceo.ok("PUT", &ct26, Some(json!({ "adjustments": {}, "ct": { "audited": true, "rd": rd } }))).await;
    approve(&mut ceo, &ct26).await;
    assert_eq!(used(&ceo.ok("GET", &ct27, None).await), expected);

    // A 2027 claim of 500,000 adds 75,000 after the carried credit; withdrawn from the register, the project's line no
    // longer counts and the return says so. The approved 2026 return keeps its credit.
    let f = ceo.ok("PUT", &ct27, Some(claim(json!([spend(&pid, "0", "500000")]), late27))).await;
    assert_eq!((f["ct"]["rd"]["used"].as_str(), f["ct"]["payable"].as_str()), (Some("171750.00"), Some("109500.00")));
    ceo.ok("PUT", &format!("{base}/projects/{pid}"), Some(project("Solid-state cells", Value::Null))).await;
    let f = ceo.ok("GET", &ct27, None).await;
    assert_eq!(used(&f), expected);
    assert!(has_check(&f, "ct_rd_project_not_approved"));

    // 60% changes hands in June 2027 (MD 24/2026 Art. 5): the register forfeits the credit carried in, unless the return
    // answers that the same business carried on.
    let holders = format!("{base}/registers/shareholders");
    let holder = |name: &str, percent: &str| json!({ "name": name, "kind": "natural", "percent": percent });
    ceo.ok("PUT", &holders, Some(json!({ "effective_on": "2026-01-01", "people": [holder("Aisha", "100")] }))).await;
    ceo.ok(
        "PUT",
        &holders,
        Some(json!({ "effective_on": "2027-06-01", "people": [holder("Aisha", "40"), holder("Omar", "60")] })),
    )
    .await;
    let f = ceo.ok("GET", &ct27, None).await;
    assert_eq!(
        (f["ct"]["rd"]["forfeited"].as_str(), f["ct"]["payable"].as_str()),
        (Some("96750.00"), Some("281250.00"))
    );
    assert!(has_check(&f, "ct_rd_forfeited_continuity"));
    // No losses to test: the continuity box shows what the register said of the credits.
    assert_eq!(f["ct"]["loss_continuity"], json!({ "holds": false, "register": true, "listed": false }));
    let f = ceo.ok("PUT", &ct27, Some(json!({ "adjustments": {}, "ct": { "loss_continuity": true } }))).await;
    assert_eq!(used(&f), expected);
    assert_eq!(f["ct"]["loss_continuity"], json!({ "holds": true, "register": false, "listed": false }));

    // 2027 approved as it stands: 96,750 of the credit used.
    let answers = json!({ "adjustments": {}, "ct": { "loss_continuity": true, "audited": true } });
    ceo.ok("PUT", &ct27, Some(answers.clone())).await;
    approve(&mut ceo, &ct27).await;

    // 2026 filed, then corrected down by 125,000 by a voluntary disclosure: no tax, and the credit is not refunded (MD
    // 24/2026 Art. 2(2)): the 11,250 it paid is carried forward again. The approved 2027 return keeps what it used, so
    // the 11,250 passes through it to 2028.
    // Filed after its due date, the claim is not considered unless the FTA accepted it (CD 215/2025 Art. 9(3)).
    if !late26 {
        let late = json!({ "reference": "CT-26", "filed_at": "2027-10-01" });
        let (status, err) = ceo.call("POST", &format!("{ct26}/mark-filed"), Some(late)).await;
        assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("rd_claim_late")), "{err}");
    }
    let filed = json!({ "reference": "CT-26", "filed_at": "2027-01-01" });
    ceo.ok("POST", &format!("{ct26}/mark-filed"), Some(filed)).await;
    // An error of the filed 2026 corrected in the 2028 return: 200,000 more is 18,000 of tax, which the 96,750 of credit
    // 2026 had left pays, and no later filed return used that credit: no difference in Payable Tax (Executive Regulation
    // of the Tax Procedures Law, Art. 10(1)), not 18,000, so the return may correct it.
    let ct28 = format!("{base}/filings/ct/2028-01-01");
    let mut errors = answers.clone();
    errors["ct_errors"] = json!([{ "period": "2026-01-01", "increase": "200000", "description": "Sales left out" }]);
    let f = ceo.ok("PUT", &ct28, Some(errors.clone())).await;
    let periods = &f["ct"]["prior_period_errors"]["periods"];
    assert_eq!(periods[0]["tax_impact"], "0.00", "{periods}");
    assert!(!has_check(&f, "ct_correction_needs_voluntary_disclosure"));
    errors["ct_errors"] = json!([]);
    ceo.ok("PUT", &ct28, Some(errors)).await;
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "-125000" }], "reason": "Salaries left out",
                       "aware_on": "2027-01-01" });
    let vd = ceo.ok("POST", &format!("{ct26}/disclosures"), Some(body)).await;
    assert_eq!(
        (vd["after"]["tax_due"].as_str(), vd["after"]["payable"].as_str(), vd["difference"].as_str()),
        (Some("0.00"), Some("0.00"), Some("0.00")),
        "{}",
        vd["after"]
    );
    let vid = vd["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/disclosures/{vid}/approve"), None).await;
    let submit = json!({ "reference": "VD-CT-26", "submitted_on": "2027-01-01" });
    let vd = ceo.ok("POST", &format!("{base}/disclosures/{vid}/submit"), Some(submit)).await;
    assert_eq!(vd["status"], "submitted");
    assert_eq!(used(&ceo.ok("GET", &ct27, None).await), expected);
    // 2028's sales (by a journal: e-invoices are issued on their day by then).
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2028-03-15", "1010", "4000", "3500000"))).await;
    let restored = (Some("11250.00".to_string()), Some("11250.00".to_string()), Some("270000.00".to_string()));
    assert_eq!(used(&ceo.ok("PUT", &ct28, Some(answers.clone())).await), restored);

    // 2027 filed. A second disclosure raising 2026's income by 1,000,000 (tax 90,000, all of it paid by 2026's own
    // credit) leaves 18,000 of it, while the filed 2027 used 96,750: that return needs its own disclosure.
    ceo.ok("POST", &format!("{ct27}/mark-filed"), Some(json!({ "reference": "CT-27", "filed_at": "2028-01-01" })))
        .await;
    let up = json!({ "rows": [{ "box": "taxable_income", "amount": "1000000" }], "reason": "Sales left out",
                     "aware_on": "2028-01-01" });
    let vd = ceo.ok("POST", &format!("{ct26}/disclosures"), Some(up)).await;
    assert_eq!(vd["difference"], "0.00", "{}", vd["after"]);
    assert_eq!(vd["rd_overused"], json!([{ "period_start": "2027-01-01", "amount": "78750.00" }]));
    // Submitted, it leaves 2027 the 18,000: 2027's own disclosure, its income unchanged, uses that much and pays 78,750
    // more; 2028 is left nothing.
    let vid = vd["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/disclosures/{vid}/approve"), None).await;
    let submit = json!({ "reference": "VD-CT-26-2", "submitted_on": "2028-01-02" });
    ceo.ok("POST", &format!("{base}/disclosures/{vid}/submit"), Some(submit)).await;
    let none = json!({ "rows": [{ "box": "taxable_income", "amount": "0" }], "reason": "R&D credit 2026 no longer leaves",
                       "aware_on": "2028-01-02" });
    let vd = ceo.ok("POST", &format!("{ct27}/disclosures"), Some(none)).await;
    assert_eq!(
        (
            vd["after"]["rd"]["brought_forward"].as_str(),
            vd["after"]["rd"]["used"].as_str(),
            vd["after"]["payable"].as_str()
        ),
        (Some("18000.00"), Some("18000.00"), Some("263250.00")),
        "{}",
        vd["after"]
    );
    assert_eq!(vd["difference"], "78750.00");
    let vid = vd["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/disclosures/{vid}/approve"), None).await;
    let submit = json!({ "reference": "VD-CT-27", "submitted_on": "2028-01-02" });
    assert_eq!(ceo.ok("POST", &format!("{base}/disclosures/{vid}/submit"), Some(submit)).await["status"], "submitted");
    let none = (Some("0.00".to_string()), Some("0.00".to_string()), Some("281250.00".to_string()));
    assert_eq!(used(&ceo.ok("GET", &ct28, None).await), none);
}

/// Submits a Corporate Tax disclosure changing the taxable income of the return at `ct` by `amount`, found and
/// submitted on `on`; returns it as submitted.
async fn disclose(b: &mut Browser, base: &str, ct: &str, amount: &str, on: &str) -> Value {
    let body =
        json!({ "rows": [{ "box": "taxable_income", "amount": amount }], "reason": "Costs left out", "aware_on": on });
    let vd = b.ok("POST", &format!("{ct}/disclosures"), Some(body)).await;
    let id = vd["id"].as_str().unwrap();
    b.ok("POST", &format!("{base}/disclosures/{id}/approve"), None).await;
    b.ok(
        "POST",
        &format!("{base}/disclosures/{id}/submit"),
        Some(json!({ "reference": format!("VD-{on}"), "submitted_on": on, "tax_assessment":{"issued": false} })),
    )
    .await
}

/// An approved disclosure is submitted with the figures approved, or approved again (Tax Procedures Law Art. 10): 2026
/// filed on 300,000 (no tax); A adds 200,000, approved at 11,250 more; B adds 100,000 and is submitted first, so A now
/// works out from 400,000 at 18,000 more. A's approval does not cover that: its submission is refused, with the screen's
/// revision or without one, until it is approved again at 18,000.
#[tokio::test]
async fn an_approved_disclosure_is_submitted_as_approved() {
    let Some(mut ceo) = owner("ct-vd-bound").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-03-15", "1010", "4000", "300000"))).await;
    let ct26 = format!("{base}/filings/ct/2026-01-01");
    file(&mut ceo, &ct26, "2027-01-01").await;
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "200000" }], "reason": "Sales left out",
                       "aware_on": "2027-01-02" });
    let a = ceo.ok("POST", &format!("{ct26}/disclosures"), Some(body)).await;
    let path = format!("{base}/disclosures/{}", a["id"].as_str().unwrap());
    let approved = ceo.ok("POST", &format!("{path}/approve"), Some(json!({ "revision": a["revision"] }))).await;
    assert_eq!(
        (approved["difference"].as_str(), approved["changed_since_approval"].as_bool()),
        (Some("11250.00"), Some(false))
    );
    disclose(&mut ceo, &base, &ct26, "100000", "2027-01-03").await;
    let now = ceo.ok("GET", &path, None).await;
    assert_eq!((now["difference"].as_str(), now["changed_since_approval"].as_bool()), (Some("18000.00"), Some(true)));
    let submit = |revision: &Value| json!({ "reference": "VD-A", "submitted_on": "2027-01-04", "revision": revision });
    for revision in [&approved["revision"], &now["revision"], &Value::Null] {
        let (status, err) = ceo.call("POST", &format!("{path}/submit"), Some(submit(revision))).await;
        assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("disclosure_changed")), "{err}");
    }
    let again = ceo.ok("POST", &format!("{path}/approve"), Some(json!({ "revision": now["revision"] }))).await;
    let sent = ceo.ok("POST", &format!("{path}/submit"), Some(submit(&again["revision"]))).await;
    assert_eq!((sent["status"].as_str(), sent["difference"].as_str()), (Some("submitted"), Some("18000.00")));
}

/// A Corporate Tax disclosure works its period's loss relief out again (Art. 37-39) and the corrected loss reaches
/// later periods: 2026, filed on 500,000, corrected by -1,300,000, ends in a loss of 800,000, which 2027 uses within
/// 75% of its 1,000,000; 2027, filed so, corrected by +400,000, uses up the loss; 2026 corrected again by +300,000
/// leaves a loss of 500,000 (no tax difference: the loss alone is reported). Filed returns keep what they used, and the
/// open return says 2027 used more than is now there.
#[tokio::test]
async fn a_disclosure_that_changes_a_loss_carries_it_on() {
    let Some(mut ceo) = owner("ct-vd-loss").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
    let sales = |date: &str, amount: &str| journal(date, "1010", "4000", amount);
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(sales("2026-03-15", "500000"))).await;
    let (ct26, ct27, ct28) = (
        format!("{base}/filings/ct/2026-01-01"),
        format!("{base}/filings/ct/2027-01-01"),
        format!("{base}/filings/ct/2028-01-01"),
    );
    approve(&mut ceo, &ct26).await;
    ceo.ok("POST", &format!("{ct26}/mark-filed"), Some(json!({ "reference": "CT-26", "filed_at": "2027-01-01" })))
        .await;
    let losses = |f: &Value| {
        let f = if f["ct"].is_object() { &f["ct"] } else { f };
        let s = |p: &str| f.pointer(p).and_then(Value::as_str).unwrap_or("-").to_string();
        [
            s("/income_before_losses"),
            s("/losses/used"),
            s("/losses/created"),
            s("/losses/carried_forward"),
            s("/taxable_income"),
            s("/tax_due"),
        ]
    };

    // A loss of 800,000 out of a taxable income of 500,000: no tax, 11,250 less than filed.
    let vd = disclose(&mut ceo, &base, &ct26, "-1300000", "2027-01-01").await;
    assert_eq!(
        losses(&vd["after"]),
        ["-800000.00", "0.00", "800000.00", "800000.00", "0.00", "0.00"],
        "{}",
        vd["after"]
    );
    assert_eq!(vd["difference"], "-11250.00");
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(sales("2027-03-15", "1000000"))).await;
    let f = ceo.ok("GET", &ct27, None).await;
    assert_eq!(
        losses(&f),
        ["1000000.00", "750000.00", "0.00", "50000.00", "250000.00", "0.00"],
        "{}",
        f["ct"]["losses"]
    );

    // 2027 filed with 750,000 used; corrected by +400,000 it uses the whole 800,000 (75% of 1,400,000 is more).
    approve(&mut ceo, &ct27).await;
    ceo.ok("POST", &format!("{ct27}/mark-filed"), Some(json!({ "reference": "CT-27", "filed_at": "2028-01-02" })))
        .await;
    let vd = disclose(&mut ceo, &base, &ct27, "400000", "2028-01-03").await;
    assert_eq!(
        losses(&vd["after"]),
        ["1400000.00", "800000.00", "0.00", "0.00", "600000.00", "20250.00"],
        "{}",
        vd["after"]
    );
    assert_eq!(vd["difference"], "20250.00");
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(sales("2028-03-15", "1000000"))).await;
    let f = ceo.ok("GET", &ct28, None).await;
    assert_eq!(losses(&f), ["1000000.00", "0.00", "0.00", "0.00", "1000000.00", "56250.00"], "{}", f["ct"]["losses"]);
    assert!(!has_check(&f, "ct_filed_return_losses_changed"));

    // 2026's loss reduced to 500,000: reported though no tax changes. 2027 keeps the 800,000 it used and its filed
    // snapshot; 2028 gets nothing and is told 2027 no longer adds up.
    let vd = disclose(&mut ceo, &base, &ct26, "300000", "2028-01-04").await;
    assert_eq!(losses(&vd["after"]), ["-500000.00", "0.00", "500000.00", "500000.00", "0.00", "0.00"]);
    assert_eq!(vd["difference"], "0.00");
    let f = ceo.ok("GET", &ct27, None).await;
    assert_eq!(losses(&f), ["1000000.00", "750000.00", "0.00", "50000.00", "250000.00", "0.00"], "the filed snapshot");
    let f = ceo.ok("GET", &ct28, None).await;
    assert_eq!(losses(&f)[1], "0.00");
    let flagged = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_filed_return_losses_changed");
    assert_eq!(flagged.map(|c| c["refs"].clone()), Some(json!(["2027-01-01"])), "{}", f["checks"]);

    // 2027's own disclosure starts from the 500,000 that 2026 now leaves it, not the 800,000 it carried in when filed:
    // 1,000,000 less leaves 400,000 of income, 300,000 of it (75%) relieved by the 2026 loss; the 200,000 left keeps
    // its date (2026), not CT's start. 2028 then receives it and is no longer told 2027 does not add up.
    let vd = disclose(&mut ceo, &base, &ct27, "-1000000", "2028-01-05").await;
    assert_eq!(
        losses(&vd["after"]),
        ["400000.00", "300000.00", "0.00", "200000.00", "100000.00", "0.00"],
        "{}",
        vd["after"]
    );
    assert_eq!(
        vd["after"]["ct_result"]["losses_after"],
        json!([{ "origin_end": "2026-12-31", "amount": "200000.00" }])
    );
    let f = ceo.ok("GET", &ct28, None).await;
    assert_eq!(f["ct"]["losses"]["available"], "200000.00", "{}", f["ct"]["losses"]);
    assert!(!has_check(&f, "ct_filed_return_losses_changed"), "{}", f["checks"]);
}

/// An earlier Tax Period that is neither approved nor filed is worked out again as its own return works it out (B096,
/// CT Law Art. 34, 37): 2026's sale to a related party at 100,000 is worth 300,000 at arm's length, so its loss is
/// 200,000, not 400,000, and 2027 gets 200,000.
#[tokio::test]
async fn an_earlier_return_worked_out_again_keeps_its_transfer_pricing() {
    let Some(mut ceo) = owner("ct-replay-tp").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
    let india = customer(&mut ceo, &base, "Falcon India Pvt Ltd").await;
    let parties = json!({ "parties": [{ "name": "Falcon India Pvt Ltd", "customer_id": india, "country": "IN",
                                        "related_party": true, "basis": "ownership" }] });
    let p = ceo.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    let party = p["related_parties"][0]["id"].as_str().unwrap().to_string();
    sell(&mut ceo, &base, &india, "2026-03-10", "100000").await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-06-30", "6300", "1010", "500000"))).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2027-03-15", "1010", "4000", "1000000"))).await;
    let ct26 = format!("{base}/filings/ct/2026-01-01");
    let values =
        json!({ "tp_values": { format!("{party}:services"): { "method": "cup", "market_income": "300000" } } });
    ceo.ok("PUT", &format!("{ct26}/classification"), Some(values)).await;
    let f = ceo.ok("GET", &ct26, None).await;
    assert_eq!(f["ct"]["losses"]["carried_forward"], "200000.00", "{}", f["ct"]);
    let f = ceo.ok("GET", &format!("{base}/filings/ct/2027-01-01"), None).await;
    assert_eq!(f["ct"]["losses"]["available"], "200000.00", "{}", f["ct"]["losses"]);
}

/// What a filed return carries in once a disclosure of an earlier one changed it passes through a period between that
/// was never approved, worked out again from its books: 2026 filed on 500,000 and corrected to a loss of 800,000;
/// 2027 (1,000,000, not approved) uses 750,000 of it; 2028, filed, now starts from the 50,000 left.
#[tokio::test]
async fn a_disclosure_reaches_a_filed_return_through_a_period_never_approved() {
    let Some(mut ceo) = owner("ct-vd-gap").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
    let (ct26, ct28) = (format!("{base}/filings/ct/2026-01-01"), format!("{base}/filings/ct/2028-01-01"));
    for (date, amount) in [("2026-03-15", "500000"), ("2027-03-15", "1000000"), ("2028-03-15", "1000000")] {
        ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, "1010", "4000", amount))).await;
    }
    for (ct, on) in [(&ct26, "2027-01-01"), (&ct28, "2029-01-02")] {
        approve(&mut ceo, ct).await;
        ceo.ok("POST", &format!("{ct}/mark-filed"), Some(json!({ "reference": format!("CT-{on}"), "filed_at": on })))
            .await;
    }
    let vd = disclose(&mut ceo, &base, &ct26, "-1300000", "2029-01-03").await;
    assert_eq!(vd["after"]["losses"]["carried_forward"], "800000.00");
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "-100000" }], "reason": "Costs left out",
                       "aware_on": "2029-01-04" });
    let vd = ceo.ok("POST", &format!("{ct28}/disclosures"), Some(body)).await;
    assert_eq!(vd["after"]["losses"]["available"], "50000.00", "{}", vd["after"]["losses"]);
}

/// A Qualifying Free Zone Person's earlier period worked out again pays its own 0% on Qualifying Income, not the normal
/// rates: its R&D Tax Credit of 108,000 is all carried into 2027 (CT Law Art. 18; CD 215/2025 Art. 3(2), 8).
#[tokio::test]
async fn an_earlier_qfzp_period_worked_out_again_keeps_its_rd_credit() {
    let Some(mut ceo) = owner("ct-replay-fz").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Labs FZCO", calendar).await;
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true, "qualifying_free_zone": true }))).await;
    let fz = customer(&mut ceo, &base, "Jafza Trading FZE").await;
    let rules = json!({ "rules": [{ "by": "customer", "key": fz, "class": "qualifying" }] });
    ceo.ok("PUT", &format!("{base}/ct-profile/qfzp-rules"), Some(rules)).await;
    let me = ceo.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-02-01" } });
    let pid = ceo.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    sell(&mut ceo, &base, &fz, "2026-03-15", "3500000").await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-06-30", "6300", "1010", "2950000"))).await;
    sell(&mut ceo, &base, &fz, "2027-03-15", "3500000").await;
    let ct26 = format!("{base}/filings/ct/2026-01-01");
    let late = fiscenvo::invoices::today().to_string().as_str() > "2027-09-30";
    let rd = json!({ "staff": "2", "qfzp_taxed": true, "accepted_late": late,
                     "projects": [{ "project_id": pid, "staff_costs": "400000", "consumables": "200000" }] });
    let f = ceo.ok("PUT", &ct26, Some(json!({ "adjustments": {}, "ct": { "rd": rd } }))).await;
    let r = &f["ct"];
    assert_eq!(
        (r["tax_due"].as_str(), r["rd"]["credit"].as_str(), r["rd"]["carried_forward"].as_str()),
        (Some("0.00"), Some("108000.00"), Some("108000.00")),
        "{r}"
    );
    let f = ceo.ok("GET", &format!("{base}/filings/ct/2027-01-01"), None).await;
    assert_eq!(f["ct"]["rd"]["brought_forward"], "108000.00", "{}", f["ct"]["rd"]);
}

/// A return whose ownership continuity failed passes nothing on (Art. 39), even when it had no losses then: 2027 said
/// more than 50% changed hands while nothing was carried in, and was filed; a disclosure then gives 2026 a loss of
/// 800,000, which does not reach 2028.
#[tokio::test]
async fn a_loss_restored_later_does_not_pass_a_return_whose_continuity_failed() {
    let Some(mut ceo) = owner("ct-vd-cont").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
    let (ct26, ct27, ct28) = (
        format!("{base}/filings/ct/2026-01-01"),
        format!("{base}/filings/ct/2027-01-01"),
        format!("{base}/filings/ct/2028-01-01"),
    );
    for (date, amount) in [("2026-03-15", "500000"), ("2027-03-15", "1000000"), ("2028-03-15", "1000000")] {
        ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, "1010", "4000", amount))).await;
    }
    approve(&mut ceo, &ct26).await;
    ceo.ok("POST", &format!("{ct26}/mark-filed"), Some(json!({ "reference": "CT-26", "filed_at": "2027-01-01" })))
        .await;
    ceo.ok("PUT", &ct27, Some(json!({ "adjustments": {}, "ct": { "loss_continuity": false } }))).await;
    approve(&mut ceo, &ct27).await;
    ceo.ok("POST", &format!("{ct27}/mark-filed"), Some(json!({ "reference": "CT-27", "filed_at": "2028-01-02" })))
        .await;
    let vd = disclose(&mut ceo, &base, &ct26, "-1300000", "2028-01-03").await;
    assert_eq!(vd["after"]["losses"]["carried_forward"], "800000.00");
    let f = ceo.ok("GET", &ct28, None).await;
    assert_eq!(f["ct"]["losses"]["available"], "0.00", "{}", f["ct"]["losses"]);
    assert!(!has_check(&f, "ct_filed_return_losses_changed"), "{}", f["checks"]);
}

/// The return as EmaraTax shows it (B117; docs/CORPORATE-TAX.md "The return as EmaraTax shows it"): sales, cost of
/// sales, salaries, client entertainment, a fine, interest both ways, a van sold at a gain and an exchange loss land on
/// their schedule lines, which add up to the accounting income; the statement of financial position balances; the tax
/// summary's lines 1-18 add up to 19 and 24 is the tax, each in whole dirhams; on the cash basis the profit or loss only;
/// a Qualifying Free Zone Person without audited statements is told; the files carry the schedule and stay sealed.
#[tokio::test]
async fn the_return_as_emaratax_shows_it() {
    let Some(mut ceo) = owner("ct-emaratax").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Wholesale LLC", calendar).await;
    let c = customer(&mut ceo, &base, "Oasis LLC").await;
    let l = format!("{base}/ledger");
    ceo.ok("POST", &format!("{l}/journals"), Some(journal("2025-12-31", "1010", "3000", "500000"))).await;
    sell(&mut ceo, &base, &c, "2026-03-15", "1000000").await;
    let cost = |date: &str, net: &str, category: &str, extra: Value| {
        let mut e = json!({ "date": date, "supplier_name": "Supplier", "supplier_country": "AE", "description": "Cost",
                            "category": category, "currency": "AED", "net_amount": net, "vat_amount": "0",
                            "treatment": "zero", "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        e
    };
    for (net, category, extra) in [
        ("400000", "cost_of_sales", json!({})),
        ("100000", "salaries", json!({})),
        ("10000", "entertainment", json!({})),
        ("2000", "other", json!({ "deductibility": "fine_penalty" })),
    ] {
        ceo.ok("POST", &format!("{base}/expenses"), Some(cost("2026-04-01", net, category, extra))).await;
    }
    for (date, debit, credit, amount) in [
        ("2026-06-30", "7150", "1010", "3000"),
        ("2026-07-31", "1010", "4150", "500"),
        ("2026-08-31", "7300", "1010", "700"),
    ] {
        ceo.ok("POST", &format!("{l}/journals"), Some(journal(date, debit, credit, amount))).await;
    }
    let van = ceo
        .ok(
            "POST",
            &format!("{l}/fixed-assets"),
            Some(json!({ "name": "Van", "acquired": "2026-01-01", "cost": "60000", "residual": "0", "useful_life_months": 60 })),
        )
        .await;
    let sale = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": c, "issue_date": "2026-06-30", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Van", "item_type": "G", "hs_code": "870421", "quantity": "1",
                                     "unit_code": "H87", "unit_price": "70000", "tax_category": "S", "asset_id": van["id"] }] })),
        )
        .await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", sale["id"].as_str().unwrap()), None).await;
    for (name, joined) in [("Khalid", "2020-01-05"), ("Lina", "2026-07-01")] {
        let person = json!({ "name": name, "nationality": "AE", "joining_date": joined, "designation": "Clerk" });
        ceo.ok("POST", &format!("{base}/people"), Some(person)).await;
    }

    let ct = format!("{base}/filings/ct/2026-01-01");
    let f = ceo.ok("GET", &ct, None).await;
    let s = &f["ct"]["accounting_schedule"];
    let line = |list: &Value, key: &str| -> (String, String) {
        let l = list.as_array().unwrap().iter().find(|l| l["key"] == key).unwrap_or_else(|| panic!("{key}: {list}"));
        (l["amount"].as_str().unwrap().to_string(), l["aed"].as_str().unwrap().to_string())
    };
    let pl = &s["profit_or_loss"];
    let gain =
        ceo.ok("GET", &format!("{l}/reports/profit-and-loss?from=2026-01-01&to=2026-12-31"), None).await["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["code"] == "4100")
            .map(|x| x["amount"].as_str().unwrap().parse::<f64>().unwrap())
            .unwrap();
    assert!(gain > 0.0, "the van sold above its carrying amount");
    for (key, want) in [
        ("operating_revenue", "1000000.00"),
        ("cost_of_revenue", "400000.00"),
        ("salaries", "100000.00"),
        ("client_entertainment", "10000.00"),
        ("fines", "2000.00"),
        ("interest_income", "500.00"),
        ("interest_expense", "3000.00"),
        ("net_interest", "-2500.00"),
        ("fx_losses", "700.00"),
        ("disposal_losses", "0"),
    ] {
        assert_eq!(line(pl, key).0.parse::<f64>().unwrap(), want.parse::<f64>().unwrap(), "{key}: {pl}");
    }
    assert_eq!(line(pl, "disposal_gains").0.parse::<f64>().unwrap(), gain, "the gain on its own line, not in revenue");
    assert_eq!(line(pl, "net_profit").0, f["ct"]["accounting_profit"].as_str().unwrap(), "the lines add up: {pl}");
    let fp = &s["financial_position"];
    assert_eq!(line(fp, "total_assets"), line(fp, "total_equity_and_liabilities"), "{fp}");
    assert_eq!(line(fp, "share_capital").0, "500000.00");
    assert_eq!(s["employees"], "1.5", "(361 + 184) / 365 days employed: Khalid from 5 January");
    let sum = f["ct"]["tax_summary"].as_array().unwrap().clone();
    assert_eq!(sum.len(), 26);
    let amount = |i: usize| sum[i]["amount"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    assert_eq!((0..18).map(amount).sum::<rust_decimal::Decimal>(), amount(18), "lines 1-18 add up to 19");
    assert_eq!(sum[18]["amount"], f["ct"]["income_before_losses"]);
    assert_eq!(
        (sum[23]["amount"].as_str(), sum[25]["amount"].as_str()),
        (f["ct"]["tax_due"].as_str(), f["ct"]["payable"].as_str())
    );
    assert_eq!(sum[23]["aed"].as_str().unwrap(), format!("{}", amount(23).round()), "whole dirhams");
    assert_eq!(amount(13).to_string(), "7000.00", "half of the entertainment and the fine are non-deductible");
    assert!(!has_check(&f, "ct_audit_required"), "a mainland company under AED 50m");

    // Files: the schedule in the CSV, the XLSX and the PDF, each sealed.
    for format in ["csv", "xlsx", "pdf"] {
        let file = download(&ceo, &format!("{ct}/export?format={format}")).await;
        if format == "csv" {
            let text = String::from_utf8_lossy(&file);
            assert!(
                text.contains("Tax summary 19: Taxable Income / (Tax Loss) before any Tax Loss adjustments"),
                "{text}"
            );
        }
        let data =
            format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(&file));
        let checked = ceo.ok("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": data }))).await;
        assert_eq!(
            (checked["format"].as_str(), checked["status"].as_str()),
            (Some(format), Some("unchanged")),
            "{format}"
        );
    }

    // On the cash basis the return carries the statement of profit or loss only.
    let cash = ceo.ok("PUT", &ct, Some(json!({ "ct": { "basis": "cash" }, "adjustments": {} }))).await;
    let s = &cash["ct"]["accounting_schedule"];
    assert!(
        s["financial_position"].is_null() && s["comprehensive_income"].is_null() && s["profit_or_loss"].is_array(),
        "{s}"
    );

    // A Qualifying Free Zone Person needs audited statements whatever its revenue (MD 84/2025): until the return says so.
    ceo.ok("PUT", &format!("{base}/ct-profile"), Some(json!({ "resident": true, "qualifying_free_zone": true }))).await;
    let f = ceo.ok("PUT", &ct, Some(json!({ "ct": { "basis": "accrual" }, "adjustments": {} }))).await;
    let check = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "ct_audit_required").cloned();
    assert_eq!(check.map(|c| c["refs"].clone()), Some(json!(["qualifying_free_zone_person"])));
    assert_eq!(f["ct"]["accounting_schedule"]["audit"]["required"], json!(["qualifying_free_zone_person"]));
    let f = ceo.ok("PUT", &ct, Some(json!({ "ct": { "basis": "accrual", "audited": true, "audit_opinion": "unmodified" }, "adjustments": {} }))).await;
    assert!(!has_check(&f, "ct_audit_required"));
}

/// A file as downloaded, its bytes.
async fn download(b: &Browser, path: &str) -> Vec<u8> {
    let res = tower::ServiceExt::oneshot(b.app.clone(), b.request("GET", path, "", true)).await.unwrap();
    assert_eq!(res.status(), 200, "{path}");
    axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec()
}

/// A company with a pre-approved R&D Project (Cabinet Decision 215/2025 Art. 3(1)(b)); returns its API base path and the
/// project.
async fn rd_company(b: &mut Browser, name: &str) -> (String, String) {
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(b, name, calendar).await;
    let me = b.ok("GET", &format!("{base}/projects"), None).await["members"][0]["id"].clone();
    let project = json!({ "name": "Solid-state cells", "billing": "non_billable", "members": [{ "user_id": me, "cost_rate": "500" }],
                          "rd": { "council_ref": "ERDC-2026-0042", "approved_on": "2026-02-01" } });
    let pid = b.ok("POST", &format!("{base}/projects"), Some(project)).await["id"].as_str().unwrap().to_string();
    (base, pid)
}

/// A return's answers claiming R&D Tax Credit on `consumables` of project `pid` with 2 R&D Staff, audited.
fn rd_claim(pid: &str, consumables: &str) -> Value {
    json!({ "adjustments": {}, "ct": { "audited": true,
            "rd": { "staff": "2", "projects": [{ "project_id": pid, "consumables": consumables }] } } })
}

/// Approves the return at `ct` and marks it filed on `on`.
async fn file(b: &mut Browser, ct: &str, on: &str) {
    approve(b, ct).await;
    b.ok("POST", &format!("{ct}/mark-filed"), Some(json!({ "reference": format!("CT-{on}"), "filed_at": on }))).await;
}

/// An error of a filed return whose R&D credit carried in a disclosure of an earlier return since reduced costs the tax
/// that credit no longer pays (Executive Regulation of the Tax Procedures Law, Art. 10(1)): 2026 (500,000, tax 11,250)
/// claims 90,000 and carries 78,750; 2027 (500,000) uses 11,250 of it; 2026 corrected by +750,000 uses 78,750 itself
/// and leaves 2027 exactly the 11,250 it used. 200,000 more in 2027 is 18,000 more tax no credit pays: above AED 10,000,
/// a voluntary disclosure, not the 2028 return.
#[tokio::test]
async fn an_error_of_a_return_a_disclosure_left_less_credit_costs_its_tax() {
    let Some(mut ceo) = owner("ct-err-rd").await else { return };
    let (base, pid) = rd_company(&mut ceo, "Falcon Labs LLC").await;
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    for y in [2026, 2027] {
        let sales = journal(&format!("{y}-03-15"), "1010", "4000", "500000");
        ceo.ok("POST", &format!("{base}/ledger/journals"), Some(sales)).await;
    }
    ceo.ok("PUT", &ct(2026), Some(rd_claim(&pid, "600000"))).await;
    file(&mut ceo, &ct(2026), "2027-01-01").await;
    let f = ceo.ok("GET", &ct(2027), None).await;
    assert_eq!((f["ct"]["rd"]["used"].as_str(), f["ct"]["payable"].as_str()), (Some("11250.00"), Some("0.00")));
    file(&mut ceo, &ct(2027), "2028-01-02").await;
    let vd = disclose(&mut ceo, &base, &ct(2026), "750000", "2028-01-03").await;
    assert_eq!(vd["after"]["rd"]["carried_forward"], "11250.00", "{}", vd["after"]["rd"]);
    assert_eq!(vd["rd_overused"], json!([]));
    let errors = json!({ "adjustments": {}, "ct": {}, "ct_errors": [{ "period": "2027-01-01", "increase": "200000",
                                                                      "description": "Sales left out" }] });
    let f = ceo.ok("PUT", &ct(2028), Some(errors)).await;
    let periods = &f["ct"]["prior_period_errors"]["periods"];
    assert_eq!(periods[0]["tax_impact"], "18000.00", "{periods}");
    assert!(has_check(&f, "ct_correction_needs_voluntary_disclosure"), "{}", f["checks"]);
}

/// R&D credit a later filed return used beyond what a disclosure leaves it counts what a period between uses that was
/// never approved, worked out from its books (CD 215/2025 Art. 6): 2026 (nil) claims 75,000; 2027 (875,000, tax 45,000,
/// not approved) uses 45,000; 2028 (1,375,000), filed, uses the 30,000 left. 2026 corrected by +675,000 uses 27,000 of
/// its credit itself: 48,000 is left, 3,000 after 2027, so 2028 used 27,000 more than it has.
#[tokio::test]
async fn rd_overuse_counts_a_period_never_approved_between() {
    let Some(mut ceo) = owner("ct-rd-gap").await else { return };
    let (base, pid) = rd_company(&mut ceo, "Falcon Labs LLC").await;
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    for (date, amount) in [("2027-03-15", "875000"), ("2028-03-15", "1375000")] {
        ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, "1010", "4000", amount))).await;
    }
    ceo.ok("PUT", &ct(2026), Some(rd_claim(&pid, "500000"))).await;
    file(&mut ceo, &ct(2026), "2027-01-01").await;
    let f = ceo.ok("GET", &ct(2028), None).await;
    let rd = &f["ct"]["rd"];
    assert_eq!((rd["brought_forward"].as_str(), rd["used"].as_str()), (Some("30000.00"), Some("30000.00")), "{rd}");
    file(&mut ceo, &ct(2028), "2029-01-02").await;
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "675000" }], "reason": "Sales left out",
                       "aware_on": "2029-01-03" });
    let vd = ceo.ok("POST", &format!("{}/disclosures", ct(2026)), Some(body)).await;
    assert_eq!(vd["after"]["rd"]["carried_forward"], "48000.00", "{}", vd["after"]["rd"]);
    assert_eq!(vd["rd_overused"], json!([{ "period_start": "2028-01-01", "amount": "27000.00" }]));
}

/// The shareholder register tests the R&D credits from every earlier period even when all of them were used (MD 24/2026
/// Art. 5(1)): 2026 (1,375,000, tax 90,000) uses all of its 90,000; 60% changes hands in June 2027, so 2027, filed with
/// no credit carried in, records that continuity fails from 2026; 2026 corrected by -600,000 then leaves 54,000, which
/// 2027's own disclosure does not use.
#[tokio::test]
async fn a_credit_restored_later_does_not_pass_a_period_whose_register_failed() {
    let Some(mut ceo) = owner("ct-rd-reg").await else { return };
    let (base, pid) = rd_company(&mut ceo, "Falcon Labs LLC").await;
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    for y in [2026, 2027] {
        let sales = journal(&format!("{y}-03-15"), "1010", "4000", "1375000");
        ceo.ok("POST", &format!("{base}/ledger/journals"), Some(sales)).await;
    }
    let holders = format!("{base}/registers/shareholders");
    let holder = |name: &str, percent: &str| json!({ "name": name, "kind": "natural", "percent": percent });
    ceo.ok("PUT", &holders, Some(json!({ "effective_on": "2026-01-01", "people": [holder("Aisha", "100")] }))).await;
    let changed = json!({ "effective_on": "2027-06-01", "people": [holder("Aisha", "40"), holder("Omar", "60")] });
    ceo.ok("PUT", &holders, Some(changed)).await;
    ceo.ok("PUT", &ct(2026), Some(rd_claim(&pid, "600000"))).await;
    file(&mut ceo, &ct(2026), "2027-01-01").await;
    let f = ceo.ok("GET", &ct(2027), None).await;
    assert_eq!(f["ct"]["ct_result"]["continuity_cut"], "2026-12-31", "{}", f["ct"]["ct_result"]);
    file(&mut ceo, &ct(2027), "2028-01-02").await;
    let vd = disclose(&mut ceo, &base, &ct(2026), "-600000", "2028-01-03").await;
    assert_eq!(vd["after"]["rd"]["carried_forward"], "54000.00", "{}", vd["after"]["rd"]);
    let body = json!({ "rows": [{ "box": "taxable_income", "amount": "0" }], "reason": "R&D credit restored",
                       "aware_on": "2028-01-04" });
    let vd = ceo.ok("POST", &format!("{}/disclosures", ct(2027)), Some(body)).await;
    assert_eq!(
        (vd["after"]["payable"].as_str(), vd["difference"].as_str()),
        (Some("90000.00"), Some("0.00")),
        "{}",
        vd["after"]["rd"]
    );
}

/// The shareholder register as of `on` at `base`: `(name, percent)` each.
async fn holders(b: &mut Browser, base: &str, on: &str, people: &[(&str, &str)]) {
    let people: Vec<Value> =
        people.iter().map(|(n, p)| json!({ "name": n, "kind": "natural", "percent": p })).collect();
    b.ok("PUT", &format!("{base}/registers/shareholders"), Some(json!({ "effective_on": on, "people": people }))).await;
}

/// Each R&D credit meets the ownership test from the start of the period it arose in to the end of the one using it
/// (MD 24/2026 Art. 5(1)(a)), a credit a disclosure gives back later too, whichever comes first: Aisha holds 100% in
/// January 2026, sells 30% to Omar in June 2026 and 30% to Lina in June 2028. 2026 (1,375,000, tax 90,000) uses all of
/// its 90,000; 2027 (nil) claims 75,000; 2028 (1,375,000) uses it: tested from 2027, 70% stayed with Aisha and Omar,
/// from 2026 only Aisha's 40%. 2026 corrected by -600,000 gives back 54,000 of its credit, before 2028 is filed or
/// after. It never reaches 2028: 2028 pays 15,000 and passes nothing on, its own disclosure of +500,000 (tax 135,000)
/// owes 60,000, and an error of 100,000 in 2028 costs 9,000 (above nothing: the 2029 return may correct it).
#[tokio::test]
async fn a_credit_given_back_later_is_tested_from_its_own_period() {
    for filed_first in [true, false] {
        let Some(mut ceo) = owner("ct-rd-origin").await else { return };
        let (base, pid) = rd_company(&mut ceo, "Falcon Labs LLC").await;
        let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
        for y in [2026, 2028] {
            let sales = journal(&format!("{y}-03-15"), "1010", "4000", "1375000");
            ceo.ok("POST", &format!("{base}/ledger/journals"), Some(sales)).await;
        }
        holders(&mut ceo, &base, "2026-01-01", &[("Aisha", "100")]).await;
        holders(&mut ceo, &base, "2026-06-01", &[("Aisha", "70"), ("Omar", "30")]).await;
        holders(&mut ceo, &base, "2028-06-01", &[("Aisha", "40"), ("Omar", "30"), ("Lina", "30")]).await;
        ceo.ok("PUT", &ct(2026), Some(rd_claim(&pid, "600000"))).await;
        file(&mut ceo, &ct(2026), "2027-01-01").await;
        ceo.ok("PUT", &ct(2027), Some(rd_claim(&pid, "500000"))).await;
        let f = ceo.ok("GET", &ct(2027), None).await;
        assert_eq!(f["ct"]["ct_result"]["continuity_cut"], Value::Null, "{}", f["ct"]["ct_result"]);
        file(&mut ceo, &ct(2027), "2028-01-02").await;
        if !filed_first {
            disclose(&mut ceo, &base, &ct(2026), "-600000", "2028-01-03").await;
        }
        let f = ceo.ok("GET", &ct(2028), None).await;
        let rd = &f["ct"]["rd"];
        let forfeited = if filed_first { "0" } else { "54000.00" };
        assert_eq!(
            (rd["used"].as_str(), rd["forfeited"].as_str(), f["ct"]["payable"].as_str()),
            (Some("75000.00"), Some(forfeited), Some("15000.00")),
            "{rd}"
        );
        file(&mut ceo, &ct(2028), "2029-01-04").await;
        if filed_first {
            let vd = disclose(&mut ceo, &base, &ct(2026), "-600000", "2029-01-05").await;
            assert_eq!(vd["after"]["rd"]["carried_forward"], "54000.00", "{}", vd["after"]["rd"]);
        }
        let f = ceo.ok("GET", &ct(2029), None).await;
        assert_eq!(f["ct"]["rd"]["brought_forward"], "0.00", "filed_first {filed_first}: {}", f["ct"]["rd"]);
        let body = json!({ "rows": [{ "box": "taxable_income", "amount": "500000" }], "reason": "Sales left out",
                           "aware_on": "2029-01-06" });
        let vd = ceo.ok("POST", &format!("{}/disclosures", ct(2028)), Some(body)).await;
        assert_eq!(vd["after"]["payable"], "60000.00", "filed_first {filed_first}: {}", vd["after"]["rd"]);
        let errors = json!({ "adjustments": {}, "ct": {}, "ct_errors": [{ "period": "2028-01-01", "increase": "100000",
                                                                          "description": "Sales left out" }] });
        let f = ceo.ok("PUT", &ct(2029), Some(errors)).await;
        let periods = &f["ct"]["prior_period_errors"]["periods"];
        assert_eq!(periods[0]["tax_impact"], "9000.00", "filed_first {filed_first}: {periods}");
        let f = ceo.ok("GET", &ct(2028), None).await;
        assert_eq!(f["ct"]["ct_result"]["continuity_cut"], "2026-12-31", "{}", f["ct"]["ct_result"]);
    }
}

/// A loss meets the ownership test from the start of the period it arose in (Art. 39(1)(a)), one a disclosure gives
/// back later too: Aisha sells 30% in June 2025 and 30% more in June 2027. 2025 (500,000) and 2026 (a loss of 200,000)
/// are filed; 2027 (1,000,000) uses the 2026 loss: tested from 2026, 70% stayed; from 2025, 40%. 2025 corrected by
/// -1,300,000 is a loss of 800,000, before 2027 is filed or after: it is lost in 2027, which keeps what it used, and
/// 2028 gets nothing.
#[tokio::test]
async fn a_loss_given_back_later_is_tested_from_its_own_period() {
    for filed_first in [true, false] {
        let Some(mut ceo) = owner("ct-loss-origin").await else { return };
        let calendar =
            json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
        let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
        let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
        for (date, debit, credit, amount) in [
            ("2025-03-15", "1010", "4000", "500000"),
            ("2026-03-15", "6300", "1010", "200000"),
            ("2027-03-15", "1010", "4000", "1000000"),
            ("2028-03-15", "1010", "4000", "1000000"),
        ] {
            ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, debit, credit, amount))).await;
        }
        holders(&mut ceo, &base, "2025-01-01", &[("Aisha", "100")]).await;
        holders(&mut ceo, &base, "2025-06-01", &[("Aisha", "70"), ("Omar", "30")]).await;
        holders(&mut ceo, &base, "2027-06-01", &[("Aisha", "40"), ("Omar", "30"), ("Lina", "30")]).await;
        for (y, on) in [(2025, "2026-01-01"), (2026, "2027-01-02")] {
            approve(&mut ceo, &ct(y)).await;
            let filed = json!({ "reference": format!("CT-{y}"), "filed_at": on });
            ceo.ok("POST", &format!("{}/mark-filed", ct(y)), Some(filed)).await;
        }
        if !filed_first {
            disclose(&mut ceo, &base, &ct(2025), "-1300000", "2027-01-03").await;
        }
        let f = ceo.ok("GET", &ct(2027), None).await;
        let c = &f["ct"];
        let forfeited = if filed_first { "0.00" } else { "800000.00" };
        assert_eq!(
            (c["losses"]["used"].as_str(), c["losses"]["forfeited"].as_str()),
            (Some("200000.00"), Some(forfeited)),
            "{}",
            c["losses"]
        );
        approve(&mut ceo, &ct(2027)).await;
        ceo.ok(
            "POST",
            &format!("{}/mark-filed", ct(2027)),
            Some(json!({ "reference": "CT-27", "filed_at": "2028-01-04" })),
        )
        .await;
        if filed_first {
            let vd = disclose(&mut ceo, &base, &ct(2025), "-1300000", "2028-01-05").await;
            assert_eq!(vd["after"]["losses"]["carried_forward"], "800000.00");
        }
        let f = ceo.ok("GET", &ct(2028), None).await;
        assert_eq!(f["ct"]["losses"]["available"], "0.00", "filed_first {filed_first}: {}", f["ct"]["losses"]);
        assert!(!has_check(&f, "ct_filed_return_losses_changed"), "{}", f["checks"]);
        let f = ceo.ok("GET", &ct(2027), None).await;
        assert_eq!(f["ct"]["ct_result"]["continuity_cut"], "2025-12-31", "{}", f["ct"]["ct_result"]);
    }
}

/// Adding a passport number to an unchanged shareholder is no change of ownership (Art. 39(1)(a)): Ahmed Ali holds 100%
/// throughout, entered in 2025 without an ID and saved again in March 2026 with one, so the 2025 loss of 300,000 is used
/// in 2026 (1,000,000): payable (1,000,000 - 300,000 - 375,000) × 9% = 29,250.
#[tokio::test]
async fn an_id_number_added_to_a_holder_keeps_the_loss() {
    let Some(mut ceo) = owner("ct-loss-id").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    for (date, debit, credit, amount) in
        [("2025-03-15", "6300", "1010", "300000"), ("2026-03-15", "1010", "4000", "1000000")]
    {
        ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, debit, credit, amount))).await;
    }
    let holders = format!("{base}/registers/shareholders");
    let ahmed = json!({ "name": "Ahmed Ali", "kind": "natural", "percent": "100" });
    ceo.ok("PUT", &holders, Some(json!({ "effective_on": "2025-01-01", "people": [ahmed] }))).await;
    let numbered = json!({ "name": "Ahmed  ALI", "kind": "natural", "percent": "100", "id_number": "N1234567" });
    ceo.ok("PUT", &holders, Some(json!({ "effective_on": "2026-03-01", "people": [numbered] }))).await;
    file(&mut ceo, &ct(2025), "2026-01-01").await;
    let f = ceo.ok("GET", &ct(2026), None).await;
    assert_eq!(f["ct"]["ct_result"]["continuity_cut"], Value::Null, "{}", f["ct"]["ct_result"]);
    assert_eq!(
        (f["ct"]["losses"]["used"].as_str(), f["ct"]["payable"].as_str()),
        (Some("300000.00"), Some("29250.00")),
        "{}",
        f["ct"]["losses"]
    );
}

/// A holder's ID typed wrong and corrected on the same day is one correction, not another holder: Amal holds 100%
/// throughout, entered in 2025 without an ID, so the 2025 loss of 100,000 is used in 2026 (1,000,000): payable
/// (1,000,000 - 100,000 - 375,000) × 9% = 47,250.
#[tokio::test]
async fn an_id_number_corrected_on_its_own_day_keeps_the_loss() {
    let Some(mut ceo) = owner("ct-loss-corr").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    let base = company(&mut ceo, "Falcon Trading LLC", calendar).await;
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    for (date, debit, credit, amount) in
        [("2025-03-15", "6300", "1010", "100000"), ("2026-03-15", "1010", "4000", "1000000")]
    {
        ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, debit, credit, amount))).await;
    }
    let holders = format!("{base}/registers/shareholders");
    for (day, id) in [("2025-01-01", Value::Null), ("2026-01-01", json!("A123")), ("2026-01-01", json!("B123"))] {
        let amal = json!({ "name": "Amal", "kind": "natural", "percent": "100", "id_number": id });
        ceo.ok("PUT", &holders, Some(json!({ "effective_on": day, "people": [amal] }))).await;
    }
    file(&mut ceo, &ct(2025), "2026-01-01").await;
    let f = ceo.ok("GET", &ct(2026), None).await;
    assert_eq!(
        (f["ct"]["losses"]["used"].as_str(), f["ct"]["payable"].as_str()),
        (Some("100000.00"), Some("47250.00")),
        "{}",
        f["ct"]
    );
}

/// A prior-period error is charged only the R&D shortfall it adds to later filed returns (Executive Regulation of the
/// Tax Procedures Law, Art. 10(1)): 2026 (nil) claims 75,000; 2027 (nil) is filed; 2028 (875,000, tax 45,000) uses 45,000
/// and is filed. 2026 corrected by +875,000 uses 45,000 itself: 2028 is already 15,000 short, that disclosure's matter.
/// An error of 10,000 in 2027 (in the 0% band) costs nothing and the 2029 return corrects it; one of 500,000 (tax 11,250)
/// uses 11,250 of the 30,000 left, which 2028 then lacks too: 11,250, a voluntary disclosure.
#[tokio::test]
async fn an_error_is_charged_only_the_rd_shortfall_it_adds() {
    let Some(mut ceo) = owner("ct-err-short").await else { return };
    let (base, pid) = rd_company(&mut ceo, "Falcon Labs LLC").await;
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2028-03-15", "1010", "4000", "875000"))).await;
    ceo.ok("PUT", &ct(2026), Some(rd_claim(&pid, "500000"))).await;
    file(&mut ceo, &ct(2026), "2027-01-01").await;
    file(&mut ceo, &ct(2027), "2028-01-02").await;
    let f = ceo.ok("GET", &ct(2028), None).await;
    assert_eq!(f["ct"]["rd"]["used"], "45000.00", "{}", f["ct"]["rd"]);
    file(&mut ceo, &ct(2028), "2029-01-03").await;
    let vd = disclose(&mut ceo, &base, &ct(2026), "875000", "2029-01-04").await;
    assert_eq!(vd["rd_overused"], json!([{ "period_start": "2028-01-01", "amount": "15000.00" }]));
    for (increase, impact, disclosure) in [("10000", "0.00", false), ("500000", "11250.00", true)] {
        let errors = json!({ "adjustments": {}, "ct": {}, "ct_errors": [{ "period": "2027-01-01", "increase": increase,
                                                                          "description": "Sales left out" }] });
        let f = ceo.ok("PUT", &ct(2029), Some(errors)).await;
        let periods = &f["ct"]["prior_period_errors"]["periods"];
        assert_eq!(periods[0]["tax_impact"], impact, "{increase}: {periods}");
        assert_eq!(
            has_check(&f, "ct_correction_needs_voluntary_disclosure"),
            disclosure,
            "{increase}: {}",
            f["checks"]
        );
    }
}

#[tokio::test]
async fn disclosure_does_not_tax_unallocated_free_zone_income() {
    let Some(mut b) = owner("fz-vd").await else { return };
    let (base, fz, _) = free_zone(&mut b).await;
    sell(&mut b, &base, &fz, "2025-03-01", "1000000").await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    file(&mut b, &ct, "2026-03-01").await;
    let body = json!({"rows":[{"box":"taxable_income","amount":"200000"}],
        "reason":"Qualifying income omitted","aware_on":"2026-04-01"});
    let (status, error) = b.call("POST", &format!("{ct}/disclosures"), Some(body)).await;
    assert_eq!((status.as_u16(), error["error"].as_str()), (409, Some("qfzp_disclosure")));
    assert_eq!(b.ok("GET", &ct, None).await["ct"]["tax_due"], "0.00");
}

#[tokio::test]
async fn disclosure_recalculates_interest_and_carries_only_the_balance() {
    let Some(mut b) = owner("ct-interest-vd").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01", "ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let journals = format!("{base}/ledger/journals");
    b.ok("POST", &journals, Some(journal("2025-03-15", "1010", "4000", "30000000"))).await;
    b.ok("POST", &journals, Some(journal("2025-06-30", "7150", "1010", "20000000"))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    file(&mut b, &ct, "2026-03-01").await;
    let vd = disclose(&mut b, &base, &ct, "20000000", "2026-04-01").await;
    assert_eq!(vd["before"]["interest_cap"]["disallowed"], "8000000.00");
    assert_eq!(vd["after"]["interest_cap"]["disallowed"], "5000000.00");
    assert_eq!(vd["after"]["income_before_losses"], "35000000.00");
    assert_eq!(vd["difference"], "1530000.00");
    assert_eq!(b.ok("GET", &ct, None).await["ct"]["interest_cap"]["disallowed"], "8000000.00");
    b.ok("POST", &journals, Some(journal("2026-03-15", "1010", "4000", "10000000"))).await;
    let next = b.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    assert_eq!(next["ct"]["interest_cap"]["brought_forward_used"], "5000000.00");
    assert_eq!(next["ct"]["tax_due"], "416250.00");
}

#[tokio::test]
async fn disclosure_retests_relief_on_corrected_revenue() {
    let Some(mut b) = owner("ct-revenue-vd").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01", "ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let journals = format!("{base}/ledger/journals");
    b.ok("POST", &journals, Some(journal("2025-03-15", "1010", "4000", "2900000"))).await;
    b.ok("POST", &journals, Some(journal("2026-03-15", "1010", "4000", "1000000"))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    let next = format!("{base}/filings/ct/2026-01-01");
    let elect = json!({"sbr_elected":true});
    assert_eq!(b.ok("PUT", &ct, Some(elect.clone())).await["ct"]["sbr_elected"], true);
    file(&mut b, &ct, "2026-03-01").await;
    assert_eq!(b.ok("PUT", &next, Some(elect)).await["ct"]["sbr_elected"], true);
    for (revenue, impact, blocked) in
        [("100000", "0.00", false), ("100000.01", "245250.00", true), ("200000", "245250.00", true)]
    {
        let f = b
            .ok(
                "PUT",
                &next,
                Some(json!({"ct_errors":[{"period":"2025-01-01","increase":"200000",
            "revenue":revenue,"description":"Sales and costs corrected"}]})),
            )
            .await;
        assert_eq!(f["ct"]["prior_period_errors"]["periods"][0]["tax_impact"], impact);
        assert_eq!(has_check(&f, "ct_correction_needs_voluntary_disclosure"), blocked);
        assert_eq!(f["ct"]["sbr_eligible"], !blocked);
        // The relief keeps 2025's Taxable Income nil (Art. 21(1)); without it all 3,100,000 is taxable.
        assert_eq!(f["ct"]["prior_period_errors"]["total"], if blocked { "3100000.00" } else { "0.00" });
    }
    let missing = b
        .ok("PUT", &next, Some(json!({"ct_errors":[{"period":"2025-01-01","increase":"200000","description":"Sale"}]})))
        .await;
    assert!(has_check(&missing, "ct_error_revenue_required"));
    assert!(missing["ct"]["prior_period_errors"]["periods"][0]["tax_impact"].is_null());
    b.ok("PUT", &next, Some(json!({"ct_errors":[],"sbr_elected":true}))).await;
    let body = json!({"rows":[{"box":"taxable_income","amount":"200000"},{"box":"revenue","amount":"200000"}],
        "reason":"Sales omitted","aware_on":"2026-04-01"});
    let vd = b.ok("POST", &format!("{ct}/disclosures"), Some(body)).await;
    let path = format!("{base}/disclosures/{}", vd["id"].as_str().unwrap());
    b.ok("POST", &format!("{path}/approve"), None).await;
    let vd =
        b.ok("POST", &format!("{path}/submit"), Some(json!({"reference":"VD-25","submitted_on":"2026-04-01"}))).await;
    assert_eq!(vd["after"]["revenue"], "3100000.00");
    assert_eq!(vd["after"]["tax_due"], "245250.00");
    assert_eq!(b.ok("GET", &ct, None).await["ct"]["tax_due"], "0.00");
    let f = b.ok("GET", &next, None).await;
    assert_eq!(f["ct"]["sbr_blockers"], json!(["earlier_period_above_limit"]));
    assert_eq!(f["ct"]["tax_due"], "56250.00");
}

#[tokio::test]
async fn new_return_cannot_claim_credit_without_foreign_net_income() {
    let Some(mut b) = owner("ct-ftc").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01", "ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2025-03-15", "1010", "4000", "575000"))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    let (status, error) = b.call("PUT", &ct, Some(json!({"adjustments":{"foreign_tax_credit":"20000"}}))).await;
    assert_eq!((status.as_u16(), error["fields"]["adjustments.foreign_tax_credit"].as_str()), (422, Some("invalid")));
    assert_eq!(b.ok("GET", &ct, None).await["ct"]["payable"], "18000.00");
}

#[tokio::test]
async fn partial_months_do_not_make_a_whole_tax_year() {
    let Some(mut b) = owner("ct-partial").await else { return };
    let calendar = |start: &str| {
        json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01",
        "ct_year_end_month":12, "ct_first_period_start":start,"ct_first_period_end":"2025-12-31"})
    };
    let base = company(&mut b, "Falcon Holdings LLC", calendar("2025-01-31")).await;
    let journals = format!("{base}/ledger/journals");
    b.ok("POST", &journals, Some(journal("2025-03-15", "1010", "4000", "13500000"))).await;
    b.ok("POST", &journals, Some(journal("2025-06-30", "7150", "1010", "11500000"))).await;
    let f = b.ok("GET", &format!("{base}/filings/ct/2025-01-31"), None).await;
    assert_eq!(f["ct"]["interest_cap"]["limit"], "11013698.63");
    assert_eq!(f["ct"]["tax_due"], "190017.12");
    let settings = format!("{base}/tax-settings");
    for start in ["2025-07-02", "2025-07-31"] {
        let (status, error) = b.call("PUT", &settings, Some(calendar(start))).await;
        assert_eq!(
            (status.as_u16(), error["fields"]["ct_first_period_end"].as_str()),
            (422, Some("first_period_length"))
        );
    }
    b.ok("PUT", &settings, Some(calendar("2025-07-01"))).await;
}

#[tokio::test]
async fn changing_year_end_keeps_the_filed_year_and_requires_a_transition() {
    let Some(mut b) = owner("ct-year-end").await else { return };
    let mut calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01", "ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar.clone()).await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2025-12-15", "1010", "4000", "1000000"))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    file(&mut b, &ct, "2026-03-01").await;
    let settings = format!("{base}/tax-settings");
    calendar["ct_year_end_month"] = json!(6);
    let (status, _) = b.call("PUT", &settings, Some(calendar.clone())).await;
    assert_eq!(status.as_u16(), 422);
    calendar["ct_transition_period_start"] = json!("2026-01-01");
    calendar["ct_transition_period_end"] = json!("2026-06-30");
    b.ok("PUT", &settings, Some(calendar.clone())).await;
    let f = b.ok("GET", &ct, None).await;
    assert_eq!(f["period_end"], "2025-12-31");
    assert_eq!(f["ct"]["tax_due"], "56250.00");
    assert_eq!(b.call("GET", &format!("{base}/filings/ct/2025-07-01"), None).await.0.as_u16(), 404);
    let f = b.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await;
    assert_eq!(f["period_end"], "2026-06-30");
    assert_eq!(f["ct"]["tax_due"], "0.00");
    assert_eq!(f["ct"]["first_period"], false);
    assert_eq!(b.ok("GET", &format!("{base}/filings/ct/2026-07-01"), None).await["period_end"], "2027-06-30");
    let empty = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01", "ct_year_end_month":12});
    let copy = company(&mut b, "Restored Falcon LLC", empty).await;
    common::backup_into(&mut b, &base, &copy, PW).await;
    let restored = b.ok("GET", &format!("{copy}/tax-settings"), None).await;
    assert_eq!(restored["ct_transitions"], json!([{"start":"2026-01-01","end":"2026-06-30"}]));
    let saved = b.ok("GET", &format!("{copy}/filings/ct/2025-01-01"), None).await;
    assert_eq!(saved["ct"]["tax_due"], "56250.00");
    assert_eq!(b.ok("GET", &format!("{copy}/filings/ct/2026-01-01"), None).await["period_end"], "2026-06-30");
}

#[tokio::test]
async fn a_displaced_filing_allows_reinstating_its_calendar() {
    let Some(mut b) = owner("ct-restore-year").await else { return };
    let mut calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01", "ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar.clone()).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    file(&mut b, &ct, "2026-03-01").await;
    // A previous installation overwrote the financial year without a transition.
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sqlx::query("UPDATE companies SET ct_year_end_month=6 WHERE id=$1")
        .bind(base.rsplit('/').next().unwrap().parse::<uuid::Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    let settings = format!("{base}/tax-settings");
    assert_eq!(b.ok("GET", &ct, None).await["period_end"], "2025-12-31");
    assert_eq!(b.call("GET", &format!("{base}/filings/ct/2025-07-01"), None).await.0.as_u16(), 404);
    calendar["ct_year_end_month"] = json!(9);
    assert_eq!(b.call("PUT", &settings, Some(calendar.clone())).await.0.as_u16(), 422);
    calendar["ct_year_end_month"] = json!(12);
    b.ok("PUT", &settings, Some(calendar.clone())).await;
    calendar["ct_year_end_month"] = json!(6);
    calendar["ct_transition_period_start"] = json!("2026-01-01");
    calendar["ct_transition_period_end"] = json!("2026-06-30");
    b.ok("PUT", &settings, Some(calendar)).await;
    assert_eq!(b.ok("GET", &ct, None).await["period_end"], "2025-12-31");
    assert_eq!(b.ok("GET", &format!("{base}/filings/ct/2026-01-01"), None).await["period_end"], "2026-06-30");
}

#[tokio::test]
async fn no_corporate_return_before_the_first_short_period() {
    let Some(mut b) = owner("ct-short").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2026-01-01", "ct_year_end_month":12,
        "ct_first_period_start":"2026-07-01","ct_first_period_end":"2026-12-31"});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let forms = format!("{base}/filings");
    for start in ["2025-01-01", "2026-01-01"] {
        let path = format!("{forms}/ct/{start}");
        assert_eq!(b.call("GET", &path, None).await.0.as_u16(), 404);
        assert_eq!(b.call("PUT", &path, Some(json!({}))).await.0.as_u16(), 404);
    }
    assert_eq!(b.ok("GET", &format!("{forms}/ct/2026-07-01"), None).await["period_end"], "2026-12-31");
    let all = b.ok("GET", &forms, None).await;
    assert!(all["ct"].as_array().unwrap().iter().all(|p| p["period_start"].as_str().unwrap() >= "2026-07-01"));
}

#[tokio::test]
async fn natural_person_uses_calendar_years_from_2024() {
    let Some(mut b) = owner("ct-natural").await else { return };
    let mut calendar = json!({"vat_period_months":3, "vat_first_period_start":"2024-01-01", "ct_year_end_month":12});
    let base = company(&mut b, "Falcon Trading", calendar.clone()).await;
    let profile = format!("{base}/ct-profile");
    let natural = json!({"entity":"natural_person","resident":true});
    b.ok("PUT", &profile, Some(natural.clone())).await;
    let settings = format!("{base}/tax-settings");
    let mut bad = calendar.clone();
    bad["ct_first_period_start"] = json!("2023-07-01");
    bad["ct_first_period_end"] = json!("2024-12-31");
    assert_eq!(b.call("PUT", &settings, Some(bad)).await.0.as_u16(), 422);
    assert_eq!(b.call("GET", &format!("{base}/filings/ct/2023-01-01"), None).await.0.as_u16(), 404);
    let journals = format!("{base}/ledger/journals");
    b.ok("POST", &journals, Some(journal("2023-11-15", "1010", "4000", "400000"))).await;
    b.ok("POST", &journals, Some(journal("2024-03-15", "1010", "4000", "600000"))).await;
    let f = b.ok("PUT", &format!("{base}/filings/ct/2024-01-01"), Some(json!({"ct":{"turnover":"1200000"}}))).await;
    assert_eq!(f["ct"]["tax_due"], "20250.00");
    calendar["ct_year_end_month"] = json!(6);
    assert_eq!(b.call("PUT", &settings, Some(calendar.clone())).await.0.as_u16(), 422);
    let other = company(&mut b, "Falcon Services", calendar).await;
    assert_eq!(b.call("PUT", &format!("{other}/ct-profile"), Some(natural)).await.0.as_u16(), 422);
}

#[tokio::test]
async fn migrated_loss_enters_only_after_its_origin_period() {
    let Some(mut b) = owner("ct-origin").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2024-01-01", "ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    for day in ["2022-12-31", "2023-11-29"] {
        let (status, error) = b
            .call(
                "PUT",
                &format!("{base}/ct-profile"),
                Some(json!({"resident":true,"opening_losses":[{"origin_end":day,"amount":"800000"}]})),
            )
            .await;
        assert_eq!(status.as_u16(), 422);
        assert_eq!(error["fields"]["opening_losses.0.origin_end"], "out_of_range");
    }
    b.ok(
        "PUT",
        &format!("{base}/ct-profile"),
        Some(json!({"resident":true,
        "opening_losses":[{"origin_end":"2025-12-31","amount":"600000"}]})),
    )
    .await;
    for year in 2024..=2027 {
        b.ok(
            "POST",
            &format!("{base}/ledger/journals"),
            Some(journal(&format!("{year}-03-15"), "1010", "4000", "1000000")),
        )
        .await;
        let ct = format!("{base}/filings/ct/{year}-01-01");
        let f = b.ok("GET", &ct, None).await;
        assert_eq!(f["ct"]["losses"]["available"], if year == 2026 { "600000.00" } else { "0.00" });
        assert_eq!(f["ct"]["tax_due"], if year == 2026 { "2250.00" } else { "56250.00" });
        if year == 2024 {
            approve(&mut b, &ct).await;
        }
    }
}

#[tokio::test]
async fn register_distinguishes_namesakes_and_follows_identity_changes() {
    let Some(mut b) = owner("ct-holder-id").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let holders = format!("{base}/registers/shareholders");
    let person = |name: &str, id: &str, pct: &str| json!({"name":name,"id_number":id,"kind":"natural","percent":pct});
    let holding = |date: &str, name: &str, id: &str| json!({"effective_on":date,"people":[person(name,id,"100")]});
    b.ok("PUT", &holders, Some(holding("2025-01-01", "Zain", "P1"))).await;
    b.ok("PUT", &holders, Some(holding("2025-07-01", "Zain Ahmad", "P1"))).await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2025-04-01", "6300", "1010", "600000"))).await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-04-01", "1010", "4000", "1000000"))).await;
    let ct = format!("{base}/filings/ct/2026-01-01");
    assert_eq!(b.ok("GET", &ct, None).await["ct"]["tax_due"], "2250.00");
    b.ok("PUT", &holders, Some(holding("2026-03-01", "Zain Ahmad", "P2"))).await;
    assert_eq!(b.ok("GET", &ct, None).await["ct"]["tax_due"], "56250.00");
    let shares = json!({"effective_on":"2026-06-01","people":[person("Zain","P1","15"),person("Zain","P2","15"),person("Nora","P3","70")]});
    let saved = b.ok("PUT", &holders, Some(shares)).await;
    assert_eq!(saved["beneficial"].as_array().unwrap().len(), 1);
    // Two names under one number: who issued it says whether they are one person.
    let mut same = json!({"effective_on":"2026-09-01","people":[person("Zain","P1","15"),person("Zain Ahmad","P1","15"),person("Nora","P3","70")]});
    let (status, err) = b.call("PUT", &holders, Some(same.clone())).await;
    assert_eq!(status.as_u16(), 422);
    assert_eq!(err["fields"], json!({ "people.0.id_country": "required", "people.1.id_country": "required" }));
    same["people"][0]["id_country"] = json!("India");
    same["people"][1]["id_country"] = json!("Pakistan");
    let saved = b.ok("PUT", &holders, Some(same.clone())).await;
    assert_eq!(saved["beneficial"].as_array().unwrap().len(), 1, "two people of 15% each");
    same["people"][1]["id_country"] = json!("IN");
    let saved = b.ok("PUT", &holders, Some(same)).await;
    assert_eq!(saved["beneficial"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn cost_below_profit_before_tax_is_not_added_back() {
    let Some(mut b) = owner("ct-pbt").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2025-04-01", "1010", "4000", "1000000"))).await;
    let cost = |account: &str| {
        json!({"date":"2025-05-01","supplier_name":"Authority","supplier_country":"AE",
        "description":"Corporate tax","category":"other","currency":"AED","net_amount":"100000","vat_amount":"0",
        "treatment":"zero","recoverable_percent":"100","account":account,"deductibility":"corporate_tax"})
    };
    for (account, pbt, add_back) in [("8000", "1000000.00", "0.00"), ("6300", "900000.00", "100000.00")] {
        b.ok("POST", &format!("{base}/expenses"), Some(cost(account))).await;
        let f = b.ok("GET", &format!("{base}/filings/ct/2025-01-01"), None).await;
        assert_eq!(f["ct"]["accounting_profit"], pbt);
        assert_eq!(f["ct"]["add_backs"]["corporate_tax"], add_back);
        assert_eq!(f["ct"]["tax_due"], "56250.00");
    }
}

#[tokio::test]
async fn exemption_includes_dividends_booked_as_revenue() {
    let Some(mut b) = owner("ct-dividend").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    b.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({"code":"4010","name":"Local dividends","type":"income"})),
    )
    .await;
    let journals = format!("{base}/ledger/journals");
    b.ok("POST", &journals, Some(journal("2025-04-01", "1010", "4000", "900000"))).await;
    b.ok("POST", &journals, Some(journal("2025-04-02", "1010", "4010", "100000"))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    let exemption = |n: &str| json!({"adjustments":{"exempt_income":n}});
    let f = b.ok("PUT", &ct, Some(exemption("100000"))).await;
    assert_eq!(f["ct"]["exempt_income"], "100000.00");
    assert_eq!(f["ct"]["tax_due"], "47250.00");
    let f = b.ok("PUT", &ct, Some(exemption("1000000.01"))).await;
    assert_eq!(f["ct"]["exempt_income"], "1000000.00");
    let register = b
        .ok(
            "PUT",
            &format!("{base}/ct-profile/participations"),
            Some(json!({"participations":[
                {"name":"Local LLC","country":"AE","percent":"1","acquired_on":"2025-01-01"}
            ]})),
        )
        .await;
    let f = b.ok("PUT",&ct,Some(json!({"adjustments":{"exempt_income":"0"},"ct":{"participation_income":[
        {"participation":register["participations"][0]["id"],"kind":"dividend","date":"2025-04-02","amount":"100000"}
    ]}}))).await;
    assert_eq!(f["ct"]["tax_summary"][7]["amount"], "-100000.00");
    assert_eq!(
        f["ct"]["tax_summary"][8]["amount"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap(),
        rust_decimal::Decimal::ZERO
    );
    assert_eq!(f["ct"]["tax_due"], "47250.00");
    assert_eq!(f["ct"]["participations"]["exempt"], "0.00");
    // In the next year a reversal debits the dividend account.
    b.ok("POST", &journals, Some(journal("2026-03-01", "1010", "4000", "1050000"))).await;
    b.ok("POST", &journals, Some(journal("2026-04-02", "4010", "1010", "50000"))).await;
    let f = b.ok("PUT",&format!("{base}/filings/ct/2026-01-01"),Some(json!({"ct":{"participation_income":[
        {"participation":register["participations"][0]["id"],"kind":"dividend","date":"2026-04-02","amount":"-50000"}
    ]}}))).await;
    let r = &f["ct"];
    assert_eq!(r["accounting_profit"], "1000000.00");
    assert_eq!(r["tax_summary"][7]["amount"], "50000.00");
    assert_eq!(r["participations"]["exempt"], "0.00");
    assert_eq!(r["taxable_income"], "1050000.00");
    assert_eq!(r["tax_due"], "60750.00");
}

#[tokio::test]
async fn participation_cost_and_asset_tests_follow_period_start() {
    let Some(mut b) = owner("ct-part-cost").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2024-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let register = format!("{base}/ct-profile/participations");
    let holding = |name: &str, cost: &str, related: bool, assets: bool| {
        json!({"name":name,"country":"GB","percent":"2",
        "acquired_on":"2022-01-01","acquisition_cost":cost,"tax_rate":"20","rights_5":false,
        "asset_test":assets,"related_party":related})
    };
    let p = b
        .ok(
            "PUT",
            &register,
            Some(json!({"participations":[
        holding("A","4000000",true,true),holding("B","5000000",false,false),holding("C","5000000",true,false),
        holding("D","3999999.99",false,true)]})),
        )
        .await;
    for (year, reasons) in [
        (2024, ["rights_below_5", "rights_below_5", "rights_below_5", "ownership_below_5"]),
        (2025, ["art_23", "art_23", "asset_test", "ownership_below_5"]),
    ] {
        let date = format!("{year}-01-01");
        let dividends: Vec<_> = p["participations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|holding| {
                json!({
            "participation":holding["id"],"date":date,"kind":"dividend","amount":"100000"})
            })
            .collect();
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(&date, "1010", "4100", "1000000"))).await;
        let f = b
            .ok("PUT", &format!("{base}/filings/ct/{date}"), Some(json!({"ct":{"participation_income":dividends}})))
            .await;
        let lines = f["ct"]["participations"]["lines"].as_array().unwrap();
        assert_eq!(lines.iter().map(|l| l["reason"].as_str().unwrap()).collect::<Vec<_>>(), reasons);
        assert_eq!(f["ct"]["tax_due"], if year == 2024 { "56250.00" } else { "38250.00" });
    }
}

#[tokio::test]
async fn participation_income_must_be_in_the_period_and_held() {
    let Some(mut b) = owner("ct-part-date").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let register = format!("{base}/ct-profile/participations");
    let p = b
        .ok(
            "PUT",
            &register,
            Some(json!({"participations":[{"name":"Gulf","country":"AE","percent":"1",
        "acquired_on":"2025-01-02","disposed_on":"2026-12-30"}]})),
        )
        .await;
    let income = |date: &str| {
        json!({"ct":{"participation_income":[{"participation":p["participations"][0]["id"],
        "date":date,"kind":"dividend","amount":"100000"}]}})
    };
    let first = format!("{base}/filings/ct/2025-01-01");
    let next = format!("{base}/filings/ct/2026-01-01");
    b.ok("PUT", &first, Some(income("2025-01-02"))).await;
    b.ok("PUT", &next, Some(income("2026-12-30"))).await;
    for (path, date) in [(&next, "2025-12-31"), (&first, "2026-01-01"), (&first, "2025-01-01"), (&next, "2026-12-31")] {
        let (status, error) = b.call("PUT", path, Some(income(date))).await;
        assert_eq!(status.as_u16(), 422, "{date}");
        assert!(error["fields"]["ct.participation_income.0.date"].is_string());
    }
}

#[tokio::test]
async fn realisation_requires_an_eligible_first_period_or_approval() {
    let Some(mut b) = owner("ct-election").await else { return };
    let calendar = json!({"vat_period_months":3,"vat_first_period_start":"2025-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let profile = format!("{base}/ct-profile");
    let election = |bank: bool, option: &str, from: &str| {
        json!({"resident":true,"bank_or_insurer":bank,
        "realisation":{"option":option,"from":from,"accounts":["7410"]}})
    };
    let invalid = election(true, "fair_value", "2025-01-01");
    let (status, err) = b.call("PUT", &profile, Some(invalid)).await;
    assert_eq!(status.as_u16(), 422);
    assert!(err["fields"]["realisation.option"].is_string());
    b.ok("PUT", &profile, Some(election(true, "capital_account", "2025-01-01"))).await;
    b.ok("PUT", &profile, Some(json!({"resident":true}))).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    file(&mut b, &ct, "2026-03-01").await;
    let mut late = election(false, "fair_value", "2026-01-01");
    let (status, err) = b.call("PUT", &profile, Some(late.clone())).await;
    assert_eq!((status.as_u16(), err["error"].as_str()), (409, Some("election_irrevocable")));
    late["realisation"]["approved_ref"] = json!("FTA-EX-01");
    b.ok("PUT", &profile, Some(late)).await;
    assert_eq!(b.ok("GET", &ct, None).await["status"], "filed");
    b.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({"code":"7410","name":"Unrealised FX","type":"expense"})),
    )
    .await;
    for year in 2026..=2027 {
        b.ok(
            "POST",
            &format!("{base}/ledger/journals"),
            Some(journal(&format!("{year}-10-15"), "1010", "7410", "100000")),
        )
        .await;
    }
    let next = format!("{base}/filings/ct/2026-01-01");
    assert_eq!(b.ok("GET", &next, None).await["ct"]["income_before_losses"], "0.00");
    file(&mut b, &next, "2027-03-01").await;
    let mut withdraw = election(false, "withdrawn", "2027-01-01");
    assert_eq!(b.call("PUT", &profile, Some(withdraw.clone())).await.0.as_u16(), 422);
    withdraw["realisation"]["approved_ref"] = json!("FTA-EX-02");
    b.ok("PUT", &profile, Some(withdraw)).await;
    let current = format!("{base}/filings/ct/2027-01-01");
    assert_eq!(b.ok("GET", &current, None).await["ct"]["income_before_losses"], "100000.00");
    assert_eq!(b.ok("GET", &next, None).await["ct"]["income_before_losses"], "0.00");
}

#[tokio::test]
async fn changing_basis_only_deducts_prepaid_rent_once() {
    let Some(mut b) = owner("ct-basis").await else { return };
    let calendar = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    for day in ["2026-04-15", "2027-04-15"] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(day, "1010", "4000", "900000"))).await;
    }
    let rent = json!({"date":"2026-12-20","supplier_name":"Landlord","supplier_country":"AE","description":"Rent",
        "category":"rent","currency":"AED","net_amount":"120000","vat_amount":"0","treatment":"zero",
        "recoverable_percent":"100","service_start":"2027-01-01","service_end":"2027-12-31"});
    b.ok("POST", &format!("{base}/expenses"), Some(rent)).await;
    let first = format!("{base}/filings/ct/2026-01-01");
    let next = format!("{base}/filings/ct/2027-01-01");
    let f = b.ok("PUT", &first, Some(json!({"ct":{"basis":"cash"}}))).await;
    assert_eq!(f["ct"]["tax_due"], "36450.00");
    file(&mut b, &first, "2027-05-01").await;
    let f = b.ok("PUT", &next, Some(json!({"ct":{"basis":"accrual","basis_change_approved":true}}))).await;
    assert_eq!(f["ct"]["accounting_profit"], "780000.00");
    assert_eq!(f["ct"]["tax_due"], "47250.00");
    assert_eq!(b.ok("GET", &first, None).await["ct"]["tax_due"], "36450.00");
}

#[tokio::test]
async fn basis_change_reconciles_unpaid_items_and_expense_tags_once() {
    let Some(mut b) = owner("ct-unpaid").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2025-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Services LLC", calendar).await;
    let c = customer(&mut b, &base, "Emirates Buyer").await;
    sell(&mut b, &base, &c, "2025-05-01", "1000000").await;
    let cost = |category: &str| {
        json!({"date":"2025-07-14","supplier_name":"Falcon Logistics","supplier_country":"AE",
        "description":"Unpaid bill","category":category,"currency":"AED","net_amount":"100000","vat_amount":"0",
        "treatment":"zero","recoverable_percent":"100","due_date":"2026-03-31"})
    };
    for category in ["rent", "entertainment"] {
        b.ok("POST", &format!("{base}/expenses"), Some(cost(category))).await;
    }
    let first = format!("{base}/filings/ct/2025-01-01");
    let f = b.ok("PUT", &first, Some(json!({"ct":{"basis":"cash"}}))).await;
    assert_eq!(f["ct"]["tax_due"], "0.00");
    file(&mut b, &first, "2026-05-01").await;
    let next = format!("{base}/filings/ct/2026-01-01");
    let f = b.ok("GET", &next, None).await;
    // Unpaid receivable less rent and the deductible half of entertainment.
    assert_eq!(f["ct"]["basis_change"]["adjustment"], "850000.00");
    assert_eq!(f["ct"]["income_before_losses"], "850000.00");
    assert_eq!(f["ct"]["tax_due"], "42750.00");
    assert!(has_check(&f, "ct_basis_approval_required"));
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{next}/confirm"), Some(json!({"item":item}))).await;
    }
    assert_eq!(b.call("POST", &format!("{next}/approve"), None).await.0.as_u16(), 409);
    let f = b.ok("PUT", &next, Some(json!({"ct":{"basis_change_approved":true}}))).await;
    assert!(!has_check(&f, "ct_basis_approval_required"));
    assert_eq!(b.ok("GET", &format!("{base}/filings/ct/2027-01-01"), None).await["ct"]["tax_due"], "0.00");
}

#[tokio::test]
async fn recovered_vat_follows_the_recoverable_expense_line() {
    let Some(mut b) = owner("ct-mixed-bill").await else { return };
    let calendar = json!({"vat_period_months":3,"vat_first_period_start":"2027-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Events LLC", calendar).await;
    let bill = json!({"date":"2027-01-02","supplier_name":"Events","supplier_country":"AE","description":"Event",
        "category":"office","currency":"AED","net_amount":"0","vat_amount":"0","treatment":"standard",
        "document_number":"EV-1","due_date":"2027-01-31","intended_payment_method":"cash",
        "lines":[{"description":"Hospitality","category":"entertainment","net_amount":"10000","vat_amount":"500",
            "treatment":"standard","recoverable_percent":"0"},
            {"description":"Exhibition","category":"office","net_amount":"120000","vat_amount":"6000",
            "treatment":"standard","recoverable_percent":"100"}]});
    let expense = b.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let id = expense["id"].as_str().unwrap();
    let ct = format!("{base}/filings/ct/2027-01-01");
    let before = b.ok("GET", &ct, None).await;
    assert_eq!(before["ct"]["add_backs"]["client_entertainment_addback"], "5250.00");
    b.ok(
        "POST",
        &format!("{base}/expenses/{id}/payments"),
        Some(json!({"date":"2027-02-01","amount":"136500","method":"bank_transfer"})),
    )
    .await;
    let after = b.ok("GET", &ct, None).await;
    assert_eq!(after["ct"]["add_backs"]["client_entertainment_addback"], "5250.00");
    assert_eq!(after["ct"]["accounting_profit"], "-130500.00");
    assert_eq!(after["ct"]["losses"]["created"], "125250.00");
    let check = b.ok("GET", &format!("{base}/faf/check?from=2027-01-01&to=2027-03-31"), None).await;
    assert_eq!((&check["purchases"]["ok"], &check["vat_accounts"]["ok"]), (&json!(true), &json!(true)));
}

#[tokio::test]
async fn natural_turnover_before_loss_relief() {
    let Some(mut b) = owner("ct-turnover-loss").await else { return };
    let base = company(
        &mut b,
        "Falcon Trading",
        json!({"vat_period_months":3,"vat_first_period_start":"2025-01-01","ct_year_end_month":12}),
    )
    .await;
    b.ok("PUT", &format!("{base}/ct-profile"), Some(json!({"entity":"natural_person","resident":true}))).await;
    for (day, debit, credit, amount) in [
        ("2025-06-01", "1010", "4000", "1000000"),
        ("2025-07-01", "6300", "1010", "1200000"),
        ("2026-06-01", "1010", "4000", "1000000.01"),
        ("2026-07-01", "6300", "1010", "400000.01"),
    ] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(day, debit, credit, amount))).await;
    }
    let next = format!("{base}/filings/ct/2026-01-01");
    let r = b.ok("PUT", &next, Some(json!({"ct":{"turnover":"1000000.01"}}))).await;
    let overview = b.ok("GET", &format!("{base}/filings"), None).await;
    let notice =
        overview["notices"].as_array().unwrap().iter().find(|n| n["code"] == "ct_registration_required").unwrap();
    assert_eq!(notice["date"], "2027-03-31");
    assert!(has_check(&r, "ct_prior_turnover_missing"));
    assert_eq!(r["ct"]["tax_due"], "20250.00");
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{next}/confirm"), Some(json!({"item":item}))).await;
    }
    assert_eq!(b.call("POST", &format!("{next}/approve"), None).await.1["error"], "ct_turnover_required");
    for (turnover, tax) in [("999999.99", "20250.00"), ("1000000", "20250.00"), ("1000000.01", "2250.00")] {
        b.ok("PUT", &format!("{base}/filings/ct/2025-01-01"), Some(json!({"ct":{"turnover":turnover}}))).await;
        let r = b.ok("GET", &next, None).await;
        assert!(!has_check(&r, "ct_prior_turnover_missing"));
        assert_eq!(r["ct"]["tax_due"], tax);
    }
}

#[tokio::test]
async fn reverse_prior_sales_breach() {
    let Some(mut b) = owner("ct-sbr-reverse").await else { return };
    let base = company(
        &mut b,
        "Falcon LLC",
        json!({"vat_period_months":3,"vat_first_period_start":"2024-01-01","ct_year_end_month":12}),
    )
    .await;
    let ct = |y| format!("{base}/filings/ct/{y}-01-01");
    for (year, amount, day) in [(2024, "2900000", "2025-03-01"), (2025, "1000000", "2026-03-01")] {
        b.ok(
            "POST",
            &format!("{base}/ledger/journals"),
            Some(journal(&format!("{year}-02-01"), "1010", "4000", amount)),
        )
        .await;
        b.ok("PUT", &ct(year), Some(json!({"sbr_elected":true}))).await;
        file(&mut b, &ct(year), day).await;
    }
    for (delta, day, other, next, tax) in [
        ("200000", "2026-04-01", "1000", "2026-04-02", "56340.00"),
        ("-200000", "2026-04-03", "-1000", "2026-04-04", "0.00"),
    ] {
        let vd = b
            .ok(
                "POST",
                &format!("{}/disclosures", ct(2024)),
                Some(json!({"rows":[{"box":"taxable_income","amount":delta},
            {"box":"revenue","amount":delta}],"reason":"Sales correction","aware_on":day})),
            )
            .await;
        let path = format!("{base}/disclosures/{}", vd["id"].as_str().unwrap());
        b.ok("POST", &format!("{path}/approve"), None).await;
        b.ok("POST", &format!("{path}/submit"), Some(json!({"reference":format!("VD-{day}"),"submitted_on":day})))
            .await;
        let revised = disclose(&mut b, &base, &ct(2025), other, next).await;
        assert_eq!(revised["after"]["tax_due"], tax);
    }
}

#[tokio::test]
async fn first_uae_deadline() {
    let Some(mut b) = owner("ct-postpone").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2023-07-01","ct_year_end_month":12,
        "ct_first_period_start":"2023-07-01","ct_first_period_end":"2023-12-31","ct_uae_formation":true});
    let base = company(&mut b, "Falcon LLC", calendar.clone()).await;
    let path = format!("{base}/filings/ct/2023-07-01");
    let f = b.ok("GET", &path, None).await;
    assert_eq!(f["due_date"], "2024-12-31");
    assert_eq!(f["ct"]["registration_waiver_by"], "2024-07-31");
    let mut unconfirmed = calendar.clone();
    unconfirmed["ct_uae_formation"] = json!(false);
    b.ok("PUT", &format!("{base}/tax-settings"), Some(unconfirmed)).await;
    file(&mut b, &path, "2024-09-10").await;
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let saved = b.ok("GET", &path, None).await;
    assert_eq!(saved["due_date"], "2024-09-30");
    assert!(has_check(&saved, "ct_first_deadline_review"));
}

#[tokio::test]
async fn unconfirmed_turnover_keeps_revenue_and_basis() {
    let Some(mut b) = owner("ct-prior-turnover").await else { return };
    let base = company(
        &mut b,
        "Falcon Trading",
        json!({"vat_period_months":3,"vat_first_period_start":"2025-01-01","ct_year_end_month":12}),
    )
    .await;
    b.ok("PUT", &format!("{base}/ct-profile"), Some(json!({"entity":"natural_person","resident":true}))).await;
    let buyer = customer(&mut b, &base, "Emirates Buyer").await;
    sell(&mut b, &base, &buyer, "2025-05-01", "3200000").await;
    for (date, debit, credit, amount) in [
        ("2025-07-01", "6300", "1010", "2700000"),
        ("2026-03-01", "1010", "4000", "2900000"),
        ("2026-05-01", "6300", "1010", "2300000"),
    ] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, debit, credit, amount))).await;
    }
    let prior = format!("{base}/filings/ct/2025-01-01");
    let next = format!("{base}/filings/ct/2026-01-01");
    let f = b.ok("PUT", &next, Some(json!({"ct":{"turnover":"2900000"},"sbr_elected":true}))).await;
    assert!(has_check(&f, "ct_prior_turnover_missing"));
    assert_eq!(f["ct"]["sbr_blockers"], json!(["earlier_period_above_limit"]));
    assert_eq!(f["ct"]["tax_due"], "20250.00");
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{next}/confirm"), Some(json!({"item":item}))).await;
    }
    assert_eq!(b.call("POST", &format!("{next}/approve"), None).await.1["error"], "ct_turnover_required");
    // On cash basis the unpaid invoice is missing from profit. Accrual must pick it up once.
    b.ok("PUT", &prior, Some(json!({"ct":{"basis":"cash"}}))).await;
    let f = b.ok("PUT", &next, Some(json!({"ct":{"turnover":"2900000"},"sbr_elected":false}))).await;
    assert_eq!(f["ct"]["basis_change"]["adjustment"], "3200000.00");
    assert!(has_check(&f, "ct_prior_turnover_missing") && has_check(&f, "ct_basis_approval_required"));
    assert_eq!(f["ct"]["tax_due"], "308250.00");
}

#[tokio::test]
async fn non_relief_sale_affects_later_election() {
    let Some(mut b) = owner("ct-error-sale").await else { return };
    let base = company(
        &mut b,
        "Falcon Trading",
        json!({"vat_period_months":3,"vat_first_period_start":"2025-01-01","ct_year_end_month":12}),
    )
    .await;
    for (date, debit, credit, amount) in [
        ("2025-06-01", "1010", "4000", "2900000"),
        ("2025-07-01", "6300", "1010", "3400000"),
        ("2026-03-01", "1010", "4000", "2500000"),
        ("2026-05-01", "6300", "1010", "1700000"),
    ] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, debit, credit, amount))).await;
    }
    file(&mut b, &format!("{base}/filings/ct/2025-01-01"), "2026-03-01").await;
    let next = format!("{base}/filings/ct/2026-01-01");
    let mut body =
        json!({"sbr_elected":true,"ct_errors":[{"period":"2025-01-01","increase":"200000","description":"Sale"}]});
    let f = b.ok("PUT", &next, Some(body.clone())).await;
    assert!(has_check(&f, "ct_error_revenue_required"));
    assert_eq!(f["ct"]["prior_period_errors"]["periods"][0]["tax_impact"], "0.00");
    for item in fiscenvo::filings::CT_CHECKLIST {
        b.ok("POST", &format!("{next}/confirm"), Some(json!({"item":item}))).await;
    }
    assert_eq!(b.call("POST", &format!("{next}/approve"), None).await.1["error"], "ct_error_revenue_required");
    body["ct_errors"][0]["revenue"] = json!("0");
    let f = b.ok("PUT", &next, Some(body.clone())).await;
    assert!(!has_check(&f, "ct_error_revenue_required"));
    assert_eq!(f["ct"]["sbr_elected"], true);
    body["ct_errors"][0]["revenue"] = json!("200000");
    let f = b.ok("PUT", &next, Some(body)).await;
    assert_eq!(f["ct"]["sbr_eligible"], false);
    assert_eq!(f["ct"]["losses"]["used"], "500000.00");
    assert_eq!(f["ct"]["tax_due"], "11250.00");
    let later = b.ok("GET", &format!("{base}/filings/ct/2027-01-01"), None).await;
    assert_eq!(later["ct"]["sbr_blockers"], json!(["earlier_period_above_limit"]));
}

/// CTGTXR1 9.5.3. Two errors together remove relief. Use the whole income once.
#[tokio::test]
async fn small_error_removing_relief() {
    let Some(mut b) = owner("ct-error-relief").await else { return };
    let base = company(
        &mut b,
        "Falcon Trading",
        json!({"vat_period_months":3,"vat_first_period_start":"2025-01-01","ct_year_end_month":12}),
    )
    .await;
    let journals = format!("{base}/ledger/journals");
    for (date, debit, credit, amount) in [
        ("2025-06-01", "1010", "4000", "2950000"),
        ("2025-07-01", "6300", "1010", "2525000"),
        ("2026-03-01", "1010", "4000", "300000"),
    ] {
        b.ok("POST", &journals, Some(journal(date, debit, credit, amount))).await;
    }
    let prior = format!("{base}/filings/ct/2025-01-01");
    b.ok("PUT", &prior, Some(json!({"sbr_elected":true}))).await;
    file(&mut b, &prior, "2026-03-01").await;
    let next = format!("{base}/filings/ct/2026-01-01");
    let sale = |n: &str| json!({"period":"2025-01-01","increase":n,"revenue":n,"description":"Omitted sale"});
    let f = b.ok("PUT", &next, Some(json!({"ct_errors":[sale("40000"),sale("20000")]}))).await;
    let ct = &f["ct"];
    assert_eq!(ct["prior_period_errors"]["periods"][0]["tax_impact"], "9900.00");
    assert_eq!(ct["prior_period_errors"]["total"], "485000.00");
    assert_eq!(ct["tax_summary"][17]["amount"], "485000.00");
    assert_eq!(ct["taxable_income"], "785000.00");
    assert_eq!(ct["tax_due"], "36900.00");
    assert!(!has_check(&f, "ct_correction_needs_voluntary_disclosure"));
    // An unapproved 2026 loss must use the same adjustment as the return.
    b.ok("POST", &journals, Some(journal("2026-06-01", "6300", "1010", "800000"))).await;
    let later = b.ok("GET", &format!("{base}/filings/ct/2027-01-01"), None).await;
    assert_eq!(later["ct"]["losses"]["available"], "15000.00");
    assert_eq!(b.ok("GET", &prior, None).await["ct"]["tax_due"], "0.00");
}

/// A company with these journals (day, debit, credit, amount): sales on 4000, costs on 6300.
async fn traded(slug: &str, rows: &[(&str, &str, &str, &str)]) -> Option<(Browser, String)> {
    let mut b = owner(slug).await?;
    let calendar = json!({"vat_period_months":3,"vat_first_period_start":"2024-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Trading", calendar).await;
    for (date, debit, credit, amount) in rows {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, debit, credit, amount))).await;
    }
    Some((b, base))
}

fn omitted(period: &str, increase: &str, revenue: &str) -> Value {
    json!({"ct_errors":[{"period":period,"increase":increase,"revenue":revenue,"description":"Omitted sale"}]})
}

fn check_refs(f: &Value, code: &str) -> Value {
    f["checks"].as_array().unwrap().iter().find(|c| c["code"] == code).map_or(Value::Null, |c| c["refs"].clone())
}

/// Tax Procedures Law Art. 10(5). 60,000 more takes 2025 above AED 3m of revenue, and 360,000 without relief stays in the
/// 0% band: 2026 is taxed on its own 500,000 (11,250). With 400,000 of losses from 2024, 485,000 without relief uses
/// 363,750 of them and is taxed on 121,250, at nil: 2026 takes the 363,750 back and uses the 400,000 still carried,
/// 463,750 (7,987.50), as the 36,250 left would have made it.
#[tokio::test]
async fn an_error_without_tax_adds_only_the_losses_it_takes() {
    for (loss24, costs25, total, tax) in
        [("0", "2650000", "0.00", "11250.00"), ("400000", "2525000", "363750.00", "7987.50")]
    {
        let mut rows = vec![
            ("2025-06-01", "1010", "4000", "2950000"),
            ("2025-07-01", "6300", "1010", costs25),
            ("2026-03-01", "1010", "4000", "500000"),
        ];
        if loss24 != "0" {
            rows.push(("2024-06-01", "6300", "1010", loss24));
        }
        let Some((mut b, base)) = traded("ct-error-nil", &rows).await else { return };
        let prior = format!("{base}/filings/ct/2025-01-01");
        b.ok("PUT", &prior, Some(json!({"sbr_elected":true}))).await;
        file(&mut b, &prior, "2026-03-01").await;
        let next = format!("{base}/filings/ct/2026-01-01");
        let f = b.ok("PUT", &next, Some(omitted("2025-01-01", "60000", "60000"))).await;
        let errors = &f["ct"]["prior_period_errors"];
        assert_eq!((&errors["periods"][0]["tax_impact"], &errors["total"]), (&json!("0.00"), &json!(total)));
        assert_eq!(f["ct"]["tax_due"], tax);
        assert_eq!(f["ct"]["sbr_blockers"], json!(["earlier_period_above_limit"]));
        assert_eq!(check_refs(&f, "ct_error_no_tax_effect"), json!(["2025-01-01"]));
    }
}

/// CD 74/2023 Art. 10(1)(b): the errors of one period are tested together. The filed 2026 return took 60,000, which left
/// 2025 at 485,000 (9,900). In 2027, 1,000 more makes 9,990 and adds 1,000; 30,000 of costs 12,600; 55,000 makes 14,850,
/// a disclosure, which starts from the 485,000.
#[tokio::test]
async fn errors_of_one_period_count_together_across_returns() {
    let rows = [
        ("2025-06-01", "1010", "4000", "2950000"),
        ("2025-07-01", "6300", "1010", "2525000"),
        ("2026-03-01", "1010", "4000", "300000"),
    ];
    let Some((mut b, base)) = traded("ct-error-again", &rows).await else { return };
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    b.ok("PUT", &ct(2025), Some(json!({"sbr_elected":true}))).await;
    file(&mut b, &ct(2025), "2026-03-01").await;
    b.ok("PUT", &ct(2026), Some(omitted("2025-01-01", "60000", "60000"))).await;
    file(&mut b, &ct(2026), "2027-03-01").await;
    for (increase, revenue, impact, total, disclosure) in [
        ("1000", "1000", "9990.00", "1000.00", false),
        ("30000", "0", "12600.00", "30000.00", true),
        ("55000", "55000", "14850.00", "55000.00", true),
    ] {
        let f = b.ok("PUT", &ct(2027), Some(omitted("2025-01-01", increase, revenue))).await;
        let errors = &f["ct"]["prior_period_errors"];
        assert_eq!((&errors["periods"][0]["tax_impact"], &errors["total"]), (&json!(impact), &json!(total)));
        assert_eq!(has_check(&f, "ct_correction_needs_voluntary_disclosure"), disclosure, "{increase}");
    }
    let filed = b.ok("GET", &ct(2026), None).await;
    assert_eq!(filed["ct"]["prior_period_errors"]["total"], "485000.00");
    assert_eq!(filed["changed_since_approval"], false);
    let body = json!({"rows":[{"box":"taxable_income","amount":"55000"},{"box":"revenue","amount":"55000"}],
        "reason":"Sales omitted","aware_on":"2027-04-01"});
    let vd = b.ok("POST", &format!("{}/disclosures", ct(2025)), Some(body)).await;
    assert_eq!((&vd["before"]["tax_due"], &vd["after"]["tax_due"]), (&json!("9900.00"), &json!("14850.00")));
    assert_eq!((&vd["difference"], &vd["route"]), (&json!("4950.00"), &json!("required")));
    let path = format!("{base}/disclosures/{}", vd["id"].as_str().unwrap());
    b.ok("POST", &format!("{path}/approve"), None).await;
    let submit = json!({"reference":"VD-25","submitted_on":"2027-04-01"});
    // The row still open in the 2027 return comes out first; the one of the filed 2026 return stays.
    let (status, error) = b.call("POST", &format!("{path}/submit"), Some(submit.clone())).await;
    assert_eq!((status.as_u16(), error["error"].as_str()), (409, Some("already_corrected")));
    b.ok("PUT", &ct(2027), Some(json!({"ct_errors":[]}))).await;
    let vd = b.ok("POST", &format!("{path}/submit"), Some(submit)).await;
    assert_eq!((&vd["status"], &vd["difference"]), (&json!("submitted"), &json!("4950.00")));
}

/// 2025 is filed with a loss of 500,000. The filed 2026 return takes back 200,000 of it with 100,000 of its own and uses
/// 225,000 (75% of 300,000). A disclosure then takes 55,000 more off 2025: 500,000 - 55,000 - 225,000 = 220,000 is left
/// for 2027, as 2026 was already taxed on the 200,000.
#[tokio::test]
async fn a_disclosure_leaves_the_losses_a_filed_return_already_took_back() {
    let rows = [
        ("2025-06-01", "1010", "4000", "1000000"),
        ("2025-07-01", "6300", "1010", "1500000"),
        ("2026-03-01", "1010", "4000", "1000000"),
        ("2026-05-01", "6300", "1010", "900000"),
    ];
    let Some((mut b, base)) = traded("ct-error-loss-vd", &rows).await else { return };
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    file(&mut b, &ct(2025), "2026-03-01").await;
    let f = b.ok("PUT", &ct(2026), Some(omitted("2025-01-01", "200000", "0"))).await;
    assert_eq!(f["ct"]["prior_period_errors"]["total"], "200000.00");
    assert_eq!(f["ct"]["losses"]["used"], "225000.00");
    file(&mut b, &ct(2026), "2027-03-01").await;
    let vd = disclose(&mut b, &base, &ct(2025), "55000", "2027-04-01").await;
    let created = |f: &Value| f["losses"]["created"].clone();
    assert_eq!((created(&vd["before"]), created(&vd["after"])), (json!("300000.00"), json!("245000.00")));
    let f = b.ok("GET", &ct(2027), None).await;
    assert_eq!(f["ct"]["losses"]["available"], "220000.00");
    assert!(!has_check(&f, "ct_filed_return_losses_changed"), "{}", f["checks"]);
}

/// MD 73/2023 Art. 2: a sale that takes 2024 above AED 3m ends the relief of the filed 2025 too, 600,000 of profit:
/// (600,000 - 375,000) x 9% = 20,250. The 2026 return names 2025 while the sale is its own row and once it is a
/// disclosure of 2024, until 2025 is disclosed.
#[tokio::test]
async fn relief_of_later_filed_years_ends_with_an_earlier_one() {
    let rows = [
        ("2024-06-01", "1010", "4000", "2950000"),
        ("2024-07-01", "6300", "1010", "2525000"),
        ("2025-06-01", "1010", "4000", "2500000"),
        ("2025-07-01", "6300", "1010", "1900000"),
    ];
    let Some((mut b, base)) = traded("ct-relief-later", &rows).await else { return };
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    for (y, on) in [(2024, "2025-03-01"), (2025, "2026-03-01")] {
        b.ok("PUT", &ct(y), Some(json!({"sbr_elected":true}))).await;
        file(&mut b, &ct(y), on).await;
    }
    assert!(!has_check(&b.ok("GET", &ct(2026), None).await, "ct_filed_return_relief_lost"));
    let f = b.ok("PUT", &ct(2026), Some(omitted("2024-01-01", "60000", "60000"))).await;
    assert_eq!(f["ct"]["prior_period_errors"]["periods"][0]["tax_impact"], "9900.00");
    assert_eq!(check_refs(&f, "ct_filed_return_relief_lost"), json!(["2025-01-01"]));
    let disclosure = |rows: Value| json!({"rows":rows,"reason":"Sales omitted","aware_on":"2026-04-01"});
    let unchanged = disclosure(json!([{"box":"taxable_income","amount":"0"}]));
    let vd25 = b.ok("POST", &format!("{}/disclosures", ct(2025)), Some(unchanged)).await;
    assert_eq!(vd25["after"]["tax_due"], "20250.00");
    b.ok("PUT", &ct(2026), Some(json!({"ct_errors":[]}))).await;
    let sale = disclosure(json!([{"box":"taxable_income","amount":"60000"},{"box":"revenue","amount":"60000"}]));
    let vd24 = b.ok("POST", &format!("{}/disclosures", ct(2024)), Some(sale)).await;
    assert_eq!(vd24["relief_lost"], json!(["2025-01-01"]));
    for (vd, on, left) in [(vd24, "2026-04-01", json!(["2025-01-01"])), (vd25, "2026-04-02", Value::Null)] {
        let path = format!("{base}/disclosures/{}", vd["id"].as_str().unwrap());
        b.ok("POST", &format!("{path}/approve"), None).await;
        let submit = json!({"reference":format!("VD-{on}"),"submitted_on":on});
        b.ok("POST", &format!("{path}/submit"), Some(submit)).await;
        assert_eq!(check_refs(&b.ok("GET", &ct(2026), None).await, "ct_filed_return_relief_lost"), left);
    }
}

/// A person with two licences files 2024 with 1,200,000 of revenue here and a turnover of 2,900,000, and 2025 under the relief
/// with 600,000 of profit. A sale of 200,000 left out of 2024 takes that turnover to 3,100,000 (MD 73/2023 Art. 2): its
/// disclosure names 2025, whose own costs 9% of 600,000 - 375,000 = 20,250. So does one recorded before results kept the
/// turnover.
#[tokio::test]
async fn a_disclosed_sale_moves_a_natural_persons_turnover() {
    let rows = [
        ("2024-06-01", "1010", "4000", "1200000"),
        ("2024-07-01", "6300", "1010", "1200000"),
        ("2025-06-01", "1010", "4000", "600000"),
    ];
    let Some((mut b, base)) = traded("ct-turnover-vd", &rows).await else { return };
    b.ok("PUT", &format!("{base}/ct-profile"), Some(json!({"entity":"natural_person","resident":true}))).await;
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    b.ok("PUT", &ct(2024), Some(json!({"ct":{"turnover":"2900000"}}))).await;
    file(&mut b, &ct(2024), "2025-03-01").await;
    let f = b.ok("PUT", &ct(2025), Some(json!({"ct":{"turnover":"1100000"},"sbr_elected":true}))).await;
    assert_eq!((&f["ct"]["sbr_blockers"], &f["ct"]["tax_due"]), (&json!([]), &json!("0.00")));
    file(&mut b, &ct(2025), "2026-03-01").await;
    let sale = json!([{"box":"taxable_income","amount":"200000"},{"box":"revenue","amount":"200000"}]);
    let sale = json!({"rows":sale,"reason":"Sales omitted","aware_on":"2026-04-01"});
    let vd = b.ok("POST", &format!("{}/disclosures", ct(2024)), Some(sale)).await;
    assert_eq!(vd["relief_lost"], json!(["2025-01-01"]));
    let id = vd["id"].as_str().unwrap();
    b.ok("POST", &format!("{base}/disclosures/{id}/approve"), None).await;
    let submit = json!({"reference":"VD-24","submitted_on":"2026-04-01"});
    b.ok("POST", &format!("{base}/disclosures/{id}/submit"), Some(submit)).await;
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let key = b.ok("POST", &format!("{base}/recovery-key"), Some(json!({"password":PW}))).await;
    common::edit_sealed(&db, &base, key["recovery_key"].as_str().unwrap(), "disclosures", id, |d| {
        let turnover = d["figures"]["ct_result"].as_object_mut().unwrap().remove("turnover");
        assert_eq!(turnover, Some(json!("3100000.00")));
    })
    .await;
    let f = b.ok("GET", &ct(2026), None).await;
    assert_eq!(check_refs(&f, "ct_filed_return_relief_lost"), json!(["2025-01-01"]));
    let same = json!({"rows":[{"box":"taxable_income","amount":"0"}],"reason":"Relief lost","aware_on":"2026-04-01"});
    let vd = b.ok("POST", &format!("{}/disclosures", ct(2025)), Some(same)).await;
    assert_eq!(vd["after"]["tax_due"], "20250.00");
}

/// CT Law Art. 37: without relief 2025 is a loss of 440,000, which its filed return does not carry. As a row in 2026 the
/// error adds nothing and the loss is lost (56,250); a disclosure of 2025 carries it on: 560,000, 16,650.
#[tokio::test]
async fn an_error_that_leaves_an_uncarried_loss_says_so() {
    let rows = [
        ("2025-06-01", "1010", "4000", "2950000"),
        ("2025-07-01", "6300", "1010", "3450000"),
        ("2026-03-01", "1010", "4000", "1000000"),
    ];
    let Some((mut b, base)) = traded("ct-error-loss", &rows).await else { return };
    let ct = |y: u32| format!("{base}/filings/ct/{y}-01-01");
    b.ok("PUT", &ct(2025), Some(json!({"sbr_elected":true}))).await;
    file(&mut b, &ct(2025), "2026-03-01").await;
    let f = b.ok("PUT", &ct(2026), Some(omitted("2025-01-01", "60000", "60000"))).await;
    let row = &f["ct"]["prior_period_errors"]["periods"][0];
    assert_eq!((&row["increase"], &row["loss_unused"]), (&json!("0.00"), &json!("440000.00")));
    assert_eq!(check_refs(&f, "ct_error_loss_unused"), json!(["2025-01-01"]));
    assert_eq!(f["ct"]["tax_due"], "56250.00");
    b.ok("PUT", &ct(2026), Some(json!({"ct_errors":[]}))).await;
    let body = json!({"rows":[{"box":"taxable_income","amount":"60000"},{"box":"revenue","amount":"60000"}],
        "reason":"Sales omitted","aware_on":"2026-04-01"});
    let vd = b.ok("POST", &format!("{}/disclosures", ct(2025)), Some(body)).await;
    let path = format!("{base}/disclosures/{}", vd["id"].as_str().unwrap());
    b.ok("POST", &format!("{path}/approve"), None).await;
    let submit = json!({"reference":"VD-25","submitted_on":"2026-04-01"});
    b.ok("POST", &format!("{path}/submit"), Some(submit)).await;
    let f = b.ok("GET", &ct(2026), None).await;
    assert_eq!(f["ct"]["losses"]["available"], "440000.00");
    assert_eq!(f["ct"]["tax_due"], "16650.00");
}

/// An approval with no loss breakdown restores the consumed balance at the
/// earliest continuity date. Both the joining suggestion and a later disclosure use it.
#[tokio::test]
async fn legacy_loss_survives_two_disclosures() {
    let Some(mut b) = owner("ct-legacy-loss").await else { return };
    let calendar = json!({"vat_period_months":3, "vat_first_period_start":"2024-01-01","ct_year_end_month":12});
    let base = company(&mut b, "Falcon Trading", calendar.clone()).await;
    let other = company(&mut b, "Falcon Services", calendar).await;
    let id = base.rsplit('/').next().unwrap();
    let cid = id.parse::<uuid::Uuid>().unwrap();
    let ct = |y| format!("{base}/filings/ct/{y}-01-01");
    for (date, debit, credit, amount) in [
        ("2024-06-01", "6300", "1010", "750000"),
        ("2025-03-01", "1010", "4000", "1000000"),
        ("2026-03-01", "1010", "4000", "1000000"),
    ] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal(date, debit, credit, amount))).await;
    }
    file(&mut b, &ct(2025), "2026-03-01").await;
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let recovery = b.ok("POST", &format!("{base}/recovery-key"), Some(json!({"password":PW}))).await;
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id=$1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = fiscenvo::crypto::parse_recovery_key(recovery["recovery_key"].as_str().unwrap()).unwrap();
    let dek = fiscenvo::crypto::open_sealed_key(
        &fiscenvo::crypto::recovery_secret(&raw),
        &fiscenvo::company::recovery_aad(cid, 1),
        &wrapped,
    )
    .unwrap();
    let start = time::macros::date!(2025 - 01 - 01);
    let aad = fiscenvo::filings::aad_for(cid, "ct", start);
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM filings WHERE company_id=$1 AND kind='ct' AND period_start=$2")
            .bind(cid)
            .bind(start)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut data: Value =
        serde_json::from_slice(&fiscenvo::crypto::decrypt(&dek, aad.as_bytes(), &sealed).unwrap()).unwrap();
    let result = data["approved"]["figures"]["ct_result"].as_object_mut().unwrap();
    assert_eq!(result.remove("losses_brought_in").unwrap()[0]["amount"], "750000.00");
    sqlx::query("UPDATE filings SET data=$3 WHERE company_id=$1 AND kind='ct' AND period_start=$2")
        .bind(cid)
        .bind(start)
        .bind(fiscenvo::crypto::encrypt(&dek, aad.as_bytes(), &serde_json::to_vec(&data).unwrap()))
        .execute(&db)
        .await
        .unwrap();

    let vd = disclose(&mut b, &base, &ct(2025), "-200000", "2026-04-01").await;
    assert_eq!(vd["after"]["losses"]["carried_forward"], "150000.00");
    let members = json!([id, other.rsplit('/').next().unwrap()]);
    let g = b.ok("POST", "/api/groups", Some(json!({"name":"Falcon","companies":members}))).await;
    let url =
        format!("/api/groups/{}/tax-group/pre-grouping?company={id}&joined_on=2026-01-01", g["id"].as_str().unwrap());
    assert_eq!(b.ok("GET", &url, None).await["amount"], "150000.00");
    assert_eq!(b.ok("GET", &ct(2026), None).await["ct"]["tax_due"], "42750.00");
    file(&mut b, &ct(2026), "2027-03-01").await;
    let vd = disclose(&mut b, &base, &ct(2026), "10000", "2027-04-01").await;
    assert_eq!(vd["after"]["losses"]["available"], "150000.00");
    assert_eq!(vd["after"]["taxable_income"], "860000.00");
    assert_eq!(vd["after"]["tax_due"], "43650.00");
}

/// A company of its own with AED `revenue` a year (from 2026), its owner Omar tagged and one bill of his for
/// AED `net`; returns the API base path, the party and the bill.
async fn paid_to_the_owner(
    b: &mut Browser,
    revenue: [&str; 2],
    bill: Value,
    related: bool,
) -> (String, String, String) {
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(b, "Falcon Trading LLC", calendar).await;
    for (year, amount) in ["2026", "2027"].into_iter().zip(revenue) {
        let sale = journal(&format!("{year}-02-01"), "1010", "4000", amount);
        b.ok("POST", &format!("{base}/ledger/journals"), Some(sale)).await;
    }
    let mut e = json!({ "date": "2026-12-20", "supplier_name": "Omar", "supplier_country": "AE", "description": "Cost",
                        "category": "professional_fees", "currency": "AED", "net_amount": "1000000", "vat_amount": "0",
                        "treatment": "zero", "recoverable_percent": "100" });
    e.as_object_mut().unwrap().extend(bill.as_object().unwrap().clone());
    let bill = b.ok("POST", &format!("{base}/expenses"), Some(e)).await["id"].as_str().unwrap().to_string();
    let parties = json!({ "parties": [{ "name": "Omar", "country": "AE", "basis": "owner", "related_party": related,
                                        "connected_person": !related }] });
    let p = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    (base, p["related_parties"][0]["id"].as_str().unwrap().to_string(), bill)
}

/// A cost of AED 100,000 worth 40,000, with revenue of 1,000,000: the 60,000 above market value is added back first, then
/// half of the 40,000 left as client entertainment or private use (CT Law Arts. 32(1), 36(1)). The same with the market
/// value recorded on the schedule and with the 60,000 entered by the user.
#[tokio::test]
async fn a_cost_above_market_value_is_added_back_once() {
    let Some(mut b) = owner("ct-excess").await else { return };
    for (extra, added, taxable, tax) in [
        (json!({ "deductibility": "client_entertainment" }), "80000.00", "980000.00", "54450.00"),
        (json!({ "private_percent": "50" }), "80000.00", "980000.00", "54450.00"),
        (json!({}), "60000.00", "960000.00", "52650.00"),
    ] {
        let mut bill = json!({ "date": "2026-05-01", "net_amount": "100000" });
        bill.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let (base, party, _) = paid_to_the_owner(&mut b, ["1000000", "1000000"], bill, false).await;
        let ct = format!("{base}/filings/ct/2026-01-01");
        let seen = |f: &Value| {
            let c = &f["ct"];
            [&c["add_backs"]["total"], &c["taxable_income"], &c["tax_due"]].map(|x| x.as_str().unwrap().to_string())
        };
        let right = [added, taxable, tax].map(String::from);
        let typed = json!({ "adjustments": { "connected_excess": "60000", "connected_excess_purchases": "60000" },
                            "ct": {} });
        assert_eq!(seen(&b.ok("PUT", &ct, Some(typed)).await), right, "entered, {extra}");
        b.ok("PUT", &ct, Some(json!({ "adjustments": {}, "ct": {} }))).await;
        let values = json!({ "tp_values": { format!("{party}:connected"): { "market_expenditure": "40000" } } });
        b.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
        assert_eq!(seen(&b.ok("GET", &ct, None).await), right, "recorded, {extra}");
    }
}

/// The owner's salary of AED 300,000 is 100,000 above market value (Art. 36(1)), and he billed 50,000 of client
/// entertainment or of a car he uses privately, with revenue of 1,000,000: profit 650,000. The 100,000 leaves the add-backs
/// of his bill whole (25,000 or 50,000), and the return asks how much of it is about purchases. Of 30,000 for the bill, half
/// of the 20,000 left of the entertainment, or the 20,000 of the car, is added back beside the 100,000.
#[tokio::test]
async fn an_excess_of_the_salary_leaves_the_add_backs_of_purchases() {
    let Some(mut b) = owner("ct-salary").await else { return };
    let code = "ct_connected_excess_purchases";
    for (extra, whole, part, asked) in [
        (
            json!({ "deductibility": "client_entertainment" }),
            ["125000.00", "775000.00", "36000.00"],
            ["110000.00", "760000.00", "34650.00"],
            true,
        ),
        (
            json!({ "private_percent": "100" }),
            ["150000.00", "800000.00", "38250.00"],
            ["120000.00", "770000.00", "35550.00"],
            true,
        ),
        (json!({}), ["100000.00", "750000.00", "33750.00"], ["100000.00", "750000.00", "33750.00"], false),
    ] {
        let mut bill = json!({ "date": "2026-05-01", "net_amount": "50000" });
        bill.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let (base, ..) = paid_to_the_owner(&mut b, ["1000000", "1000000"], bill, false).await;
        b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-12-31", "6300", "1010", "300000"))).await;
        let ct = format!("{base}/filings/ct/2026-01-01");
        let mut saved = async |about: Option<&str>| {
            let mut adjustments = json!({ "connected_excess": "100000" });
            if let Some(about) = about {
                adjustments["connected_excess_purchases"] = json!(about);
            }
            b.call("PUT", &ct, Some(json!({ "adjustments": adjustments, "ct": {} }))).await
        };
        for (about, right, asked) in [(None, whole, asked), (Some("0"), whole, false), (Some("30000"), part, false)] {
            let (status, f) = saved(about).await;
            assert_eq!(status, 200, "{f}");
            let c = &f["ct"];
            let seen = [&c["add_backs"]["total"], &c["taxable_income"], &c["tax_due"]].map(|x| x.as_str().unwrap());
            assert_eq!((seen, has_check(&f, code)), (right, asked), "{extra} {about:?}");
        }
        let (status, err) = saved(Some("100000.01")).await;
        assert_eq!(status, 422);
        assert_eq!(err["fields"]["adjustments.connected_excess_purchases"], "out_of_range");
    }
}

/// A company of its own with AED 2,000,000 of revenue in 2025 and in 2026 whose director Omar is a Connected Person;
/// returns the API base path and his tag.
async fn with_a_director(b: &mut Browser) -> (String, String) {
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    let base = company(b, "Falcon Trading LLC", calendar).await;
    for year in ["2025", "2026"] {
        let sale = journal(&format!("{year}-02-01"), "1010", "4000", "2000000");
        b.ok("POST", &format!("{base}/ledger/journals"), Some(sale)).await;
    }
    let parties =
        json!({ "parties": [{ "name": "Omar", "country": "AE", "basis": "director", "connected_person": true }] });
    let p = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    (base, p["related_parties"][0]["id"].as_str().unwrap().to_string())
}

/// Omar gets AED `advance` ahead on `on`, bills `bill` of `category` on 1 June 2026, and the advance is applied to the bill.
async fn billed_after_an_advance(b: &mut Browser, base: &str, advance: &str, on: &str, bill: &str, category: &str) {
    let mut buy = async |extra: Value| {
        let mut e = json!({ "supplier_name": "Omar", "supplier_country": "AE", "description": "Cost", "currency": "AED",
                            "vat_amount": "0" });
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        b.ok("POST", &format!("{base}/expenses"), Some(e)).await["id"].as_str().unwrap().to_string()
    };
    let ahead = buy(json!({ "date": on, "category": "supplier_advance", "net_amount": advance,
                            "treatment": "out_of_scope", "recoverable_percent": "0" }))
    .await;
    let billed = buy(json!({ "date": "2026-06-01", "due_date": "2026-06-30", "category": category,
                             "net_amount": bill, "treatment": "zero", "recoverable_percent": "100" }))
    .await;
    let credit = json!({ "credit_note_id": ahead });
    b.ok("POST", &format!("{base}/expenses/{billed}/apply-credit"), Some(credit)).await;
}

/// An advance to a Connected Person and the bill that takes it up are one payment (CT Law Arts. 36, 55). Of 300,000 ahead
/// and a bill of 300,000 worth 240,000, he was paid 300,000 and 60,000 are added back on both bases. Of 400,000 ahead for
/// that bill, he was paid 400,000 worth 320,000: accrual deducts the 300,000 of the bill, cash all 400,000, and a fifth of
/// each is added back. When that bill is for goods worth 240,000 and the 100,000 left are worth 70,000, cash adds back
/// 60,000 and 30,000. Nobody is above AED 500,000 (16.2).
#[tokio::test]
async fn an_advance_to_a_connected_person_counts_once() {
    let Some(mut b) = owner("ct-advance").await else { return };
    for (advance, category, worth, rows) in [
        (
            "300000",
            "professional_fees",
            vec![("connected", "240000")],
            [("accrual", "60000.00", "1760000.00", "124650.00"), ("cash", "60000.00", "1760000.00", "124650.00")],
        ),
        (
            "400000",
            "professional_fees",
            vec![("connected", "320000")],
            [("accrual", "60000.00", "1760000.00", "124650.00"), ("cash", "80000.00", "1680000.00", "117450.00")],
        ),
        (
            "400000",
            "cost_of_sales",
            vec![("goods:connected", "240000"), ("services:connected", "70000")],
            [("accrual", "60000.00", "1760000.00", "124650.00"), ("cash", "90000.00", "1690000.00", "118350.00")],
        ),
    ] {
        let (base, omar) = with_a_director(&mut b).await;
        billed_after_an_advance(&mut b, &base, advance, "2026-03-01", "300000", category).await;
        let ct = format!("{base}/filings/ct/2026-01-01");
        let values: Value = (worth.iter())
            .map(|(row, x)| (format!("{omar}:{row}"), json!({ "market_expenditure": x })))
            .collect::<serde_json::Map<_, _>>()
            .into();
        b.ok("PUT", &format!("{ct}/classification"), Some(json!({ "tp_values": values }))).await;
        for (basis, added, taxable, tax) in rows {
            // Both years on the basis, so none changes it.
            for year in ["2025", "2026"] {
                let body = json!({ "adjustments": {}, "ct": { "basis": basis } });
                b.ok("PUT", &format!("{base}/filings/ct/{year}-01-01"), Some(body)).await;
            }
            let f = b.ok("GET", &ct, None).await;
            let (c, tp) = (&f["ct"], &f["ct"]["transfer_pricing"]);
            assert_eq!(tp["connected"].as_array().unwrap().len(), worth.len(), "{tp}");
            assert_eq!(tp["connected"][0]["value"], format!("{advance}.00"), "{basis}: {tp}");
            assert_eq!(tp["connected_required"], false, "{basis}");
            let seen = [&c["add_backs"]["transfer_pricing"], &c["taxable_income"], &c["tax_due"]];
            assert_eq!(seen, [added, taxable, tax], "{advance} {basis}");
        }
    }
}

/// AED 1,000,000 ahead in December 2025 for a bill of June 2026 worth 600,000: each year's schedule shows what was paid or
/// billed in it. Accrual adds the 400,000 back in 2026 with the bill, cash in 2025 with the payment (CT Law Art. 36(1)).
#[tokio::test]
async fn an_advance_billed_in_the_next_year_counts_in_its_own() {
    let Some(mut b) = owner("ct-advance-years").await else { return };
    let (base, omar) = with_a_director(&mut b).await;
    billed_after_an_advance(&mut b, &base, "1000000", "2025-12-15", "1000000", "professional_fees").await;
    let [first, second] = ["2025", "2026"].map(|y| format!("{base}/filings/ct/{y}-01-01"));
    for ct in [&first, &second] {
        let values = json!({ "tp_values": { format!("{omar}:connected"): { "market_expenditure": "600000" } } });
        b.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
    }
    for (basis, taxable) in [("accrual", ["2000000.00", "1400000.00"]), ("cash", ["1400000.00", "2000000.00"])] {
        for ct in [&first, &second] {
            b.ok("PUT", ct, Some(json!({ "adjustments": {}, "ct": { "basis": basis } }))).await;
        }
        for (ct, taxable) in [&first, &second].into_iter().zip(taxable) {
            let f = b.ok("GET", ct, None).await;
            assert_eq!(f["ct"]["transfer_pricing"]["connected"][0]["value"], "1000000.00", "{basis} {ct}");
            assert_eq!(f["ct"]["taxable_income"], taxable, "{basis} {ct}");
        }
    }
}

/// EUR 100,000 invoiced at 4.00 in November 2025 and received in March 2026 at the closing rate of 2025, with the
/// realisation basis elected (CT Law Art. 20(3)): 2025 on the accrual basis is taxed on 400,000, not on the unrealised
/// difference. On the cash basis from 2026, the 400,000 come off what was received and the difference is taxed. The other
/// way round, 2026 takes in the 400,000 and books the difference as realised.
#[tokio::test]
async fn a_change_of_basis_taxes_a_difference_when_it_is_realised() {
    let Some(mut b) = owner("ct-basis-fx").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    for (rate, path, adjustment, income) in [
        ("4.5", ["accrual", "cash"], "-400000.00", ["400000.00", "50000.00"]),
        ("3.5", ["accrual", "cash"], "-400000.00", ["400000.00", "-50000.00"]),
        ("4.5", ["cash", "accrual"], "400000.00", ["0.00", "450000.00"]),
        ("3.5", ["cash", "accrual"], "400000.00", ["0.00", "350000.00"]),
    ] {
        let base = company(&mut b, "Falcon Export LLC", calendar.clone()).await;
        let election = json!({ "resident": true,
            "realisation": { "option": "fair_value", "from": "2025-01-01", "accounts": [] } });
        b.ok("PUT", &format!("{base}/ct-profile"), Some(election)).await;
        let buyer = customer(&mut b, &base, "Emirates Buyer").await;
        let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2025-11-01", "currency": "EUR",
            "exchange_rate": "4", "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "Services", "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": "100000", "tax_category": "Z" }] });
        let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        let run = json!({ "date": "2025-12-31", "rates": { "EUR": rate } });
        b.ok("POST", &format!("{base}/ledger/fx-revaluations"), Some(run)).await;
        let paid = json!({ "date": "2026-03-01", "amount": "100000", "method": "30", "rate": rate });
        b.ok("POST", &format!("{base}/invoices/{id}/payments"), Some(paid)).await;
        for (year, basis) in ["2025", "2026"].into_iter().zip(path) {
            let body = json!({ "adjustments": {}, "ct": { "basis": basis, "basis_change_approved": true } });
            b.ok("PUT", &format!("{base}/filings/ct/{year}-01-01"), Some(body)).await;
        }
        for (year, right) in ["2025", "2026"].into_iter().zip(income) {
            let f = b.ok("GET", &format!("{base}/filings/ct/{year}-01-01"), None).await;
            assert_eq!(f["ct"]["income_before_losses"], right, "{rate} {path:?} {year}");
            if year == "2026" {
                assert_eq!(f["ct"]["basis_change"]["adjustment"], adjustment, "{rate} {path:?}");
            }
        }
    }
}

/// A fee of AED 600,000 for October to December 2025, invoiced to a related party on 10 January 2026: 2025 earns it, so its
/// schedule holds the invoice and its market value moves the income of 2025 alone (CT Law Art. 34(1)): down to 500,000 or up
/// to 1,000,000, also once 2025 is filed.
#[tokio::test]
async fn income_billed_later_is_at_market_value_in_the_year_that_earns_it() {
    let Some(mut b) = owner("ct-late-fee").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 });
    let base = company(&mut b, "Falcon Services LLC", calendar).await;
    let buyer = customer(&mut b, &base, "Emirates Buyer").await;
    let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-01-10", "currency": "AED",
        "period_start": "2025-10-01", "period_end": "2025-12-31", "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Fee", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "600000",
                    "tax_category": "S" }] });
    let id = b.ok("POST", &format!("{base}/invoices"), Some(draft)).await["id"].as_str().unwrap().to_string();
    b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
    let parties = json!({ "parties": [{ "name": "Emirates Buyer", "customer_id": buyer, "country": "AE",
                                        "basis": "ownership", "related_party": true }] });
    let p = b.ok("PUT", &format!("{base}/ct-profile/related-parties"), Some(parties)).await;
    let key = format!("{}:services", p["related_parties"][0]["id"].as_str().unwrap());
    let [first, second] = ["2025", "2026"].map(|y| format!("{base}/filings/ct/{y}-01-01"));
    for (worth, taxable, tax) in [("500000", "500000.00", "11250.00"), ("1000000", "1000000.00", "56250.00")] {
        let value = json!({ "method": "cup", "market_income": worth, "downward_approved": true });
        b.ok("PUT", &format!("{first}/classification"), Some(json!({ "tp_values": { key.as_str(): value } }))).await;
        let f = b.ok("GET", &first, None).await;
        assert_eq!((f["ct"]["taxable_income"].as_str(), f["ct"]["tax_due"].as_str()), (Some(taxable), Some(tax)));
        assert_eq!(f["ct"]["transfer_pricing"]["across"], json!([id]));
        assert_eq!(b.ok("GET", &second, None).await["ct"]["income_before_losses"], "0.00", "{worth}");
    }
    file(&mut b, &first, "2026-06-30").await;
    let f = b.ok("GET", &second, None).await;
    assert_eq!((&f["ct"]["income_before_losses"], &f["ct"]["transfer_pricing"]["rows"]), (&json!("0.00"), &json!([])));
}

/// AED 1,000,000 billed by the owner or a related party in December 2026 and worth 600,000: the excess is added back
/// with what each period deducts (CT Law Art. 36(1)). The schedule of 2026 shows the whole 400,000.
/// a) an asset of two years deducts nothing until its book value is down to 600,000 (MD 134/2023 Art. 3(1)(a), 3(3)):
///    the 41,666.67 of December and 358,333.33 of the 500,000.04 of 2027 are added back;
/// b) the rent of 2027: nothing in 2026, 400,000 in 2027;
/// c) the same with 2026 filed under Small Business Relief: 2027 still reads the share from that return;
/// d) on the cash basis, paid in January 2027: nothing in 2026, 400,000 in 2027.
#[tokio::test]
async fn the_excess_over_market_value_follows_the_deduction() {
    let Some(mut b) = owner("ct-timing").await else { return };
    let rent = json!({ "category": "rent", "service_start": "2027-01-01", "service_end": "2027-12-31" });
    let asset = json!({ "date": "2026-12-01", "capitalize": true, "useful_life_months": 24 });
    let unpaid = json!({ "due_date": "2027-01-31" });
    let nil = json!({ "adjustments": {}, "ct": {} });
    let relief = json!({ "adjustments": {}, "ct": {}, "sbr_elected": true });
    let cash = json!({ "adjustments": {}, "ct": { "basis": "cash" } });
    for (case, bill, related, revenue, options, before, taxable, tax) in [
        // 1,000,000 - 41,666.67 + 41,666.67; 1,000,000 - 500,000.04 + 358,333.33
        (
            "asset",
            &asset,
            true,
            ["1000000", "1000000"],
            [&nil, &nil],
            ["1000000.00", "858333.29"],
            "858333.29",
            "43500.00",
        ),
        (
            "rent",
            &rent,
            false,
            ["2000000", "2000000"],
            [&nil, &nil],
            ["2000000.00", "1400000.00"],
            "1400000.00",
            "92250.00",
        ),
        (
            "relief",
            &rent,
            false,
            ["2000000", "3000000"],
            [&relief, &nil],
            ["2000000.00", "2400000.00"],
            "2400000.00",
            "182250.00",
        ),
        (
            "cash",
            &unpaid,
            false,
            ["2000000", "2000000"],
            [&cash, &cash],
            ["2000000.00", "1400000.00"],
            "1400000.00",
            "92250.00",
        ),
    ] {
        let (base, party, bill) = paid_to_the_owner(&mut b, revenue, bill.clone(), related).await;
        let [first, second] = ["2026", "2027"].map(|y| format!("{base}/filings/ct/{y}-01-01"));
        let key = if related { format!("{party}:assets") } else { format!("{party}:connected") };
        let values = json!({ "tp_values": { key: { "method": "cup", "market_expenditure": "600000" } } });
        b.ok("PUT", &format!("{first}/classification"), Some(values)).await;
        for (ct, body) in [&first, &second].into_iter().zip(options) {
            b.ok("PUT", ct, Some(body.clone())).await;
        }
        if case == "cash" {
            let paid = json!({ "date": "2027-01-15", "amount": "1000000", "method": "bank_transfer" });
            b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(paid)).await;
        }
        let f = b.ok("GET", &first, None).await;
        assert_eq!(f["ct"]["transfer_pricing"]["upward"], "400000.00", "{case}: the disclosure stays on the document");
        assert_eq!(f["ct"]["income_before_losses"], before[0], "{case} 2026: {}", f["ct"]["add_backs"]);
        if case == "asset" {
            assert_eq!(f["ct"]["add_backs"]["transfer_pricing"], "41666.67");
            assert_eq!(f["ct"]["tax_due"], "56250.00");
        }
        let check = |f: &Value, when: &str| {
            let c = &f["ct"];
            assert_eq!(c["income_before_losses"], before[1], "{case} 2027 {when}: {}", c["add_backs"]);
            assert_eq!(
                (c["taxable_income"].as_str(), c["tax_due"].as_str()),
                (Some(taxable), Some(tax)),
                "{case} {when}"
            );
        };
        check(&b.ok("GET", &second, None).await, "after an open return");
        file(&mut b, &first, "2027-01-20").await;
        let f = b.ok("GET", &second, None).await;
        check(&f, "after a filed return");
        let added = if case == "asset" { "358333.33" } else { "400000.00" };
        assert_eq!(f["ct"]["transfer_pricing"]["applied"], json!({ "upward": added, "downward": "0.00" }), "{case}");
        assert_eq!(b.ok("GET", &first, None).await["changed_since_approval"], false, "{case}");
    }
}

/// AED 100,000 for a service of December 2026, invoiced by the owner on 5 January 2027 and worth 60,000 (CT Law Arts. 28,
/// 36(1)): 2026 deducts it, so its schedule holds the bill and its 40,000 are added back there. 2027 holds it nowhere, also
/// once 2026 is filed. The same bill entered after that is in 2027's schedule, and the filed return keeps what it had.
#[tokio::test]
async fn a_service_billed_later_is_in_the_schedule_of_its_year() {
    let Some(mut b) = owner("ct-accrued").await else { return };
    let late = json!({ "date": "2027-01-05", "net_amount": "100000", "service_start": "2026-12-01", "service_end": "2026-12-31" });
    let (base, party, bill) = paid_to_the_owner(&mut b, ["1000000", "1000000"], late.clone(), false).await;
    let [first, second] = ["2026", "2027"].map(|y| format!("{base}/filings/ct/{y}-01-01"));
    let held = async |b: &mut Browser, ct: &str| -> Vec<String> {
        let c = b.ok("GET", &format!("{ct}/classification"), None).await;
        c["related"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!((held(&mut b, &first).await, held(&mut b, &second).await), (vec![bill.clone()], vec![]));
    let values = json!({ "tp_values": { format!("{party}:connected"): { "market_expenditure": "60000" } } });
    b.ok("PUT", &format!("{first}/classification"), Some(values)).await;
    let f = b.ok("GET", &first, None).await;
    // 1,000,000 - 100,000 + 40,000; (940,000 - 375,000) x 9%.
    assert_eq!(
        (f["ct"]["taxable_income"].as_str(), f["ct"]["tax_due"].as_str()),
        (Some("940000.00"), Some("50850.00"))
    );
    assert_eq!(f["ct"]["transfer_pricing"]["across"], json!([bill]));
    let next = b.ok("GET", &second, None).await;
    assert_eq!(next["ct"]["taxable_income"], "1000000.00");
    file(&mut b, &first, "2027-01-20").await;
    assert_eq!(b.ok("GET", &first, None).await["changed_since_approval"], false);
    assert_eq!((held(&mut b, &first).await, held(&mut b, &second).await), (vec![bill.clone()], vec![]));
    let mut again = json!({ "supplier_name": "Omar", "supplier_country": "AE", "description": "Cost", "document_number": "2",
                            "category": "professional_fees", "currency": "AED", "vat_amount": "0", "treatment": "zero",
                            "recoverable_percent": "100" });
    again.as_object_mut().unwrap().extend(late.as_object().unwrap().clone());
    let again = b.ok("POST", &format!("{base}/expenses"), Some(again)).await["id"].as_str().unwrap().to_string();
    assert_eq!((held(&mut b, &first).await, held(&mut b, &second).await), (vec![bill], vec![again]));
}

/// A machine bought from a related party for AED 1,000,000, worth 1,250,000 and scrapped in the same year (MD 134/2023 Art.
/// 3(1)(b)): the 250,000 come off only once the seller's tax on them is confirmed. 2,000,000 - 1,000,000 = 1,000,000 before,
/// 750,000 after; (750,000 - 375,000) x 9%.
#[tokio::test]
async fn an_asset_below_market_value_waits_for_the_sellers_tax() {
    let Some(mut b) = owner("ct-seller-tax").await else { return };
    let machine = json!({ "date": "2026-01-01", "capitalize": true, "useful_life_months": 120 });
    let (base, party, bill) = paid_to_the_owner(&mut b, ["2000000", "1000000"], machine, true).await;
    let assets = format!("{base}/ledger/fixed-assets");
    let asset = json!({ "name": "Machine", "residual": "0", "useful_life_months": 120, "disposed": "2026-06-30", "proceeds": "0" });
    b.ok("PUT", &format!("{assets}/{bill}"), Some(asset)).await;
    let ct = format!("{base}/filings/ct/2026-01-01");
    for (confirmed, unconfirmed, taxable, tax) in
        [(false, json!("250000.00"), "1000000.00", "56250.00"), (true, Value::Null, "750000.00", "33750.00")]
    {
        let value = json!({ "method": "cup", "market_expenditure": "1250000", "downward_approved": true, "seller_taxed": confirmed });
        let values = json!({ "tp_values": { format!("{party}:assets"): value } });
        b.ok("PUT", &format!("{ct}/classification"), Some(values)).await;
        let f = b.ok("GET", &ct, None).await;
        assert_eq!(f["ct"]["transfer_pricing"]["rows"][0]["unconfirmed"], unconfirmed);
        assert_eq!((f["ct"]["taxable_income"].as_str(), f["ct"]["tax_due"].as_str()), (Some(taxable), Some(tax)));
    }
}

/// Corporate Tax is not deductible whatever expense account holds it (CT Law Art. 33(6)): 2026 filed on 1,000,000 and
/// corrected by +200,000 books 18,000 on 6700; then by -100,000, 9,000 back; a journal sets 5,000 more against 2600.
/// 2027 earns 1,000,000: its profit is 986,000 and its taxable income 1,000,000.
#[tokio::test]
async fn corporate_tax_booked_to_another_account_is_added_back() {
    let Some(mut b) = owner("ct-booked").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut b, "Falcon Trading LLC", calendar).await;
    for entry in [
        journal("2026-02-01", "1010", "4000", "1000000"),
        journal("2027-02-01", "1010", "4000", "1000000"),
        journal("2027-03-01", "6700", "2600", "5000"),
    ] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(entry)).await;
    }
    let [ct26, ct27] = ["2026", "2027"].map(|y| format!("{base}/filings/ct/{y}-01-01"));
    file(&mut b, &ct26, "2027-01-05").await;
    for (amount, on) in [("200000", "2027-01-10"), ("-100000", "2027-01-11")] {
        let body = json!({ "rows": [{ "box": "taxable_income", "amount": amount }], "reason": "Left out",
                           "aware_on": on, "book_to": "6700" });
        let vd = b.ok("POST", &format!("{ct26}/disclosures"), Some(body)).await;
        let path = format!("{base}/disclosures/{}", vd["id"].as_str().unwrap());
        b.ok("POST", &format!("{path}/approve"), None).await;
        let sent =
            json!({ "reference": format!("VD-{on}"), "submitted_on": on, "tax_assessment": { "issued": false } });
        b.ok("POST", &format!("{path}/submit"), Some(sent)).await;
    }
    let f = b.ok("GET", &ct27, None).await;
    assert_eq!(f["ct"]["accounting_profit"], "986000.00", "{}", f["ct"]["pnl"]);
    assert_eq!(f["ct"]["add_backs"]["corporate_tax"], "14000.00", "{}", f["ct"]["add_backs"]);
    assert_eq!(f["ct"]["taxable_income"], "1000000.00");
}

/// A Qualifying Free Zone Person with nothing taxable makes no tax loss: 0.00, on the return and in its file.
#[tokio::test]
async fn a_loss_of_nothing_has_no_sign() {
    let Some(mut b) = owner("fz-zero").await else { return };
    let (base, fz, _) = free_zone(&mut b).await;
    sell(&mut b, &base, &fz, "2024-03-01", "100000").await;
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2024-06-30", "6300", "1010", "400000"))).await;
    let ct = format!("{base}/filings/ct/2024-01-01");
    let f = b.ok("GET", &ct, None).await;
    assert_eq!((&f["ct"]["accounting_profit"], &f["ct"]["losses"]["created"]), (&json!("-300000.00"), &json!("0.00")));
    assert!(!f.to_string().contains("\"-0.00\""), "{f}");
    let csv = String::from_utf8(download(&b, &format!("{ct}/export?format=csv")).await).unwrap();
    assert!(csv.contains("\"losses.created\",\"0.00\"") && !csv.contains("\"-0.00\""), "{csv}");
}

/// An impairment of 100,000 of a qualifying foreign holding, on an account of the realisation basis, leaves taxable income
/// once, whichever of the exemption (CT Law Art. 23(5)(d)) and the election (Art. 20(3)) hold it: 900,000 of profit is
/// taxed on 1,000,000 (56,250). Nor does the user's own exempt income take out a gain the election does.
#[tokio::test]
async fn an_impairment_leaves_taxable_income_once() {
    let Some(mut b) = owner("ct-impair-once").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    for (code, name, kind) in [("7410", "Impairment of investments", "expense"), ("4910", "Fair value gains", "income")]
    {
        let account = json!({ "code": code, "name": name, "type": kind });
        b.ok("POST", &format!("{base}/ledger/accounts"), Some(account)).await;
    }
    for entry in [journal("2026-03-01", "1010", "4000", "1000000"), journal("2026-12-31", "7410", "2610", "100000")] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(entry)).await;
    }
    let holding = json!({ "name": "Gulf Logistics SA", "country": "SA", "percent": "10", "acquired_on": "2023-01-01",
                          "tax_rate": "20", "rights_5": true, "asset_test": true });
    let register = json!({ "participations": [holding] });
    let p = b.ok("PUT", &format!("{base}/ct-profile/participations"), Some(register)).await;
    let ct = format!("{base}/filings/ct/2026-01-01");
    let row = json!([{ "participation": p["participations"][0]["id"], "kind": "impairment", "date": "2026-12-31",
                       "amount": "-100000" }]);
    let number = |v: &Value| v.as_str().unwrap().parse::<f64>().unwrap();
    for (elected, rows, exempt, unrealised) in [
        (false, &row, -100_000.0, None),
        (true, &row, -100_000.0, Some(0.0)),
        (true, &json!([]), 0.0, Some(-100_000.0)),
    ] {
        let mut profile = json!({ "resident": true });
        if elected {
            profile["realisation"] =
                json!({ "option": "fair_value", "from": "2026-01-01", "accounts": ["7410", "4910"] });
        }
        b.ok("PUT", &format!("{base}/ct-profile"), Some(profile)).await;
        let body = json!({ "adjustments": {}, "ct": { "participation_income": rows } });
        let f = b.ok("PUT", &ct, Some(body)).await;
        let r = &f["ct"];
        assert_eq!(
            (&r["income_before_losses"], &r["tax_due"]),
            (&json!("1000000.00"), &json!("56250.00")),
            "{elected} {rows}: {r}"
        );
        assert_eq!(r["participations"]["exempt"].as_str().map_or(0.0, |x| x.parse().unwrap()), exempt);
        assert_eq!(r["realisation"].get("unrealised").map(number), unrealised, "{}", r["realisation"]);
        let line = &r["participations"]["lines"][0];
        assert_eq!(line["election"].as_bool(), (elected && exempt != 0.0).then_some(true), "{line}");
    }
    // Unrealised gains of 40,000 on another investment net the account to 60,000: the impairment is still its entry, and the
    // gain is taken out as unrealised.
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-12-31", "2610", "7410", "40000"))).await;
    let body = json!({ "adjustments": {}, "ct": { "participation_income": row } });
    let f = b.ok("PUT", &ct, Some(body)).await;
    let r = &f["ct"];
    assert_eq!((&r["income_before_losses"], &r["tax_due"]), (&json!("1000000.00"), &json!("56250.00")), "{r}");
    assert_eq!(
        (number(&r["participations"]["exempt"]), number(&r["realisation"]["unrealised"])),
        (-100_000.0, 40_000.0)
    );
    assert!(!has_check(&f, "ct_participation_unrealised"), "{}", f["checks"]);
    // A gain of 50,000 on the election's account: of the 1,050,000 of income, the user's row can take out 1,000,000.
    b.ok("POST", &format!("{base}/ledger/journals"), Some(journal("2026-12-31", "2610", "4910", "50000"))).await;
    let body = json!({ "adjustments": { "exempt_income": "5000000" }, "ct": {} });
    assert_eq!(b.ok("PUT", &ct, Some(body)).await["ct"]["exempt_income"], "1000000.00");
}

/// A 10% holding in an unrelated foreign company fails the asset test in 2024 (MD 116/2023), so its impairment of 100,000
/// is deducted; from 2025 it qualifies (MD 302/2024). Of a dividend of 150,000 in 2025 only 50,000 is exempt (CT Law Art.
/// 23(6)(b)): 1,000,000 of profit pays 9% of 950,000 - 375,000, 51,750, before and after 2024 is filed. In 2026 nothing is
/// left to take back.
#[tokio::test]
async fn an_impairment_deducted_before_is_taken_back() {
    let Some(mut b) = owner("ct-impair-back").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2024-01-01", "ct_year_end_month": 12 });
    let base = company(&mut b, "Falcon Holdings LLC", calendar).await;
    let account = json!({ "code": "7410", "name": "Impairment of investments", "type": "expense" });
    b.ok("POST", &format!("{base}/ledger/accounts"), Some(account)).await;
    for entry in [
        journal("2024-03-01", "1010", "4000", "1000000"),
        journal("2024-12-31", "7410", "2610", "100000"),
        journal("2025-03-01", "1010", "4000", "850000"),
        journal("2025-06-30", "1010", "4100", "150000"),
        journal("2026-06-30", "1010", "4100", "100000"),
    ] {
        b.ok("POST", &format!("{base}/ledger/journals"), Some(entry)).await;
    }
    let holding = json!({ "name": "Thames Ltd", "country": "GB", "percent": "10", "acquired_on": "2022-01-01",
                          "tax_rate": "25", "rights_5": true, "asset_test": false, "related_party": false });
    let register = json!({ "participations": [holding] });
    let p = b.ok("PUT", &format!("{base}/ct-profile/participations"), Some(register)).await;
    let ct = |year: u16| format!("{base}/filings/ct/{year}-01-01");
    for (year, kind, day, amount) in [
        (2024, "impairment", "2024-12-31", "-100000"),
        (2025, "dividend", "2025-06-30", "150000"),
        (2026, "dividend", "2026-06-30", "100000"),
    ] {
        let row = json!({ "participation": p["participations"][0]["id"], "kind": kind, "date": day, "amount": amount });
        b.ok("PUT", &ct(year), Some(json!({ "adjustments": {}, "ct": { "participation_income": [row] } }))).await;
    }
    let f24 = b.ok("GET", &ct(2024), None).await;
    assert_eq!(f24["ct"]["participations"]["lines"][0]["reason"], "asset_test");
    assert_eq!(f24["ct"]["tax_due"], "47250.00");
    for filed in [false, true] {
        if filed {
            file(&mut b, &ct(2024), "2025-06-30").await;
        }
        let f25 = b.ok("GET", &ct(2025), None).await;
        let line = &f25["ct"]["participations"]["lines"][0];
        assert_eq!(
            (&line["recaptured"], &line["exempt_portion"], &f25["ct"]["tax_due"]),
            (&json!("100000.00"), &json!("50000.00"), &json!("51750.00")),
            "{filed} {line}"
        );
        let f26 = b.ok("GET", &ct(2026), None).await;
        let line = &f26["ct"]["participations"]["lines"][0];
        assert_eq!((line["exempt"].as_bool(), &line["recaptured"]), (Some(true), &Value::Null), "{filed} {line}");
        assert!(!has_check(&f26, "ct_filed_return_impairment"));
    }
}

/// 1,000,000 of sales, 14,000 of client dinners by journal on 6500 and 50,000 of dividends on 4100. Half of the dinners is
/// added back (CT Law Art. 32), the dividend has its own line of the accounting schedule, a closing entry is named until
/// it is reversed on its day, and a filed mark repeated says the return is filed.
#[tokio::test]
async fn a_return_from_journals_alone() {
    let rows = [
        ("2025-03-01", "1010", "4000", "1000000"),
        ("2025-04-01", "6500", "1010", "14000"),
        ("2025-06-30", "1010", "4100", "50000"),
    ];
    let Some((mut b, base)) = traded("ct-journals", &rows).await else { return };
    let register = json!({ "participations": [{ "name": "Gulf", "country": "AE", "percent": "1",
                                                "acquired_on": "2024-01-02" }] });
    let p = b.ok("PUT", &format!("{base}/ct-profile/participations"), Some(register)).await;
    let ct = format!("{base}/filings/ct/2025-01-01");
    let income = json!([{ "participation": p["participations"][0]["id"], "date": "2025-06-30", "kind": "dividend",
                          "amount": "50000" }]);
    let f = b.ok("PUT", &ct, Some(json!({ "ct": { "participation_income": income } }))).await;
    let backs = &f["ct"]["add_backs"];
    assert_eq!(
        (&backs["client_entertainment"], &backs["client_entertainment_addback"], &f["ct"]["taxable_income"]),
        (&json!("14000.00"), &json!("7000.00"), &json!("993000.00"))
    );
    let line = |f: &Value, key: &str| {
        let lines = f["ct"]["accounting_schedule"]["profit_or_loss"].as_array().unwrap();
        lines.iter().find(|l| l["key"] == key).unwrap()["amount"].clone()
    };
    assert_eq!((line(&f, "dividends"), line(&f, "other_revenue")), (json!("50000.00"), json!("0.00")));
    assert_eq!((line(&f, "client_entertainment"), line(&f, "net_profit")), (json!("14000.00"), json!("1036000.00")));

    let closing = journal("2025-12-31", "4000", "3100", "1000000");
    let id = b.ok("POST", &format!("{base}/ledger/journals"), Some(closing)).await["id"].clone();
    let f = b.ok("GET", &ct, None).await;
    assert_eq!((&f["ct"]["revenue"], check_refs(&f, "ct_closing_entries")), (&json!("50000.00"), json!([id])));
    let undo = format!("{base}/ledger/journals/{}/reverse", id.as_str().unwrap());
    b.ok("POST", &undo, Some(json!({ "date": "2025-12-31" }))).await;
    let f = b.ok("GET", &ct, None).await;
    assert_eq!((&f["ct"]["revenue"], check_refs(&f, "ct_closing_entries")), (&json!("1050000.00"), Value::Null));

    file(&mut b, &ct, "2026-03-01").await;
    let again = json!({ "reference": "CT-2026-03-01", "filed_at": "2026-03-01" });
    let (status, err) = b.call("POST", &format!("{ct}/mark-filed"), Some(again)).await;
    assert_eq!((status.as_u16(), &err["error"]), (409, &json!("already_filed")));
}
