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
