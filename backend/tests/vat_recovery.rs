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
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut owner = Browser::new(&app);
    owner.register("Aisha Owner", &format!("owner-{run}@falcon.ae"), PW).await;
    let profile = json!({
        "legal_name": "Falcon Holdings LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = owner.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    owner.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    Some((owner, base))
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
        json!({ "exempt_supplies": false, "special": null, "year_ends": [], "actual_use": [] })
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
    assert_eq!(vat_box(&f, "9"), ("3000".into(), "150".into(), "0".into()), "2000 + 25% of 4000; 100 + 50");
    assert_eq!(vat_box(&f, "10"), ("250".into(), "12.5".into(), "0".into()));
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
    assert_eq!(vat_box(&f, "10"), ("15200".into(), "760".into(), "0".into()));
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
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2028-05-10", "currency": "AED",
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
}

/// Issues a credit note of the invoice at `invoice` dated `date` for one line at `price`.
async fn credit(b: &mut Browser, invoice: &str, date: &str, price: &str) -> (StatusCode, Value) {
    let mut d = b.ok("POST", &format!("{invoice}/credit-note"), Some(json!({}))).await;
    let path = format!("{}/{}", invoice.rsplit_once('/').unwrap().0, d["id"].as_str().unwrap());
    (d["issue_date"], d["lines"][0]["unit_price"]) = (json!(date), json!(price));
    b.ok("PUT", &path, Some(d)).await;
    b.call("POST", &format!("{path}/issue"), None).await
}

/// Purchases are encrypted: a return reads only the tax years its rules cover (the period, the year before for its
/// wash-up) and the purchases behind capital assets. An older purchase that cannot be read does not stop it.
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
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sqlx::query("UPDATE expenses SET data = decode('00', 'hex') WHERE id = $1::uuid")
        .bind(&old)
        .execute(&db)
        .await
        .unwrap();
    let f = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let w = &f["vat"]["recovery"]["annual"];
    assert_eq!([&w["percent"], &w["recovered"], &w["adjustment"]].map(n), ["50", "50", "0"]);
}

/// Marks the VAT period `start..=end` filed (the period lock reads only these columns).
async fn file_vat(base: &str, start: &str, end: &str) {
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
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
    let fields = refused(&mut b, "PUT", &format!("{assets}/{id}"), sold).await;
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
    let cn = b.ok("POST", &format!("{base}/invoices/{inv}/credit-note"), Some(json!({}))).await;
    let cn_id = cn["id"].as_str().unwrap().to_string();
    let cn = b.ok("POST", &format!("{base}/invoices/{cn_id}/issue"), None).await;
    let back = cn["issue_date"].as_str().unwrap().to_string();
    let list = b.ok("GET", &assets, None).await;
    let a = list.as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap().clone();
    assert_eq!((a["disposed"].as_str(), a["sale"]["returned"].as_str()), (None, Some(back.as_str())));
    // The months it was away are not depreciated; the rest of its life follows.
    let schedule: Vec<&str> = a["schedule"].as_array().unwrap().iter().map(|x| x["date"].as_str().unwrap()).collect();
    assert_eq!((schedule.len(), schedule[4], schedule[5]), (60, "2026-05-31", "2026-12-31"));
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
