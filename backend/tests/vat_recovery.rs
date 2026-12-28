//! Partial exemption (input tax apportionment, Executive Regulation Art. 55, with its actual-use adjustment and tax
//! year ends), the capital assets scheme (Art. 57-58) and imported goods by customs treatment (Art. 47-50): the VAT
//! 201 boxes, the ledger and the FAF (FTA checklist gaps 16 and 17, docs/TAX-FILING.md). `DATABASE_URL_TEST=postgres://… cargo test --test vat_recovery`.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";
const TRN: &str = "100765432100003";

fn dec(v: &str) -> Decimal {
    v.parse().unwrap()
}

/// A VAT-registered company on calendar quarters (tax years April to March, Art. 55(1)(c)).
async fn setup() -> Option<(Browser, String)> {
    setup_keyed().await.map(|(b, base, _)| (b, base))
}

/// `setup`, with the company's recovery key.
async fn setup_keyed() -> Option<(Browser, String, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(common::later_filings(AppState::new(db, test_config(url))));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha Owner", &format!("owner-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Holdings LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let made = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
    let base = format!("/api/companies/{}", made["company"]["id"].as_str().unwrap());
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    Some((owner, base, made["recovery_key"].as_str().unwrap().to_string()))
}

fn purchase(date: &str, net: &str, vat: &str, attribution: &str, extra: Value) -> Value {
    let mut e = json!({ "date": date, "supplier_name": "Gulf Supplies LLC", "supplier_trn": TRN, "supplier_country": "AE",
        "description": "Purchase", "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat,
        "treatment": "standard", "recoverable_percent": "100", "attribution": attribution });
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn import(date: &str, net: &str, vat: &str, customs: &str, permit: &str, extra: Value) -> Value {
    let mut e = purchase(
        date,
        net,
        vat,
        "taxable",
        json!({ "supplier_name": "Shenzhen Parts Ltd", "supplier_trn": null, "supplier_country": "CN",
                "category": "cost_of_sales", "treatment": "import_goods", "customs": customs, "permit_no": permit }),
    );
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

/// `(amount, vat, adjustment)` of a VAT 201 box, normalised (`"0"` for 0.00).
fn vat_box(filing: &Value, id: &str) -> (String, String, String) {
    let b = filing["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == id).unwrap();
    let s = |k: &str| b[k].as_str().map(|x| dec(x).normalize().to_string()).unwrap_or_default();
    (s("amount"), s("vat"), s("adjustment"))
}

fn n(v: &Value) -> String {
    v.as_str().map(|x| dec(x).normalize().to_string()).unwrap_or_else(|| v.to_string())
}

/// Debit minus credit of an account in the trial balance.
async fn balance(b: &mut Browser, base: &str, account: &str, as_of: &str) -> Decimal {
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
    // As numbers: "60000.00" and "60000" are the same total.
    let total = |k: &str| dec(tb[k].as_str().unwrap());
    assert_eq!(total("total_debit"), total("total_credit"), "{as_of}");
    tb["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == account)
        .map_or(Decimal::ZERO, |r| dec(r["debit"].as_str().unwrap()) - dec(r["credit"].as_str().unwrap()))
}

async fn post(b: &mut Browser, base: &str, body: Value) -> String {
    b.ok("POST", &format!("{base}/expenses"), Some(body)).await["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn mixed_company_recovers_residual_input_tax_at_the_period_percentage() {
    let Some((mut b, base)) = setup().await else { return };
    let rec = format!("{base}/tax-settings/recovery");
    assert_eq!(
        b.ok("GET", &rec, None).await,
        json!({ "exempt_supplies": false, "special": null, "year_ends": [], "actual_use": [], "ecommerce": [] })
    );
    b.ok("PUT", &rec, Some(json!({ "exempt_supplies": true }))).await;

    // Q2 2026: input tax used only for taxable supplies (100), only for exempt supplies (300) and for both (250,
    // of which 50 is the reverse charge on imported goods).
    post(&mut b, &base, purchase("2026-04-10", "2000", "100", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2026-04-11", "6000", "300", "exempt", json!({}))).await;
    let residual = post(&mut b, &base, purchase("2026-05-02", "4000", "200", "residual", json!({}))).await;
    post(
        &mut b,
        &base,
        import("2026-05-20", "1000", "50", "reverse_charge", "BOE-77", json!({ "attribution": "residual" })),
    )
    .await;
    let (status, err) = b
        .call("POST", &format!("{base}/expenses"), Some(purchase("2026-05-21", "1", "0.05", "mixed", json!({}))))
        .await;
    assert_eq!((status, err["fields"]["attribution"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let r = &f["vat"]["recovery"];
    assert_eq!(
        (r["method"].as_str(), r["basis"].as_str(), r["computed"].as_bool()),
        (Some("standard"), Some("input_tax"), Some(true))
    );
    // 100 / (100 + 300) = 25%, of 250 residual = 62.50 (12.50 of it on the import).
    assert_eq!(
        [
            &r["percent"],
            &r["input_tax"]["taxable"],
            &r["input_tax"]["exempt"],
            &r["input_tax"]["residual"],
            &r["recoverable"],
            &r["recoverable_box10"]
        ]
        .map(n),
        ["25", "100", "300", "250", "62.5", "12.5"]
    );
    assert_eq!(vat_box(&f, "6"), ("1000".into(), "50".into(), String::new()));
    // The amount column holds the full net value behind the VAT recovered (FTA VAT Returns User Guide, boxes 9-10).
    assert_eq!(vat_box(&f, "9"), ("6000".into(), "150".into(), "0".into()), "2000 + 4000; 100 + 25% of 200");
    assert_eq!(vat_box(&f, "10"), ("1000".into(), "12.5".into(), String::new()), "box 10 has no adjustment");
    assert_eq!(vat_box(&f, "13").1, "162.5");
    assert_eq!(vat_box(&f, "14").1, "-112.5");
    assert!(f["checks"].as_array().unwrap().iter().all(|c| c["code"] != "expense_missing_trn"));

    // Ledger: the unrecovered residual tax (187.50) is a cost at the period end; 1300 keeps what the return recovers.
    assert_eq!(balance(&mut b, &base, "7260", "2026-06-29").await, Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "7260", "2026-06-30").await, dec("187.50"));
    assert_eq!(balance(&mut b, &base, "1300", "2026-06-30").await, dec("162.50"));
    assert_eq!(
        balance(&mut b, &base, "7000", "2026-06-30").await,
        dec("12300"),
        "exempt-only input tax is part of the cost"
    );

    // The FAF lists the documents with their VAT; its check reconciles direct and apportioned recovery.
    let faf = b.ok("GET", &format!("{base}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(faf["purchases"]["ok"], true, "{faf}");
    assert_eq!(n(&faf["purchases"]["recoverable_vat"]), "162.5");
    assert_eq!(faf["ledger"]["ok"], true, "{faf}");

    // The return changes as soon as a purchase does: the residual one becomes exempt.
    b.ok(
        "PUT",
        &format!("{base}/expenses/{residual}"),
        Some(purchase("2026-05-02", "4000", "200", "exempt", json!({}))),
    )
    .await;
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(n(&f["vat"]["recovery"]["percent"]), "17", "100 / 600 = 16.67%, rounded");
    assert_eq!(vat_box(&f, "10").1, "8.5");
}

/// The FTA VAT Returns User Guide's box 10 example: 1,000,000 under the reverse charge with half its VAT recoverable is
/// 1,000,000 and 50,000 in box 3, and 1,000,000 and 25,000 in box 10. Recovered at the period's 50% or at a 50% share
/// of its own, and in box 9 too; a purchase that recovers nothing is in neither.
#[tokio::test]
async fn partly_recovered_purchases_report_their_full_net_value() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let abroad = |attribution: &str, extra: Value| {
        let mut e = purchase("2026-02-01", "1000000", "50000", attribution, extra);
        for (k, v) in [("supplier_name", json!("London Advisers Ltd")), ("supplier_trn", Value::Null)] {
            e[k] = v;
        }
        e["supplier_country"] = json!("GB");
        e["treatment"] = json!("reverse_charge");
        e
    };
    // Q1: 50 / (50 + 50) = 50% of the residual tax.
    post(&mut b, &base, purchase("2026-01-05", "1000", "50", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2026-01-06", "1000", "50", "exempt", json!({}))).await;
    post(&mut b, &base, abroad("residual", json!({}))).await;
    post(&mut b, &base, purchase("2026-02-02", "10000", "500", "residual", json!({}))).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(n(&q1["vat"]["recovery"]["percent"]), "50", "{}", q1["vat"]["recovery"]);
    assert_eq!(vat_box(&q1, "3"), ("1000000".into(), "50000".into(), String::new()));
    assert_eq!(vat_box(&q1, "10"), ("1000000".into(), "25000".into(), String::new()));
    assert_eq!(vat_box(&q1, "9"), ("11000".into(), "300".into(), "0".into()), "1000 + 10000; 50 + 250");
    // Q2: a share of its own, and one that recovers nothing.
    let mut half = abroad("taxable", json!({ "recoverable_percent": "50" }));
    half["date"] = json!("2026-04-10");
    post(&mut b, &base, half).await;
    post(&mut b, &base, purchase("2026-04-11", "2000", "100", "taxable", json!({ "recoverable_percent": "50" }))).await;
    post(&mut b, &base, purchase("2026-04-12", "3000", "150", "taxable", json!({ "recoverable_percent": "0" }))).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&q2, "10"), ("1000000".into(), "25000".into(), String::new()));
    assert_eq!(vat_box(&q2, "9"), ("2000".into(), "50".into(), "0".into()));
}

#[tokio::test]
async fn exempt_only_company_recovers_nothing() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "individual", "name": "Tenant One", "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let inv = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-07-05", "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [{ "description": "Residential rent", "item_type": "S", "quantity": "1",
                "unit_code": "C62", "unit_price": "50000", "tax_category": "E", "exemption_code": "DL8.46.2" }] })),
        )
        .await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", inv["id"].as_str().unwrap()), None).await;
    post(&mut b, &base, purchase("2026-07-10", "1000", "50", "exempt", json!({}))).await;
    post(&mut b, &base, purchase("2026-08-10", "2000", "100", "exempt", json!({}))).await;

    let f = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&f, "5").0, "50000");
    assert_eq!(vat_box(&f, "9"), ("0".into(), "0".into(), "0".into()));
    assert_eq!(vat_box(&f, "14").1, "0");
    let r = &f["vat"]["recovery"];
    assert_eq!([&r["percent"], &r["input_tax"]["exempt"], &r["input_tax"]["residual"]].map(n), ["0", "150", "0"]);
    assert_eq!(balance(&mut b, &base, "1300", "2026-09-30").await, Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "7000", "2026-09-30").await, dec("3150"), "the VAT is a cost");
    assert_eq!(balance(&mut b, &base, "7260", "2026-09-30").await, Decimal::ZERO);
}

#[tokio::test]
async fn annual_adjustment_in_the_first_return_of_the_next_tax_year() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    // Tax year April 2025 to March 2026. Q2 2025: 100 / 200 = 50% of 100. Q3 2025: 300 / 300 = 100% of 100.
    for (date, vat, attribution) in [
        ("2025-04-10", "100", "taxable"),
        ("2025-04-11", "100", "exempt"),
        ("2025-05-12", "100", "residual"),
        ("2025-07-10", "300", "taxable"),
        ("2025-08-12", "100", "residual"),
    ] {
        let net = (dec(vat) * dec("20")).to_string();
        post(&mut b, &base, purchase(date, &net, vat, attribution, json!({}))).await;
    }
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2025-04-01"), None).await;
    assert_eq!(
        (n(&q2["vat"]["recovery"]["percent"]), n(&q2["vat"]["recovery"]["recoverable"])),
        ("50".into(), "50".into())
    );
    assert!(q2["vat"]["recovery"]["annual"].is_null());

    // The year: 400 / 500 = 80% of 200 = 160, against 150 recovered: 10 more, in box 9's adjustment column.
    let path = format!("{base}/filings/vat/2026-04-01");
    let f = b.ok("GET", &path, None).await;
    let w = &f["vat"]["recovery"]["annual"];
    assert_eq!(
        [&w["year_start"], &w["year_end"]].map(|x| x.as_str().unwrap().to_string()),
        ["2025-04-01".to_string(), "2026-03-31".to_string()]
    );
    assert_eq!(
        [&w["percent"], &w["recovered"], &w["recoverable"], &w["adjustment"]].map(n),
        ["80", "150", "160", "10"]
    );
    assert_eq!(vat_box(&f, "9").2, "10");
    assert_eq!(vat_box(&f, "11").2, "10");
    assert_eq!(vat_box(&f, "13").1, "10");
    // A manual box 9 adjustment adds to it; the wash-up is never stored as one.
    let f = b.ok("PUT", &path, Some(json!({ "adjustments": { "9": "5" } }))).await;
    assert_eq!((vat_box(&f, "9").2, n(&f["adjustments"]["9"])), ("15".into(), "5".into()));

    // Ledger: 50 not recovered in Q2 2025, 0 in Q3, then 10 back on the first day of the next tax year.
    assert_eq!(balance(&mut b, &base, "7260", "2026-03-31").await, dec("50"));
    assert_eq!(balance(&mut b, &base, "7260", "2026-04-01").await, dec("40"));
    assert_eq!(balance(&mut b, &base, "1300", "2026-04-01").await, dec("560"), "400 + 200 - 50 + 10");
}

#[tokio::test]
async fn special_method_approved_by_the_fta() {
    let Some((mut b, base)) = setup().await else { return };
    let rec = format!("{base}/tax-settings/recovery");
    let special = |kind: &str, percent: &str, from: &str| json!({ "exempt_supplies": true, "special": { "kind": kind, "reference": "FTA/ITA/2026/123", "percent": percent, "from": from } });
    for (body, field, code) in [
        (special("specified", "30.5", "2026-07-01"), "special.percent", "invalid_decimal"),
        (special("specified", "30", "2026-07-02"), "special.from", "invalid"),
        (special("guess", "30", "2026-07-01"), "special.kind", "invalid"),
        (
            json!({ "special": { "kind": "specified", "reference": "", "percent": "30", "from": "2026-07-01" } }),
            "special.reference",
            "required",
        ),
    ] {
        let (status, err) = b.call("PUT", &rec, Some(body)).await;
        assert_eq!((status, err["fields"][field].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)), "{err}");
    }
    let saved = b.ok("PUT", &rec, Some(special("specified", "30", "2026-07-01"))).await;
    assert_eq!(saved["special"]["reference"], "FTA/ITA/2026/123");

    post(&mut b, &base, purchase("2026-05-10", "2000", "100", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2026-05-11", "2000", "100", "exempt", json!({}))).await;
    post(&mut b, &base, purchase("2026-05-12", "2000", "100", "residual", json!({}))).await;
    post(&mut b, &base, purchase("2026-08-12", "2000", "100", "residual", json!({}))).await;
    let q2 = &b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await["vat"]["recovery"];
    assert_eq!((q2["method"].as_str(), n(&q2["percent"])), (Some("standard"), "50".into()), "before the approval");
    let q3 = &b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await["vat"]["recovery"];
    assert_eq!(
        (q3["method"].as_str(), q3["reference"].as_str(), n(&q3["percent"]), n(&q3["recoverable"])),
        (Some("specified"), Some("FTA/ITA/2026/123"), "30".into(), "30".into())
    );
    assert_eq!(balance(&mut b, &base, "7260", "2026-09-30").await, dec("120"), "50 in Q2, 70 in Q3");

    // Closed books keep their figures: the approval cannot reach back into them.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-06-30" }))).await;
    let (status, err) = b.call("PUT", &rec, Some(special("alternative", "40", "2026-04-01"))).await;
    assert_eq!(
        (status, err["fields"]["special.from"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("period_locked"))
    );
    b.ok("PUT", &rec, Some(special("alternative", "40", "2026-07-01"))).await;
    let q3 = &b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await["vat"]["recovery"];
    assert_eq!((q3["method"].as_str(), n(&q3["recoverable"])), (Some("alternative"), "40".into()));
    // Renewed from October at 70%: the periods of the old approval, closed, keep it.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-09-30" }))).await;
    let saved = b.ok("PUT", &rec, Some(special("specified", "70", "2026-10-01"))).await;
    assert_eq!(
        (&saved["earlier_special"][0]["percent"], &saved["earlier_special"][0]["until"]),
        (&json!("40"), &json!("2026-09-30"))
    );
    post(&mut b, &base, purchase("2026-10-12", "2000", "100", "residual", json!({}))).await;
    for (start, recovered) in [("2026-07-01", "40"), ("2026-10-01", "70")] {
        let r = &b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await["vat"]["recovery"];
        assert_eq!(n(&r["recoverable"]), recovered, "{start}");
    }
    let history = b.ok("GET", &format!("{base}/history/tax_settings/{}", base.rsplit('/').next().unwrap()), None).await;
    let fields: Vec<&str> = history
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["changes"].as_array().unwrap())
        .filter_map(|c| c["field"].as_str())
        .collect();
    assert!(fields.contains(&"recovery.special.percent"), "{history}");
}

#[tokio::test]
async fn imported_goods_by_customs_treatment() {
    let Some((mut b, base)) = setup().await else { return };
    // A registered importer's reverse charge; VAT paid at customs; goods into a customs warehouse; their release.
    post(&mut b, &base, import("2026-07-05", "10000", "500", "reverse_charge", "BOE-1", json!({}))).await;
    post(&mut b, &base, import("2026-07-06", "2000", "100", "paid_at_customs", "BOE-2", json!({}))).await;
    let (status, err) = b
        .call(
            "POST",
            &format!("{base}/expenses"),
            Some(import("2026-07-07", "5000", "250", "suspended", "BOE-3", json!({}))),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["vat_amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let suspended = post(&mut b, &base, import("2026-07-07", "5000", "0", "suspended", "BOE-3", json!({}))).await;
    let release = |extra: Value| import("2026-08-20", "5200", "260", "reverse_charge", "BOE-4", extra);
    let (status, err) = b
        .call(
            "POST",
            &format!("{base}/expenses"),
            Some(release(json!({ "customs_release": true, "capitalize": true, "useful_life_months": 60 }))),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["customs_release"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let released = b.ok("POST", &format!("{base}/expenses"), Some(release(json!({ "customs_release": true })))).await;
    assert_eq!(
        (released["customs"].as_str(), released["customs_release"].as_bool(), n(&released["totals"]["total_aed"])),
        (Some("reverse_charge"), Some(true), "0".into())
    );

    let f = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&f, "6"), ("15200".into(), "760".into(), String::new()), "reverse charge and the release");
    assert_eq!(vat_box(&f, "9"), ("2000".into(), "100".into(), "0".into()), "VAT paid at customs");
    assert_eq!(vat_box(&f, "10"), ("15200".into(), "760".into(), String::new()));
    assert_eq!(vat_box(&f, "14").1, "-100");
    assert!(f["vat"]["recovery"].is_null(), "no partial exemption, nothing changes");
    let info = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "expense_import_suspended").unwrap();
    assert_eq!(info["refs"], json!([suspended]));

    // Ledger: the goods' cost once (the release books VAT only), customs VAT paid from the bank.
    assert_eq!(balance(&mut b, &base, "5000", "2026-09-30").await, dec("17000"), "10000 + 2000 + 5000");
    assert_eq!(balance(&mut b, &base, "1300", "2026-09-30").await, dec("860"));
    assert_eq!(balance(&mut b, &base, "2100", "2026-09-30").await, dec("-760"), "self-assessed import VAT owed");
    assert_eq!(balance(&mut b, &base, "1010", "2026-09-30").await, dec("-17100"), "10000 + 2100 + 5000");

    // FAF: every import with its permit; reverse charge RC, paid at customs SR, suspended OS.
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-07-01&to=2026-09-30"), None).await;
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
    let rows: Vec<(String, String, String)> = faf["content"]
        .as_str()
        .unwrap()
        .split("\r\n")
        .skip_while(|l| *l != "PurcDataStart")
        .skip(1)
        .take_while(|l| !l.starts_with("PurcDataEnd"))
        .map(|l| {
            let c: Vec<&str> = l.split(',').collect();
            (c[4].to_string(), c[8].to_string(), c[9].to_string())
        })
        .collect();
    assert_eq!(
        rows,
        [("BOE-1", "500.00", "RC"), ("BOE-2", "100.00", "SR"), ("BOE-3", "0.00", "OS"), ("BOE-4", "260.00", "RC")]
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
    );

    // The dashboard counts the goods once too (its 12 months reach back to these dates until mid-2027).
    let dash = b.ok("GET", &format!("{base}/dashboard"), None).await;
    let month =
        |m: &str| dash["monthly"].as_array().unwrap().iter().find(|x| x["month"] == m).map(|x| n(&x["expenses"]));
    for (m, want) in [("2026-07", "17000"), ("2026-08", "0")] {
        assert!(month(m).is_none_or(|got| got == want), "{m}: {dash}");
    }
}

#[tokio::test]
async fn supplies_based_percentage_from_tax_years_after_october_2027() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let line = |price: &str, category: &str| {
        let mut l = json!({ "description": "Supply", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price, "tax_category": category });
        if category == "E" {
            l["exemption_code"] = json!("DL8.46.1");
        }
        l
    };
    // The 1000 sells a van of the fixed asset register: capital assets stay out of the percentage.
    let van = b
        .ok(
            "POST",
            &format!("{base}/ledger/fixed-assets"),
            Some(json!({ "name": "Van", "acquired": "2026-01-10", "cost": "50000", "useful_life_months": 60, "paid_from": "1010" })),
        )
        .await;
    let mut van_line = line("1000", "S");
    van_line["asset_id"] = van["id"].clone();
    let inv = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2028-05-10", "issue_date_reason": "Issued on paper during an outage", "currency": "AED",
                "payment_means": "30", "transaction_flags": "00000000",
                "lines": [line("6000", "S"), van_line, line("2000", "E")] }),
            ),
        )
        .await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", inv["id"].as_str().unwrap()), None).await;
    // Directly attributable input tax no longer decides: 6000 / (6000 + 2000) = 75%.
    post(&mut b, &base, purchase("2028-05-12", "2000", "100", "exempt", json!({}))).await;
    post(&mut b, &base, purchase("2028-05-12", "2000", "100", "residual", json!({}))).await;
    let r = &b.ok("GET", &format!("{base}/filings/vat/2028-04-01"), None).await["vat"]["recovery"];
    assert_eq!(r["basis"], "supplies");
    assert_eq!(
        [
            &r["supplies"]["taxable"],
            &r["supplies"]["total"],
            &r["supplies"]["capital_assets"],
            &r["percent"],
            &r["recoverable"]
        ]
        .map(n),
        ["6000", "8000", "1000", "75", "75"]
    );
    // A transfer of a going concern (Art. 7(2)) only in the register did not enter those
    // supplies. Removing its proceeds would wipe out unrelated taxable turnover.
    let building = post(
        &mut b,
        &base,
        purchase("2026-03-10", "20000000", "1000000", "taxable", json!({"capitalize":true,"useful_life_months":300})),
    )
    .await;
    b.ok(
        "PUT",
        &format!("{base}/ledger/fixed-assets/{building}"),
        Some(json!({
            "disposed":"2028-05-20","proceeds":"500000","capital_scheme":{"building":true,"transferred":"2028-05-20"}
        })),
    )
    .await;
    let r = &b.ok("GET", &format!("{base}/filings/vat/2028-04-01"), None).await["vat"]["recovery"];
    assert_eq!([&r["supplies"]["taxable"], &r["supplies"]["total"], &r["recoverable"]].map(n), ["6000", "8000", "75"]);
    // The tax year that commenced on 1 April 2027 still divides input tax.
    post(&mut b, &base, purchase("2028-02-12", "2000", "100", "residual", json!({}))).await;
    let r = &b.ok("GET", &format!("{base}/filings/vat/2028-01-01"), None).await["vat"]["recovery"];
    assert_eq!((r["basis"].as_str(), r["computed"].as_bool()), (Some("input_tax"), Some(false)));
    let f = b.ok("GET", &format!("{base}/filings/vat/2028-01-01"), None).await;
    assert!(f["checks"].as_array().unwrap().iter().any(|c| c["code"] == "expense_recovery_percent_unknown"));
}

/// `422` field errors of a request.
async fn refused(b: &mut Browser, method: &str, path: &str, body: Value) -> Value {
    let (status, err) = b.call(method, path, Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    err["fields"].clone()
}

#[tokio::test]
async fn actual_use_adjustment_and_tax_year_ends() {
    let Some((mut b, base)) = setup().await else { return };
    let rec = format!("{base}/tax-settings/recovery");
    // Tax year April 2025 to March 2026: 100,000 / 200,000 = 50% of AED 2,000,000 residual input tax.
    for (date, net, vat, attribution) in [
        ("2025-05-10", "2000000", "100000", "taxable"),
        ("2025-05-11", "2000000", "100000", "exempt"),
        ("2025-05-12", "40000000", "2000000", "residual"),
    ] {
        post(&mut b, &base, purchase(date, net, vat, attribution, json!({}))).await;
    }
    let actual = |year_end: &str, method: &str, percent: Option<&str>| {
        let mut a = json!({ "year_end": year_end, "method": method });
        if let Some(p) = percent {
            a["percent"] = json!(p);
        }
        a
    };
    for (body, field, code) in [
        (
            json!({ "actual_use": [actual("2025-12-31", "floorspace", Some("20"))] }),
            "actual_use.0.year_end",
            "not_year_end",
        ),
        (json!({ "actual_use": [actual("2026-03-31", "floorspace", None)] }), "actual_use.0.percent", "required"),
        (
            json!({ "actual_use": [actual("2026-03-31", "floorspace", Some("20.5"))] }),
            "actual_use.0.percent",
            "invalid_decimal",
        ),
        (json!({ "actual_use": [actual("2026-03-31", "guess", Some("20"))] }), "actual_use.0.method", "invalid"),
        (
            json!({ "year_ends": [{ "date": "2026-08-31", "reason": "deregistration" }] }),
            "year_ends.0.date",
            "not_period_end",
        ),
        (json!({ "year_ends": [{ "date": "2026-09-30", "reason": "moved" }] }), "year_ends.0.reason", "invalid"),
    ] {
        let fields = refused(&mut b, "PUT", &rec, body).await;
        assert_eq!(fields[field], code, "{fields}");
    }

    // Floor space shows an actual use of 20%: 400,000 against the wash-up's 1,000,000, more than AED 250,000 apart.
    let use_2026 = actual("2026-03-31", "floorspace", Some("20"));
    b.ok("PUT", &rec, Some(json!({ "exempt_supplies": true, "actual_use": [use_2026] }))).await;
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let w = &f["vat"]["recovery"]["annual"];
    assert_eq!(
        [
            &w["adjustment"],
            &w["actual_use"]["recoverable"],
            &w["actual_use"]["threshold"],
            &w["actual_use"]["adjustment"]
        ]
        .map(n),
        ["0", "400000", "250000", "-600000"]
    );
    assert_eq!((vat_box(&f, "9").2, n(&f["vat"]["recovery"]["adjustment"])), ("-600000".into(), "-600000".into()));
    // Ledger: 1,000,000 not recovered at the end of Q2 2025, 600,000 more once the year has ended.
    assert_eq!(balance(&mut b, &base, "7260", "2026-03-31").await, dec("1000000"));
    assert_eq!(balance(&mut b, &base, "7260", "2026-04-01").await, dec("1600000"));

    // The company joins a tax group on 1 October 2026: its tax year ends on 30 September (Art. 55(4)(b)). That half
    // year's wash-up and actual use go in the return from 1 October, against half the threshold (Art. 55(12)).
    for (date, net, vat, attribution) in [
        ("2026-05-10", "2000000", "100000", "taxable"),
        ("2026-05-11", "2000000", "100000", "exempt"),
        ("2026-05-12", "40000000", "2000000", "residual"),
    ] {
        post(&mut b, &base, purchase(date, net, vat, attribution, json!({}))).await;
    }
    let settings = |percent_2026: &str| {
        json!({ "exempt_supplies": true,
                "year_ends": [{ "date": "2026-09-30", "reason": "tax_group_joined" }],
                "actual_use": [actual("2026-03-31", "floorspace", Some(percent_2026)), actual("2026-09-30", "floorspace", Some("40"))] })
    };
    b.ok("PUT", &rec, Some(settings("20"))).await;
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let w = &f["vat"]["recovery"]["annual"];
    assert_eq!((w["year_start"].as_str(), w["year_end"].as_str()), (Some("2026-04-01"), Some("2026-09-30")));
    assert_eq!([&w["actual_use"]["threshold"], &w["actual_use"]["adjustment"]].map(n), ["125000", "-200000"]);
    assert_eq!(vat_box(&f, "9").2, "-200000");
    assert!(b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await["vat"]["recovery"]["annual"].is_null());
    assert_eq!(balance(&mut b, &base, "7260", "2026-10-01").await, dec("2800000"), "1,600,000 + 1,000,000 + 200,000");

    // Closed books keep their figures: a year reported in them cannot get another actual use.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-06-30" }))).await;
    let fields = refused(&mut b, "PUT", &rec, settings("30")).await;
    assert_eq!(fields["actual_use"], "period_locked", "{fields}");
}

#[tokio::test]
async fn capital_assets_scheme_in_box_9_and_the_ledger() {
    let Some((mut b, base)) = setup().await else { return };
    // A commercial building bought in May 2023 (year 1: April 2023 to March 2024), its VAT recovered in full (X = 100%).
    let capital = json!({ "category": "other", "capitalize": true, "useful_life_months": 300 });
    let building = post(&mut b, &base, purchase("2023-05-10", "20000000", "1000000", "taxable", capital)).await;
    let asset = format!("{base}/ledger/fixed-assets/{building}");
    let scheme = |uses: Value, disposal: Option<&str>| json!({ "building": true, "uses": uses, "disposal": disposal });
    let fields = refused(
        &mut b,
        "PUT",
        &asset,
        json!({ "capital_scheme": scheme(json!([{ "year": 11, "attribution": "exempt" }]), None),
                "disposed": "2026-05-20", "proceeds": "18000000" }),
    )
    .await;
    assert_eq!(
        (fields["capital_scheme.uses.0.year"].as_str(), fields["capital_scheme.disposal"].as_str()),
        (Some("out_of_range"), Some("required"))
    );
    // Without a purchase to take them from, W and X are entered.
    let fields = refused(
        &mut b,
        "POST",
        &format!("{base}/ledger/fixed-assets"),
        json!({ "name": "Crane", "acquired": "2025-01-10", "cost": "6000000", "useful_life_months": 120, "paid_from": "1010",
                "capital_scheme": { "building": false } }),
    )
    .await;
    assert_eq!(
        (fields["capital_scheme.input_tax"].as_str(), fields["capital_scheme.initial_percent"].as_str()),
        (Some("required"), Some("required"))
    );

    // Let as housing (exempt) from year 3, April 2025 to March 2026: a tenth of the VAT back each year (Art. 58(8)-(11)).
    let exempt_from_3 = json!([{ "year": 3, "attribution": "exempt" }]);
    b.ok("PUT", &asset, Some(json!({ "capital_scheme": scheme(exempt_from_3.clone(), None) }))).await;
    let list = b.ok("GET", &format!("{base}/ledger/fixed-assets"), None).await;
    assert_eq!(list[0]["capital_scheme"]["building"], true);
    let f = b.ok("GET", &format!("{base}/filings/vat/2025-04-01"), None).await;
    let year2 = &f["vat"]["recovery"]["capital_assets"][0];
    assert_eq!((year2["year"].as_u64(), n(&year2["adjustment"])), (Some(2), "0".into()), "year 2: no change of use");
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let c = &f["vat"]["recovery"]["capital_assets"][0];
    assert_eq!(
        [&c["input_tax"], &c["initial_percent"], &c["percent"], &c["adjustment"]].map(n),
        ["1000000", "100", "0", "-100000"]
    );
    assert_eq!((c["year"].as_u64(), c["intervals"].as_u64()), (Some(3), Some(10)));
    assert_eq!(vat_box(&f, "9").2, "-100000");
    assert_eq!(balance(&mut b, &base, "7260", "2026-04-01").await, dec("100000"));
    assert_eq!(balance(&mut b, &base, "1300", "2026-04-01").await, dec("900000"));

    // Sold on 20 May 2026 (year 4) as residential, on an exempt invoice line: that sets the treatment, so years 5 to
    // 10 count as exempt and are settled in that return (Art. 58(12), (15)), with year 3's adjustment.
    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Homes", "legal_name": "Oasis Homes LLC", "trn": TRN,
                         "legal_id_type": "TL", "legal_id": "778899", "legal_id_authority": "DET",
                         "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let sale = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-05-20", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Residential building", "item_type": "G", "hs_code": "940600",
                                     "quantity": "1", "unit_code": "H87", "unit_price": "18000000", "tax_category": "E",
                                     "exemption_code": "DL8.46.2", "asset_id": building }] }),
            ),
        )
        .await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", sale["id"].as_str().unwrap()), None).await;
    let list = b.ok("GET", &format!("{base}/ledger/fixed-assets"), None).await;
    assert_eq!(list[0]["capital_scheme"]["disposal"], "exempt", "from the invoice line");
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let rows = f["vat"]["recovery"]["capital_assets"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|r| r["after_disposal"] == true).count(), 6);
    assert_eq!(vat_box(&f, "9").2, "-700000");
    assert_eq!(balance(&mut b, &base, "7260", "2026-05-20").await, dec("700000"));

    // Closed books keep the adjustments they hold: year 2's cannot change any more.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-06-30" }))).await;
    let (status, err) = b
        .call(
            "PUT",
            &asset,
            Some(json!({ "disposed": "2026-05-20", "proceeds": "18000000",
                         "capital_scheme": scheme(json!([{ "year": 2, "attribution": "exempt" }]), Some("exempt")) })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));

    // Credit notes on the sale after Q2 is closed. Dated in the closed period: refused. Half of it: nothing moves.
    let sale_path = format!("{base}/invoices/{}", sale["id"].as_str().unwrap());
    let (status, err) = credit(&mut b, &sale_path, "2026-06-25", "18000000").await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert!(credit(&mut b, &sale_path, "2026-08-05", "9000000").await.0.is_success());
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    let reversals = |f: &Value| {
        f["vat"]["recovery"]["capital_assets"]
            .as_array()
            .map_or(0, |r| r.iter().filter(|c| c["reversal"] == true).count())
    };
    assert_eq!((reversals(&q3), vat_box(&q3, "9").2), (0, "0".into()), "a partial credit note takes nothing back");
    // The rest on 10 August: the building is back. Q2 keeps the six deemed years it settled (and 7260 its 700,000);
    // Q3 reverses them, +600,000 in box 9 (Art. 58(12), (15); Decree-Law Art. 61-62).
    assert!(credit(&mut b, &sale_path, "2026-08-10", "9000000").await.0.is_success());
    let list = b.ok("GET", &format!("{base}/ledger/fixed-assets"), None).await;
    assert_eq!(
        (list[0]["sale"]["returned"].as_str(), list[0]["sale"]["disposal"].as_str()),
        (Some("2026-08-10"), Some("exempt"))
    );
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&q2, "9").2, "-700000");
    assert_eq!(balance(&mut b, &base, "7260", "2026-06-30").await, dec("700000"));
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!((reversals(&q3), vat_box(&q3, "9").2), (6, "600000".into()), "{}", q3["vat"]["recovery"]);
    assert_eq!(balance(&mut b, &base, "7260", "2026-08-10").await, dec("100000"));
    // VAT 201 = ledger = FAF: box 13 is what 1300 gained in Q3, and the audit file's own check passes.
    let gained =
        balance(&mut b, &base, "1300", "2026-09-30").await - balance(&mut b, &base, "1300", "2026-06-30").await;
    assert_eq!((vat_box(&q3, "13").1, gained), ("600000".into(), dec("600000")));
    let faf = b.ok("GET", &format!("{base}/faf/check?from=2026-07-01&to=2026-09-30"), None).await;
    assert_eq!(faf["ok"], true, "{faf}");
}

/// A van with a net book value of 55,000 delivered on 28 December 2026 and invoiced on 5 January 2027 for 50,000: the
/// loss of 5,000 is 2026's and 2027 shows nothing of the sale (IAS 16.67-71; CT Law Art. 20).
#[tokio::test]
async fn asset_sale_income_on_the_date_of_supply() {
    let Some((mut b, base)) = setup().await else { return };
    // AED 60,000 over 60 months from July 2026: July to November depreciated by 28 December.
    let van = json!({ "name": "Delivery van", "acquired": "2026-07-10", "cost": "60000", "useful_life_months": 60,
                      "paid_from": "1010" });
    let id = b.ok("POST", &format!("{base}/ledger/fixed-assets"), Some(van)).await["id"].clone();
    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": TRN,
                         "address": { "street": "Khalifa St", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let inv = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2027-01-05", "supply_date": "2026-12-28",
                         "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Sale of fixed asset: Delivery van", "item_type": "G", "hs_code": "870421",
                                     "quantity": "1", "unit_code": "H87", "unit_price": "50000", "tax_category": "S",
                                     "asset_id": id }] })),
        )
        .await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", inv["id"].as_str().unwrap()), None).await;
    let pl = |from: &str, to: &str| format!("{base}/ledger/reports/profit-and-loss?from={from}&to={to}");
    let amount = |pl: &Value, code: &str| {
        pl["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["code"] == code)
            .map_or(Decimal::ZERO, |l| dec(l["amount"].as_str().unwrap()))
    };
    let y26 = b.ok("GET", &pl("2026-01-01", "2026-12-31"), None).await;
    assert_eq!((amount(&y26, "4100"), amount(&y26, "7900")), (Decimal::ZERO, dec("5000")), "{y26}");
    let y27 = b.ok("GET", &pl("2027-01-01", "2027-12-31"), None).await;
    assert_eq!((amount(&y27, "4100"), amount(&y27, "7900")), (Decimal::ZERO, Decimal::ZERO), "{y27}");
    // Its entry is booked on the date of supply (docs/LEDGER.md "Date of supply"): the receivable holds the sale from 28
    // December and nothing waits in accrued income; the trial balance balances on both dates.
    assert_eq!(balance(&mut b, &base, "1100", "2026-12-31").await, dec("52500"));
    assert_eq!(balance(&mut b, &base, "1150", "2026-12-31").await, Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "1150", "2027-01-31").await, Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "1500", "2026-12-27").await, dec("60000"));
    // Invoiced before its handover, a van cannot come back before it either.
    let van = json!({ "name": "Second van", "acquired": "2026-07-10", "cost": "60000", "useful_life_months": 60,
                      "paid_from": "1010" });
    let id = b.ok("POST", &format!("{base}/ledger/fixed-assets"), Some(van)).await["id"].clone();
    let mut early = inv["lines"][0].clone();
    early["asset_id"] = id;
    let early = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-20", "supply_date": "2026-12-28",
                        "currency": "AED", "payment_means": "30", "transaction_flags": "00000000", "lines": [early] });
    let early = b.ok("POST", &format!("{base}/invoices"), Some(early)).await;
    let path = format!("{base}/invoices/{}", early["id"].as_str().unwrap());
    b.ok("POST", &format!("{path}/issue"), None).await;
    let (status, err) = credit(&mut b, &path, "2026-12-27", "50000").await;
    assert_eq!(
        (status, err["fields"]["issue_date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
}

/// Credit against a fixed asset sale, for a return under Art. 61(1)(d).
async fn credit(b: &mut Browser, invoice: &str, date: &str, price: &str) -> (StatusCode, Value) {
    let mut d = b.ok("POST", &format!("{invoice}/credit-note"), Some(json!({}))).await;
    let path = format!("{}/{}", invoice.rsplit_once('/').unwrap().0, d["id"].as_str().unwrap());
    d["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    (d["issue_date"], d["lines"][0]["unit_price"]) = (json!(date), json!(price));
    b.ok("PUT", &path, Some(d)).await;
    b.call("POST", &format!("{path}/issue"), None).await
}

/// Purchases are encrypted: a return reads only the tax years its rules cover (the period, the year before for its
/// wash-up) and the purchases behind capital assets. An older purchase that cannot be read does not stop it; the
/// bills a return follows for their input tax changes list it.
#[tokio::test]
async fn a_return_reads_only_the_purchases_its_rules_need() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let old = post(&mut b, &base, purchase("2021-05-10", "2000", "100", "residual", json!({}))).await;
    for (date, vat, attribution) in
        [("2025-05-10", "100", "taxable"), ("2025-05-11", "100", "exempt"), ("2025-05-12", "100", "residual")]
    {
        let net = (dec(vat) * dec("20")).to_string();
        post(&mut b, &base, purchase(date, &net, vat, attribution, json!({}))).await;
    }
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sqlx::query("UPDATE expenses SET data = decode('00', 'hex') WHERE id = $1::uuid")
        .bind(&old)
        .execute(&db)
        .await
        .unwrap();
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let w = &f["vat"]["recovery"]["annual"];
    assert_eq!([&w["percent"], &w["recovered"], &w["adjustment"]].map(n), ["50", "50", "0"]);
    // The bills of any age a return follows for their input tax changes (B040): an unreadable one is listed.
    assert_eq!(check_refs(&f, "expense_unreadable"), Some(("error".into(), vec![old])));
}

/// Marks the VAT period `start..=end` filed (the period lock reads only these columns).
async fn file_vat(base: &str, start: &str, end: &str) {
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sqlx::query(
        "INSERT INTO filings (company_id, kind, period_start, period_end, due_date, status, data) \
         VALUES ($1::uuid, 'vat', $2::date, $3::date, $3::date, 'filed', '\\x00')",
    )
    .bind(base.rsplit('/').next().unwrap())
    .bind(start)
    .bind(end)
    .execute(&db)
    .await
    .unwrap();
}

/// A manual asset added by hand under the scheme, not depreciated (residual value = cost), adjusted from year 2.
fn scheme_asset(name: &str, scheme: Value) -> Value {
    json!({ "name": name, "acquired": "2023-05-10", "cost": "6000000", "residual": "6000000", "useful_life_months": 120,
            "paid_from": "1010", "capital_scheme": scheme })
}

/// Under "corrections by adjusting entries only", a change of use and the first disposal's treatment of a scheme asset
/// are not corrections; a recorded treatment is.
#[tokio::test]
async fn scheme_asset_under_adjusting_entries_only() {
    let Some((mut b, base)) = setup().await else { return };
    let capital = json!({ "category": "other", "capitalize": true, "useful_life_months": 300 });
    let building = post(&mut b, &base, purchase("2023-05-10", "20000000", "1000000", "taxable", capital)).await;
    let asset = format!("{base}/ledger/fixed-assets/{building}");
    let scheme = |uses: Value, disposal: Option<&str>| json!({ "building": true, "uses": uses, "disposal": disposal });
    b.ok("PUT", &asset, Some(json!({ "capital_scheme": scheme(json!([]), None) }))).await;
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;

    let uses = json!([{ "year": 4, "attribution": "exempt" }]);
    b.ok("PUT", &asset, Some(json!({ "capital_scheme": scheme(uses.clone(), None) }))).await;
    let sold = |how: &str| json!({ "disposed": "2026-05-20", "proceeds": "0", "capital_scheme": scheme(uses.clone(), Some(how)) });
    b.ok("PUT", &asset, Some(sold("exempt"))).await;
    let (status, err) = b.call("PUT", &asset, Some(sold("taxable"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("adjusting_entries_only")));
}

/// Reversing a scheme asset whose adjustment is in a filed return is refused, though none of its own entries is there.
#[tokio::test]
async fn reversing_a_scheme_asset_keeps_filed_adjustments() {
    let Some((mut b, base)) = setup().await else { return };
    let exempt_from_2 =
        json!({ "input_tax": "300000", "initial_percent": "100", "uses": [{ "year": 2, "attribution": "exempt" }] });
    let id =
        b.ok("POST", &format!("{base}/ledger/fixed-assets"), Some(scheme_asset("Works", exempt_from_2))).await["id"]
            .as_str()
            .unwrap()
            .to_string();
    // A capitalised purchase too, not depreciated either.
    let capital = json!({ "category": "other", "capitalize": true, "useful_life_months": 300 });
    let building = post(&mut b, &base, purchase("2023-05-10", "20000000", "1000000", "taxable", capital)).await;
    let overlay = json!({ "residual": "20000000", "capital_scheme": { "building": true, "uses": [{ "year": 2, "attribution": "exempt" }] } });
    b.ok("PUT", &format!("{base}/ledger/fixed-assets/{building}"), Some(overlay)).await;
    // Year 2 (April 2024 to March 2025) is reported in the return from 1 April 2025, now filed.
    file_vat(&base, "2025-04-01", "2025-06-30").await;
    for path in [format!("{base}/ledger/fixed-assets/{id}/reverse"), format!("{base}/expenses/{building}/reverse")] {
        let (status, err) = b.call("POST", &path, Some(json!({}))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{path}");
    }
}

/// Two assets with the same adjustment on the same day: taking one out of the scheme changes a filed return.
#[tokio::test]
async fn identical_scheme_adjustments_count_each() {
    let Some((mut b, base)) = setup().await else { return };
    let taxable_from_2 =
        json!({ "input_tax": "500000", "initial_percent": "40", "uses": [{ "year": 2, "attribution": "taxable" }] });
    let assets = format!("{base}/ledger/fixed-assets");
    b.ok("POST", &assets, Some(scheme_asset("Crane A", taxable_from_2.clone()))).await;
    let second =
        b.ok("POST", &assets, Some(scheme_asset("Crane B", taxable_from_2))).await["id"].as_str().unwrap().to_string();
    file_vat(&base, "2025-04-01", "2025-06-30").await;
    let mut plain = scheme_asset("Crane B", Value::Null);
    plain.as_object_mut().unwrap().remove("capital_scheme");
    let (status, err) = b.call("PUT", &format!("{assets}/{second}"), Some(plain)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}

/// A capital asset sold with the business (Decree-Law Art. 7(2); Executive Regulation Art. 58(13)): the seller adjusts
/// the year of the transfer in that return and nothing after it; the buyer continues with the seller's W and X.
#[tokio::test]
async fn capital_asset_transferred_with_the_business() {
    let Some((mut b, base)) = setup().await else { return };
    // Bought in May 2023 (year 1: April 2023 to March 2024), let as housing (exempt) from year 3.
    let capital = json!({ "category": "other", "capitalize": true, "useful_life_months": 300 });
    let building = post(&mut b, &base, purchase("2023-05-10", "20000000", "1000000", "taxable", capital)).await;
    let asset = format!("{base}/ledger/fixed-assets/{building}");
    let scheme = |transferred: Option<&str>| json!({ "building": true, "uses": [{ "year": 3, "attribution": "exempt" }], "transferred": transferred });
    let fields = refused(
        &mut b,
        "PUT",
        &asset,
        json!({ "disposed": "2026-05-20", "proceeds": "18000000", "capital_scheme": scheme(Some("2026-05-21")) }),
    )
    .await;
    assert_eq!(fields["capital_scheme.transferred"], "out_of_range", "after the sale");
    // Transferred on 20 May 2026 (year 4), no VAT on it: no disposal treatment, nothing deemed. Not a correction:
    // accepted with corrections by adjusting entries only on.
    b.ok("PUT", &asset, Some(json!({ "capital_scheme": scheme(None) }))).await;
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;
    b.ok(
        "PUT",
        &asset,
        Some(json!({ "disposed": "2026-05-20", "proceeds": "18000000", "capital_scheme": scheme(Some("2026-05-20")) })),
    )
    .await;
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let rows: Vec<(u64, String)> = f["vat"]["recovery"]["capital_assets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["year"].as_u64().unwrap(), n(&r["adjustment"])))
        .collect();
    assert_eq!(rows, [(3, "-100000".to_string()), (4, "-100000".to_string())], "years 5 to 10 are the buyer's");
    assert_eq!(vat_box(&f, "9").2, "-200000");
    assert_eq!(balance(&mut b, &base, "7260", "2026-05-20").await, dec("200000"));

    // The buyer (another company) enters it with the seller's W and X, from year 5 (the day after the transfer).
    let Some((mut buyer, buyer_base)) = setup().await else { return };
    let assets = format!("{buyer_base}/ledger/fixed-assets");
    let entered = |scheme: Value| {
        json!({ "name": "Tower", "acquired": "2026-05-21", "cost": "18000000", "useful_life_months": 300,
                "paid_from": "1010", "capital_scheme": scheme })
    };
    let fields = refused(&mut buyer, "POST", &assets, entered(json!({ "building": true, "continues": 5 }))).await;
    assert_eq!(fields["capital_scheme.initial_percent"], "required");
    let continued = json!({ "building": true, "continues": 5, "input_tax": "1000000", "initial_percent": "100",
                            "uses": [{ "year": 5, "attribution": "exempt" }] });
    buyer.ok("POST", &assets, Some(entered(continued))).await;
    let f = buyer.ok("GET", &format!("{buyer_base}/filings/vat/2027-04-01"), None).await;
    let c = &f["vat"]["recovery"]["capital_assets"][0];
    assert_eq!((c["year"].as_u64(), n(&c["adjustment"])), (Some(5), "-100000".into()));
    assert_eq!(vat_box(&f, "9").2, "-100000");
}

/// A fixed asset sold for a price is a supply on an invoice (requirements crosswalk D1): its VAT reaches box 1 and the
/// FAF supply listing, the register takes the disposal and its proceeds from the invoice line, the income is counted
/// once, and a credit note for the whole sale brings the asset back.
#[tokio::test]
async fn selling_a_fixed_asset_on_an_invoice() {
    let Some((mut b, base)) = setup().await else { return };
    let assets = format!("{base}/ledger/fixed-assets");
    // A van: AED 60,000 over 60 months from January 2026, AED 1,000 a month.
    let van = json!({ "name": "Delivery van", "acquired": "2026-01-10", "cost": "60000", "useful_life_months": 60,
                      "paid_from": "1010" });
    let id = b.ok("POST", &assets, Some(van.clone())).await["id"].as_str().unwrap().to_string();
    // The register no longer records a sale for a price: no VAT would be charged on it.
    let mut sold = van.clone();
    (sold["disposed"], sold["proceeds"]) = (json!("2026-06-15"), json!("50000"));
    let fields = refused(&mut b, "PUT", &format!("{assets}/{id}"), sold.clone()).await;
    assert_eq!(fields["proceeds"], "invoice_required");
    // Nor does a correction that reverses the asset and enters it again as sold.
    let fields = refused(&mut b, "POST", &format!("{assets}/{id}/reverse"), json!({ "replacement": sold })).await;
    assert_eq!(fields["proceeds"], "invoice_required");

    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": TRN,
                         "address": { "street": "Khalifa St", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let sale = |asset: &str, date: &str| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000",
                "lines": [{ "description": "Sale of fixed asset: Delivery van", "item_type": "G", "hs_code": "870421",
                            "quantity": "1", "unit_code": "H87", "unit_price": "50000", "tax_category": "S",
                            "asset_id": asset }] })
    };
    let inv = b.ok("POST", &format!("{base}/invoices"), Some(sale(&id, "2026-06-15"))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    // Sold once only.
    let again = b.ok("POST", &format!("{base}/invoices"), Some(sale(&id, "2026-06-20"))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, err) = b.call("POST", &format!("{base}/invoices/{again}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("asset_disposed")));
    b.call("DELETE", &format!("{base}/invoices/{again}"), None).await;

    // Box 1 (Dubai) and the FAF supply listing carry the sale and its VAT.
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&f, "1b"), ("50000".into(), "2500".into(), "0".into()));
    let faf = b.ok("GET", &format!("{base}/faf?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
    let content = faf["content"].as_str().unwrap();
    let supplies: Vec<&str> = content
        .split("\r\n")
        .skip_while(|l| *l != "SuppDataStart")
        .skip(1)
        .take_while(|l| !l.starts_with("SuppDataEnd"))
        .collect();
    assert!(supplies.iter().any(|r| r.contains("50000.00") && r.contains("2500.00")), "{supplies:?}");

    // The register: disposed on the invoice's date with its net as proceeds, five months depreciated.
    let list = b.ok("GET", &assets, None).await;
    let a = list.as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap().clone();
    assert_eq!(
        (a["disposed"].as_str(), n(&a["proceeds"]), a["sale"]["invoice_id"].as_str()),
        (Some("2026-06-15"), "50000".into(), Some(inv.as_str()))
    );
    // The books: the income once (no sales, the gain or loss only), the asset out, the VAT owed, both bases.
    for (account, want) in [
        ("4000", "0"),
        ("4100", "0"),
        ("7900", "5000"),
        ("1500", "0"),
        ("1590", "0"),
        ("1100", "52500"),
        ("2100", "-2500"),
    ] {
        assert_eq!(balance(&mut b, &base, account, "2026-06-30").await, dec(want), "{account}");
    }
    let cash = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-06-30&basis=cash"), None).await;
    assert!(cash["rows"].as_array().unwrap().iter().all(|r| r["code"] != "4100"), "nothing received yet: {cash}");

    // A credit note for the whole sale takes it back: the asset returns on the credit note's day.
    let mut cn = b.ok("POST", &format!("{base}/invoices/{inv}/credit-note"), Some(json!({}))).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    cn["credit_note"]["reason_code"] = json!("DL8.61.1.A");
    b.ok("PUT", &format!("{base}/invoices/{cn_id}"), Some(cn)).await;
    let cn = b.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    let back = cn["issue_date"].as_str().unwrap().to_string();
    let list = b.ok("GET", &assets, None).await;
    let a = list.as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap().clone();
    assert_eq!((a["disposed"].as_str(), a["sale"]["returned"].as_str()), (None, Some(back.as_str())));
    // The months it was away are not depreciated; the rest of its life follows.
    let schedule: Vec<&str> = a["schedule"].as_array().unwrap().iter().map(|x| x["date"].as_str().unwrap()).collect();
    // Back today: depreciated again from this month's end; scrapped three month ends later.
    let month_end = |d: time::Date| d.replace_day(time::util::days_in_month(d.month(), d.year())).unwrap();
    let resumed =
        month_end(time::Date::parse(&back, time::macros::format_description!("[year]-[month]-[day]")).unwrap());
    let scrapped = month_end(resumed + time::Duration::days(70)).to_string();
    let after = month_end(month_end(resumed + time::Duration::days(70)).next_day().unwrap()).to_string();
    assert_eq!((schedule.len(), schedule[4], schedule[5]), (60, "2026-05-31", resumed.to_string().as_str()));
    for (account, want) in [
        ("4000", "0"),
        ("4100", "0"),
        ("7900", "0"),
        ("1500", "60000"),
        ("1590", "-5000"),
        ("1100", "0"),
        ("2100", "0"),
    ] {
        assert_eq!(balance(&mut b, &base, account, &back).await, dec(want), "{account} after the credit note");
    }
    let path = format!("{assets}/{id}");
    let again = b.ok("POST", &format!("{base}/invoices"), Some(sale(&id, "2026-12-29"))).await;
    assert_eq!(
        b.call("POST", &format!("{base}/invoices/{}/issue", again["id"].as_str().unwrap()), None).await.0,
        StatusCode::CONFLICT
    );
    let mut scrap = van;
    scrap["disposed"] = json!("2026-06-30");
    assert_eq!(refused(&mut b, "PUT", &path, scrap.clone()).await["disposed"], "out_of_range");
    scrap["disposed"] = json!(scrapped);
    scrap["proceeds"] = json!("0.01");
    assert_eq!(refused(&mut b, "PUT", &path, scrap.clone()).await["proceeds"], "invoice_required");
    scrap["proceeds"] = json!("0");
    b.ok("PUT", &path, Some(scrap)).await;
    for code in ["1500", "1590"] {
        assert_eq!(balance(&mut b, &base, code, &after).await, dec("0"));
    }
    let list = b.ok("GET", &assets, None).await;
    assert_eq!(list[0]["schedule"].as_array().unwrap().last().unwrap()["date"], scrapped.as_str());
    let mut bill =
        purchase("2026-07-01", "60000", "3000", "taxable", json!({"capitalize":true,"useful_life_months":60}));
    let equipment = post(&mut b, &base, bill.clone()).await;
    let purchase_path = format!("{base}/expenses/{equipment}");
    let d = b.ok("POST", &format!("{base}/invoices"), Some(sale(&equipment, "2026-08-01"))).await;
    let invoice = format!("{base}/invoices/{}", d["id"].as_str().unwrap());
    b.ok("POST", &format!("{invoice}/issue"), None).await;
    bill["capitalize"] = json!(false);
    for (method, url, payload) in [
        ("PUT", purchase_path.clone(), Some(bill)),
        ("DELETE", purchase_path.clone(), None),
        ("POST", format!("{purchase_path}/reverse"), Some(json!({}))),
    ] {
        let (status, err) = b.call(method, &url, payload).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("sold_on_invoice")));
    }
    let mut debit = b.ok("POST", &format!("{invoice}/debit-note"), None).await;
    let dn = format!("{base}/invoices/{}", debit["id"].as_str().unwrap());
    debit["issue_date"] = json!("2026-08-02");
    debit["lines"][0]["unit_price"] = json!("5000");
    debit["debit_note"]["reason_code"] = json!("DL8.61.1.C");
    b.ok("PUT", &dn, Some(debit)).await;
    b.ok("POST", &format!("{dn}/issue"), None).await;
    assert_eq!(balance(&mut b, &base, "4100", "2026-08-02").await, dec("-5000"));
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&f, "1b").1, "2750");
    // The increase is still outstanding when the original 50,000 has been credited.
    for (date, price, returned) in
        [("2026-08-03", "20000", false), ("2026-08-04", "30000", false), ("2026-08-05", "5000", true)]
    {
        let (status, body) = credit(&mut b, &invoice, date, price).await;
        assert!(status.is_success(), "{body}");
        let list = b.ok("GET", &assets, None).await;
        let a = list.as_array().unwrap().iter().find(|a| a["id"] == equipment).unwrap();
        assert_eq!(n(&a["sale"]["proceeds"]), "50000");
        assert_eq!(a["sale"]["returned"].as_str(), returned.then_some(date));
        for (code, amount) in [
            ("4000", "0"),
            ("1500", if returned { "60000" } else { "0" }),
            ("1590", if returned { "-1000" } else { "0" }),
        ] {
            assert_eq!(balance(&mut b, &base, code, date).await, dec(amount));
        }
    }
}

/// The FAF purchase rows of `[from, to]`: (InvoiceNo, LineNo, PurchaseValueAED, VATValueAED, TaxCode).
async fn faf_purchases(
    b: &mut Browser,
    base: &str,
    from: &str,
    to: &str,
) -> Vec<(String, String, String, String, String)> {
    let faf = b.ok("GET", &format!("{base}/faf?from={from}&to={to}"), None).await;
    let content = faf["content"].as_str().unwrap();
    let start = content.find("PurcDataStart").unwrap();
    let rows = &content[start..content.find("PurcDataEnd").unwrap()];
    rows.split("\r\n")
        .skip(1)
        .filter(|r| !r.is_empty())
        .map(|r| {
            let cells: Vec<String> = r.split(',').map(|c| c.trim_matches('"').to_string()).collect();
            (cells[3].clone(), cells[5].clone(), cells[7].clone(), cells[8].clone(), cells[9].clone())
        })
        .collect()
}

/// B001: one supplier document with lines of different VAT treatments and accounts: each line in its own box, its own
/// FAF purchase line (LineNo 1..n, the same InvoiceNo) and its own ledger account; the payable is the document's total.
#[tokio::test]
async fn bills_with_lines_report_each_line() {
    let Some((mut b, base)) = setup().await else { return };
    let custom = json!({ "code": "6450", "name": "Insurance", "type": "expense" });
    b.ok("POST", &format!("{base}/ledger/accounts"), Some(custom)).await;
    let line = |description: &str, net: &str, vat: &str, treatment: &str, extra: Value| {
        let mut l = json!({ "description": description, "category": "office", "net_amount": net, "vat_amount": vat,
                            "treatment": treatment });
        for (k, v) in extra.as_object().unwrap() {
            l[k] = v.clone();
        }
        l
    };
    // A UAE supplier: rent standard rated (6100), insurance exempt on a custom account.
    let lines = json!([
        line("Rent", "1000", "50", "standard", json!({ "category": "rent" })),
        line("Insurance", "500", "0", "exempt", json!({ "account": "6450" }))
    ]);
    let e = b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(purchase("2026-04-10", "0", "0", "taxable", json!({ "document_number": "GS-100", "lines": lines }))),
        )
        .await;
    assert_eq!([&e["net_amount"], &e["vat_amount"], &e["totals"]["total_aed"]].map(n), ["1500", "50", "1550"]);
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!(vat_box(&q2, "9"), ("1000".into(), "50".into(), "0".into()), "the exempt line is in no input box");
    let rows = faf_purchases(&mut b, &base, "2026-04-01", "2026-06-30").await;
    assert_eq!(
        rows,
        [
            ("GS-100".into(), "1".into(), "1000.00".into(), "50.00".into(), "SR".into()),
            ("GS-100".into(), "2".into(), "500.00".into(), "0.00".into(), "EX".into())
        ]
    );
    let check = b.ok("GET", &format!("{base}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(check["purchases"]["ok"], true, "the FAF purchases equal boxes 9 and 10: {check}");
    let (rent, insurance) =
        (balance(&mut b, &base, "6100", "2026-04-30").await, balance(&mut b, &base, "6450", "2026-04-30").await);
    assert_eq!((rent, insurance), (dec("1000"), dec("500")));
    assert_eq!(balance(&mut b, &base, "1010", "2026-04-30").await, dec("-1550"), "paid the document's total");
    // The duplicate rule stays per document.
    let (status, err) = b
        .call(
            "POST",
            &format!("{base}/expenses"),
            Some(purchase("2026-04-11", "10", "0.5", "taxable", json!({ "document_number": "GS-100" }))),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("duplicate")));
    // A purchase file is checked like the form: a line's account must be an expense account of the chart.
    let row = purchase(
        "2026-04-12",
        "0",
        "0",
        "taxable",
        json!({ "document_number": "GS-101", "lines": [
        line("Rent", "100", "5", "standard", json!({ "account": "1010" })),
        line("Insurance", "50", "0", "exempt", json!({ "account": "6450" }))
    ] }),
    );
    let r = b.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "dry_run": true, "rows": [row] }))).await;
    assert_eq!(r["errors"][0]["fields"]["lines.0.account"], "invalid", "{r}");

    // One document, four lines as a PINT AE invoice gives them: S 1,000/50, Z 500, E 200, a domestic reverse charge
    // of 2,000: box 9 1,000/50, boxes 3 and 10 2,000/100, four FAF lines.
    let lines = json!([
        line("Cables", "1000", "50", "standard", json!({})),
        line("Export packing", "500", "0", "zero", json!({})),
        line("Bank fee", "200", "0", "exempt", json!({})),
        line("Gold", "2000", "100", "reverse_charge", json!({}))
    ]);
    b.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(purchase("2026-07-10", "0", "0", "taxable", json!({ "document_number": "PA-7", "lines": lines }))),
    )
    .await;
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&q3, "9"), ("1000".into(), "50".into(), "0".into()));
    assert_eq!((vat_box(&q3, "3").0, vat_box(&q3, "3").1), ("2000".into(), "100".into()));
    assert_eq!((vat_box(&q3, "10").0, vat_box(&q3, "10").1), ("2000".into(), "100".into()));
    let rows = faf_purchases(&mut b, &base, "2026-07-01", "2026-09-30").await;
    assert_eq!(
        rows.iter().map(|r| (r.1.as_str(), r.4.as_str())).collect::<Vec<_>>(),
        [("1", "SR"), ("2", "ZR"), ("3", "EX"), ("4", "RC")]
    );
    // A foreign supplier: reverse charge on the services line only, the zero-rated line carries no VAT.
    let lines = json!([
        line("Consulting", "1000", "50", "reverse_charge", json!({})),
        line("Shipped samples", "1000", "0", "zero", json!({}))
    ]);
    let abroad = json!({ "document_number": "DE-1", "supplier_name": "Berlin Consulting GmbH", "supplier_trn": null,
                         "supplier_country": "DE", "lines": lines });
    b.ok("POST", &format!("{base}/expenses"), Some(purchase("2026-10-10", "0", "0", "taxable", abroad))).await;
    let q4 = b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    assert_eq!(
        (vat_box(&q4, "3").0, vat_box(&q4, "3").1, vat_box(&q4, "10").1),
        ("1000".into(), "50".into(), "50".into())
    );
    // Paid: 1,550, then 3,750 (the reverse-charge VAT is owed to the FTA, not paid), then 2,000.
    assert_eq!(balance(&mut b, &base, "1010", "2026-10-31").await, dec("-7300"), "the supplier of DE-1 is paid 2,000");
}

/// B039: input tax is recovered in the period the tax invoice is received (or the next, by choice; later is flagged
/// for a voluntary disclosure), and a supplier credit note reduces it when received, whether the earlier period is
/// open or filed. The FAF keeps the supplier's date.
#[tokio::test]
async fn input_tax_follows_the_tax_invoice() {
    let Some((mut b, base)) = setup().await else { return };
    let monthly = json!({ "vat_period_months": 1, "vat_first_period_start": "2027-01-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(monthly)).await;
    let vat = async |b: &mut Browser, month: &str| b.ok("GET", &format!("{base}/filings/vat/{month}"), None).await;
    let late_check = |f: &Value| {
        f["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["code"] == "input_tax_recovered_late")
            .map(|c| c["refs"].clone())
    };
    // Dated 20 January, received 5 March: in March, never in January.
    let received = post(
        &mut b,
        &base,
        purchase(
            "2027-01-20",
            "1000",
            "50",
            "taxable",
            json!({ "document_number": "R-1", "received_on": "2027-03-05" }),
        ),
    )
    .await;
    assert_eq!(vat_box(&vat(&mut b, "2027-01-01").await, "9").1, "0");
    assert_eq!(vat_box(&vat(&mut b, "2027-03-01").await, "9").1, "50");
    let rows = faf_purchases(&mut b, &base, "2027-03-01", "2027-03-31").await;
    assert_eq!(rows.len(), 1);
    let faf = b.ok("GET", &format!("{base}/faf?from=2027-03-01&to=2027-03-31"), None).await;
    assert!(faf["content"].as_str().unwrap().contains("20-01-2027"), "the FAF keeps the supplier's date");
    // April by choice (the period after), no check; May needs a voluntary disclosure instead: flagged.
    post(
        &mut b,
        &base,
        purchase(
            "2027-01-21",
            "100",
            "5",
            "taxable",
            json!({ "document_number": "R-2", "received_on": "2027-03-05", "vat_date": "2027-04-10" }),
        ),
    )
    .await;
    let april = vat(&mut b, "2027-04-01").await;
    assert_eq!((vat_box(&april, "9").1, late_check(&april)), ("5".into(), None));
    let may = post(
        &mut b,
        &base,
        purchase(
            "2027-01-22",
            "200",
            "10",
            "taxable",
            json!({ "document_number": "R-3", "received_on": "2027-03-05", "vat_date": "2027-05-10" }),
        ),
    )
    .await;
    assert_eq!(late_check(&vat(&mut b, "2027-05-01").await), Some(json!([may])));
    let _ = received;
    // January filed: a tax invoice dated then but received in February is recorded in February; dated and received
    // then, it is refused.
    file_vat(&base, "2027-01-01", "2027-01-31").await;
    post(
        &mut b,
        &base,
        purchase(
            "2027-01-25",
            "300",
            "15",
            "taxable",
            json!({ "document_number": "R-4", "received_on": "2027-02-03" }),
        ),
    )
    .await;
    assert_eq!(vat_box(&vat(&mut b, "2027-02-01").await, "9").1, "15");
    let refused = b
        .call(
            "POST",
            &format!("{base}/expenses"),
            Some(purchase("2027-01-25", "300", "15", "taxable", json!({ "document_number": "R-5" }))),
        )
        .await;
    assert_eq!((refused.0, refused.1["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    // A credit note dated 31 March, received 2 April, reduces April's input tax, March open or filed.
    let credit = |n: &str| {
        purchase(
            "2027-03-31",
            "100",
            "5",
            "taxable",
            json!({ "document_number": n, "credit_note": true, "received_on": "2027-04-02" }),
        )
    };
    post(&mut b, &base, credit("CN-1")).await;
    assert_eq!(vat_box(&vat(&mut b, "2027-03-01").await, "9").1, "50", "March as it was");
    file_vat(&base, "2027-03-01", "2027-03-31").await;
    post(&mut b, &base, credit("CN-2")).await;
    assert_eq!(vat_box(&vat(&mut b, "2027-04-01").await, "9").1, "-5", "5 claimed less two credits of 5");
}

/// B003: goods and services employees use for their own benefit recover no input tax unless an exception of Executive
/// Regulation Art. 53(1)(c) holds (Cabinet Decision 149/2026 from 1 October 2026, FTA Decision 17/2026).
#[tokio::test]
async fn employee_benefits_recover_only_under_an_exception() {
    let Some((mut b, base)) = setup().await else { return };
    let benefit = |date: &str, number: &str, exception: Value, extra: Value| {
        let mut e = purchase(
            date,
            "10000",
            "500",
            "taxable",
            json!({ "document_number": number, "category": "employee_benefits",
                                                                         "description": "Staff accommodation", "employee_benefit": exception }),
        );
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let checks = |f: &Value| -> Vec<String> {
        f["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["code"] == "employee_benefit_input_claimed")
            .map_or(Vec::new(), |c| {
                c["refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect()
            })
    };
    // No exception: recoverable 0 by default, box 9 leaves its VAT out.
    let none =
        b.ok("POST", &format!("{base}/expenses"), Some(benefit("2026-10-01", "A-1", Value::Null, json!({})))).await;
    assert_eq!((n(&none["recoverable_percent"]), n(&none["totals"]["recoverable_vat_aed"])), ("0".into(), "0".into()));
    // A documented policy in an FTA Decision 17/2026 case with its condition (no cash alternative): recoverable.
    let policy = json!({ "exception": "contract_or_policy", "policy_case": "work_accommodation", "no_cash_alternative": true, "policy_file": "HR-POL-7" });
    let ok = b.ok("POST", &format!("{base}/expenses"), Some(benefit("2026-10-01", "A-2", policy, json!({})))).await;
    assert_eq!(n(&ok["totals"]["recoverable_vat_aed"]), "500");
    // Without the condition after the decision, nothing; the day before, the old rule takes any policy.
    let bare = json!({ "exception": "contract_or_policy", "policy_file": "HR-POL-7" });
    let after =
        b.ok("POST", &format!("{base}/expenses"), Some(benefit("2026-10-01", "A-3", bare.clone(), json!({})))).await;
    assert_eq!(n(&after["totals"]["recoverable_vat_aed"]), "0");
    let before = b.ok("POST", &format!("{base}/expenses"), Some(benefit("2026-09-30", "A-4", bare, json!({})))).await;
    assert_eq!(n(&before["totals"]["recoverable_vat_aed"]), "500");
    assert!(
        checks(&b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await).is_empty(),
        "no check under the old rule"
    );
    // Health insurance: the employee, one spouse and three children; a fourth child is flagged. A new hire housed for
    // 45 days is flagged too (30 at most).
    let family = |children: u8| json!({ "exception": "health_insurance", "spouses": 1, "children": children });
    let three = b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(benefit("2026-10-05", "H-3", family(3), json!({ "description": "Medical cover" }))),
        )
        .await;
    let four = b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(benefit("2026-10-05", "H-4", family(4), json!({ "description": "Medical cover" }))),
        )
        .await;
    let hire = json!({ "exception": "contract_or_policy", "policy_case": "new_hire_accommodation" });
    let long = b
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(benefit(
                "2026-10-06",
                "N-1",
                hire,
                json!({ "service_start": "2026-10-06", "service_end": "2026-11-19" }),
            )),
        )
        .await;
    let q4 = b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    let flagged = checks(&q4);
    assert!(
        flagged.contains(&four["id"].as_str().unwrap().to_string())
            && flagged.contains(&long["id"].as_str().unwrap().to_string()),
        "{flagged:?}"
    );
    assert!(
        !flagged.contains(&three["id"].as_str().unwrap().to_string())
            && !flagged.contains(&ok["id"].as_str().unwrap().to_string())
    );
    // Box 9 of Q4: the policy's 500, the family's 2 × 500, the new hire's 500; the blocked ones none.
    assert_eq!(vat_box(&q4, "9").1, "2000");
    // 6320 Staff benefits: six purchases of 10,000 (the two blocked ones with their 500), the new hire's 26 of 45 days.
    assert_eq!(balance(&mut b, &base, "6320", "2026-10-31").await, dec("66777.78"), "blocked VAT is a cost");
}

/// Confirms the checklist of the VAT return of the period starting `start`, approves it and marks it filed.
async fn approve_and_file(b: &mut Browser, base: &str, start: &str) {
    let path = format!("{base}/filings/vat/{start}");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{path}/confirm"), Some(json!({ "item": item }))).await;
    }
    b.ok("POST", &format!("{path}/approve"), None).await;
    b.ok("POST", &format!("{path}/mark-filed"), Some(json!({ "reference": "FTA-1", "filed_at": "2028-01-20" }))).await;
}

fn check_refs(filing: &Value, code: &str) -> Option<(String, Vec<String>)> {
    let c = filing["checks"].as_array().unwrap().iter().find(|c| c["code"] == code)?;
    let refs = c["refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect();
    Some((c["severity"].as_str().unwrap().to_string(), refs))
}

#[tokio::test]
async fn supplier_notice_runs_from_supply() {
    let Some((mut b, base)) = setup().await else { return };
    let id = post(
        &mut b,
        &base,
        purchase("2026-04-05", "1000", "50", "taxable", json!({"supply_date":"2026-03-25","due_date":"2026-04-30"})),
    )
    .await;
    let path = format!("{base}/expenses/{id}/bad-debt-notice");
    let early = b.call("POST", &path, Some(json!({"date":"2026-09-25","amount":"1050"}))).await;
    assert_eq!(early.1["fields"]["date"], "too_early");
    b.ok("POST", &path, Some(json!({"date":"2026-09-30","amount":"1050"}))).await;
    let q = b.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    assert_eq!(vat_box(&q, "9").2, "-50");
    assert_eq!(balance(&mut b, &base, "1310", "2026-09-30").await, dec("50"));
}

/// Two equal payments of a bill are two. A filed return without the bill's input tax leaves its money alone; closed books
/// keep it.
#[tokio::test]
async fn a_closed_month_counts_equal_bill_payments_separately() {
    let Some((mut b, base)) = setup().await else { return };
    let extra = json!({ "document_number": "U-0", "due_date": "2027-03-31", "treatment": "zero" });
    let bill = post(&mut b, &base, purchase("2027-01-10", "1000", "0", "taxable", extra)).await;
    let path = format!("{base}/expenses/{bill}/payments");
    let pay = json!({ "date": "2027-02-01", "amount": "100", "method": "bank_transfer" });
    b.ok("POST", &path, Some(pay.clone())).await;
    let both = b.ok("POST", &path, Some(pay.clone())).await;
    let id = both["payments"][0]["id"].as_str().unwrap();
    approve_and_file(&mut b, &base, "2027-01-01").await;
    let third = b.ok("POST", &path, Some(pay.clone())).await;
    let extra = third["payments"][2]["id"].as_str().unwrap();
    b.ok("DELETE", &format!("{path}/{extra}"), None).await;
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let company: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    sqlx::query("UPDATE companies SET books_closed_until = '2027-03-31' WHERE id = $1")
        .bind(company)
        .execute(&db)
        .await
        .unwrap();
    for (status, error) in
        [b.call("DELETE", &format!("{path}/{id}"), None).await, b.call("POST", &path, Some(pay)).await]
    {
        assert_eq!((status, error["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    }
    assert_eq!(balance(&mut b, &base, "2000", "2027-03-31").await, dec("-800"));
}

/// B040: input tax on what a bill still owes six months after its agreed payment date is taken back in the return of
/// the period holding the first day after them (Executive Regulation Art. 54(2); VATP017), and recovered again in the
/// return of the period it is paid in; a supplier's bad-debt notice takes it back in the notice's period (Decree-Law
/// Art. 64(2)-(3)). Box 9's adjustment column, 1310 Input VAT suspended in the books; derived, so a return worked out
/// twice is the same, and a filed return keeps its figures.
#[tokio::test]
async fn unpaid_bills_give_back_their_input_tax() {
    let Some((mut b, base)) = setup().await else { return };
    let bill = |date: &str, net: &str, vat: &str, due: &str, n: &str| {
        purchase(date, net, vat, "taxable", json!({ "document_number": n, "due_date": due }))
    };
    let pay = async |b: &mut Browser, id: &str, date: &str, amount: &str| {
        let body = json!({ "date": date, "amount": amount, "method": "bank_transfer" });
        b.ok("POST", &format!("{base}/expenses/{id}/payments"), Some(body)).await
    };
    let q3 = format!("{base}/filings/vat/2027-07-01");
    let q4 = format!("{base}/filings/vat/2027-10-01");
    // Due 31 December 2026: the six months end on 30 June 2027, so Q3 2027 takes the 50 back; paid 15 November: Q4.
    let a = post(&mut b, &base, bill("2026-12-01", "1000", "50", "2026-12-31", "U-1")).await;
    // Paid on the last day of the six months: nothing.
    let paid_in_time = post(&mut b, &base, bill("2026-12-02", "200", "10", "2026-12-31", "U-2")).await;
    pay(&mut b, &paid_in_time, "2027-06-30", "210").await;
    // Due 31 January 2027: the six months end on 31 July, mid-quarter; Q3 takes it (the return holding 1 August).
    let c = post(&mut b, &base, bill("2027-01-15", "2000", "100", "2027-01-31", "U-3")).await;
    let d = post(&mut b, &base, bill("2027-01-16", "400", "20", "2027-01-31", "U-4")).await;
    pay(&mut b, &d, "2027-07-31", "420").await;
    // Half paid before the six months end: only the other half's 15; the rest paid in December restores exactly that.
    let e = post(&mut b, &base, bill("2027-01-17", "600", "30", "2027-01-31", "U-5")).await;
    pay(&mut b, &e, "2027-02-15", "315").await;
    let f = b.ok("GET", &q3, None).await;
    assert_eq!(vat_box(&f, "9").2, "-165", "-50 - 100 - 15: {}", f["vat"]["input_vat"]);
    let (severity, refs) = check_refs(&f, "input_tax_adjusted").unwrap();
    assert_eq!((severity.as_str(), refs.len()), ("info", 3));
    assert!(refs.contains(&a) && refs.contains(&c) && refs.contains(&e) && !refs.contains(&d), "{refs:?}");
    let reasons: Vec<(&str, &str)> = f["vat"]["input_vat"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["date"].as_str().unwrap(), c["reason"].as_str().unwrap()))
        .collect();
    assert!(reasons.contains(&("2027-07-01", "unpaid")) && reasons.contains(&("2027-08-01", "unpaid")), "{reasons:?}");
    // In the books: the 165 sits in 1310 from 1 August, out of 1300.
    assert_eq!(balance(&mut b, &base, "1310", "2027-07-31").await, dec("50"));
    assert_eq!(balance(&mut b, &base, "1310", "2027-08-01").await, dec("165"));
    assert_eq!(f["vat_accounts"]["ok"], true, "{}", f["vat_accounts"]);
    assert_eq!(b.ok("GET", &q3, None).await["vat"], f["vat"], "worked out twice, the same");

    // A supplier's notice: too early up to six months after the date of supply, never more than is owed.
    let g = post(&mut b, &base, bill("2027-01-10", "1000", "50", "2027-12-31", "U-6")).await;
    let notice = format!("{base}/expenses/{g}/bad-debt-notice");
    let refused = b.call("POST", &notice, Some(json!({ "date": "2027-07-10", "amount": "1050" }))).await;
    assert_eq!(
        (refused.0, refused.1["fields"]["date"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("too_early"))
    );
    let refused = b.call("POST", &notice, Some(json!({ "date": "2027-08-20", "amount": "1050.01" }))).await;
    assert_eq!(refused.1["fields"]["amount"], "amount_exceeds_due");
    let noted = b.ok("POST", &notice, Some(json!({ "date": "2027-08-20", "amount": "1050" }))).await;
    assert_eq!(
        (noted["bad_debt_notice"]["amount"].as_str(), noted["input_vat_changes"][0]["reason"].as_str()),
        (Some("1050"), Some("bad_debt"))
    );
    // An edit keeps the notice (the server's), and a body cannot set one.
    let mut edited = noted.clone();
    edited["bad_debt_notice"] = Value::Null;
    edited["description"] = json!("Printer paper");
    let edited = b.ok("PUT", &format!("{base}/expenses/{g}"), Some(edited)).await;
    assert_eq!(edited["bad_debt_notice"]["date"], "2027-08-20");
    assert_eq!(vat_box(&b.ok("GET", &q3, None).await, "9").2, "-215");
    // Nor a purchase file: the notice is recorded, and checked, on the bill.
    let mut row = bill("2027-01-11", "100", "5", "2027-12-31", "U-7");
    row["bad_debt_notice"] = json!({ "date": "2027-01-12", "amount": "-105" });
    let imported = b.ok("POST", &format!("{base}/import/expenses"), Some(json!({ "rows": [row] }))).await;
    assert_eq!(imported["created"]["expenses"], 1, "{imported}");
    let list = b.ok("GET", &format!("{base}/expenses"), None).await;
    let u7 = list.as_array().unwrap().iter().find(|e| e["document_number"] == "U-7").cloned().unwrap();
    assert!(u7["bad_debt_notice"].is_null(), "{u7}");
    assert!(u7["input_vat_changes"].as_array().unwrap().iter().all(|c| c["reason"] == "unpaid"), "{u7}");

    // Q3 approved and filed: what is paid later goes in Q4 and Q3 stays as filed; a payment that would change Q3 is
    // refused.
    approve_and_file(&mut b, &base, "2027-07-01").await;
    let filed = b.ok("GET", &q3, None).await;
    pay(&mut b, &a, "2027-11-15", "1050").await;
    pay(&mut b, &e, "2027-12-01", "315").await;
    pay(&mut b, &g, "2027-12-20", "1050").await;
    let late = b
        .call("POST", &format!("{base}/expenses/{c}/payments"), Some(json!({ "date": "2027-07-20", "amount": "2100" })))
        .await;
    assert_eq!((late.0, late.1["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(b.ok("GET", &q3, None).await["vat"], filed["vat"]);
    let f4 = b.ok("GET", &q4, None).await;
    assert_eq!(vat_box(&f4, "9").2, "115", "+50 + 15 + 50 recovered again");
    assert_eq!(balance(&mut b, &base, "1310", "2027-12-31").await, dec("100"), "only U-3 is still unpaid");
    assert_eq!(f4["vat_accounts"]["ok"], true, "{}", f4["vat_accounts"]);
    // The notice cannot be taken away from the filed quarter.
    let gone = b.call("DELETE", &notice, None).await;
    assert_eq!((gone.0, gone.1["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));

    // On the cash basis the books hold a bill's input tax only once paid: the adjustments book nothing and are entered.
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "basis": "cash" }))).await;
    let cash = b.ok("GET", &q4, None).await;
    assert_eq!(
        (&cash["vat_accounts"]["ok"], &cash["vat_accounts"]["basis"]),
        (&json!(true), &json!("cash")),
        "{}",
        cash["vat_accounts"]
    );
}

/// A reverse-charge bill (imported services) unpaid six months after its due date gives back the input tax box 10
/// recovered, in box 9's adjustment column: EmaraTax's VAT 201 has one input tax adjustment column (box 9's; the online
/// form and its offline template have none in box 10). Box 11 carries it, the books agree.
#[tokio::test]
async fn a_reverse_charge_bills_change_is_in_box_9s_adjustment() {
    let Some((mut b, base)) = setup().await else { return };
    let extra = json!({ "document_number": "CH-9", "due_date": "2027-01-31", "supplier_name": "Cloud Hosting Inc",
        "supplier_trn": null, "supplier_country": "US", "treatment": "reverse_charge" });
    post(&mut b, &base, purchase("2027-01-15", "2000", "100", "taxable", extra)).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!((vat_box(&q1, "3").1, vat_box(&q1, "10").1), ("100".into(), "100".into()));
    // Unpaid on 31 July 2027: Q3 takes the 100 back, in box 9's adjustment column.
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2027-07-01"), None).await;
    assert_eq!(vat_box(&q3, "9").2, "-100", "{}", q3["vat"]["input_vat"]);
    assert_eq!(
        (vat_box(&q3, "10").2, vat_box(&q3, "11").2),
        (String::new(), "-100".into()),
        "box 10 has no adjustment"
    );
    assert_eq!((n(&q3["vat"]["input_vat"]["box9"]), n(&q3["vat"]["input_vat"]["box10"])), ("0".into(), "-100".into()));
    assert_eq!(vat_box(&q3, "13").1, "-100");
    assert_eq!(q3["vat_accounts"]["ok"], true, "{}", q3["vat_accounts"]);
}

/// Residual input tax is recovered at its period's percentage, and that is what the six-month rule takes back and the
/// payment recovers again (Executive Regulation Art. 54(2), 55(7); VATP017): 50 of VAT on a bill due 31 March 2027,
/// 25 of it recovered at 50%, unpaid on 30 September: Q4 takes the 25 back, paid in January 2028: Q1 2028 recovers it.
#[tokio::test]
async fn an_unpaid_bills_residual_input_tax_is_taken_back_as_recovered() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    post(&mut b, &base, purchase("2027-02-01", "1000", "50", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2027-02-02", "1000", "50", "exempt", json!({}))).await;
    let extra = json!({ "document_number": "R-1", "due_date": "2027-03-31" });
    let bill = post(&mut b, &base, purchase("2027-03-01", "1000", "50", "residual", extra)).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(
        (n(&q1["vat"]["recovery"]["percent"]), n(&q1["vat"]["recovery"]["recoverable"])),
        ("50".into(), "25".into())
    );

    approve_and_file(&mut b, &base, "2027-01-01").await;
    let q4 = b.ok("GET", &format!("{base}/filings/vat/2027-10-01"), None).await;
    assert_eq!(vat_box(&q4, "9").2, "-25", "{}", q4["vat"]["input_vat"]);
    assert_eq!(balance(&mut b, &base, "1310", "2027-09-30").await, Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "1310", "2027-10-01").await, dec("25"));
    assert_eq!(q4["vat_accounts"]["ok"], true, "{}", q4["vat_accounts"]);

    approve_and_file(&mut b, &base, "2027-10-01").await;
    let early = json!({ "date": "2027-09-30", "amount": "525", "method": "bank_transfer" });
    let (status, _) = b.call("POST", &format!("{base}/expenses/{bill}/payments"), Some(early)).await;
    assert_eq!(status, StatusCode::CONFLICT, "a September payment would change the filed October reduction");
    let body = json!({ "date": "2028-01-15", "amount": "1050", "method": "bank_transfer" });
    let paid = b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(body)).await;
    // The bill shows the changes the returns report.
    let listed = b.ok("GET", &format!("{base}/expenses"), None).await;
    let listed = listed.as_array().unwrap().iter().find(|e| e["id"] == bill.as_str()).unwrap().clone();
    let read = b.ok("GET", &format!("{base}/expenses/{bill}"), None).await;
    for e in [&paid, &listed, &read] {
        let changes: Vec<_> = e["input_vat_changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["date"].as_str().unwrap().to_string(), n(&c["box9"])))
            .collect();
        assert_eq!(changes, [("2027-10-01".into(), "-25".into()), ("2028-01-15".into(), "25".into())]);
    }
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2028-01-01"), None).await;
    assert_eq!(vat_box(&q1, "9").2, "25", "{}", q1["vat"]["input_vat"]);
    assert_eq!(balance(&mut b, &base, "1310", "2028-01-15").await, Decimal::ZERO);
    assert_eq!(q1["vat_accounts"]["ok"], true, "{}", q1["vat_accounts"]);
}

/// A return filed before residual input tax followed its bills (a legacy one) took back only the direct 50 of a mixed
/// bill unpaid six months after its due date, not the 33.50 of residual VAT its quarter recovered. Its payments, in two
/// parts, give back only those 50: the residual the filed return never took back is never recovered a second time.
#[tokio::test]
async fn a_legacy_return_keeps_a_mixed_bills_later_changes_direct() {
    let Some((mut b, base, recovery)) = setup_keyed().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    post(&mut b, &base, purchase("2027-01-05", "1000", "50", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2027-01-06", "1000", "50", "exempt", json!({}))).await;
    let line = |attribution: &str| {
        json!({ "description": "Goods", "category": "office", "net_amount": "1000", "vat_amount": "50",
                "treatment": "standard", "attribution": attribution })
    };
    let extra =
        json!({ "document_number": "M-1", "due_date": "2027-01-31", "lines": [line("taxable"), line("residual")] });
    let bill = post(&mut b, &base, purchase("2027-01-10", "0", "0", "taxable", extra)).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    // 100 taxable against 50 exempt: 67%, so 33.50 of the residual 50.
    assert_eq!(n(&q1["vat"]["recovery"]["recoverable"]), "33.5", "{}", q1["vat"]["recovery"]);
    approve_and_file(&mut b, &base, "2027-01-01").await;
    // Unpaid on 1 August: today's app takes back 83.50 (the direct 50 and the residual 33.50).
    let q3 = b.ok("GET", &format!("{base}/filings/vat/2027-07-01"), None).await;
    assert_eq!(vat_box(&q3, "9").2, "-83.5", "{}", q3["vat"]["input_vat"]);
    approve_and_file(&mut b, &base, "2027-07-01").await;
    // As an older version filed it: the direct 50 only.
    let cid: uuid::Uuid = base.rsplit('/').next().unwrap().parse().unwrap();
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let wrapped: Vec<u8> = sqlx::query_scalar("SELECT recovery_wrapped_dek FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(&db)
        .await
        .unwrap();
    let raw = fiscenvo::crypto::parse_recovery_key(&recovery).unwrap();
    let aad = fiscenvo::company::recovery_aad(cid, 1);
    let dek = fiscenvo::crypto::open_sealed_key(&fiscenvo::crypto::recovery_secret(&raw), &aad, &wrapped).unwrap();
    let q3_start = time::macros::date!(2027 - 07 - 01);
    let at = fiscenvo::filings::aad_for(cid, "vat", q3_start);
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM filings WHERE company_id = $1 AND kind = 'vat' AND period_start = $2")
            .bind(cid)
            .bind(q3_start)
            .fetch_one(&db)
            .await
            .unwrap();
    let mut data: Value =
        serde_json::from_slice(&fiscenvo::crypto::decrypt(&dek, at.as_bytes(), &sealed).unwrap()).unwrap();
    let changes = data["approved"]["figures"]["input_vat"]["changes"].as_array_mut().unwrap();
    let row = changes.iter_mut().find(|c| c["expense_id"] == bill.as_str()).unwrap();
    row["box9"] = json!("-50.00");
    sqlx::query("UPDATE filings SET data = $3 WHERE company_id = $1 AND kind = 'vat' AND period_start = $2")
        .bind(cid)
        .bind(q3_start)
        .bind(fiscenvo::crypto::encrypt(&dek, at.as_bytes(), &serde_json::to_vec(&data).unwrap()))
        .execute(&db)
        .await
        .unwrap();
    // Half paid in November, the rest in January: 25 back each time.
    for (date, quarter) in [("2027-11-10", "2027-10-01"), ("2028-01-20", "2028-01-01")] {
        let body = json!({ "date": date, "amount": "1050", "method": "bank_transfer" });
        b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(body)).await;
        let r = b.ok("GET", &format!("{base}/filings/vat/{quarter}"), None).await;
        assert_eq!(vat_box(&r, "9").2, "25", "{quarter}: {}", r["vat"]["input_vat"]);
    }
    let changes = b.ok("GET", &format!("{base}/expenses/{bill}"), None).await["input_vat_changes"].clone();
    let total: Decimal = changes.as_array().unwrap().iter().map(|c| dec(c["box9"].as_str().unwrap())).sum();
    assert_eq!(total, dec("0"), "what the filed return took back, given back once: {changes}");
}

/// B041 for residual input tax: a bill of AED 120,000 to be paid in cash recovers none of its 6,000 residual VAT in Q1;
/// paid by bank in April, Q2 recovers what Q1's 50% gives it (3,000), as a bill's direct input tax is recovered then.
#[tokio::test]
async fn a_cash_blocked_residual_bill_paid_by_bank_recovers_its_share() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    post(&mut b, &base, purchase("2027-01-05", "1000", "50", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2027-01-06", "1000", "50", "exempt", json!({}))).await;
    let extra = json!({ "document_number": "R-C", "due_date": "2027-03-31", "intended_payment_method": "cash" });
    let bill = post(&mut b, &base, purchase("2027-01-10", "120000", "6000", "residual", extra)).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(vat_box(&q1, "9").1, "50", "{}", q1["vat"]["recovery"]);
    approve_and_file(&mut b, &base, "2027-01-01").await;
    let body = json!({ "date": "2027-04-05", "amount": "126000", "method": "bank_transfer" });
    let paid = b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(body)).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2027-04-01"), None).await;
    assert_eq!(vat_box(&q2, "9").2, "3000", "{}", q2["vat"]["input_vat"]);
    assert_eq!(q2["vat_accounts"]["ok"], true, "{}", q2["vat_accounts"]);
    assert_eq!(balance(&mut b, &base, "1300", "2027-04-05").await, dec("3050"));
    let change = &paid["input_vat_changes"][0];
    assert_eq!(
        (change["date"].as_str(), change["reason"].as_str(), n(&change["box9"])),
        (Some("2027-04-05"), Some("cash"), "3000".into())
    );
}

/// B041: a supply dated from 1 January 2027 whose VAT-exclusive value paid, or to be paid, in cash is above AED
/// 100,000.00 recovers no input tax (Executive Regulation Art. 54(3); MD 256/2026 Art. 3(1), 5): out of box 9, its VAT a
/// cost, the FAF agreeing. Paid partly in cash, the cash share counts. A bill to be paid in cash and paid by bank after
/// its quarter recovers in the quarter it is paid. Over 12 months above AED 1,000,000 the crossing supply is named;
/// cash purchases close together from one supplier look split (Art. 3(2), 4(2)). The cash payments report lists how
/// each purchase was paid (Art. 4(3)).
#[tokio::test]
async fn cash_payments_above_the_limit() {
    let Some((mut b, base)) = setup().await else { return };
    let cash = |date: &str, net: &str, vat: &str, n: &str, supplier: &str| {
        let extra =
            json!({ "document_number": n, "payment_method": "cash", "supplier_name": supplier, "supplier_trn": null });
        purchase(date, net, vat, "taxable", extra)
    };
    let q1 = format!("{base}/filings/vat/2027-01-01");
    let at_limit = post(&mut b, &base, cash("2027-01-01", "100000.00", "5000", "C-1", "Souk Traders")).await;
    let over = post(&mut b, &base, cash("2027-01-01", "100000.01", "5000", "C-2", "Souk Traders")).await;
    // The day before the decision applies: recovered.
    post(&mut b, &base, cash("2026-12-31", "150000", "7500", "C-3", "Souk Traders")).await;
    // By bank, any amount.
    let bank = purchase(
        "2027-02-01",
        "500000",
        "25000",
        "taxable",
        json!({ "document_number": "B-1", "payment_method": "bank_transfer" }),
    );
    post(&mut b, &base, bank).await;
    let f = b.ok("GET", &q1, None).await;
    assert_eq!(vat_box(&f, "9"), ("600000".into(), "30000".into(), "0".into()), "5,000 + 25,000; not C-2's");
    assert_eq!(check_refs(&f, "input_tax_cash_over_limit"), Some(("error".into(), vec![over.clone()])));
    assert_eq!(f["vat"]["input_vat"]["cash_blocked_vat"], "5000.00");
    assert_eq!(vat_box(&b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await, "9").1, "7500");
    let e = b.ok("GET", &format!("{base}/expenses/{over}"), None).await;
    assert_eq!((e["cash_blocked"].as_bool(), e["totals"]["recoverable_vat_aed"].as_str()), (Some(true), Some("0.00")));
    let _ = at_limit;
    // The FAF agrees with box 9 and the VAT accounts; the VAT taken is a cost (7000 Office: 150,000 + 100,000 +
    // 100,000.01 + 5,000).
    let check = b.ok("GET", &format!("{base}/faf/check?from=2027-01-01&to=2027-03-31"), None).await;
    assert_eq!((&check["purchases"]["ok"], &check["vat_accounts"]["ok"]), (&json!(true), &json!(true)), "{check}");
    assert_eq!(balance(&mut b, &base, "1300", "2027-01-01").await, dec("12500"), "C-3's 7,500 and C-1's 5,000");
    assert_eq!(balance(&mut b, &base, "7000", "2027-01-01").await, dec("355000.01"));

    // Paid partly in cash: 105,000 of 157,500 in cash is 100,000.00 of value, recovered with a warning.
    let part = purchase(
        "2027-02-15",
        "150000",
        "7500",
        "taxable",
        json!({ "document_number": "P-1", "due_date": "2027-03-15" }),
    );
    let part = post(&mut b, &base, part).await;
    for (amount, method) in [("105000", "cash"), ("52500", "bank_transfer")] {
        let body = json!({ "date": "2027-02-15", "amount": amount, "method": method });
        b.ok("POST", &format!("{base}/expenses/{part}/payments"), Some(body)).await;
    }
    let f = b.ok("GET", &q1, None).await;
    assert_eq!(check_refs(&f, "cash_part_paid"), Some(("warning".into(), vec![part.clone()])));
    assert_eq!(vat_box(&f, "9").1, "37500");

    // To be paid in cash at its tax point: nothing recovered in Q1; paid by bank in Q2 after Q1 is filed: Q2 recovers it.
    let intended = purchase(
        "2027-03-10",
        "200000",
        "10000",
        "taxable",
        json!({ "document_number": "I-1", "due_date": "2027-03-31", "intended_payment_method": "cash" }),
    );
    let intended = post(&mut b, &base, intended).await;
    assert_eq!(vat_box(&b.ok("GET", &q1, None).await, "9").1, "37500");
    approve_and_file(&mut b, &base, "2027-01-01").await;
    let filed = b.ok("GET", &q1, None).await;
    let body = json!({ "date": "2027-04-05", "amount": "210000", "method": "bank_transfer" });
    b.ok("POST", &format!("{base}/expenses/{intended}/payments"), Some(body)).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2027-04-01"), None).await;
    assert_eq!(vat_box(&q2, "9").2, "10000", "{}", q2["vat"]["input_vat"]);
    assert_eq!(q2["vat"]["input_vat"]["changes"][0]["reason"], "cash");
    assert_eq!(q2["vat_accounts"]["ok"], true, "{}", q2["vat_accounts"]);
    assert_eq!(b.ok("GET", &q1, None).await["vat"], filed["vat"], "Q1 as filed");

    // Split: two cash purchases of 60,000 from one supplier ten days apart.
    let s1 = post(&mut b, &base, cash("2027-04-10", "60000", "3000", "S-1", "Split Co")).await;
    let s2 = post(&mut b, &base, cash("2027-04-20", "60000", "3000", "S-2", "Split Co")).await;
    // An employee paid in cash: it counts too. With what went before (100,000 + 100,000.01 + 100,000 + 120,000),
    // 500,000 stays under AED 1,000,000 and 400,000.01 more crosses it.
    let mut big = cash("2027-05-02", "500000", "25000", "Y-1", "Yard Co");
    big["payment_method"] = json!("employee");
    big["paid_in_cash"] = json!(true);
    post(&mut b, &base, big).await;
    let cross = post(&mut b, &base, cash("2027-06-01", "400000.01", "20000", "Y-2", "Yard Co")).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2027-04-01"), None).await;
    let (_, split) = check_refs(&q2, "cash_split_suspected").unwrap();
    assert!(split.contains(&s1) && split.contains(&s2) && split.len() == 2, "{split:?}");
    assert_eq!(check_refs(&q2, "input_tax_cash_over_aggregate"), Some(("error".into(), vec![cross.clone()])));

    // The cash payments report: how each purchase was paid, and the 12 months' cash against AED 1,000,000.
    let r = b.ok("GET", &format!("{base}/reports/cash-purchases?from=2027-01-01&to=2027-06-30"), None).await;
    let row = |id: &str| r["rows"].as_array().unwrap().iter().find(|x| x["id"] == id).cloned().unwrap();
    assert_eq!((row(&over)["status"].as_str(), row(&part)["status"].as_str()), (Some("over_limit"), Some("part_cash")));
    assert!(row(&part)["paid"].as_str().unwrap().contains("2027-02-15 cash 105000"), "{}", row(&part));
    assert_eq!(r["year"]["over"], true, "{}", r["year"]);
    let csv =
        b.call("GET", &format!("{base}/reports/cash-purchases?from=2027-01-01&to=2027-06-30&format=csv"), None).await;
    assert_eq!(csv.0, StatusCode::OK);
    let bad = b.call("GET", &format!("{base}/reports/cash-purchases?from=2027-01-01&to=2026-06-30"), None).await;
    assert_eq!(bad.0, StatusCode::UNPROCESSABLE_ENTITY);

    // Above AED 1,000,000 a blocking warning: approval waits for the adviser's decision, confirmed with its reason.
    let q2p = format!("{base}/filings/vat/2027-04-01");
    let review = q2["checklist"].as_array().unwrap().iter().find(|c| c["item"] == "cash_aggregate_reviewed").cloned();
    assert_eq!(review.map(|c| c["reason"].clone()), Some(json!(true)), "{}", q2["checklist"]);
    for item in fiscenvo::filings::VAT_CHECKLIST {
        b.ok("POST", &format!("{q2p}/confirm"), Some(json!({ "item": item }))).await;
    }
    let refused = b.call("POST", &format!("{q2p}/approve"), None).await;
    assert_eq!((refused.0, refused.1["error"].as_str()), (StatusCode::CONFLICT, Some("checklist_incomplete")));
    let bare = b.call("POST", &format!("{q2p}/confirm"), Some(json!({ "item": "cash_aggregate_reviewed" }))).await;
    assert_eq!((bare.0, bare.1["fields"]["note"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let reason = "Adviser: Y-2 keeps its input VAT pending FTA guidance";
    b.ok("POST", &format!("{q2p}/confirm"), Some(json!({ "item": "cash_aggregate_reviewed", "note": reason }))).await;
    assert_eq!(b.ok("POST", &format!("{q2p}/approve"), None).await["status"], "approved");
    // A return without the check has no such item.
    let q1 = b.ok("GET", &q1, None).await;
    assert!(q1["checklist"].as_array().unwrap().iter().all(|c| c["reason"].is_null()), "{}", q1["checklist"]);
}

/// A bill the cash limit takes at its tax point still has each line's recoverable share checked (0 to 100): paid by
/// bank later, the line recovers at that share, which may never exceed the VAT charged (Decree-Law Arts. 54-55).
#[tokio::test]
async fn a_cash_blocked_bill_still_checks_each_lines_recoverable_share() {
    let Some((mut b, base)) = setup().await else { return };
    for percent in ["1000", "-5"] {
        let line = |net: &str, vat: &str, p: &str| {
            json!({ "description": "Part", "category": "office", "net_amount": net, "vat_amount": vat,
                    "treatment": "standard", "recoverable_percent": p, "attribution": "taxable" })
        };
        let extra = json!({ "document_number": "M-1", "due_date": "2027-03-31", "intended_payment_method": "cash",
                            "lines": [line("120000", "6000", percent), line("1", "0.05", "100")] });
        let (status, err) =
            b.call("POST", &format!("{base}/expenses"), Some(purchase("2027-02-01", "0", "0", "taxable", extra))).await;
        let field = err["fields"]["lines.0.recoverable_percent"].as_str();
        assert_eq!((status, field), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")), "{err}");
    }
}

/// B043: an out-of-scope sales line for a supply made outside the UAE that would be taxable here (Decree-Law Art.
/// 54(1)(b)) counts as a taxable supply in the supplies-based recovery percentage (tax years commencing after 1 October
/// 2027, Executive Regulation Art. 55(7) as amended); unflagged ones count for nothing, and the input-tax method ignores
/// the flag.
#[tokio::test]
async fn supplies_made_abroad_that_would_be_taxable_here() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({ "exempt_supplies": true }))).await;
    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis Retail", "legal_name": "Oasis Retail LLC", "trn": "100765432100003",
                         "legal_id_type": "TL", "legal_id": "1234", "legal_id_authority": "DET",
                         "address": { "street": "Khalifa St", "city": "Dubai", "emirate": "DXB", "country": "AE" } })),
        )
        .await;
    let sell = async |b: &mut Browser, date: &str, lines: Value| {
        let body = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED",
            "issue_date_reason": "Issued on paper during an outage",
            "payment_means": "30", "transaction_flags": "00000000", "lines": lines });
        let id = b.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
        b.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await
    };
    let line = |cat: &str, price: &str, flag: bool| {
        let mut l = json!({ "description": "Work", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price,
                            "tax_category": cat, "would_be_taxable": flag });
        if cat == "E" {
            l["exemption_code"] = json!("DL8.46.1");
        }
        l
    };
    // Tax year April 2028 to March 2029 is on the supplies basis: 100,000 taxable, 100,000 exempt, and 100,000 abroad.
    for (date, flag) in [("2028-04-10", true), ("2027-04-10", true)] {
        sell(&mut b, date, json!([line("S", "100000", false), line("E", "100000", false), line("O", "100000", flag)]))
            .await;
        let shared = purchase(
            &date.replace("-10", "-12"),
            "1000",
            "50",
            "residual",
            json!({ "document_number": format!("R-{date}") }),
        );
        post(&mut b, &base, shared).await;
    }
    let percent = async |b: &mut Browser, start: &str| {
        let f = b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await;
        (f["vat"]["recovery"]["basis"].as_str().unwrap().to_string(), n(&f["vat"]["recovery"]["percent"]))
    };
    assert_eq!(percent(&mut b, "2028-04-01").await, ("supplies".into(), "67".into()), "200,000 of 300,000");
    // Before the switch the input-tax method ignores the flag (and there is no direct input tax: not computed).
    assert_eq!(percent(&mut b, "2027-04-01").await.0, "input_tax");
    // Unflagged, the abroad line counts for nothing: 100,000 of 200,000.
    sell(&mut b, "2028-04-11", json!([line("O", "100000", false)])).await;
    assert_eq!(percent(&mut b, "2028-04-01").await.1, "67");
    // A flag on any other line is dropped.
    let flagged = sell(&mut b, "2028-04-12", json!([line("Z", "10", true)])).await;
    assert!(flagged["lines"][0].get("would_be_taxable").is_none(), "{}", flagged["lines"][0]);
}

#[tokio::test]
async fn asset_classes_roll_forward_and_partial_retirement() {
    let Some((mut b, base)) = setup().await else { return };
    let ledger = format!("{base}/ledger");
    for (code, kind) in [("1601", "asset"), ("1602", "asset"), ("7401", "expense"), ("7402", "expense")] {
        b.ok(
            "POST",
            &format!("{ledger}/accounts"),
            Some(json!({"code":code,"name":format!("Equipment {code}"),"type":kind})),
        )
        .await;
    }
    let class=b.ok("POST",&format!("{ledger}/asset-classes"),Some(json!({"name":"Machines","cost_account":"1601","accumulated_account":"1602","expense_account":"7401","impairment_account":"7402","method":"declining_balance","rate":"20","useful_life_months":60}))).await;
    let path = format!("{ledger}/fixed-assets");
    let mut machine = json!({"name":"Press","class_id":class["id"],"cost":"100000","acquired":"2025-12-01","in_use_from":"2026-01-01","tag":"P1","location":"Dubai","custodian":"Sam"});
    let asset = b.ok("POST", &path, Some(machine.clone())).await;
    let url = format!("{path}/{}", asset["id"].as_str().unwrap());
    for (day, value) in [("2025-12-31", "0"), ("2026-12-31", "20000"), ("2027-12-31", "36000")] {
        assert_eq!(balance(&mut b, &base, "7401", day).await, dec(value));
    }
    machine["impairments"] = json!([{"date":"2027-12-31","amount":"5000"}]);
    b.ok("PUT", &url, Some(machine.clone())).await;
    assert_eq!(balance(&mut b, &base, "7402", "2027-12-31").await, dec("5000"));
    machine["impairments"].as_array_mut().unwrap().push(json!({"date":"2028-01-01","amount":"-5000.01"}));
    assert_eq!(refused(&mut b, "PUT", &url, machine.clone()).await["impairments"], "out_of_range");
    machine["impairments"][1]["amount"] = json!("-5000");
    machine["partial_disposals"] = json!([{"date":"2028-01-02","amount":"25000"}]);
    b.ok("PUT", &url, Some(machine.clone())).await;
    let report = format!("{path}/roll-forward?from=2028-01-01&to=2028-01-02");
    let r = b.ok("GET", &report, None).await;
    let row = &r["rows"][0];
    assert_eq!(
        (n(&row["opening"]), n(&row["disposals"]), n(&row["closing"])),
        ("59000".into(), "16000".into(), "48000".into())
    );
    assert_eq!(
        balance(&mut b, &base, "1601", "2028-01-02").await + balance(&mut b, &base, "1602", "2028-01-02").await,
        dec("48000")
    );
    assert_eq!(b.call("GET", &format!("{report}&format=csv"), None).await.0, StatusCode::OK);
    let purchase =
        purchase("2026-01-02", "100000", "5000", "taxable", json!({"capitalize":true,"class_id":class["id"]}));
    post(&mut b, &base, purchase).await;
    assert_eq!(balance(&mut b, &base, "1601", "2026-01-31").await, dec("200000"));
    assert_eq!(balance(&mut b, &base, "1500", "2026-01-31").await, Decimal::ZERO);
    // Corrections by adjusting entries only: what is recorded stays, details and the next entries can be added.
    b.ok("PUT", &format!("{ledger}/settings"), Some(json!({"adjusting_entries_only":true}))).await;
    machine["tag"] = json!("P2");
    machine["impairments"].as_array_mut().unwrap().push(json!({"date":"2028-03-31","amount":"1000.00"}));
    b.ok("PUT", &url, Some(machine.clone())).await;
    assert_eq!(balance(&mut b, &base, "7402", "2028-03-31").await, dec("1000"));
    for (field, value) in [("impairments", json!([{"date":"2027-12-31","amount":"4000"}])), ("rate", json!("25"))] {
        let mut changed = machine.clone();
        changed[field] = value;
        let (status, err) = b.call("PUT", &url, Some(changed)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("adjusting_entries_only")), "{field}");
    }
}

#[tokio::test]
async fn residual_vat_depreciates_at_acquisition_percentage() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT",&format!("{base}/tax-settings/recovery"),Some(json!({"exempt_supplies":true,"special":{"kind":"specified","reference":"FTA/ITA/42","percent":"40","from":"2026-01-01"}}))).await;
    post(
        &mut b,
        &base,
        purchase("2026-01-01", "100000", "5000", "residual", json!({"capitalize":true,"useful_life_months":120})),
    )
    .await;
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(vat_box(&f, "9").1, "2000");
    // The VAT in the asset's cost leaves 1300 inside the period: the return still reconciles with the books and FAF.
    assert_eq!(f["vat_accounts"]["ok"], true, "{}", f["vat_accounts"]);
    let faf = b.ok("GET", &format!("{base}/faf/check?from=2026-01-01&to=2026-03-31"), None).await;
    assert_eq!(faf["ok"], true, "{faf}");
    for (code, want) in [("1300", "2000"), ("7260", "0")] {
        assert_eq!(balance(&mut b, &base, code, "2026-03-31").await, dec(want), "{code} before the annual wash-up");
    }
    for (code, want) in [("1500", "103000"), ("7200", "10300"), ("1590", "-10300")] {
        assert_eq!(balance(&mut b, &base, code, "2026-12-31").await, dec(want), "{code}");
    }
    assert_eq!(n(&b.ok("GET", &format!("{base}/ledger/fixed-assets"), None).await[0]["cost"]), "103000");
}

#[tokio::test]
async fn closing_mid_quarter_freezes_the_residual_share() {
    mid_quarter(false).await;
}

#[tokio::test]
async fn checklist_freezes_asset_vat() {
    mid_quarter(true).await;
}

async fn mid_quarter(checklist: bool) {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    post(&mut b, &base, purchase("2026-01-03", "2000", "100", "exempt", json!({}))).await;
    post(
        &mut b,
        &base,
        purchase("2026-01-04", "100000", "5000", "residual", json!({"capitalize":true,"useful_life_months":120})),
    )
    .await;
    let url = format!("{base}/ledger/settings");
    if checklist {
        b.ok("POST", &format!("{base}/close/2026-01-31/close"), Some(json!({}))).await;
    } else {
        b.ok("PUT", &url, Some(json!({"books_closed_until":"2026-01-31"}))).await;
    }
    assert_eq!(balance(&mut b, &base, "7200", "2026-01-31").await, dec("875"));
    post(&mut b, &base, purchase("2026-02-02", "2000", "100", "taxable", json!({}))).await;
    assert_eq!(balance(&mut b, &base, "1500", "2026-01-31").await, dec("105000"));
    assert_eq!(balance(&mut b, &base, "7200", "2026-01-31").await, dec("875"));
    assert_eq!(balance(&mut b, &base, "7260", "2026-03-31").await, dec("-2500"));
    assert_eq!(balance(&mut b, &base, "1300", "2026-03-31").await, dec("2600"));
    b.ok("PUT", &url, Some(json!({"books_closed_until":null,"reason":"Review acquisition percentage"}))).await;
    assert_eq!(balance(&mut b, &base, "1500", "2026-01-31").await, dec("102500"));
}

#[tokio::test]
async fn locked_asset_vat_depreciation() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    post(&mut b, &base, purchase("2026-01-03", "2000", "100", "exempt", json!({}))).await;
    let id = post(
        &mut b,
        &base,
        purchase("2026-01-04", "100000", "5000", "residual", json!({"capitalize":true,"useful_life_months":120})),
    )
    .await;
    let asset = format!("{base}/ledger/fixed-assets/{id}");
    let overlay = |date: &str| json!({"in_use_from":date,"residual":"100000"});
    b.ok("PUT", &asset, Some(overlay("2026-01-04"))).await;
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"books_closed_until":"2026-01-31"}))).await;
    let (status, err) = b.call("PUT", &asset, Some(overlay("2026-02-01"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(balance(&mut b, &base, "7200", "2026-01-31").await, dec("41.67"));
    assert_eq!(balance(&mut b, &base, "1590", "2026-01-31").await, dec("-41.67"));
}

#[tokio::test]
async fn lease_in_arrears_keeps_invoice_vat_and_runs_off() {
    let Some((mut b, base)) = setup().await else { return };
    let url = format!("{base}/ledger/leases");
    let terms = json!({"name":"Warehouse","start":"2026-01-01","term_months":60,"payment":"100000","annual_rate":"6"});
    assert_eq!(b.call("POST", &url, Some(terms.clone())).await.0, StatusCode::CONFLICT);
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"framework":"ifrs"}))).await;
    let lease = b.ok("POST", &url, Some(terms.clone())).await;
    assert_eq!(n(&lease["plan"]["initial_liability"]), "421236.38");
    for year in 2026..=2030 {
        post(
            &mut b,
            &base,
            purchase(
                &format!("{year}-12-31"),
                "100000",
                "5000",
                "taxable",
                json!({"category":"rent","lease_id":lease["id"]}),
            ),
        )
        .await;
    }
    for (code, want) in [("1520", "421236.38"), ("7210", "84247.28"), ("7160", "25274.18"), ("1592", "-84247.28")] {
        assert_eq!(balance(&mut b, &base, code, "2026-12-31").await, dec(want), "{code}");
    }
    for code in ["2630", "2640"] {
        assert_eq!(balance(&mut b, &base, code, "2030-12-31").await, Decimal::ZERO);
    }
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    assert_eq!(vat_box(&f, "9").1, "5000");
    assert_eq!(f["vat_accounts"]["ok"], true, "{}", f["vat_accounts"]);
    let mut exempt = terms.clone();
    exempt["exemption"] = json!("short_term");
    assert_eq!(refused(&mut b, "POST", &url, exempt.clone()).await["exemption"], "invalid");
    exempt["term_months"] = json!(12);
    let short = b.ok("POST", &url, Some(exempt)).await;
    assert_eq!(short["plan"]["schedule"], json!([]));
    let second = b.ok("POST", &url, Some(terms)).await;
    let change = format!("{url}/{}/modify", second["id"].as_str().unwrap());
    let updated=b.ok("POST",&change,Some(json!({"start":"2027-01-01","term_months":48,"monthly":true,"payment":"9000","incentive":"500","annual_rate":"0"}))).await;
    assert_eq!(updated["schedule"][11], second["plan"]["schedule"][11]);
    assert_eq!(n(&updated["schedule"][12]["payment"]), "8500");
    assert_eq!(n(&updated["schedule"][59]["liability"]), "0");
    // A lease entered by mistake leaves while no purchase is linked to it and its entries are open.
    let (status, err) = b.call("DELETE", &format!("{url}/{}", lease["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("lease_in_use")));
    let gone = b.call("DELETE", &format!("{url}/{}", short["id"].as_str().unwrap()), None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT);
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"books_closed_until":"2026-01-31"}))).await;
    let (status, err) = b.call("DELETE", &change.replace("/modify", ""), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert_eq!(b.ok("GET", &url, None).await.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn rent_waits_for_lease_removal() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"framework":"ifrs"}))).await;
    let lease = b
        .ok(
            "POST",
            &format!("{base}/ledger/leases"),
            Some(json!({
                "name":"Warehouse","start":"2026-01-01","term_months":60,"payment":"100000","annual_rate":"6"
            })),
        )
        .await;
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("DELETE FROM leases WHERE id=$1::uuid")
        .bind(lease["id"].as_str().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    let rent = purchase("2026-12-31", "100000", "5000", "taxable", json!({"category":"rent","lease_id":lease["id"]}));
    let path = format!("{base}/expenses");
    let save = b.call("POST", &path, Some(rent));
    tokio::pin!(save);
    tokio::select! {
        _ = common::wait_blocked(&db,1,"FROM leases") => (),
        (status,_) = &mut save => panic!("purchase finished before lease removal: {status}"),
    }
    tx.commit().await.unwrap();
    let (status, err) = save.await;
    assert_eq!((status, err["fields"]["lease_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
}

#[tokio::test]
async fn import_vat_includes_excise_without_increasing_the_supplier_bill() {
    let Some((mut b, base)) = setup().await else { return };
    let goods = import("2026-10-02", "400", "45", "reverse_charge", "IMP-1", json!({"import_value": "900"}));
    let bill = b.ok("POST", &format!("{base}/expenses"), Some(goods)).await;
    assert_eq!(n(&bill["totals"]["total_aed"]), "400");
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    for id in ["6", "10"] {
        assert_eq!(vat_box(&f, id), ("900".into(), "45".into(), String::new()));
    }
    assert_eq!(balance(&mut b, &base, "5000", "2026-12-31").await, dec("400"));
    assert_eq!(balance(&mut b, &base, "2100", "2026-12-31").await, dec("-45"));
}

#[tokio::test]
async fn split_reverse_credit_keeps_its_liability_on_merge_and_edit() {
    let Some((mut b, base)) = setup().await else { return };
    // Unmarked backup row. The explicit supply date equals the credit date.
    let row = purchase(
        "2026-03-28",
        "2000",
        "100",
        "taxable",
        json!({
            "received_on":"2026-04-03","supply_date":"2026-03-28","credit_note":true,
            "document_number":"CN-R","original_document":"R","treatment":"reverse_charge"
        }),
    );
    let backup = json!({"format":"fiscenvo/backup","version":1,"expenses":[row]});
    let merged = b.ok("POST", &format!("{base}/import/backup"), Some(json!({"backup":backup}))).await;
    assert_eq!(merged["created"]["expenses"], 1, "{merged}");
    for edit in [false, true] {
        let path = format!("{base}/expenses");
        let mut bill = b.ok("GET", &path, None).await[0].clone();
        assert_eq!(bill["supply_date"], "2026-03-28");
        if edit {
            let url = format!("{path}/{}", bill["id"].as_str().unwrap());
            bill["notes"] = json!("Supplier confirmed");
            b.ok("PUT", &url, Some(bill)).await;
        }
        let q1 = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
        let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
        assert_eq!(vat_box(&q1, "3").1, "-100");
        assert_eq!(vat_box(&q1, "10").1, "0");
        assert_eq!(vat_box(&q2, "3").1, "0");
        assert_eq!(vat_box(&q2, "10").1, "-100");
        assert_eq!(balance(&mut b, &base, "2100", "2026-03-31").await, dec("100"));
    }
}

#[tokio::test]
async fn reverse_charge_credit_adjusts_both_sides_on_receipt() {
    let Some((mut b, base)) = setup().await else { return };
    post(
        &mut b,
        &base,
        purchase("2026-03-15", "10000", "500", "taxable", json!({"document_number":"R1","treatment":"reverse_charge"})),
    )
    .await;
    approve_and_file(&mut b, &base, "2026-01-01").await;
    let q1 = format!("{base}/filings/vat/2026-01-01");
    let before = b.ok("GET", &q1, None).await;
    post(
        &mut b,
        &base,
        purchase(
            "2026-04-02",
            "2000",
            "100",
            "taxable",
            json!({"credit_note":true,"original_document":"R1","document_number":"RC1",
            "supply_date":"2026-03-15","treatment":"reverse_charge"}),
        ),
    )
    .await;
    assert_eq!(b.ok("GET", &q1, None).await["vat"], before["vat"]);
    let q = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    for id in ["3", "10"] {
        let row = vat_box(&q, id);
        assert_eq!((row.0.as_str(), row.1.as_str()), ("-2000", "-100"));
    }
    assert_eq!(q["vat_accounts"]["ok"], true);
    let faf = b.ok("GET", &format!("{base}/faf/check?from=2026-04-01&to=2026-06-30"), None).await;
    assert_eq!(n(&faf["reverse_charge"]["listed"]), "-100");
    assert_eq!(faf["ok"], true);
}

#[tokio::test]
async fn reverse_charge_is_due_before_deferred_input_recovery() {
    let Some((mut b, base)) = setup().await else { return };
    let goods = import("2026-03-31", "10000", "500", "reverse_charge", "IMP-1", json!({"vat_date": "2026-04-01"}));
    let id = post(&mut b, &base, goods.clone()).await;
    post(
        &mut b,
        &base,
        purchase(
            "2026-03-30",
            "200",
            "10",
            "taxable",
            json!({"treatment":"reverse_charge","received_on":"2026-04-02"}),
        ),
    )
    .await;
    for (start, end, due, recovered) in
        [("2026-01-01", "2026-03-31", "500", "0"), ("2026-04-01", "2026-06-30", "0", "510")]
    {
        let f = b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await;
        assert_eq!(vat_box(&f, "6").1, due);
        assert_eq!(vat_box(&f, "3").1, if due == "0" { "0" } else { "10" });
        assert_eq!(vat_box(&f, "10").1, recovered);
        assert_eq!(balance(&mut b, &base, "2100", end).await, dec("-510"));
        assert_eq!(balance(&mut b, &base, "1310", end).await, dec("510") - dec(recovered));
        assert_eq!(balance(&mut b, &base, "1300", end).await, dec(recovered));
        let faf = b.ok("GET", &format!("{base}/faf?from={start}&to={end}"), None).await;
        assert_eq!(faf["summary"]["ok"], true, "{}", faf["summary"]);
        assert_eq!(faf["summary"]["vat_accounts"]["ok"], true, "{}", faf["summary"]);
        assert_eq!(faf["content"].as_str().unwrap().contains("IMP-1"), due != "0");
    }
    file_vat(&base, "2026-01-01", "2026-03-31").await;
    for (method, path, body, code) in [
        ("DELETE", format!("{base}/expenses/{id}"), None, "period_locked"),
        ("POST", format!("{base}/expenses"), Some(goods), "reverse_charge_filed"),
    ] {
        let (status, error) = b.call(method, &path, body).await;
        assert_eq!((status, error["error"].as_str()), (StatusCode::CONFLICT, Some(code)));
    }
}

#[tokio::test]
async fn foreign_order_bills_distinguish_customs_goods_from_services() {
    let Some((mut b, base)) = setup().await else { return };
    let item = b
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({
                "name":"Bearings", "item_type":"G", "unit_code":"H87", "price":"10000", "track_stock":true
            })),
        )
        .await;
    let po = json!({"supplier":{"name":"Atlas", "country":"US"}, "issue_date":"2026-03-01", "currency":"AED",
        "lines":[{"item_id":item["id"], "description":"Bearings", "unit_price":"10000","unit_code":"H87","quantity":"1","tax_category":"S"},
                 {"description":"Consulting", "unit_price":"200","unit_code":"C62","quantity":"1","tax_category":"S"}]});
    let order = b.ok("POST", &format!("{base}/purchase-orders"), Some(po)).await;
    let path = format!("{base}/purchase-orders/{}", order["id"].as_str().unwrap());
    b.ok("POST", &format!("{path}/mark-sent"), None).await;
    let bill = b
        .ok(
            "POST",
            &format!("{path}/bill"),
            Some(json!({"date":"2026-03-15","permit_no":"IMP-2","customs":"reverse_charge"})),
        )
        .await;
    assert_eq!(bill["expense"]["lines"][0]["treatment"], "import_goods");
    assert_eq!(bill["expense"]["permit_no"], "IMP-2");
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    assert_eq!(vat_box(&f, "6").1, "500");
    assert_eq!(vat_box(&f, "3").1, "10");
    assert_eq!(vat_box(&f, "10").1, "510");
}

#[tokio::test]
async fn supplier_terms_do_not_clear_intended_cash() {
    let Some((mut b, base)) = setup().await else { return };
    let bill = purchase(
        "2027-01-05",
        "120000",
        "6000",
        "taxable",
        json!({
        "document_number":"C-1","pay_later":true,"intended_payment_method":"cash"}),
    );
    let out = b.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    assert_eq!(out["due_date"], "2027-01-05");
    assert_eq!(out["intended_payment_method"], "cash");
    let ret = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(vat_box(&ret, "9").1, "0");
    assert_eq!(ret["vat"]["input_vat"]["cash_blocked_vat"], "6000.00");
}

#[tokio::test]
async fn retention_keeps_the_cash_intention_until_paid() {
    let Some((mut b, base)) = setup().await else { return };
    let id = post(
        &mut b,
        &base,
        purchase(
            "2027-01-10",
            "105000",
            "5250",
            "taxable",
            json!({
        "document_number":"S-1","due_date":"2027-03-31","intended_payment_method":"cash"}),
        ),
    )
    .await;
    let url = format!("{base}/expenses/{id}");
    b.ok("POST", &format!("{url}/retention"), Some(json!({"amount":"10500","date":"2027-01-11"}))).await;
    let ret = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(vat_box(&ret, "9").2, "0");
    assert_eq!(balance(&mut b, &base, "1300", "2027-01-31").await, Decimal::ZERO);
    b.ok(
        "POST",
        &format!("{url}/payments"),
        Some(json!({"date":"2027-02-02","amount":"99750","method":"bank_transfer"})),
    )
    .await;
    assert_eq!(balance(&mut b, &base, "1300", "2027-02-02").await, dec("5250"));
}

#[tokio::test]
async fn cash_advance_keeps_its_payment_method_on_the_bill() {
    let Some((mut b, base)) = setup().await else { return };
    let advance = post(
        &mut b,
        &base,
        purchase(
            "2027-01-01",
            "126000",
            "0",
            "taxable",
            json!({
        "document_number":"A-1","category":"supplier_advance","treatment":"out_of_scope","payment_method":"cash"}),
        ),
    )
    .await;
    let bill = post(
        &mut b,
        &base,
        purchase(
            "2027-01-05",
            "120000",
            "6000",
            "taxable",
            json!({
        "document_number":"B-1","due_date":"2027-01-20"}),
        ),
    )
    .await;
    b.ok("POST", &format!("{base}/expenses/{bill}/apply-credit"), Some(json!({"credit_note_id":advance}))).await;
    let ret = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(dec(&vat_box(&ret, "9").1) + dec(&vat_box(&ret, "9").2), Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "1300", "2027-03-31").await, Decimal::ZERO);
}

#[tokio::test]
async fn a_cash_refund_reverses_the_input_vat_of_a_bank_purchase() {
    let Some((mut b, base)) = setup().await else { return };
    post(
        &mut b,
        &base,
        purchase(
            "2027-01-10",
            "120000",
            "6000",
            "taxable",
            json!({
        "document_number":"B-1","payment_method":"bank_transfer"}),
        ),
    )
    .await;
    post(
        &mut b,
        &base,
        purchase(
            "2027-01-25",
            "120000",
            "6000",
            "taxable",
            json!({
        "document_number":"C-1","original_document":"B-1","credit_note":true,"payment_method":"cash"}),
        ),
    )
    .await;
    let ret = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(vat_box(&ret, "9").1, "0");
    assert_eq!(balance(&mut b, &base, "1300", "2027-03-31").await, Decimal::ZERO);
    assert_eq!(ret["vat_accounts"]["ok"], true);
}

#[tokio::test]
async fn cash_books_recognize_input_vat_when_a_transfer_releases_it() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({"basis":"cash"}))).await;
    let id = post(
        &mut b,
        &base,
        purchase(
            "2027-01-05",
            "120000",
            "6000",
            "taxable",
            json!({
        "document_number":"B-1","due_date":"2027-03-31","intended_payment_method":"cash"}),
        ),
    )
    .await;
    let path = format!("{base}/expenses/{id}/payments");
    b.ok("POST", &path, Some(json!({"date":"2027-02-05","method":"bank_transfer","amount":"21000"}))).await;
    b.ok("POST", &path, Some(json!({"date":"2027-04-04","method":"bank_transfer","amount":"105000"}))).await;
    assert_eq!(balance(&mut b, &base, "1300", "2027-01-31").await, Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "1300", "2027-02-05").await, dec("1000"));
    assert_eq!(balance(&mut b, &base, "1300", "2027-04-04").await, dec("6000"));
    let ret = b.ok("GET", &format!("{base}/filings/vat/2027-01-01"), None).await;
    assert_eq!(vat_box(&ret, "9").2, "6000");
}

#[tokio::test]
async fn released_residual_input_enters_the_years_wash_up() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    post(&mut b, &base, purchase("2027-04-01", "1000", "50", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2027-04-02", "1000", "50", "exempt", json!({}))).await;
    let id = post(
        &mut b,
        &base,
        purchase(
            "2027-04-03",
            "120000",
            "6000",
            "residual",
            json!({
        "document_number":"B-1","due_date":"2027-06-30","intended_payment_method":"cash"}),
        ),
    )
    .await;
    b.ok(
        "POST",
        &format!("{base}/expenses/{id}/payments"),
        Some(json!({
        "date":"2027-07-10","amount":"126000","method":"bank_transfer"})),
    )
    .await;
    post(&mut b, &base, purchase("2027-08-01", "2000", "100", "exempt", json!({}))).await;
    let released = b.ok("GET", &format!("{base}/filings/vat/2027-07-01"), None).await;
    assert_eq!(vat_box(&released, "9").2, "3000");
    let ret = b.ok("GET", &format!("{base}/filings/vat/2028-04-01"), None).await;
    let w = &ret["vat"]["recovery"]["annual"];
    assert_eq!(
        [&w["percent"], &w["recovered"], &w["recoverable"], &w["adjustment"]].map(n),
        ["25", "3000", "1500", "-1500"]
    );
    assert_eq!(vat_box(&ret, "9").2, "-1500");
    assert_eq!(ret["vat_accounts"]["ok"], true);
}

#[tokio::test]
async fn capital_year_one_follows_acquisition_unless_first_use_applies() {
    let Some((mut b, base)) = setup().await else { return };
    // Supply in March, first use on 1 April, invoice and recovery on 2 April.
    let asset = post(
        &mut b,
        &base,
        purchase(
            "2026-04-02",
            "6000000",
            "300000",
            "taxable",
            json!({"supply_date":"2026-03-25","capitalize":true,"useful_life_months":120,"description":"Machine"}),
        ),
    )
    .await;
    let path = format!("{base}/ledger/fixed-assets/{asset}");
    let mut scheme = json!({"capital_scheme":{"first_use":"2026-04-01","uses":[{"year":3,"attribution":"exempt"}]}});
    let mut early = scheme.clone();
    early["capital_scheme"]["first_use"] = json!("2026-03-24");
    assert_eq!(refused(&mut b, "PUT", &path, early).await["capital_scheme.first_use"], "out_of_range");
    b.ok("PUT", &path, Some(scheme.clone())).await;
    assert_eq!(balance(&mut b, &base, "1300", "2026-03-31").await, Decimal::ZERO);
    assert_eq!(balance(&mut b, &base, "1300", "2026-04-02").await, dec("300000"));
    let ret = format!("{base}/filings/vat/2028-04-01");
    let q = b.ok("GET", &ret, None).await;
    assert_eq!(q["vat"]["recovery"]["capital_assets"][0]["year"], 3);
    assert_eq!(vat_box(&q, "9").2, "-60000");
    assert_eq!(n(&q["vat_accounts"]["input"]["books"]), "-60000");
    scheme["capital_scheme"]["first_use_year"] = json!(true);
    b.ok("PUT", &path, Some(scheme)).await;
    let q = b.ok("GET", &ret, None).await;
    assert_eq!(q["vat"]["recovery"]["capital_assets"][0]["year"], 2);
    assert_eq!(vat_box(&q, "9").2, "0");
}

#[tokio::test]
async fn asset_scheme_uses_the_recovery_of_all_purchase_lines() {
    let Some((mut b, base)) = setup().await else { return };
    let part = |attribution: &str| {
        json!({"description":attribution,"category":"other","net_amount":"5000000",
        "vat_amount":"250000","treatment":"standard","recoverable_percent":"100","attribution":attribution})
    };
    let id = post(
        &mut b,
        &base,
        purchase(
            "2026-04-15",
            "10000000",
            "500000",
            "taxable",
            json!({
        "description":"Mixed building","capitalize":true,"useful_life_months":300,
        "lines":[part("taxable"),part("exempt")]}),
        ),
    )
    .await;
    b.ok(
        "PUT",
        &format!("{base}/ledger/fixed-assets/{id}"),
        Some(json!({"capital_scheme":{
        "building":true, "uses":[{"year":2,"attribution":"taxable"}]}})),
    )
    .await;
    let ret = b.ok("GET", &format!("{base}/filings/vat/2028-04-01"), None).await;
    let asset = &ret["vat"]["recovery"]["capital_assets"][0];
    assert_eq!(
        [&asset["input_tax"], &asset["initial_percent"], &asset["adjustment"]].map(n),
        ["500000", "50", "25000"]
    );
    assert_eq!(vat_box(&ret, "9").2, "25000");
    assert_eq!(ret["vat_accounts"]["ok"], true);
}

#[tokio::test]
async fn asset_scheme_includes_year_one_recovery_after_non_cash_payment() {
    let Some((mut b, base)) = setup().await else { return };
    let id = post(
        &mut b,
        &base,
        purchase(
            "2027-04-05",
            "5000000",
            "250000",
            "taxable",
            json!({
        "description":"Machinery","category":"other","capitalize":true,"useful_life_months":120,
        "document_number":"B-1","due_date":"2027-06-30","intended_payment_method":"cash"}),
        ),
    )
    .await;
    b.ok(
        "PUT",
        &format!("{base}/ledger/fixed-assets/{id}"),
        Some(json!({"capital_scheme":{
        "building":false,"uses":[{"year":2,"attribution":"exempt"}]}})),
    )
    .await;
    b.ok(
        "POST",
        &format!("{base}/expenses/{id}/payments"),
        Some(json!({
        "date":"2027-07-01","amount":"5250000","method":"bank_transfer"})),
    )
    .await;
    let ret = b.ok("GET", &format!("{base}/filings/vat/2029-04-01"), None).await;
    let asset = &ret["vat"]["recovery"]["capital_assets"][0];
    assert_eq!(
        [&asset["input_tax"], &asset["initial_percent"], &asset["adjustment"]].map(n),
        ["250000", "100", "-50000"]
    );
    assert_eq!(vat_box(&ret, "9").2, "-50000");
    assert_eq!(ret["vat_accounts"]["ok"], true);
}

#[tokio::test]
async fn cash_report_shows_actual_recovery_and_payments_through_its_end() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    post(&mut b, &base, purchase("2027-04-01", "1000", "50", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2027-04-02", "1000", "50", "exempt", json!({}))).await;
    let id = post(
        &mut b,
        &base,
        purchase(
            "2027-04-03",
            "120000",
            "6000",
            "residual",
            json!({
        "document_number":"B-1","due_date":"2027-06-30","intended_payment_method":"cash"}),
        ),
    )
    .await;
    b.ok(
        "POST",
        &format!("{base}/expenses/{id}/payments"),
        Some(json!({
        "date":"2027-07-10","amount":"126000","method":"bank_transfer"})),
    )
    .await;
    for (end, cash, blocked, recovered, status) in
        [("2027-07-09", "120000", "6000", "0", "over_limit"), ("2027-07-10", "0", "0", "3000", "")]
    {
        let r = b.ok("GET", &format!("{base}/reports/cash-purchases?from=2027-04-01&to={end}"), None).await;
        let row = r["rows"].as_array().unwrap().iter().find(|x| x["id"] == id).unwrap();
        assert_eq!(
            [&row["cash_aed"], &r["totals"]["blocked_vat_aed"], &row["recovered_vat_aed"]].map(n),
            [cash, blocked, recovered]
        );
        assert_eq!(row["status"], status);
        assert_eq!(row["how"]["payments"].as_array().unwrap().len(), usize::from(blocked == "0"));
    }
}

#[tokio::test]
async fn faf_sums_recovery_at_each_vat_periods_percentage() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    post(&mut b, &base, purchase("2026-01-03", "2000", "100", "taxable", json!({}))).await;
    post(&mut b, &base, purchase("2026-02-01", "20000", "1000", "residual", json!({}))).await;
    post(&mut b, &base, purchase("2026-05-01", "2000", "100", "exempt", json!({}))).await;
    let q1 = b.ok("GET", &format!("{base}/filings/vat/2026-01-01"), None).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    assert_eq!((vat_box(&q1, "9").1, vat_box(&q2, "9").1), ("1100".to_string(), "0".to_string()));
    let faf = b.ok("GET", &format!("{base}/faf/check?from=2026-01-01&to=2026-06-30"), None).await;
    let p = &faf["purchases"];
    assert_eq!([&p["recoverable_vat"], &p["return_recoverable_vat"]].map(n), ["1100", "1100"]);
    assert_eq!(p["ok"], true);
    assert_eq!(faf["vat_accounts"]["ok"], true);
}

#[tokio::test]
async fn a_partial_faf_uses_the_whole_periods_percentage_at_both_ends() {
    let Some((mut b, base)) = setup().await else { return };
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    for (date, use_) in [
        ("2026-01-03", "taxable"),
        ("2026-02-01", "residual"),
        ("2026-03-03", "exempt"),
        ("2026-05-01", "residual"),
        ("2026-06-03", "taxable"),
    ] {
        post(&mut b, &base, purchase(date, "20000", "1000", use_, json!({}))).await;
    }
    let faf = b.ok("GET", &format!("{base}/faf/check?from=2026-02-01&to=2026-05-01"), None).await;
    let p = &faf["purchases"];
    // The January and June bills set the rates (50% and 100%), but are outside the file.
    assert_eq!([&p["recoverable_vat"], &p["return_recoverable_vat"]].map(n), ["1500", "1500"]);
    assert_eq!(p["ok"], true);
    assert_eq!(faf["vat_accounts"]["basis"], "accrual");
    assert_eq!(faf["vat_accounts"]["ok"], true);

    // Another company, its quarters ending in January: November has 100 for taxable supplies, 100 for exempt ones and 50
    // shared, half of it recovered. The 25 lost is booked on 31 January: timing in 2026, and the other way in 2027.
    let Some((mut b, base)) = setup().await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-02-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    b.ok("PUT", &format!("{base}/tax-settings/recovery"), Some(json!({"exempt_supplies":true}))).await;
    for (net, vat, use_) in [("2000", "100", "taxable"), ("2000", "100", "exempt"), ("1000", "50", "residual")] {
        post(&mut b, &base, purchase("2026-11-10", net, vat, use_, json!({}))).await;
    }
    for (from, to, books, ret, timing) in [
        ("2026-11-01", "2027-01-31", "125", "125", "0"),
        ("2026-01-01", "2026-12-31", "150", "125", "-25"),
        ("2027-01-01", "2027-12-31", "-25", "0", "25"),
    ] {
        let faf = b.ok("GET", &format!("{base}/faf/check?from={from}&to={to}"), None).await;
        let input = &faf["vat_accounts"]["input"];
        assert_eq!(
            [&input["books"], &input["return"], &input["timing"]].map(n),
            [books, ret, timing],
            "{from}: {input}"
        );
        assert_eq!(faf["vat_accounts"]["ok"], true, "{from}: {input}");
    }
}

#[tokio::test]
async fn paying_an_old_bill_in_cash_can_trigger_the_aggregate_review() {
    let Some((mut b, base)) = setup().await else { return };
    let early = purchase(
        "2027-01-02",
        "50000",
        "2500",
        "taxable",
        json!({"due_date":"2027-04-30","document_number":"B","supplier_name":"Workshop"}),
    );
    let bill = post(&mut b, &base, early).await;
    for n in 1..=10 {
        let cash = purchase(
            "2027-03-05",
            "100000",
            "5000",
            "taxable",
            json!({"document_number":format!("C-{n}"),"payment_method":"cash",
                   "supplier_name":format!("Supplier {n}"),"supplier_trn":null}),
        );
        post(&mut b, &base, cash).await;
    }
    let ret = async |b: &mut Browser, start: &str| b.ok("GET", &format!("{base}/filings/vat/{start}"), None).await;
    let check = "input_tax_cash_over_aggregate";
    assert!(check_refs(&ret(&mut b, "2027-01-01").await, check).is_none());
    approve_and_file(&mut b, &base, "2027-01-01").await;
    let filed = ret(&mut b, "2027-01-01").await;
    let payment = json!({"date":"2027-04-15","amount":"52500","method":"cash"});
    b.ok("POST", &format!("{base}/expenses/{bill}/payments"), Some(payment)).await;
    let second = ret(&mut b, "2027-04-01").await;
    assert_eq!(check_refs(&second, check), Some(("error".into(), vec![bill])));
    assert!(second["checklist"].as_array().unwrap().iter().any(|i| i["item"] == "cash_aggregate_reviewed"));
    let first = ret(&mut b, "2027-01-01").await;
    assert_eq!(first["vat"], filed["vat"]);
    assert!(check_refs(&first, check).is_none());
    assert!(check_refs(&ret(&mut b, "2027-07-01").await, check).is_none());
}

#[tokio::test]
async fn late_cash_invoice_triggers_aggregate_review() {
    let Some((mut b, base)) = setup().await else { return };
    for n in 1..=10 {
        let cash = purchase(
            "2027-03-31",
            "100000",
            "5000",
            "taxable",
            json!({"document_number":format!("C-{n}"),"payment_method":"cash",
                   "supplier_name":format!("Supplier {n}"),"supplier_trn":null}),
        );
        post(&mut b, &base, cash).await;
    }
    approve_and_file(&mut b, &base, "2027-01-01").await;
    let late = purchase(
        "2027-04-02",
        "50000",
        "2500",
        "taxable",
        json!({"document_number":"Late","payment_method":"cash","supply_date":"2027-03-25",
               "supplier_name":"Workshop","supplier_trn":null}),
    );
    let bill = post(&mut b, &base, late).await;
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2027-04-01"), None).await;
    assert_eq!(check_refs(&q2, "input_tax_cash_over_aggregate"), Some(("error".into(), vec![bill])));
    assert!(q2["checklist"].as_array().unwrap().iter().any(|i| i["item"] == "cash_aggregate_reviewed"));
}

/// A purchase of 120,000 + 6,000 typed as paid by transfer and matched to what a cash float paid is paid in cash, as the
/// same purchase entered on the float: nothing of its VAT is recovered (Art. 54(3)). Undone, it is as it was.
#[tokio::test]
async fn a_purchase_matched_to_a_float_is_paid_in_cash() {
    let Some((mut b, base)) = setup().await else { return };
    let float = json!({ "name": "Site cash", "kind": "cash" });
    let float = b.ok("POST", &format!("{base}/bank/accounts"), Some(float)).await;
    assert_eq!(float["ledger_code"], "1001");
    let bought = |number: &str, how: Value| {
        let mut extra = json!({ "document_number": number });
        for (k, v) in how.as_object().unwrap() {
            extra[k] = v.clone();
        }
        purchase("2027-01-10", "120000", "6000", "taxable", extra)
    };
    let typed = post(&mut b, &base, bought("F-1", json!({ "payment_method": "bank_transfer" }))).await;
    post(&mut b, &base, bought("F-2", json!({ "payment_method": "cash", "paid_account": "1001" }))).await;
    let q1 = format!("{base}/filings/vat/2027-01-01");
    let recovered = async |b: &mut Browser| vat_box(&b.ok("GET", &q1, None).await, "9").1;
    assert_eq!(recovered(&mut b).await, "6000", "only the transfer's");
    let entry = json!({ "date": "2027-01-10", "amount": "-126000", "description": "Paid on site" });
    let entries = format!("{base}/bank/accounts/{}/entries", float["id"].as_str().unwrap());
    let line = b.ok("POST", &entries, Some(entry)).await;
    let line = format!("{base}/bank/transactions/{}", line["id"].as_str().unwrap());
    let links = json!({ "links": [{ "kind": "expense", "id": typed }] });
    b.ok("POST", &format!("{line}/match"), Some(links)).await;
    let path = format!("{base}/expenses/{typed}");
    let paid = async |b: &mut Browser| {
        let e = b.ok("GET", &path, None).await;
        (e["payment_method"].clone(), e["paid_account"].clone())
    };
    assert_eq!(paid(&mut b).await, (json!("cash"), json!("1001")));
    assert_eq!(recovered(&mut b).await, "0");
    assert_eq!(balance(&mut b, &base, "1001", "2027-01-31").await, dec("-252000"));
    b.ok("POST", &format!("{line}/reset"), None).await;
    assert_eq!(paid(&mut b).await.0, json!("bank_transfer"));
    assert_eq!(recovered(&mut b).await, "6000");
}
