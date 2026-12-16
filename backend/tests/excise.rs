//! UAE Excise Tax end to end: registration, an import, production, goods imported into a designated zone
//! and released (by transfer and by sale) under the digital tax stamp rule with an admin override, an export
//! deduction, goods used as raw material, a shortage in the zone, duty-paid goods entering the zone, the
//! EX200 return with stockpiling, the ledger, the Excise FTA Audit File and the period lock after filing.
//! `DATABASE_URL_TEST=postgres://… cargo test --test excise` (skipped when unset).

mod common;

use axum::http::StatusCode;
use base64::Engine;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn num(v: &Value) -> Decimal {
    v.as_str().map(|s| s.parse().unwrap()).unwrap_or_default()
}

fn line(lines: &Value, code: &str) -> Decimal {
    lines.as_array().unwrap().iter().find(|l| l["code"] == code).map(|l| num(&l["amount"])).unwrap_or_default()
}

fn boxed(f: &Value, b: &str) -> (Decimal, Decimal) {
    let r = f["excise"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == b).unwrap();
    (num(&r["value"]), num(&r["tax"]))
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

async fn item(b: &mut Browser, base: &str, name: &str, sku: &str, excise: Value) -> String {
    let body = json!({ "name": name, "sku": sku, "item_type": "G", "unit_code": "H87", "price": "30", "hs_code": "220299",
                       "track_stock": true, "excise": excise });
    b.ok("POST", &format!("{base}/items"), Some(body)).await["id"].as_str().unwrap().to_string()
}

/// Records a movement and returns its id.
async fn movement(b: &mut Browser, base: &str, item: &str, body: Value) -> String {
    let detail = b.ok("POST", &format!("{base}/items/{item}/movements"), Some(body)).await;
    detail["movements"][0]["source_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn excise_from_import_to_filed_return() {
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
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), pw).await;
    let profile = json!({
        "legal_name": "Falcon Beverages LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let stock = format!("{base}/stock");
    let oct = format!("{base}/filings/excise/2026-10-01");

    // --- Not registered: no excise return, no excise FAF ---------------------------------------
    let (status, err) = ceo.call("GET", &oct, None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("excise_not_registered")));
    let faf = format!("{base}/faf/excise?from=2026-10-01&to=2026-10-31");
    assert_eq!(ceo.call("GET", &faf, None).await.0, StatusCode::CONFLICT);

    // --- Registration ---------------------------------------------------------------------------
    let (status, err) = ceo.call("PUT", &format!("{base}/excise/settings"), Some(json!({ "registered": true }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    for f in ["trn", "registered_from", "activities"] {
        assert_eq!(err["fields"][f], "required", "{err}");
    }
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                           "activities": ["importer", "producer", "warehouse_keeper"], "export_evidence": true });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let overview = ceo.ok("GET", &format!("{base}/filings"), None).await;
    assert_eq!(overview["excise"][0]["kind"], "excise", "{overview}");

    // --- Locations: the main (duty-paid) one and a designated zone -------------------------------
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let zone = ceo
        .ok(
            "POST",
            &format!("{stock}/locations"),
            Some(json!({ "name": "Jebel Ali bonded", "code": "JA", "designated_zone": "DZ-0001" })),
        )
        .await;
    assert_eq!(zone["designated_zone"], "DZ-0001");
    let zone = zone["id"].as_str().unwrap().to_string();

    // --- Excise goods ---------------------------------------------------------------------------
    let energy =
        item(&mut ceo, &base, "Volt Energy", "VOLT", json!({ "category": "energy", "retail_price": "10" })).await;
    let cigs = item(
        &mut ceo,
        &base,
        "Falcon Gold 20s",
        "FG20",
        json!({ "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true }),
    )
    .await;
    let juice = item(
        &mut ceo,
        &base,
        "Mango Nectar 330 ml",
        "MN330",
        json!({ "category": "sweetened", "retail_price": "3", "volume_l": "0.33", "sugar_g": "9" }),
    )
    .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Cola", "item_type": "G", "unit_code": "H87", "price": "3",
                          "excise": { "category": "sweetened", "retail_price": "3" } })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        (
            err["fields"]["excise.volume_l"].as_str(),
            err["fields"]["excise.sugar_g"].as_str(),
            err["fields"]["track_stock"].as_str()
        ),
        (Some("required"), None, Some("required")),
        "without a lab report the highest sugar band applies"
    );

    // --- Movements --------------------------------------------------------------------------------
    // Import into the main location: due (box 1). 100 × 5.
    movement(
        &mut ceo,
        &base,
        &energy,
        json!({ "kind": "receipt", "date": "2026-10-02", "quantity": "100", "unit_cost": "4",
                              "excise": "import", "permit_no": "IMP-778", "location_id": main }),
    )
    .await;
    // Production: due (box 2). 1000 × 0.33 l × 1.09 = 359.70.
    movement(
        &mut ceo,
        &base,
        &juice,
        json!({ "kind": "receipt", "date": "2026-10-03", "quantity": "1000", "unit_cost": "1",
                             "excise": "production", "location_id": main }),
    )
    .await;
    // Imported into the designated zone: suspended.
    let batch = movement(
        &mut ceo,
        &base,
        &cigs,
        json!({ "kind": "receipt", "date": "2026-10-04", "quantity": "500", "unit_cost": "6",
                                         "excise": "import", "location_id": zone }),
    )
    .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/items/{energy}/movements"),
            Some(
                json!({ "kind": "receipt", "date": "2026-10-04", "quantity": "1", "unit_cost": "1", "excise": "lost" }),
            ),
        )
        .await;
    assert_eq!((status, err["fields"]["excise"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));

    // --- Release by transfer: refused until stamps cover the units -------------------------------
    let tr = ceo
        .ok("POST", &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": zone, "to_location_id": main, "lines": [{ "item_id": cigs, "quantity": "200" }] })))
        .await;
    let tr_url = format!("{stock}/transfers/{}", tr["id"].as_str().unwrap());
    let (status, err) = ceo.call("POST", &format!("{tr_url}/send"), Some(json!({ "date": "2026-10-06" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("stamps_missing")), "{err}");
    // The stamps bought: an expense under "tax_stamps", their cost capitalised by the stamp range.
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(json!({ "date": "2026-10-05", "supplier_name": "Crane Authentication", "supplier_country": "AE",
                      "description": "200 digital tax stamps", "category": "tax_stamps", "currency": "AED",
                      "net_amount": "16.80", "vat_amount": "0", "treatment": "out_of_scope", "recoverable_percent": "0" })),
    )
    .await;
    let stamps = format!("{base}/excise/stamps");
    let range = ceo
        .ok(
            "POST",
            &stamps,
            Some(json!({ "item_id": cigs, "movement_id": batch, "first": "ae000000001", "last": "AE000000200",
                                          "order_ref": "DTS-1", "date": "2026-10-05", "cost": "16.80" })),
        )
        .await;
    assert_eq!((range["first"].as_str(), range["quantity"].as_str()), (Some("AE000000001"), Some("200")));
    let (status, err) = ceo
        .call(
            "POST",
            &stamps,
            Some(json!({ "item_id": cigs, "first": "AE000000150", "last": "AE000000250", "date": "2026-10-05" })),
        )
        .await;
    assert_eq!((status, err["fields"]["first"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("overlaps")));
    let (status, err) = ceo
        .call("POST", &stamps, Some(json!({ "item_id": energy, "first": "X1", "last": "X9", "date": "2026-10-05" })))
        .await;
    assert_eq!(
        (status, err["fields"]["item_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "no stamps needed"
    );
    let found = ceo.ok("GET", &format!("{stamps}?q=AE000000150"), None).await;
    assert_eq!(found["ranges"].as_array().unwrap().len(), 1);
    assert!(ceo.ok("GET", &format!("{stamps}?q=AE000000201"), None).await["ranges"].as_array().unwrap().is_empty());
    let (status, csv) = ceo.call("GET", &format!("{stamps}?format=csv"), None).await;
    assert!(status.is_success() && csv.as_str().unwrap().contains("AE000000200"), "{csv}");
    // Now the release goes through: box 3, 200 × 12 (excise price 24 less the tax in it).
    ceo.ok("POST", &format!("{tr_url}/send"), Some(json!({ "date": "2026-10-06" }))).await;
    ceo.ok("POST", &format!("{tr_url}/receive"), Some(json!({ "date": "2026-10-07" }))).await;

    // --- A sale in the UAE from the zone: more units than stamped, allowed once by an admin ------
    let customer = |name: &str, country: &str| {
        let mut c = json!({ "kind": "business", "name": name, "legal_name": name, "address": { "street": "Main St", "city": "City", "country": country } });
        if country == "AE" {
            c["trn"] = json!("100765432100003");
            c["address"]["emirate"] = json!("AUH");
        } else {
            c["address"]["region"] = json!("NY");
        }
        c
    };
    let oasis = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Oasis LLC", "AE"))).await;
    let globex = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Globex Inc", "US"))).await;
    let draft = |c: &Value, date: &str, item: &str, qty: &str, location: &str, export: bool| {
        let mut body = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": date, "currency": "AED",
                               "payment_means": "30", "transaction_flags": "00000000", "location_id": location,
                               "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "240220", "quantity": qty, "unit_code": "H87",
                                           "unit_price": "30", "tax_category": if export { "Z" } else { "S" }, "item_id": item }] });
        if export {
            body["currency"] = json!("USD");
            body["exchange_rate"] = json!("3.6725");
            body["transaction_flags"] = json!("00000001");
        }
        body
    };
    let sale =
        ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&oasis, "2026-10-10", &cigs, "50", &zone, false))).await;
    let sale_id = sale["id"].as_str().unwrap().to_string();
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{sale_id}/issue"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("stamps_missing")), "{err}");
    let (status, _) =
        ceo.call("POST", &format!("{stamps}/override"), Some(json!({ "source_id": sale_id, "reason": "no" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "a reason is required");
    ceo.ok(
        "POST",
        &format!("{stamps}/override"),
        Some(json!({ "source_id": sale_id, "reason": "Stamped by the producer, range not yet received" })),
    )
    .await;
    ceo.ok("POST", &format!("{base}/invoices/{sale_id}/issue"), None).await;
    let audit: Value = sqlx::query_scalar(
        "SELECT details FROM audit_log WHERE company_id = $1::uuid AND action = 'excise.stamp_override'",
    )
    .bind(&cid)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(audit.get("reason").is_none() && audit["source_id"] == sale_id.as_str(), "identifiers only: {audit}");

    // --- Export of duty-paid goods: deductible (box 7) -------------------------------------------
    let export = ceo
        .ok("POST", &format!("{base}/invoices"), Some(draft(&globex, "2026-10-12", &energy, "10", &main, true)))
        .await;
    let export = export["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{export}/issue"), None).await;
    // Its own proof of export makes it deductible (Executive Regulation Art. 16; docs/TAX-FILING.md "Exports").
    let evidence = json!({ "kind": "direct", "exported_on": "2026-10-13", "customs_declaration": "101-1",
                           "transport_document": "AWB 176-1" });
    let ev = ceo.ok("PUT", &format!("{base}/invoices/{export}/export-evidence"), Some(evidence)).await;
    assert_eq!(ev["export_evidence"]["excise_deducted"], true, "{ev}");
    // The same export without its proof: not deducted (box 7 below holds the first only), and listed.
    let unproven = ceo
        .ok("POST", &format!("{base}/invoices"), Some(draft(&globex, "2026-10-12", &energy, "10", &main, true)))
        .await;
    let unproven = unproven["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{unproven}/issue"), None).await;
    // Raw material for other excise goods: deductible. A shortage in the zone: a release.
    movement(
        &mut ceo,
        &base,
        &juice,
        json!({ "kind": "adjustment", "date": "2026-10-14", "quantity": "-100", "reason": "Blended into energy mix",
                             "excise": "input", "location_id": main }),
    )
    .await;
    movement(
        &mut ceo,
        &base,
        &cigs,
        json!({ "kind": "adjustment", "date": "2026-10-15", "quantity": "-5", "reason": "Shortage at count",
                            "excise": "lost", "location_id": zone }),
    )
    .await;
    // Duty-paid goods entering the zone: deductible.
    let back = ceo
        .ok("POST", &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": main, "to_location_id": zone, "lines": [{ "item_id": energy, "quantity": "20" }] })))
        .await;
    let back_url = format!("{stock}/transfers/{}", back["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{back_url}/send"), Some(json!({ "date": "2026-10-16" }))).await;
    ceo.ok("POST", &format!("{back_url}/receive"), Some(json!({ "date": "2026-10-17" }))).await;

    // --- The return ---------------------------------------------------------------------------------
    let f = ceo.ok("GET", &oct, None).await;
    assert_eq!(
        (f["kind"].as_str(), f["due_date"].as_str()),
        (Some("excise"), Some("2026-11-16")),
        "15 Nov is a Sunday"
    );
    assert_eq!(boxed(&f, "1"), (d("1000"), d("500")));
    assert_eq!(boxed(&f, "2"), (d("3000"), d("359.70")));
    assert_eq!(boxed(&f, "3"), (d("6120"), d("3060")), "transfer 2400 + sale 600 + shortage 60");
    assert_eq!(boxed(&f, "4"), (d("0"), d("0")));
    assert_eq!(boxed(&f, "7"), (d("600"), d("185.97")), "export 50 + input 35.97 + entering the zone 100");
    assert_eq!(boxed(&f, "8").1, d("3733.73"));
    let decl = &f["excise"]["declarations"];
    assert_eq!(decl["imports"][0]["reference"], "IMP-778");
    assert_eq!(decl["production"][0]["quantity"], "1000");
    let zone_moves: Vec<&str> =
        decl["zone_movements"].as_array().unwrap().iter().map(|m| m["movement"].as_str().unwrap()).collect();
    assert_eq!(zone_moves, ["import_to_zone", "release", "release", "lost", "enter_zone"], "{decl}");
    assert!(f["checks"].as_array().unwrap().iter().any(|c| c["code"] == "excise_stamp_overrides"));
    let not_deducted = f["checks"].as_array().unwrap().iter().find(|c| c["code"] == "excise_exports_not_deducted");
    assert_eq!(not_deducted.map(|c| c["refs"].clone()), Some(json!([unproven])), "{}", f["checks"]);
    // Stockpiling is entered (box 5); only listed rows can be adjusted.
    let (status, _) = ceo.call("PUT", &oct, Some(json!({ "adjustments": { "1": "10" } }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let f = ceo.ok("PUT", &oct, Some(json!({ "adjustments": { "5_value": "1000", "5": "500" } }))).await;
    assert_eq!(
        (boxed(&f, "5"), boxed(&f, "6").1, boxed(&f, "8").1),
        ((d("1000"), d("500")), d("4419.70"), d("4233.73"))
    );
    let (status, csv) = ceo.call("GET", &format!("{oct}/export?format=csv"), None).await;
    let csv = csv.as_str().unwrap();
    assert!(status.is_success() && csv.contains("EX200") && csv.contains("EX202A") && csv.contains("DZ-0001"), "{csv}");
    assert_eq!(ceo.call("GET", &format!("{oct}/export?format=xlsx"), None).await.0, StatusCode::OK);
    let json_export = ceo.ok("GET", &format!("{oct}/export"), None).await;
    assert_eq!(
        (json_export["form"].as_str(), json_export["taxpayer"]["excise_trn"].as_str()),
        (Some("EX200"), Some("100234567800003"))
    );

    // --- Ledger: excise payable, excise cost, capitalised excise and stamps ---------------------
    let l = format!("{base}/ledger/reports");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-10-31"), None).await;
    assert_eq!(line(&bs["liabilities"], "2150"), d("3733.73"), "stockpiling is entered, not posted: {bs}");
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-10-01&to=2026-10-31"), None).await;
    assert_eq!(line(&pl["lines"], "5150"), d("574.03"), "sale 600 + shortage 60 − export 50 − input 35.97: {pl}");
    assert_eq!(line(&pl["lines"], "5160"), Decimal::ZERO, "the stamps went into stock");
    let cig = ceo.ok("GET", &format!("{base}/items/{cigs}"), None).await;
    assert_eq!((cig["stock"]["on_hand"].as_str(), cig["stock"]["value"].as_str()), (Some("445"), Some("4820.95")));

    // --- Excise FTA Audit File ----------------------------------------------------------------
    let file = ceo.ok("GET", &faf, None).await;
    assert_eq!(file["summary"]["ok"], true, "{}", file["summary"]);
    assert_eq!(file["name"], "100234567800003_ExciseFAF_2026-10-01_2026-10-31.csv");
    let content = file["content"].as_str().unwrap();
    let rows: Vec<&str> = content.split("\r\n").collect();
    let after = |marker: &str| rows.iter().position(|r| *r == marker).unwrap() + 1;
    let p = after("PurcDataStart");
    assert!(rows[p].contains(",IMP-778,1,Volt Energy,400.00,500.00,T,XXX,0.00,0.00"), "{}", rows[p]);
    assert!(rows[p + 1].contains("Falcon Gold 20s,3000.00,0.00,S,"), "{}", rows[p + 1]);
    assert_eq!(rows[p + 2], "PurcDataEnd,3400.00,500.00,2");
    let s = after("SuppDataStart");
    assert!(
        rows[s].starts_with("Oasis LLC,100765432100003,10-10-2026,")
            && rows[s].ends_with(",1500.00,600.00,T,,XXX,0.00,0.00"),
        "{}",
        rows[s]
    );
    assert!(rows[s + 1].contains(",-50.00,D,US,USD,"), "{}", rows[s + 1]);
    assert!(rows[s + 1].ends_with(",-13.61"), "the excise at the invoice's rate: {}", rows[s + 1]);
    assert!(
        content.contains("DZ-0001,FG20,100.00,Opening balance,Quantity 0,,01-10-2026,31-12-9999,Duty suspended"),
        "{content}"
    );
    assert!(content.contains("DZ-0001,FG20,100.00,Loss,") && content.contains(",Shortage at count,"));
    assert!(
        content.contains(&format!(",{},07-10-2026,", tr["number"].as_str().unwrap())),
        "transfer id on the stock file"
    );

    // --- Approve, file, and the period is closed for excise goods ---------------------------------
    for item in
        ["movements_complete", "zones_reconciled", "deductions_evidenced", "stockpiling_reviewed", "figures_reconciled"]
    {
        ceo.ok("POST", &format!("{oct}/confirm"), Some(json!({ "item": item }))).await;
    }
    assert_eq!(ceo.ok("POST", &format!("{oct}/approve"), None).await["status"], "approved");
    let filed = ceo
        .ok(
            "POST",
            &format!("{oct}/mark-filed"),
            Some(json!({ "reference": "EX200-778899", "filed_at": "2026-11-12" })),
        )
        .await;
    assert_eq!(filed["status"], "filed");
    // Paid on 14 November by a bank transfer, categorised to 2150 with the return it pays (the FTA account).
    let payable = num(&filed["excise"]["payable"]);
    assert!(payable > Decimal::ZERO, "{}", filed["excise"]);
    let account = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Main", "iban": "AE070331234567890123456" })),
        )
        .await;
    let statement = format!(
        "Account;AE070331234567890123456\n\nTransaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
         14/11/2026;FTA EXCISE;EX10;{payable};;0.00\n"
    );
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/import", account["id"].as_str().unwrap()),
        Some(json!({ "content": statement, "filename": "s" })),
    )
    .await;
    let lines = ceo.ok("GET", &format!("{base}/bank/transactions"), None).await;
    let paid = lines["items"].as_array().unwrap().iter().find(|t| t["reference"] == "EX10").unwrap()["id"].clone();
    ceo.ok(
        "POST",
        &format!("{base}/bank/transactions/{}/categorise", paid.as_str().unwrap()),
        Some(json!({ "account": "2150", "tax_period": "2026-10-01" })),
    )
    .await;
    let fta = ceo.ok("GET", &format!("{base}/tax-account"), None).await;
    let o = fta["obligations"].as_array().unwrap().iter().find(|o| o["kind"] == "excise").unwrap().clone();
    assert_eq!((o["outstanding"].as_str(), o["settled_on"].as_str()), (Some("0.00"), Some("2026-11-14")), "{o}");
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/items/{energy}/movements"),
            Some(json!({ "kind": "adjustment", "date": "2026-10-20", "quantity": "-1", "reason": "Late write-off" })),
        )
        .await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let late =
        ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&oasis, "2026-10-28", &juice, "1", &main, false))).await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{}/issue", late["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    let paper = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper", "item_type": "G", "unit_code": "H87", "price": "1", "track_stock": true })),
        )
        .await;
    ceo.ok(
        "POST",
        &format!("{base}/items/{}/movements", paper["id"].as_str().unwrap()),
        Some(json!({ "kind": "receipt", "date": "2026-10-20", "quantity": "5", "unit_cost": "1" })),
    )
    .await; // not excise goods: open
    // The tax of goods in a filed return is fixed; the stamp flag is not part of it.
    let mut volt = ceo.ok("GET", &format!("{base}/items/{energy}"), None).await;
    volt["excise"]["retail_price"] = json!("12");
    let (status, err) = ceo.call("PUT", &format!("{base}/items/{energy}"), Some(volt.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("excise_filed")));
    volt["excise"]["retail_price"] = json!("10");
    volt["excise"]["stamps"] = json!(true);
    ceo.ok("PUT", &format!("{base}/items/{energy}"), Some(volt)).await;
    let (status, err) =
        ceo.call("PUT", &format!("{stock}/locations/{zone}"), Some(json!({ "name": "Jebel Ali bonded" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("excise_filed")));
    let customs =
        json!({ "name": "Jebel Ali bonded", "code": "JA", "designated_zone": "DZ-0001", "zone_customs": true });
    let (status, err) = ceo.call("PUT", &format!("{stock}/locations/{zone}"), Some(customs)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("excise_filed")), "box 3 stays box 3");
    // Registration settings that would move the filed return's events stay as they are.
    let mut settings = ceo.ok("GET", &format!("{base}/excise/settings"), None).await;
    settings["registered_from"] = json!("2026-11-01");
    let (status, err) = ceo.call("PUT", &format!("{base}/excise/settings"), Some(settings.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("excise_filed")));
    settings["registered_from"] = json!("2026-01-01");
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await; // nothing filed moves
    let content = ceo.ok("GET", &faf, None).await["content"].as_str().unwrap().to_string();
    assert!(content.contains(",06-10-2026,14-11-2026,Duty suspended"), "tax payment date of the release");
}

async fn stamp_company() -> Option<(Browser, String, String, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@stamps.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Tobacco LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let stock = format!("{base}/stock");
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                           "activities": ["importer", "warehouse_keeper"] });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let zone = ceo
        .ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Bonded", "designated_zone": "DZ-0002" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    Some((ceo, base, main, zone))
}

/// Two tills selling the last stamped units, a release by transfer at the same moment and two people
/// recording the same stamp range: coverage is checked and used up one document at a time.
#[tokio::test]
async fn stamp_coverage_is_used_once() {
    let Some((mut ceo, base, main, zone)) = stamp_company().await else { return };
    let stock = format!("{base}/stock");
    let cigs = item(
        &mut ceo,
        &base,
        "Falcon Gold 20s",
        "FG20",
        json!({ "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true }),
    )
    .await;
    movement(
        &mut ceo,
        &base,
        &cigs,
        json!({ "kind": "receipt", "date": "2026-11-02", "quantity": "10", "unit_cost": "6", "excise": "import", "location_id": zone }),
    )
    .await;

    // The same range twice at once: recorded once.
    let stamps = format!("{base}/excise/stamps");
    let range = json!({ "item_id": cigs, "first": "AE000000001", "last": "AE000000005", "date": "2026-11-03" });
    let mut tab = ceo.clone();
    let (a, b) =
        tokio::join!(ceo.call("POST", &stamps, Some(range.clone())), tab.call("POST", &stamps, Some(range.clone())));
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::UNPROCESSABLE_ENTITY], "{a:?} {b:?}");
    assert_eq!(ceo.ok("GET", &stamps, None).await["ranges"].as_array().unwrap().len(), 1);

    // 5 stamps: a sale of 3 from the zone and a release of 3 by transfer, at once. Each alone fits.
    let oasis = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis LLC", "legal_name": "Oasis LLC", "trn": "100765432100003",
                          "address": { "street": "Main St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let sale = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": oasis["id"], "issue_date": "2026-11-10", "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000", "location_id": zone,
                          "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "240220", "quantity": "3", "unit_code": "H87",
                                      "unit_price": "30", "tax_category": "S", "item_id": cigs }] })),
        )
        .await;
    let tr = ceo
        .ok("POST", &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": zone, "to_location_id": main, "lines": [{ "item_id": cigs, "quantity": "3" }] })))
        .await;
    let issue = format!("{base}/invoices/{}/issue", sale["id"].as_str().unwrap());
    let send = format!("{stock}/transfers/{}/send", tr["id"].as_str().unwrap());
    let (a, b) =
        tokio::join!(ceo.call("POST", &issue, None), tab.call("POST", &send, Some(json!({ "date": "2026-11-10" }))));
    let refused: Vec<&Value> = [&a, &b].into_iter().filter(|r| !r.0.is_success()).map(|r| &r.1).collect();
    assert_eq!(refused.len(), 1, "{a:?} {b:?}");
    assert_eq!(refused[0]["error"], "stamps_missing", "{a:?} {b:?}");

    // A shortfall an admin allowed never holds up a document that puts no units on the market.
    let invoice = |customer: &Value, date: &str, export: bool| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date,
                "currency": if export { "USD" } else { "AED" }, "exchange_rate": if export { Some("3.6725") } else { None },
                "payment_means": "30", "transaction_flags": if export { "00000001" } else { "00000000" }, "location_id": zone,
                "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "240220", "quantity": if export { "1" } else { "4" },
                            "unit_code": "H87", "unit_price": "30", "tax_category": if export { "Z" } else { "S" }, "item_id": cigs }] })
    };
    let short = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice(&oasis, "2026-11-11", false))).await;
    let short_id = short["id"].as_str().unwrap();
    ceo.ok(
        "POST",
        &format!("{stamps}/override"),
        Some(json!({ "source_id": short_id, "reason": "Stamped by the producer" })),
    )
    .await;
    ceo.ok("POST", &format!("{base}/invoices/{short_id}/issue"), None).await;
    let globex = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Globex Inc", "legal_name": "Globex Inc",
                          "address": { "street": "Main St", "city": "City", "region": "NY", "country": "US" } })),
        )
        .await;
    let export = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice(&globex, "2026-11-12", true))).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", export["id"].as_str().unwrap()), None).await;
}

/// Review fixes: a debit note and a price-only credit note move no goods, so they are no excise release,
/// deduction or stamp need; a stock count shortage in a designated zone is a release (box 3, also in a
/// customs zone); box 7 can be corrected down but not below zero; the Excise FAF counts no excise before
/// the registration.
#[tokio::test]
async fn notes_counts_and_corrections() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@notes.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Tobacco LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let stock = format!("{base}/stock");
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                           "activities": ["importer", "warehouse_keeper"], "export_evidence": true });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    // A fenced free zone: releases through customs (box 4); losses inside it are not (box 3).
    let zone = ceo
        .ok(
            "POST",
            &format!("{stock}/locations"),
            Some(json!({ "name": "Free zone", "designated_zone": "DZ-0003", "zone_customs": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cigs = item(
        &mut ceo,
        &base,
        "Falcon Gold 20s",
        "FG20",
        json!({ "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true }),
    )
    .await;
    let energy =
        item(&mut ceo, &base, "Volt Energy", "VOLT", json!({ "category": "energy", "retail_price": "10" })).await;
    let receipt = |date: &str, qty: &str, location: &str| json!({ "kind": "receipt", "date": date, "quantity": qty, "unit_cost": "6", "excise": "import", "location_id": location });
    let batch = movement(&mut ceo, &base, &cigs, receipt("2025-12-01", "300", &zone)).await;
    movement(&mut ceo, &base, &energy, receipt("2026-10-02", "100", &main)).await;
    ceo.ok(
        "POST",
        &format!("{base}/excise/stamps"),
        Some(json!({ "item_id": cigs, "movement_id": batch, "first": "AE000000001", "last": "AE000000060", "date": "2025-12-02" })),
    )
    .await;

    let customer = |name: &str, country: &str| {
        let mut c = json!({ "kind": "business", "name": name, "legal_name": name, "address": { "street": "Main St", "city": "City", "country": country } });
        if country == "AE" {
            c["trn"] = json!("100765432100003");
            c["address"]["emirate"] = json!("AUH");
        } else {
            c["address"]["region"] = json!("NY");
        }
        c
    };
    let oasis = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Oasis LLC", "AE"))).await;
    let globex = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Globex Inc", "US"))).await;
    let draft = |c: &Value, date: &str, item: &str, qty: &str, location: &str, export: bool| {
        let mut body = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": date, "currency": "AED",
                               "payment_means": "30", "transaction_flags": "00000000", "location_id": location,
                               "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "240220", "quantity": qty, "unit_code": "H87",
                                           "unit_price": "30", "tax_category": if export { "Z" } else { "S" }, "item_id": item }] });
        if export {
            body["currency"] = json!("USD");
            body["exchange_rate"] = json!("3.6725");
            body["transaction_flags"] = json!("00000001");
        }
        body
    };
    let mut issue = async |body: Value| {
        let d = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await;
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await
    };
    // Before the registration (1 Jan 2026): no excise, in the return or the FAF.
    issue(draft(&oasis, "2025-12-20", &cigs, "10", &zone, false)).await;
    let sale = issue(draft(&oasis, "2026-10-10", &cigs, "50", &zone, false)).await;
    let export = issue(draft(&globex, "2026-10-12", &energy, "10", &main, true)).await;
    // Deductible with its own proof of export (docs/TAX-FILING.md "Exports").
    let evidence = json!({ "kind": "direct", "exported_on": "2026-10-13", "customs_declaration": "101-1",
                           "transport_document": "AWB 176-1" });
    ceo.ok("PUT", &format!("{base}/invoices/{}/export-evidence", export["id"].as_str().unwrap()), Some(evidence)).await;

    // A debit note (more consideration) and a price-only credit note on the zone sale, dated in October.
    let mut note = async |path: &str, date: &str| {
        let mut d = ceo.ok("POST", &format!("{base}/invoices/{}/{path}", sale["id"].as_str().unwrap()), None).await;
        d["issue_date"] = json!(date);
        d["lines"][0]["unit_price"] = json!("5");
        let id = d["id"].as_str().unwrap().to_string();
        ceo.ok("PUT", &format!("{base}/invoices/{id}"), Some(d)).await;
        ceo.call("POST", &format!("{base}/invoices/{id}/issue"), None).await
    };
    let (status, res) = note("debit-note", "2026-10-15").await;
    assert!(status.is_success(), "a debit note needs no more stamps: {res}");
    let (status, res) = note("credit-note", "2026-10-16").await;
    assert!(status.is_success(), "{res}");
    let (status, res) = note("debit-note", "2026-10-17").await;
    assert!(status.is_success(), "a price credit note frees no stamps, a debit note needs none: {res}");

    // A count at the zone finds 10 missing: an unexcused shortage, released (box 3, not the customs box 4).
    let count = ceo
        .ok(
            "POST",
            &format!("{stock}/counts"),
            Some(json!({ "location_id": zone, "date": "2026-10-20", "item_ids": [cigs] })),
        )
        .await;
    let count_url = format!("{stock}/counts/{}", count["id"].as_str().unwrap());
    let expected = num(&count["lines"][0]["expected"]);
    ceo.ok(
        "PUT",
        &count_url,
        Some(json!({ "lines": [{ "item_id": cigs, "counted": (expected - d("10")).to_string() }] })),
    )
    .await;
    ceo.ok("POST", &format!("{count_url}/submit"), None).await;
    ceo.ok("POST", &format!("{count_url}/approve"), None).await;

    let oct = format!("{base}/filings/excise/2026-10-01");
    let f = ceo.ok("GET", &oct, None).await;
    assert_eq!(boxed(&f, "4"), (d("1200"), d("600")), "the sale only, not the debit notes: {}", f["excise"]["boxes"]);
    assert_eq!(boxed(&f, "3"), (d("240"), d("120")), "the shortage: 10 × 12");
    assert_eq!(boxed(&f, "7"), (d("100"), d("50")), "the export");
    let moves: Vec<&str> = f["excise"]["declarations"]["zone_movements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["movement"].as_str().unwrap())
        .collect();
    assert_eq!(moves, ["release", "lost"], "notes move no goods");
    assert!(!f["checks"].as_array().unwrap().iter().any(|c| c["code"] == "excise_credit_notes"), "a price credit note");

    // Box 7 can be corrected down (a deduction at today's rate exceeded the tax paid), not below zero.
    let (status, err) = ceo.call("PUT", &oct, Some(json!({ "adjustments": { "7": "-60" } }))).await;
    assert_eq!(
        (status, err["fields"]["adjustments.7"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let f = ceo.ok("PUT", &oct, Some(json!({ "adjustments": { "7": "-20" } }))).await;
    assert_eq!((boxed(&f, "7").1, boxed(&f, "8").1), (d("30"), d("1190")), "import 500 + 600 + 120 − 30");

    // The Excise FAF over the registration date agrees with the returns.
    let file = ceo.ok("GET", &format!("{base}/faf/excise?from=2025-12-01&to=2026-10-31"), None).await;
    assert_eq!(file["summary"]["ok"], true, "{}", file["summary"]);
    let content = file["content"].as_str().unwrap();
    assert!(
        content.contains(",20-12-2025,") && content.contains(",300.00,0.00,S,"),
        "pre-registration sale: no excise"
    );
    // Sealed beside it (RD 3.1.3): the file check reads both.
    let seal = file["seal"].as_str().unwrap();
    let data = format!("data:text/csv;base64,{}", base64::engine::general_purpose::STANDARD.encode(content));
    let checked =
        ceo.ok("POST", &format!("{base}/filings/check-file"), Some(json!({ "file": data, "seal": seal }))).await;
    assert_eq!(checked, json!({ "format": "faf", "status": "unchanged" }));
}

/// A negative box 7 correction saved while a deduction covered it cannot be approved once that deduction
/// is gone (here the zone status changed before any excise return was filed).
#[tokio::test]
async fn approval_refuses_a_negative_box_7() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@box7.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Drinks LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let stock = format!("{base}/stock");
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                           "activities": ["importer", "warehouse_keeper"] });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let zone = ceo
        .ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Bonded", "designated_zone": "DZ-0004" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let energy =
        item(&mut ceo, &base, "Volt Energy", "VOLT", json!({ "category": "energy", "retail_price": "10" })).await;
    movement(
        &mut ceo,
        &base,
        &energy,
        json!({ "kind": "receipt", "date": "2026-10-02", "quantity": "100", "unit_cost": "4", "excise": "import", "location_id": main }),
    )
    .await;
    // Duty-paid goods into the zone: 20 × 5 deductible.
    let tr = ceo
        .ok("POST", &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": main, "to_location_id": zone, "lines": [{ "item_id": energy, "quantity": "20" }] })))
        .await;
    let tr_url = format!("{stock}/transfers/{}", tr["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{tr_url}/send"), Some(json!({ "date": "2026-10-05" }))).await;
    ceo.ok("POST", &format!("{tr_url}/receive"), Some(json!({ "date": "2026-10-05" }))).await;
    let oct = format!("{base}/filings/excise/2026-10-01");
    let f = ceo.ok("PUT", &oct, Some(json!({ "adjustments": { "7": "-60" } }))).await;
    assert_eq!(boxed(&f, "7").1, d("40"));

    // No return filed yet: the zone can still become an ordinary location, and the deduction goes.
    ceo.ok("PUT", &format!("{stock}/locations/{zone}"), Some(json!({ "name": "Bonded" }))).await;
    assert_eq!(boxed(&ceo.ok("GET", &oct, None).await, "7").1, d("-60"));
    for item in
        ["movements_complete", "zones_reconciled", "deductions_evidenced", "stockpiling_reviewed", "figures_reconciled"]
    {
        ceo.ok("POST", &format!("{oct}/confirm"), Some(json!({ "item": item }))).await;
    }
    let (status, err) = ceo.call("POST", &format!("{oct}/approve"), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("deductible_negative")), "{err}");
    // Corrected, it approves.
    ceo.ok("PUT", &oct, Some(json!({ "adjustments": {} }))).await;
    assert_eq!(ceo.ok("POST", &format!("{oct}/approve"), None).await["status"], "approved");
}

/// Excise events post to the ledger, so closed books lock them like a filed excise return, a registration
/// back-dated into them included.
#[tokio::test]
async fn closed_books_lock_excise_events() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@closed.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Drinks LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let energy =
        item(&mut ceo, &base, "Volt Energy", "VOLT", json!({ "category": "energy", "retail_price": "10" })).await;
    let receipt =
        json!({ "kind": "receipt", "date": "2026-10-02", "quantity": "100", "unit_cost": "6", "excise": "import" });
    movement(&mut ceo, &base, &energy, receipt).await;
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-10-31" }))).await;

    let settings = format!("{base}/excise/settings");
    let mut reg = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                          "activities": ["importer"], "export_evidence": true });
    let (status, err) = ceo.call("PUT", &settings, Some(reg.clone())).await;
    assert_eq!(
        (status, err["error"].as_str()),
        (StatusCode::CONFLICT, Some("excise_filed")),
        "the import of 2 October"
    );
    reg["registered_from"] = json!("2026-11-01");
    ceo.ok("PUT", &settings, Some(reg.clone())).await;
    reg["registered_from"] = json!("2026-10-01");
    let (status, err) = ceo.call("PUT", &settings, Some(reg)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("excise_filed")));
}

/// The minimum excise price needs the content: an e-liquid cannot be saved without it, a device needs none; a 10 ml
/// e-liquid at a designated price of AED 6 is taxed at the AED 10 minimum from 1 September 2026 and at half of 6 the
/// day before (CD 137/2026 Art. 2). The Excise FAF writes the FTA's reference as TransferID (and warns when a zone
/// movement has none), the stock held at the registration, and a foreign-currency import in its currency; it is read
/// back like the VAT file (FTA Requirements Document, Appendix 2 and 6).
#[tokio::test]
async fn content_minimum_price_and_the_audit_file() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@vape.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Vapour LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let stock = format!("{base}/stock");
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-08-01",
                           "activities": ["importer", "warehouse_keeper"], "export_evidence": true });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let zone = ceo
        .ok(
            "POST",
            &format!("{stock}/locations"),
            Some(json!({ "name": "Bonded store", "code": "BS", "designated_zone": "DZ-0002" })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // --- Content ---------------------------------------------------------------------------------
    let body = |excise: Value| {
        json!({ "name": "Mango Ice 10 ml", "sku": "MI10", "item_type": "G", "unit_code": "H87", "price": "8", "hs_code": "240412",
                "track_stock": true, "excise": excise })
    };
    let (status, err) = ceo
        .call("POST", &format!("{base}/items"), Some(body(json!({ "category": "e_liquid", "retail_price": "6" }))))
        .await;
    assert_eq!(
        (status, err["fields"]["excise.content"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    let liquid = item(
        &mut ceo,
        &base,
        "Mango Ice 10 ml",
        "MI10",
        json!({ "category": "e_liquid", "retail_price": "6", "content": "10" }),
    )
    .await;
    let device =
        item(&mut ceo, &base, "Pod device", "POD1", json!({ "category": "e_device", "retail_price": "100" })).await;

    // 100 units in the zone before the registration (1 August), released 10 on 31 August and 10 on 1 September.
    movement(
        &mut ceo,
        &base,
        &liquid,
        json!({ "kind": "receipt", "date": "2026-07-15", "quantity": "100", "unit_cost": "2", "location_id": zone }),
    )
    .await;
    let release = |reference: Option<&str>| {
        json!({ "from_location_id": zone, "to_location_id": main, "lines": [{ "item_id": liquid, "quantity": "10" }],
                "fta_reference": reference })
    };
    let first = ceo.ok("POST", &format!("{stock}/transfers"), Some(release(Some(" DZ-99 ")))).await;
    assert_eq!(first["fta_reference"], "DZ-99");
    let first_url = format!("{stock}/transfers/{}", first["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{first_url}/send"), Some(json!({ "date": "2026-08-31" }))).await;
    let second = ceo.ok("POST", &format!("{stock}/transfers"), Some(release(None))).await;
    let second_url = format!("{stock}/transfers/{}", second["id"].as_str().unwrap());
    let second = ceo.ok("POST", &format!("{second_url}/send"), Some(json!({ "date": "2026-09-01" }))).await;
    let aug = ceo.ok("GET", &format!("{base}/filings/excise/2026-08-01"), None).await;
    let sep = ceo.ok("GET", &format!("{base}/filings/excise/2026-09-01"), None).await;
    assert_eq!(
        (boxed(&aug, "3"), boxed(&sep, "3")),
        ((d("60"), d("30")), (d("60"), d("100"))),
        "half of 6, then 10 ml × AED 1"
    );

    // A USD import of the devices, linked to its purchase: 10 × AED 367.25, excise 10 × 50.
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-08-10", "supplier_name": "Shenzhen Vape Co", "supplier_country": "CN",
                         "description": "Pod devices", "category": "cost_of_sales", "currency": "USD", "exchange_rate": "3.6725",
                         "net_amount": "1000", "vat_amount": "0", "treatment": "out_of_scope", "recoverable_percent": "0",
                         "document_number": "SVC-77" })),
        )
        .await;
    movement(
        &mut ceo,
        &base,
        &device,
        json!({ "kind": "receipt", "date": "2026-08-10", "quantity": "10", "unit_cost": "367.25", "excise": "import",
                "permit_no": "IMP-55", "location_id": main, "expense_id": bill["id"] }),
    )
    .await;

    // --- The Excise FAF of August: the registration's opening stock, the FTA reference, the import in USD ----------
    let file = ceo.ok("GET", &format!("{base}/faf/excise?from=2026-08-01&to=2026-08-31"), None).await;
    let summary = &file["summary"];
    assert_eq!((summary["ok"].as_bool(), summary["file"]["ok"].as_bool()), (Some(true), Some(true)), "{summary}");
    assert!(!summary["warnings"].as_array().unwrap().contains(&json!("zone_transfer_reference_missing")));
    let content = file["content"].as_str().unwrap();
    assert!(
        content.contains(
            "DZ-0002,MI10,100.00,Opening stock at registration,Quantity 100 · excise registration,,01-08-2026,"
        ),
        "{content}"
    );
    assert!(content.contains(",DZ-99,31-08-2026,"), "the FTA reference as TransferID: {content}");
    assert!(
        content.contains(&format!("Quantity -10 · balance 90 · {}", first["number"].as_str().unwrap())),
        "our number stays in the details"
    );
    assert!(content.contains(",SVC-77,IMP-55,1,Pod device,3672.50,500.00,T,USD,1000.00,136.15\r\n"), "{content}");
    // September: the second release has no FTA reference yet; the file still generates, with a warning.
    let sep_faf = format!("{base}/faf/excise?from=2026-09-01&to=2026-09-30");
    let file = ceo.ok("GET", &sep_faf, None).await;
    assert_eq!(file["summary"]["ok"], true, "{}", file["summary"]);
    assert!(file["summary"]["warnings"].as_array().unwrap().contains(&json!("zone_transfer_reference_missing")));
    assert_eq!(file["summary"]["transfers_without_reference"], json!([second["id"]]));
    assert!(
        file["content"].as_str().unwrap().contains(&format!(",{},01-09-2026,", second["number"].as_str().unwrap()))
    );
    // Sent, only the reference can still change.
    let mut late = second.clone();
    late["fta_reference"] = json!("DZ-100");
    let late = ceo.ok("PUT", &second_url, Some(late)).await;
    assert_eq!((late["fta_reference"].as_str(), late["status"].as_str()), (Some("DZ-100"), Some("sent")));
    let mut moved = late.clone();
    moved["lines"][0]["quantity"] = json!("11");
    let (status, err) = ceo.call("PUT", &second_url, Some(moved)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("status")));
    let file = ceo.ok("GET", &sep_faf, None).await;
    assert!(file["content"].as_str().unwrap().contains(",DZ-100,01-09-2026,"));
    assert!(!file["summary"]["warnings"].as_array().unwrap().contains(&json!("zone_transfer_reference_missing")));
}

#[tokio::test]
async fn deductions_consume_original_duty_across_sugar_change() {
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
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), pw).await;
    let profile = json!({
        "legal_name": "Falcon Beverages LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT",&format!("{base}/excise/settings"),Some(json!({"registered":true,"trn":"100234567800003","registered_from":"2025-12-01","activities":["importer"],"export_evidence":true}))).await;
    let locations = ceo.ok("GET", &format!("{base}/stock/locations"), None).await;
    let main = locations["locations"][0]["id"].as_str().unwrap();
    let juice = item(
        &mut ceo,
        &base,
        "Juice",
        "J1",
        json!({"category":"sweetened","retail_price":"3","volume_l":"0.33","sugar_g":"9"}),
    )
    .await;
    for (date, q) in [("2025-12-31", "1000"), ("2026-01-01", "100")] {
        movement(
            &mut ceo,
            &base,
            &juice,
            json!({"kind":"receipt","quantity":q,"date":date,"unit_cost":"1","excise":"import"}),
        )
        .await;
    }
    movement(&mut ceo, &base, &juice, json!({"kind":"receipt","quantity":"1","date":"2026-01-02","unit_cost":"1"}))
        .await;
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    let evidence =
        ceo.ok("POST", &format!("{base}/files"), Some(json!({"filename":"declaration.png","file":PNG}))).await;
    let mut receipt = json!({"kind":"receipt","quantity":"2","date":"2026-01-03","unit_cost":"1",
        "supplier_excise_declaration":{"per_unit":"0.3333","file":uuid::Uuid::nil()}});
    let url = format!("{base}/items/{juice}/movements");
    assert_eq!(ceo.call("POST", &url, Some(receipt.clone())).await.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    receipt["supplier_excise_declaration"]["file"] = evidence["id"].clone();
    movement(&mut ceo, &base, &juice, receipt).await;
    let customer = |name: &str, country: &str| {
        let mut c = json!({ "kind": "business", "name": name, "legal_name": name, "address": { "street": "Main St", "city": "City", "country": country } });
        if country == "AE" {
            c["trn"] = json!("100765432100003");
            c["address"]["emirate"] = json!("AUH");
        } else {
            c["address"]["region"] = json!("NY");
        }
        c
    };

    let globex = ceo.ok("POST", &format!("{base}/customers"), Some(customer("Globex Inc", "US"))).await;
    let draft = |c: &Value, date: &str, item: &str, qty: &str, location: &str, export: bool| {
        let mut body = json!({ "kind": "invoice", "customer_id": c["id"], "issue_date": date, "currency": "AED",
                               "payment_means": "30", "transaction_flags": "00000000", "location_id": location,
                               "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "240220", "quantity": qty, "unit_code": "H87",
                                           "unit_price": "30", "tax_category": if export { "Z" } else { "S" }, "item_id": item }] });
        if export {
            body["currency"] = json!("USD");
            body["exchange_rate"] = json!("3.6725");
            body["transaction_flags"] = json!("00000001");
        }
        body
    };

    let jan = format!("{base}/filings/excise/2026-01-01");
    for (date, q, want) in [
        ("2026-01-03", "400", "400"),
        ("2026-01-04", "600", "1000"),
        ("2026-01-05", "100", "1035.97"),
        ("2026-01-06", "1", "1035.97"),
        ("2026-01-07", "2", "1036.64"),
    ] {
        let doc = ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&globex, date, &juice, q, main, true))).await;
        let url = format!("{base}/invoices/{}", doc["id"].as_str().unwrap());
        ceo.ok("POST", &format!("{url}/issue"), None).await;
        ceo.ok("PUT",&format!("{url}/export-evidence"),Some(json!({"kind":"direct","exported_on":date,"customs_declaration":"101-1","transport_document":"AWB 176-1"}))).await;
        let f = ceo.ok("GET", &jan, None).await;
        assert_eq!(boxed(&f, "7").1, d(want));
        assert_eq!(
            f["checks"].as_array().unwrap().iter().any(|c| c["code"] == "excise_deduction_evidence_missing"),
            matches!(q, "1" | "2")
        );
    }
    // Opening stock brought in with the duty paid on it and its evidence supports a deduction like a purchase.
    let opening = json!({"kind":"opening","quantity":"1","date":"2026-01-08","unit_cost":"1",
        "supplier_excise_declaration":{"per_unit":"1.5","file":evidence["id"]}});
    movement(&mut ceo, &base, &juice, opening).await;
    let doc =
        ceo.ok("POST", &format!("{base}/invoices"), Some(draft(&globex, "2026-01-09", &juice, "1", main, true))).await;
    let url = format!("{base}/invoices/{}", doc["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{url}/issue"), None).await;
    ceo.ok("PUT",&format!("{url}/export-evidence"),Some(json!({"kind":"direct","exported_on":"2026-01-09","customs_declaration":"101-1","transport_document":"AWB 176-1"}))).await;
    assert_eq!(boxed(&ceo.ok("GET", &jan, None).await, "7").1, d("1038.14"));
    // The Excise FAF lists each export at the deduction box 7 takes (the tax paid on what left: Executive Regulation
    // Art. 16), so its supplies reconcile with the return.
    let faf = ceo.ok("GET", &format!("{base}/faf/excise/check?from=2026-01-01&to=2026-01-31"), None).await;
    assert_eq!(
        (faf["supplies"]["ok"].as_bool(), num(&faf["supplies"]["excise"])),
        (Some(true), d("-1038.14")),
        "{faf}"
    );
}

#[tokio::test]
async fn stockpile_and_accepted_sugar_evidence() {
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
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), pw).await;
    let profile = json!({
        "legal_name": "Falcon Beverages LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok("PUT",&format!("{base}/excise/settings"),Some(json!({"registered":true,"trn":"100234567800003","registered_from":"2025-12-01","activities":["importer"],"export_evidence":true}))).await;
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    let evidence =
        ceo.ok("POST", &format!("{base}/files"), Some(json!({"filename":"declaration.png","file":PNG}))).await;
    let drink = json!({"category":"sweetened","retail_price":"3","volume_l":"1","sugar_g":"4"});
    let juice = item(&mut ceo, &base, "Juice", "JU", drink.clone()).await;
    for day in ["2026-01-30", "2026-01-31"] {
        movement(
            &mut ceo,
            &base,
            &juice,
            json!({"kind":"receipt","quantity":"10","unit_cost":"1","date":day,"excise":"production"}),
        )
        .await;
    }
    let jan = format!("{base}/filings/excise/2026-01-01");
    assert_eq!(boxed(&ceo.ok("GET", &jan, None).await, "2").1, d("21.80"));
    let path = format!("{base}/items/{juice}");
    let mut body = json!({"name":"Juice","sku":"JU","item_type":"G","unit_code":"H87","price":"30","track_stock":true,"excise":drink});
    body["excise"]["lab_report"] = json!({"file_id":uuid::Uuid::nil(),"version_id":evidence["version_id"],"accepted_on":"2026-01-31","accredited":true});
    assert_eq!(ceo.call("PUT", &path, Some(body.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    body["excise"]["lab_report"]["file_id"] = evidence["id"].clone();
    ceo.ok("PUT", &path, Some(body)).await;
    assert_eq!(
        ceo.call("DELETE", &format!("{base}/files/{}", evidence["id"].as_str().unwrap()), None).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(boxed(&ceo.ok("GET", &jan, None).await, "2").1, d("10.90"));
    let energy = item(&mut ceo, &base, "Energy", "E1", json!({"category":"energy","retail_price":"10"})).await;
    let cola =
        item(&mut ceo, &base, "Cola", "C1", json!({"category":"sweetened","retail_price":"3","volume_l":"1"})).await;
    for id in [&energy, &cola] {
        movement(&mut ceo, &base, id, json!({"kind":"receipt","quantity":"20","unit_cost":"2","date":"2025-12-31"}))
            .await;
    }
    let mut req = json!({"stockpile":[{"date":"2026-01-01","item_id":energy,"previous_duty":"4","excluded":"2","reason":"Exempt","audited":true},
        {"date":"2026-01-01","item_id":cola,"previous_duty":"1","excluded":"0","reason":"","audited":true}]});
    let r = ceo.ok("PUT", &jan, Some(req.clone())).await;
    assert_eq!(boxed(&r, "5"), (d("240"), d("19.80")));
    let categories = &r["excise"]["stockpile_categories"];
    assert_eq!(num(&categories[0]["tax"]) + num(&categories[1]["tax"]), boxed(&r, "5").1);
    let lines = &r["excise"]["declarations"]["stockpile"];
    assert_eq!(num(&lines[0]["acquired"]), d("20"));
    assert_eq!(num(&lines[0]["tax"]), d("18"));
    assert_eq!(num(&lines[1]["tax"]), d("1.80"));
    req["stockpile"][0]["reason"] = json!("");
    assert_eq!(ceo.call("PUT", &jan, Some(req)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

/// A release and a mainland sale consume one stamp only when they move the same pack.
#[tokio::test]
async fn stamp_coverage_follows_the_released_batch() {
    check_released_batch(false, false).await
}

#[tokio::test]
async fn stamp_coverage_starts_on_the_application_day() {
    check_released_batch(true, false).await
}

#[tokio::test]
async fn a_combined_return_keeps_stamp_coverage_for_each_named_batch() {
    check_released_batch(true, true).await
}

async fn check_released_batch(with_later_stamps: bool, with_return: bool) {
    let Some((mut ceo, base, main, zone)) = stamp_company().await else { return };
    let goods = ceo.ok("POST",&format!("{base}/items"),Some(json!({
        "name":"Falcon Gold","sku":"FG","item_type":"G","unit_code":"H87","price":"30","hs_code":"240220",
        "track_stock":true,"tracking":"batch","excise":{"category":"cigarettes","retail_price":"24","content":"20","stamps":true}
    }))).await;
    let item = goods["id"].as_str().unwrap();
    let lots = |name: &str| json!([{"lot":name,"quantity":"100"}]);
    let receipt = |location: &str, name: &str| {
        json!({"kind":"receipt","quantity":"100","unit_cost":"6",
        "location_id":location,"date":"2026-01-02","excise":"import","lots":lots(name)})
    };
    let a = movement(&mut ceo, &base, item, receipt(&zone, "A")).await;
    let b = movement(&mut ceo, &base, item, receipt(&main, "B")).await;
    let stamps = format!("{base}/excise/stamps");
    ceo.ok(
        "POST",
        &stamps,
        Some(json!({"item_id":item,"movement_id":a,"date":"2026-01-03","first":"AE001","last":"AE100"})),
    )
    .await;
    let transfers = format!("{base}/stock/transfers");
    let tr = ceo
        .ok(
            "POST",
            &transfers,
            Some(json!({"from_location_id":zone,"to_location_id":main,
        "lines":[{"item_id":item,"quantity":"100","lots":lots("A")}]})),
        )
        .await;
    let path = format!("{transfers}/{}", tr["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{path}/send"), Some(json!({"date":"2026-01-04"}))).await;
    ceo.ok("POST", &format!("{path}/receive"), Some(json!({"date":"2026-01-05"}))).await;
    let buyer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({
        "kind":"business","name":"Oasis LLC","legal_name":"Oasis LLC","trn":"100765432100003",
        "address":{"street":"Main St","city":"Abu Dhabi","emirate":"AUH","country":"AE"}})),
        )
        .await;
    if with_later_stamps {
        let range = json!({"item_id":item,"movement_id":b,"date":"2026-01-07","first":"AE101","last":"AE200"});
        ceo.ok("POST", &stamps, Some(range)).await;
    }
    let sell = async |ceo: &mut Browser, name: &str, day: &str| {
        let invoice = ceo
            .ok(
                "POST",
                &format!("{base}/invoices"),
                Some(json!({
            "kind":"invoice","customer_id":buyer["id"],"issue_date":day,"currency":"AED",
            "payment_means":"30","transaction_flags":"00000000","location_id":main,
            "lines":[{"description":"Packs","item_type":"G","hs_code":"240220","quantity":"100","unit_code":"H87",
              "unit_price":"30","tax_category":"S","item_id":item,"lots":lots(name)}]})),
            )
            .await;
        ceo.call("POST", &format!("{base}/invoices/{}/issue", invoice["id"].as_str().unwrap()), None).await
    };
    let (status, err) = sell(&mut ceo, "B", "2026-01-06").await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("stamps_missing")));
    let (status, first) = sell(&mut ceo, "A", "2026-01-06").await;
    assert!(status.is_success(), "the transfer already counted the stamps on batch A");
    if with_later_stamps {
        let (status, second) = sell(&mut ceo, "B", "2026-01-07").await;
        assert!(status.is_success());
        if with_return {
            let from = format!("{base}/invoices/{}/credit-note", first["id"].as_str().unwrap());
            let mut note = ceo.ok("POST", &from, None).await;
            let path = format!("{base}/invoices/{}", note["id"].as_str().unwrap());
            note["issue_date"] = json!("2026-01-08");
            note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
            note["credit_note"]["references"] = json!([{"invoice_id":second["id"]}]);
            note["lines"][0]["quantity"] = json!("200");
            note["lines"][0]["lots"] = json!([{"lot":"A","quantity":"100"},{"lot":"B","quantity":"100"}]);
            ceo.ok("PUT", &path, Some(note)).await;
            ceo.ok("POST", &format!("{path}/issue"), None).await;
            for batch in ["A", "B"] {
                let (status, code) = sell(&mut ceo, batch, "2026-01-09").await;
                assert!(status.is_success(), "the original sale already counted {batch}: {}", code["error"]);
            }
        }
    }
}

#[tokio::test]
async fn excise_faf_follows_the_release_and_its_active_payment() {
    let Some((mut ceo, base, main, zone)) = stamp_company().await else { return };
    let drink = item(&mut ceo, &base, "Volt Energy", "VOLT", json!({"category":"energy","retail_price":"10"})).await;
    for (date, at) in [("2026-01-15", &zone), ("2026-02-02", &main)] {
        movement(
            &mut ceo,
            &base,
            &drink,
            json!({"kind":"receipt","date":date,"quantity":"10","unit_cost":"4",
            "excise":"import","location_id":at}),
        )
        .await;
    }
    let transfers = format!("{base}/stock/transfers");
    let tr = ceo
        .ok(
            "POST",
            &transfers,
            Some(json!({"from_location_id":zone,"to_location_id":main,
        "fta_reference":"DZ-JAN","lines":[{"item_id":drink,"quantity":"10"}]})),
        )
        .await;
    let path = format!("{transfers}/{}", tr["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{path}/send"), Some(json!({"date":"2026-01-31"}))).await;
    ceo.ok("POST", &format!("{path}/receive"), Some(json!({"date":"2026-02-01"}))).await;
    for (start, paid) in [("2026-01-01", "2026-02-12"), ("2026-02-01", "2026-03-10")] {
        let path = format!("{base}/filings/excise/{start}");
        for key in [
            "movements_complete",
            "zones_reconciled",
            "deductions_evidenced",
            "stockpiling_reviewed",
            "figures_reconciled",
        ] {
            ceo.ok("POST", &format!("{path}/confirm"), Some(json!({"item":key}))).await;
        }
        ceo.ok("POST", &format!("{path}/approve"), None).await;
        ceo.ok(
            "POST",
            &format!("{path}/mark-filed"),
            Some(json!({"reference":format!("EX200-{start}"),
            "filed_at":paid,"paid_at":paid})),
        )
        .await;
    }
    let faf = format!("{base}/faf/excise?from=2026-01-01&to=2026-02-28");
    let file = ceo.ok("GET", &faf, None).await;
    let content = file["content"].as_str().unwrap();
    assert!(content.contains(",DZ-JAN,31-01-2026,12-02-2026,"));
    let receipt_paid = content.contains(",DZ-JAN,01-02-2026,12-02-2026,");
    assert!(content.contains(",02-02-2026,10-03-2026,"));
    let account = ceo.ok("GET", &format!("{base}/tax-account"), None).await;
    let payment = account["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"] == "payment" && e["period_start"] == "2026-01-01")
        .unwrap();
    ceo.ok("DELETE", &format!("{base}/tax-account/entries/{}", payment["id"].as_str().unwrap()), None).await;
    let current = ceo.ok("GET", &faf, None).await;
    let content = current["content"].as_str().unwrap();
    let removed =
        content.contains(",DZ-JAN,31-01-2026,31-12-9999,") && content.contains(",DZ-JAN,01-02-2026,31-12-9999,");
    assert_eq!((receipt_paid, removed), (true, true), "both legs must use the release period's current payment");
}
