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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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

/// The stamps must be on the goods when they physically leave the zone (CD 42/2018 Arts. 2–3): a sale
/// released on 31 October and invoiced on 2 November is not covered by a range applied on 1 November.
#[tokio::test]
async fn stamps_are_checked_on_the_release_day() {
    let Some((mut ceo, base, _, zone)) = stamp_company().await else { return };
    let cigs = item(
        &mut ceo,
        &base,
        "Falcon Blue 20s",
        "FB20",
        json!({ "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true }),
    )
    .await;
    movement(
        &mut ceo,
        &base,
        &cigs,
        json!({ "kind": "receipt", "date": "2026-10-20", "quantity": "100", "unit_cost": "6", "excise": "import", "location_id": zone }),
    )
    .await;
    let stamps = format!("{base}/excise/stamps");
    let range = json!({ "item_id": cigs, "first": "AE000000001", "last": "AE000000100", "date": "2026-11-01" });
    ceo.ok("POST", &stamps, Some(range)).await;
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
            Some(json!({ "kind": "invoice", "customer_id": oasis["id"], "issue_date": "2026-11-02", "currency": "AED",
                          "stock_release_date": "2026-10-31",
                          "payment_means": "30", "transaction_flags": "00000000", "location_id": zone,
                          "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "240220", "quantity": "100", "unit_code": "H87",
                                      "unit_price": "30", "tax_category": "S", "item_id": cigs }] })),
        )
        .await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{}/issue", sale["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("stamps_missing")), "{err}");
    assert!(err["message"].as_str().unwrap().contains(": 100 more units"), "{err}");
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    // A single delivery can appear on two different supplier invoices. Its value appears only once in the footer.
    let po=ceo.ok("POST",&format!("{base}/purchase-orders"),Some(json!({
        "supplier":{"name":"Device Trading","trn":"100222333444003"},"issue_date":"2026-10-01","currency":"AED",
        "lines":[{"item_id":device,"description":"Pod device","quantity":"10","unit_code":"H87","unit_price":"100","tax_category":"S"}]
    }))).await;
    let order = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{order}/mark-sent"), None).await;
    ceo.ok(
        "POST",
        &format!("{order}/receive"),
        Some(json!({"date":"2026-10-02","lines":[{"line":0,"quantity":"10"}]})),
    )
    .await;
    for (number, qty) in [("P-A", "4"), ("P-B", "6")] {
        ceo.ok(
            "POST",
            &format!("{order}/bill"),
            Some(json!({"date":"2026-10-03","document_number":number,"lines":[{"line":0,"quantity":qty}]})),
        )
        .await;
    }
    let split = ceo.ok("GET", &format!("{base}/faf/excise?from=2026-10-01&to=2026-10-31"), None).await;
    let rows = split["content"].as_str().unwrap();
    assert!(rows.contains(",P-A,,1,Pod device,400.00,") && rows.contains(",P-B,,1,Pod device,600.00,"), "{rows}");
    assert!(rows.contains("PurcDataEnd,1000.00,0.00,2"));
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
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

struct Warehouse {
    b: Browser,
    base: String,
    main: String,
    zone: String,
    energy: String,
    customer: String,
}

const FIXTURE_PASSWORD: &str = "correct horse battery staple";

async fn warehouse(from: &str) -> Option<Warehouse> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let pw = FIXTURE_PASSWORD;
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
    let settings = json!({"registered":true, "trn":"100234567800003","registered_from":from,
        "activities":["importer","warehouse_keeper"],"export_evidence":true});
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let locations = format!("{stock}/locations");
    let main = ceo.ok("GET", &locations, None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let zone = ceo.ok("POST", &locations, Some(json!({"name":"Bonded","designated_zone":"DZ-0033"}))).await;
    let energy = item(&mut ceo, &base, "Energy", "E1", json!({"category":"energy","retail_price":"10"})).await;
    let buyer = json!({"kind":"business","name":"Overseas","legal_name":"Overseas","foreign_tax_id":"US123456789",
        "address":{"street":"Main St","city":"New York","country":"US","region":"NY"}});
    let customer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await;
    Some(Warehouse {
        b: ceo,
        base,
        main,
        zone: zone["id"].as_str()?.to_string(),
        energy,
        customer: customer["id"].as_str()?.to_string(),
    })
}

impl Warehouse {
    fn sale(&self, date: &str, item: &str, qty: &str, location: &str) -> Value {
        json!({"kind":"invoice","customer_id":self.customer,"issue_date":date,"currency":"AED",
               "payment_means":"30","transaction_flags":"00000000","location_id":location,
               "delivery":{"address":{"street":"The Walk","city":"Dubai","country":"AE","emirate":"DXB"}},
               "lines":[{"description":"Drinks","item_type":"G","hs_code":"220299","quantity":qty,
                   "unit_code":"H87","unit_price":"10","tax_category":"S","item_id":item}]})
    }

    async fn issue(&mut self, body: Value) -> String {
        let path = format!("{}/invoices", self.base);
        let draft = self.b.ok("POST", &path, Some(body)).await;
        let url = format!("{path}/{}", draft["id"].as_str().unwrap());
        self.b.ok("POST", &format!("{url}/issue"), None).await;
        url
    }

    async fn period(&mut self, month: &str) -> Value {
        self.b.ok("GET", &format!("{}/filings/excise/{month}-01", self.base), None).await
    }

    async fn proof(&mut self, path: &str, date: &str) {
        let proof =
            json!({"kind":"direct","exported_on":date,"customs_declaration":"101-1","transport_document":"AWB 176-1"});
        self.b.ok("PUT", &format!("{path}/export-evidence"), Some(proof)).await;
    }

    fn export(&self, date: &str, item: &str, qty: &str, location: &str) -> Value {
        let mut doc = self.sale(date, item, qty, location);
        doc["delivery"]["address"] = json!({"street":"Main St","city":"Toronto","country":"CA","region":"ON"});
        doc["transaction_flags"] = json!("00000001");
        doc["lines"][0]["tax_category"] = json!("Z");
        doc
    }
}

/// A zone holds 100 cans of batch A and 100 of B (AED 10, so AED 5 of tax each). Counted 90 and 110: ten stood under the
/// other batch, nothing left the zone and nothing is due. Counted 85 of the 90 a month later, with B right: five are short,
/// AED 25. VAT treats them as imported, and the return of that quarter says so.
#[tokio::test]
async fn units_found_under_another_batch_are_not_short() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    w.b.ok("PUT", &format!("{}/tax-settings", w.base), Some(calendar)).await;
    let can = json!({ "name": "Volt", "sku": "V1", "item_type": "G", "unit_code": "H87", "price": "30", "hs_code": "220299",
        "track_stock": true, "tracking": "batch", "excise": { "category": "energy", "retail_price": "10" } });
    let can = w.b.ok("POST", &format!("{}/items", w.base), Some(can)).await["id"].as_str().unwrap().to_string();
    for lot in ["A", "B"] {
        let receipt = json!({ "kind": "receipt", "date": "2026-09-01", "quantity": "100", "unit_cost": "2", "excise": "import",
            "location_id": w.zone, "lots": [{ "lot": lot, "quantity": "100" }] });
        movement(&mut w.b, &w.base, &can, receipt).await;
    }
    let counts = format!("{}/stock/counts", w.base);
    let zone = w.zone.clone();
    let count = async |w: &mut Warehouse, date: &str, a: &str, b: &str| {
        let new = json!({ "location_id": zone, "date": date, "item_ids": [can] });
        let path = format!("{counts}/{}", w.b.ok("POST", &counts, Some(new)).await["id"].as_str().unwrap());
        let line = |lot: &str, counted: &str| json!({ "item_id": can, "lot": lot, "counted": counted });
        w.b.ok("PUT", &path, Some(json!({ "lines": [line("A", a), line("B", b)] }))).await;
        w.b.ok("POST", &format!("{path}/submit"), None).await;
        w.b.ok("POST", &format!("{path}/approve"), None).await;
    };
    let short = async |w: &mut Warehouse, start: &str| {
        let ret = w.b.ok("GET", &format!("{}/filings/vat/{start}", w.base), None).await;
        ret["checks"].as_array().unwrap().iter().find(|c| c["code"] == "designated_zone_shortage").cloned()
    };
    count(&mut w, "2026-09-20", "90", "110").await;
    assert_eq!(boxed(&w.period("2026-09").await, "3"), (d("0"), d("0")));
    assert_eq!(short(&mut w, "2026-07-01").await, None);
    count(&mut w, "2026-10-20", "85", "110").await;
    assert_eq!(boxed(&w.period("2026-10").await, "3"), (d("50"), d("25")));
    let check = short(&mut w, "2026-10-01").await.expect("a shortage");
    assert_eq!((check["severity"].as_str(), &check["refs"]), (Some("info"), &json!([can])));
    // In one count: 85 to 70 of A, 110 to 120 of B: ten moved, five short.
    count(&mut w, "2026-11-20", "70", "120").await;
    assert_eq!(boxed(&w.period("2026-11").await, "3"), (d("50"), d("25")));
}

/// Ten units missing with the FTA's excuse are `destroyed` for Excise Tax and owe none, and the count that follows finds what
/// is left. VAT knows no excuse (Executive Regulation Art. 51(9)(b)): its return names the goods.
#[tokio::test]
async fn an_excused_shortage_is_named_in_the_vat_return() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    w.b.ok("PUT", &format!("{}/tax-settings", w.base), Some(calendar)).await;
    let receipt = json!({ "kind": "receipt", "date": "2026-07-01", "quantity": "100", "unit_cost": "2", "excise": "import", "location_id": w.zone });
    movement(&mut w.b, &w.base, &w.energy, receipt).await;
    let excused = json!({ "kind": "adjustment", "date": "2026-07-10", "quantity": "-10", "excise": "destroyed",
        "reason": "Shortage notified to the FTA", "location_id": w.zone });
    movement(&mut w.b, &w.base, &w.energy, excused).await;
    let counts = format!("{}/stock/counts", w.base);
    let new = json!({ "location_id": w.zone, "date": "2026-07-20", "item_ids": [w.energy] });
    let path = format!("{counts}/{}", w.b.ok("POST", &counts, Some(new)).await["id"].as_str().unwrap());
    w.b.ok("PUT", &path, Some(json!({ "lines": [{ "item_id": w.energy, "counted": "90" }] }))).await;
    w.b.ok("POST", &format!("{path}/submit"), None).await;
    w.b.ok("POST", &format!("{path}/approve"), None).await;
    assert_eq!(boxed(&w.period("2026-07").await, "3"), (d("0"), d("0")));
    let ret = w.b.ok("GET", &format!("{}/filings/vat/2026-07-01", w.base), None).await;
    let check = ret["checks"].as_array().unwrap().iter().find(|c| c["code"] == "designated_zone_shortage");
    assert_eq!(check.map(|c| &c["refs"]), Some(&json!([w.energy])), "{}", ret["checks"]);
}

/// A serial the books have in bin A is found in bin B of the same zone, in one count: it moves, and none is short. One
/// counted in both bins is refused: a serial is one unit.
#[tokio::test]
async fn a_serial_found_in_another_bin_moves_there() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let zone = json!({ "name": "Bonded", "designated_zone": "DZ-0033", "bins": ["A", "B"] });
    w.b.ok("PUT", &format!("{}/stock/locations/{}", w.base, w.zone), Some(zone)).await;
    let device = json!({ "name": "Pod", "sku": "P1", "item_type": "G", "unit_code": "H87", "price": "30", "hs_code": "854340",
        "track_stock": true, "tracking": "serial", "excise": { "category": "e_device", "retail_price": "10" } });
    let device = w.b.ok("POST", &format!("{}/items", w.base), Some(device)).await["id"].as_str().unwrap().to_string();
    let receipt = json!({ "kind": "receipt", "date": "2026-07-01", "quantity": "1", "unit_cost": "2", "excise": "import",
        "location_id": w.zone, "lots": [{ "lot": "S1", "bin": "A", "quantity": "1" }] });
    movement(&mut w.b, &w.base, &device, receipt).await;
    let counts = format!("{}/stock/counts", w.base);
    let zone = w.zone.clone();
    let count = async |w: &mut Warehouse, date: &str, a: &str, b: &str| {
        let new = json!({ "location_id": zone, "date": date, "item_ids": [device] });
        let path = format!("{counts}/{}", w.b.ok("POST", &counts, Some(new)).await["id"].as_str().unwrap());
        let line = |bin: &str, counted: &str| json!({ "item_id": device, "lot": "S1", "bin": bin, "counted": counted });
        w.b.ok("PUT", &path, Some(json!({ "lines": [line("A", a), line("B", b)] }))).await;
        w.b.ok("POST", &format!("{path}/submit"), None).await;
        w.b.call("POST", &format!("{path}/approve"), None).await
    };
    let places = async |w: &mut Warehouse| {
        let found = w.b.ok("GET", &format!("{}/stock/lots?q=S1", w.base), None).await;
        let places = found["lots"][0]["places"].as_array().unwrap().clone();
        places.iter().map(|p| (p["bin"].as_str().unwrap().to_string(), num(&p["quantity"]))).collect::<Vec<_>>()
    };
    let (status, done) = count(&mut w, "2026-07-20", "0", "1").await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(places(&mut w).await, [("B".to_string(), d("1"))]);
    assert_eq!(boxed(&w.period("2026-07").await, "3"), (d("0"), d("0")), "nothing left the zone");
    let (status, refused) = count(&mut w, "2026-07-21", "1", "1").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let codes: Vec<_> = refused["fields"].as_object().unwrap().values().collect();
    assert_eq!(codes, [&json!("duplicate")], "{refused}");
    assert_eq!(places(&mut w).await, [("B".to_string(), d("1"))]);
}

/// 500 units of e-liquid on hand as their tax rises from AED 3 to AED 10 on 1 September, `excluded` of them left out of the
/// schedule saved on September's return.
async fn raised_stock(excluded: &str) -> Option<(Warehouse, String)> {
    let mut w = warehouse("2025-09-01").await?;
    let liquid = json!({ "category": "e_liquid", "retail_price": "6", "content": "10" });
    let liquid = item(&mut w.b, &w.base, "Vape", "VP", liquid).await;
    for (date, quantity) in [("2025-09-05", "1200"), ("2026-08-20", "500")] {
        let import = json!({ "kind": "receipt", "date": date, "quantity": quantity, "unit_cost": "2", "excise": "import", "location_id": w.main });
        movement(&mut w.b, &w.base, &liquid, import).await;
        if quantity == "1200" {
            let sale = w.sale("2025-10-15", &liquid, "1200", &w.main);
            w.issue(sale).await;
        }
    }
    let row = json!({ "item_id": liquid, "date": "2026-09-01", "previous_duty": "3", "excluded": excluded,
        "reason": if excluded == "0" { "" } else { "For export only" }, "audited": true });
    let september = format!("{}/filings/excise/2026-09-01", w.base);
    w.b.ok("PUT", &september, Some(json!({ "stockpile": [row] }))).await;
    Some((w, liquid))
}

/// 1,200 sold in the twelve months before: of the 400 units not left out, 200 are usual stock and 200 excess, AED 1,400. The
/// app shares it over all 500: 100 exported give back 300 and 280. The return says that it cannot tell which units were left
/// out, and box 7 is corrected by hand to the 300 paid on them.
#[tokio::test]
async fn deductions_of_goods_with_units_left_out_of_the_schedule_are_named() {
    let Some((mut w, liquid)) = raised_stock("100").await else { return };
    let path = w.confirm("2026-09").await;
    let r = w.b.ok("POST", &format!("{path}/approve"), None).await;
    assert_eq!(boxed(&r, "5"), (d("1200"), d("1400")));
    w.evidenced_export("2026-10-05", &liquid, "100", &w.main.clone()).await;
    let r = w.period("2026-10").await;
    assert_eq!(boxed(&r, "7").1, d("580"));
    let check = r["checks"].as_array().unwrap().iter().find(|c| c["code"] == "excise_excluded_units_deducted");
    assert_eq!(check.map(|c| &c["refs"]), Some(&json!([liquid])), "{}", r["checks"]);
    let october = format!("{}/filings/excise/2026-10-01", w.base);
    let r = w.b.ok("PUT", &october, Some(json!({ "adjustments": { "7": "-280" } }))).await;
    assert_eq!(boxed(&r, "7").1, d("300"));
}

/// 200 of 500 units exported in October. While October is filed with 600 (200 x 3), September's schedule of 2,100 is not
/// approved: October's deduction would become 1,440 in the books. Approved first, October is filed with 1,440, and then the
/// schedule is not reopened: the books keep 5,100 paid on import less 1,440.
#[tokio::test]
async fn a_schedule_a_filed_month_uses_does_not_change() {
    let Some((mut w, liquid)) = raised_stock("0").await else { return };
    w.evidenced_export("2026-10-05", &liquid, "200", &w.main.clone()).await;
    let filed = w.file("2026-10", "2026-11-12").await;
    assert_eq!(boxed(&filed, "7").1, d("600"));
    let september = w.confirm("2026-09").await;
    let refused = async |w: &mut Warehouse, action: &str| {
        let (status, err) = w.b.call("POST", &format!("{september}/{action}"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("schedule_in_use")), "{err}");
        assert!(err["message"].as_str().unwrap().ends_with(": 2026-10-01"), "{err}");
    };
    refused(&mut w, "approve").await;
    let october = format!("{}/filings/excise/2026-10-01", w.base);
    w.b.ok("POST", &format!("{october}/take-back"), Some(json!({ "reason": "Never filed on EmaraTax" }))).await;
    w.b.ok("POST", &format!("{october}/reopen"), None).await;
    w.b.ok("POST", &format!("{september}/approve"), None).await;
    // Nothing filed uses it yet: it can still be corrected.
    w.b.ok("POST", &format!("{september}/reopen"), None).await;
    w.b.ok("POST", &format!("{september}/approve"), None).await;
    let filed = w.file("2026-10", "2026-11-12").await;
    assert_eq!(boxed(&filed, "7").1, d("1440"));
    refused(&mut w, "reopen").await;
    assert_eq!(boxed(&w.period("2026-10").await, "7").1, d("1440"));
    let bs = w.b.ok("GET", &format!("{}/ledger/reports/balance-sheet?as_of=2026-10-31", w.base), None).await;
    assert_eq!(line(&bs["liabilities"], "2150"), d("3660"));
}

/// The same with October's books closed and its return never filed: September's schedule is neither reopened nor approved,
/// which would move Excise Tax payable of 3,660 in them. With only September closed, whose books it does not move, it is.
#[tokio::test]
async fn a_schedule_closed_books_use_does_not_change() {
    let Some((mut w, liquid)) = raised_stock("0").await else { return };
    let september = w.confirm("2026-09").await;
    w.b.ok("POST", &format!("{september}/approve"), None).await;
    w.evidenced_export("2026-10-05", &liquid, "200", &w.main.clone()).await;
    let settings = format!("{}/ledger/settings", w.base);
    let refused = async |w: &mut Warehouse, action: &str, month: &str| {
        let (status, err) = w.b.call("POST", &format!("{september}/{action}"), None).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("schedule_in_use")), "{err}");
        assert!(err["message"].as_str().unwrap().ends_with(&format!(": {month}")), "{err}");
    };
    let october = json!({ "books_closed_until": "2026-10-31" });
    w.b.ok("PUT", &settings, Some(october.clone())).await;
    refused(&mut w, "reopen", "2026-10-01").await;
    let bs = w.b.ok("GET", &format!("{}/ledger/reports/balance-sheet?as_of=2026-10-31", w.base), None).await;
    assert_eq!(line(&bs["liabilities"], "2150"), d("3660"));
    let back = |until: &str| json!({ "books_closed_until": until, "reason": "To correct the schedule" });
    w.b.ok("PUT", &settings, Some(back("2026-09-30"))).await;
    w.b.ok("POST", &format!("{september}/reopen"), None).await;
    w.b.ok("PUT", &settings, Some(october)).await;
    refused(&mut w, "approve", "2026-10-01").await;
    // Its own month, once something of it is exported.
    w.b.ok("PUT", &settings, Some(back("2026-08-31"))).await;
    w.evidenced_export("2026-09-20", &liquid, "100", &w.main.clone()).await;
    w.b.ok("PUT", &settings, Some(json!({ "books_closed_until": "2026-09-30" }))).await;
    refused(&mut w, "approve", "2026-09-01").await;
}

/// 500 units of e-liquid taxed at AED 3 when imported in August. The tax rises to AED 10 on 1 September; 1,200 were sold in
/// the twelve months before, so 200 are usual stock and 300 excess: AED 2,100. Exported later, the goods give back both:
/// 1,500 + 2,100, an even share with each unit. The books agree.
#[tokio::test]
async fn exported_goods_give_back_the_tax_of_their_schedule() {
    let Some(mut w) = warehouse("2025-09-01").await else { return };
    let liquid = json!({ "category": "e_liquid", "retail_price": "6", "content": "10" });
    let liquid = item(&mut w.b, &w.base, "Vape", "VP", liquid).await;
    let import = |date: &str, quantity: &str| json!({ "kind": "receipt", "date": date, "quantity": quantity, "unit_cost": "2", "excise": "import", "location_id": w.main });
    let (first, second) = (import("2025-09-05", "1200"), import("2026-08-20", "500"));
    movement(&mut w.b, &w.base, &liquid, first).await;
    let sale = w.sale("2025-10-15", &liquid, "1200", &w.main);
    w.issue(sale).await;
    movement(&mut w.b, &w.base, &liquid, second).await;
    assert_eq!(boxed(&w.period("2026-08").await, "1").1, d("1500"));
    let row = json!({ "item_id": liquid, "date": "2026-09-01", "previous_duty": "3", "excluded": "0", "reason": "", "audited": true });
    let september = format!("{}/filings/excise/2026-09-01", w.base);
    let r = w.b.ok("PUT", &september, Some(json!({ "stockpile": [row] }))).await;
    assert_eq!(boxed(&r, "5"), (d("1800"), d("2100")));

    let export = async |w: &mut Warehouse, date: &str, quantity: &str| {
        let sale = w.export(date, &liquid, quantity, &w.main);
        let path = w.issue(sale).await;
        w.proof(&path, date).await;
    };
    export(&mut w, "2026-10-05", "200").await;
    assert_eq!(boxed(&w.period("2026-10").await, "7").1, d("600"), "nobody approved the schedule yet: 200 x 3");
    w.file("2026-09", "2026-10-12").await;
    // 600 and 200/500 of 2,100.
    let r = w.period("2026-10").await;
    assert_eq!(boxed(&r, "7").1, d("1440"));
    let layer = &r["excise"]["declarations"]["deductible"][0]["paid_layers"][0];
    assert_eq!((num(&layer["tax"]), num(&layer["stockpile_tax"])), (d("600"), d("840")));
    export(&mut w, "2026-10-06", "300").await;
    assert_eq!(boxed(&w.period("2026-10").await, "7").1, d("3600"));
    // The audit file has the deductions of the return, not the 600 and 900 of the receipts alone.
    let faf = w.b.ok("GET", &format!("{}/faf/excise?from=2026-10-01&to=2026-10-31", w.base), None).await;
    let supplies = &faf["summary"]["supplies"];
    assert_eq!((num(&supplies["excise"]), &supplies["ok"]), (d("-3600"), &json!(true)), "{supplies}");
    let content = faf["content"].as_str().unwrap();
    assert!(content.contains("-1440.00") && content.contains("-2160.00"), "{content}");
    // 3 x 1,200 and 3 x 500 on import, less 3,600 back; box 5 is a journal of its own.
    let bs = w.b.ok("GET", &format!("{}/ledger/reports/balance-sheet?as_of=2026-10-31", w.base), None).await;
    assert_eq!(line(&bs["liabilities"], "2150"), d("1500"));
}

#[tokio::test]
async fn excise_follows_delivery_not_a_foreign_billing_address() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let receipt = json!({"kind":"receipt","date":"2026-01-01","quantity":"110","unit_cost":"3","location_id":w.zone,"excise":"import"});
    movement(&mut w.b, &w.base, &w.energy, receipt).await;
    let sale = w.sale("2026-01-10", &w.energy, "100", &w.zone);
    w.issue(sale).await;
    let r = w.period("2026-01").await;
    assert_eq!(boxed(&r, "3").1, d("500"));
    let bs = w.b.ok("GET", &format!("{}/ledger/reports/balance-sheet?as_of=2026-01-31", w.base), None).await;
    assert_eq!(line(&bs["liabilities"], "2150"), d("500"));
    let export = w.export("2026-01-12", &w.energy, "10", &w.zone);
    let path = w.issue(export).await;
    // Until the export is evidenced, an exit from suspension is a release.
    assert_eq!(boxed(&w.period("2026-01").await, "3").1, d("550"));
    w.proof(&path, "2026-01-13").await;
    let r = w.period("2026-01").await;
    assert_eq!(boxed(&r, "3").1, d("500"));
    assert_eq!(boxed(&r, "7").1, d("0"));
    let movements = &r["excise"]["declarations"]["zone_movements"];
    assert_eq!(movements[1]["movement"], "release");
    assert_eq!(movements[2]["movement"], "export");

    // A UAE delivery from duty-paid stock is neither a fresh release nor an export.
    let receipt = json!({"kind":"receipt","date":"2026-01-14","quantity":"1","unit_cost":"3","location_id":w.main,"excise":"import"});
    movement(&mut w.b, &w.base, &w.energy, receipt).await;
    w.issue(w.sale("2026-01-15", &w.energy, "1", &w.main)).await;
    let r = w.period("2026-01").await;
    assert_eq!(boxed(&r, "1").1, d("5"));
    assert_eq!(boxed(&r, "3").1, d("500"));
    assert_eq!(boxed(&r, "7").1, d("0"));
}

impl Warehouse {
    async fn confirm(&mut self, month: &str) -> String {
        let path = format!("{}/filings/excise/{month}-01", self.base);
        for item in [
            "movements_complete",
            "zones_reconciled",
            "deductions_evidenced",
            "stockpiling_reviewed",
            "figures_reconciled",
        ] {
            self.b.ok("POST", &format!("{path}/confirm"), Some(json!({"item":item}))).await;
        }
        path
    }

    async fn file(&mut self, month: &str, filed: &str) -> Value {
        let path = self.confirm(month).await;
        self.b.ok("POST", &format!("{path}/approve"), None).await;
        self.b.ok("POST", &format!("{path}/mark-filed"), Some(json!({"reference":"EX200-123","filed_at":filed}))).await
    }
}

#[tokio::test]
async fn a_catalogue_sale_without_stock_has_no_release_posting() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let product =
        w.b.ok(
            "POST",
            &format!("{}/items", w.base),
            Some(json!({
                "name":"Cups","sku":"C1","item_type":"G","unit_code":"H87","price":"10",
                "hs_code":"392410","track_stock":false
            })),
        )
        .await;
    w.b.ok("PUT", &format!("{}/ledger/settings", w.base), Some(json!({"books_closed_until":"2026-01-31"}))).await;
    let mut sale = w.sale("2026-02-02", product["id"].as_str().unwrap(), "1", &w.main);
    sale["lines"][0]["description"] = json!("Cups");
    sale["lines"][0]["hs_code"] = json!("392410");
    sale["delivery"]["date"] = json!("2026-01-31");
    let path = w.issue(sale).await;
    assert!(w.b.ok("GET", &path, None).await["stock_release_date"].is_null());
}

#[tokio::test]
async fn excise_stock_and_audit_file_follow_the_release_day() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let receipt = json!({"kind":"receipt","date":"2026-01-01","quantity":"100","unit_cost":"3","location_id":w.zone,"excise":"import"});
    movement(&mut w.b, &w.base, &w.energy, receipt).await;
    let buyer = json!({"kind":"business","name":"Oasis LLC","legal_name":"Oasis LLC","trn":"100765432100003",
        "address":{"street":"The Walk","city":"Dubai","country":"AE","emirate":"DXB"}});
    let local = w.b.ok("POST", &format!("{}/customers", w.base), Some(buyer)).await;
    w.customer = local["id"].as_str().unwrap().to_string();
    let mut sale = w.sale("2026-02-02", &w.energy, "60", &w.zone);
    sale["supply_date"] = json!("2026-01-31");
    w.issue(sale.clone()).await;
    sale["supply_date"] = json!("2026-02-01");
    sale["delivery"]["date"] = json!("2026-01-30");
    sale["lines"][0]["quantity"] = json!("20");
    w.issue(sale.clone()).await;
    // The carrier took delivery before the goods reached the customer.
    sale["stock_release_date"] = json!("2026-01-29");
    w.issue(sale.clone()).await;
    let jan = w.period("2026-01").await;
    assert_eq!(boxed(&jan, "3").1, d("500"));
    assert_eq!(boxed(&w.period("2026-02").await, "3").1, d("0"));
    let moves = &jan["excise"]["declarations"]["zone_movements"];
    assert_eq!(moves[1]["date"], "2026-01-29");
    assert_eq!(moves[2]["date"], "2026-01-30");
    assert_eq!(moves[3]["date"], "2026-01-31");
    let history = w.b.ok("GET", &format!("{}/items/{}/movements", w.base, w.energy), None).await;
    assert_eq!(history[0]["date"], "2026-01-31");
    assert_eq!(num(&history[0]["on_hand"]), d("0"));
    let faf = w.b.ok("GET", &format!("{}/faf/excise/check?from=2026-01-01&to=2026-01-31", w.base), None).await;
    assert_eq!(faf["supplies"]["ok"], true);
    assert_eq!(num(&faf["supplies"]["excise"]), d("500"));
    w.file("2026-01", "2026-02-12").await;
    let draft = w.b.ok("POST", &format!("{}/invoices", w.base), Some(sale)).await;
    let issue = format!("{}/invoices/{}/issue", w.base, draft["id"].as_str().unwrap());
    let (status, error) = w.b.call("POST", &issue, None).await;
    assert_eq!((status, error["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));

    // A partial restore also adds issued documents to the existing company. The
    // invoice and VAT dates are both open, but dispatch was in the filed month.
    let mut backup = w.b.ok("POST", &format!("{}/export", w.base), Some(json!({"password":FIXTURE_PASSWORD}))).await;
    let mut row = backup["invoices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["status"] == "issued" && r["doc"]["stock_release_date"] == "2026-01-29")
        .unwrap()
        .clone();
    row["number"] = json!("EX-900");
    backup["invoices"] = json!([row]);
    let restored = w.b.ok("POST", &format!("{}/import/backup", w.base), Some(json!({"backup":backup}))).await;
    assert_eq!(restored["created"]["invoices"], 0);
    assert_eq!(restored["errors"][0]["fields"]["stock_release_date"], "period_locked");
}

impl Warehouse {
    async fn transfer(&mut self, from: &str, to: &str, item: &str, n: &str, sent: &str, received: &str) {
        let path = format!("{}/stock/transfers", self.base);
        let tr = self
            .b
            .ok(
                "POST",
                &path,
                Some(json!({"from_location_id":from,"to_location_id":to,
            "lines":[{"item_id":item,"quantity":n}]})),
            )
            .await;
        for (action, date) in [("send", sent), ("receive", received)] {
            self.b
                .ok("POST", &format!("{path}/{}/{action}", tr["id"].as_str().unwrap()), Some(json!({"date":date})))
                .await;
        }
    }

    async fn evidenced_export(&mut self, date: &str, item: &str, qty: &str, location: &str) {
        let doc = self.export(date, item, qty, location);
        let path = self.issue(doc).await;
        self.proof(&path, date).await;
    }
}

/// Ten cans imported at 4 with 5 of duty each, 90, are written down to 30, then moved into the designated zone: the 50 of duty
/// taken back lower the write-down from 60 to 10, and the goods stay worth 30.
#[tokio::test]
async fn duty_taken_back_on_goods_written_down_leaves_their_value() {
    let Some(mut w) = warehouse("2026-08-01").await else { return };
    let (main, zone, energy) = (w.main.clone(), w.zone.clone(), w.energy.clone());
    for body in [
        json!({ "kind": "receipt", "date": "2026-09-05", "quantity": "10", "unit_cost": "4", "excise": "import", "location_id": main }),
        json!({ "kind": "value", "date": "2026-09-30", "value": "-60", "reason": "NRV review", "location_id": main }),
    ] {
        movement(&mut w.b, &w.base, &energy, body).await;
    }
    let books = async |w: &mut Warehouse, day: &str| {
        let reports = format!("{}/ledger/reports", w.base);
        let bs = w.b.ok("GET", &format!("{reports}/balance-sheet?as_of={day}"), None).await;
        let pl = w.b.ok("GET", &format!("{reports}/profit-and-loss?from=2026-09-01&to={day}"), None).await;
        (line(&bs["assets"], "1200"), line(&pl["lines"], "5100"))
    };
    assert_eq!(books(&mut w, "2026-09-30").await, (d("30"), d("60")));
    w.transfer(&main, &zone, &energy, "10", "2026-10-08", "2026-10-08").await;
    assert_eq!(boxed(&w.period("2026-10").await, "7").1, d("50"));
    assert_eq!(books(&mut w, "2026-10-31").await, (d("30"), d("10")));
}

#[tokio::test]
async fn deductions_follow_paid_units_between_warehouses() {
    let Some(mut w) = warehouse("2025-12-01").await else { return };
    let other = w.b.ok("POST", &format!("{}/stock/locations", w.base), Some(json!({"name":"East"}))).await;
    let other = other["id"].as_str().unwrap();
    let main = w.main.clone();
    let zone = w.zone.clone();
    let juice = item(
        &mut w.b,
        &w.base,
        "Juice",
        "J",
        json!({"category":"sweetened","retail_price":"3",
        "volume_l":"0.33","sugar_g":"9"}),
    )
    .await;
    let mut ids = Vec::new();
    for (date, location) in [("2025-12-31", main.as_str()), ("2026-01-01", other)] {
        ids.push(
            movement(
                &mut w.b,
                &w.base,
                &juice,
                json!({"kind":"receipt","date":date,
            "quantity":"100","unit_cost":"1","excise":"import","location_id":location}),
            )
            .await,
        );
    }
    w.evidenced_export("2026-01-03", &juice, "100", other).await;
    let jan = w.period("2026-01").await;
    assert_eq!(boxed(&jan, "7").1, d("35.97"));
    assert_eq!(jan["excise"]["declarations"]["deductible"][0]["paid_layers"][0]["receipt"], ids[1]);
    w.transfer(&main, other, &juice, "40", "2026-01-04", "2026-01-05").await;
    w.evidenced_export("2026-01-06", &juice, "30", other).await;
    w.transfer(other, &zone, &juice, "10", "2026-01-07", "2026-01-08").await;
    assert_eq!(boxed(&w.period("2026-01").await, "7").1, d("75.97"));
    // Releasing the same 10 units starts a fresh layer at the current duty.
    w.transfer(&zone, other, &juice, "10", "2026-01-09", "2026-01-10").await;
    w.evidenced_export("2026-01-11", &juice, "10", other).await;
    let jan = w.period("2026-01").await;
    assert_eq!(boxed(&jan, "3").1, d("3.60"));
    assert_eq!(boxed(&jan, "7").1, d("79.57"));
}

/// Ten drinks at 10 (duty 50) go from the main store to East and on into the zone on one day. The duty follows them,
/// though the transfer into the zone was drafted first. Days closed before the rule keep their figures.
#[tokio::test]
async fn deductions_follow_the_legs_not_the_drafts() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let transfers = format!("{}/stock/transfers", w.base);
    let east = w.b.ok("POST", &format!("{}/stock/locations", w.base), Some(json!({"name":"East"}))).await;
    let receipt = json!({"kind":"receipt","date":"2026-01-02","quantity":"10","unit_cost":"3","location_id":w.main,"excise":"import"});
    movement(&mut w.b, &w.base, &w.energy, receipt).await;
    let mut drafted = Vec::new();
    for (from, to) in [(east["id"].clone(), json!(w.zone)), (json!(w.main), east["id"].clone())] {
        let body = json!({"from_location_id":from,"to_location_id":to,"lines":[{"item_id":w.energy,"quantity":"10"}]});
        drafted.push(w.b.ok("POST", &transfers, Some(body)).await["id"].as_str().unwrap().to_string());
    }
    for transfer in drafted.iter().rev() {
        for action in ["send", "receive"] {
            let day = json!({"date":"2026-01-05"});
            w.b.ok("POST", &format!("{transfers}/{transfer}/{action}"), Some(day)).await;
        }
    }
    let jan = w.period("2026-01").await;
    assert_eq!((boxed(&jan, "1").1, boxed(&jan, "7").1), (d("50"), d("50")));
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    for (from, deducted) in [("2026-02-01", "0"), ("2026-01-05", "50")] {
        sqlx::query("UPDATE companies SET ledger_rules2_from = $2::date WHERE id = $1::uuid")
            .bind(w.base.rsplit('/').next().unwrap())
            .bind(from)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(boxed(&w.period("2026-01").await, "7").1, d(deducted), "in force from {from}");
    }
}

#[tokio::test]
async fn restored_return_follows_every_credited_invoice() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let (main, item) = (w.main.clone(), w.energy.clone());
    movement(
        &mut w.b,
        &w.base,
        &item,
        json!({"kind":"receipt","date":"2026-01-01",
        "quantity":"4","unit_cost":"3","location_id":main,"excise":"import"}),
    )
    .await;
    let first = w.issue(w.sale("2026-01-02", &item, "1", &main)).await;
    let second = w.issue(w.sale("2026-01-03", &item, "1", &main)).await;
    let mut note = w.b.ok("POST", &format!("{first}/credit-note"), None).await;
    note["issue_date"] = json!("2026-01-04");
    note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    note["credit_note"]["references"] = json!([{"invoice_id":second.rsplit('/').next().unwrap()}]);
    note["lines"][0]["quantity"] = json!("2");
    let path = format!("{}/invoices/{}", w.base, note["id"].as_str().unwrap());
    w.b.ok("PUT", &path, Some(note)).await;
    w.b.ok("POST", &format!("{path}/issue"), None).await;

    // Restore a second pair of sales and their combined return. Both links must
    // use the new document IDs, since the first pair has already been returned.
    let mut backup = w.b.ok("POST", &format!("{}/export", w.base), Some(json!({"password":FIXTURE_PASSWORD}))).await;
    for row in backup["invoices"].as_array_mut().unwrap() {
        row["doc"]["uuid"] = json!(uuid::Uuid::new_v4());
        row["number"] = json!(format!("B-{}", row["number"].as_str().unwrap()));
    }
    let report = w.b.ok("POST", &format!("{}/import/backup", w.base), Some(json!({"backup":backup}))).await;
    assert_eq!(report["created"]["invoices"], 3);
    w.evidenced_export("2026-01-05", &item, "4", &main).await;
    assert_eq!(boxed(&w.period("2026-01").await, "7").1, d("20"));
}

#[tokio::test]
async fn a_return_restores_the_original_lot_and_duty_once() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let item =
        w.b.ok(
            "POST",
            &format!("{}/items", w.base),
            Some(json!({"name":"Tracked","sku":"B1",
        "item_type":"G","unit_code":"H87","price":"10","hs_code":"220299","track_stock":true,
        "tracking":"batch","excise":{"category":"energy","retail_price":"10"}})),
        )
        .await;
    let item = item["id"].as_str().unwrap();
    let lots = json!([{"lot":"A","quantity":"1"}]);
    let receipt = movement(
        &mut w.b,
        &w.base,
        item,
        json!({"kind":"receipt","date":"2026-01-01","quantity":"1",
        "unit_cost":"3","location_id":w.main,"excise":"import","lots":lots}),
    )
    .await;
    let mut sale = w.sale("2026-01-03", item, "1", &w.main);
    sale["lines"][0]["lots"] = lots.clone();
    let invoice = w.issue(sale).await;
    let mut note = w.b.ok("POST", &format!("{invoice}/credit-note"), None).await;
    note["issue_date"] = json!("2026-01-04");
    note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    note["lines"][0]["lots"] = lots.clone();
    let path = format!("{}/invoices/{}", w.base, note["id"].as_str().unwrap());
    w.b.ok("PUT", &path, Some(note)).await;
    w.b.ok("POST", &format!("{path}/issue"), None).await;
    assert_eq!(boxed(&w.period("2026-01").await, "7").1, d("0"));
    let mut export = w.export("2026-01-05", item, "1", &w.main);
    export["lines"][0]["lots"] = lots;
    let path = w.issue(export).await;
    w.proof(&path, "2026-01-06").await;
    let jan = w.period("2026-01").await;
    assert_eq!(boxed(&jan, "7").1, d("5"));
    let paid = &jan["excise"]["declarations"]["deductible"][0]["paid_layers"];
    assert_eq!(paid[0]["receipt"], receipt);
    assert_eq!(paid[0]["lot"], "A");
    assert_eq!(num(&paid[0]["tax"]), d("5"));
}

#[tokio::test]
async fn supplier_declarations_keep_the_version_that_supported_the_receipt() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let files = format!("{}/files", w.base);
    let folder = w.b.ok("POST", &format!("{files}/folders"), Some(json!({"name":"Receipts"}))).await;
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
    let proof = json!({"filename":"supplier.png","file":PNG,"folder_id":folder["id"]});
    let file = w.b.ok("POST", &files, Some(proof)).await;
    let id = file["id"].as_str().unwrap();
    let receipt = json!({"kind":"receipt","quantity":"100","date":"2026-01-01","unit_cost":"8",
        "supplier_excise_declaration":{"per_unit":"5","file":id}});
    movement(&mut w.b, &w.base, &w.energy, receipt).await;
    w.evidenced_export("2026-01-02", &w.energy.clone(), "100", &w.main.clone()).await;
    let path = format!("{files}/{id}");
    w.b.ok("POST", &format!("{path}/versions"), Some(json!({"filename":"new.png","file":PNG}))).await;
    let f = w.period("2026-01").await;
    assert_eq!(boxed(&f, "7").1, d("500"));
    assert_eq!(w.b.call("DELETE", &path, None).await.0, StatusCode::CONFLICT);
    assert_eq!(f["excise"]["declarations"]["deductible"][0]["paid_layers"][0]["version_id"], file["version_id"]);

    // Restoring remaps the evidence and version together. The sealed receipt
    // must protect the copied proof before the first background index pass.
    let mut profile = w.b.ok("GET", &w.base, None).await["profile"].clone();
    profile["legal_name"] = json!("Falcon copy");
    let other = w.b.ok("POST", "/api/companies", Some(json!({"profile":profile}))).await;
    let copy = format!("/api/companies/{}", other["company"]["id"].as_str().unwrap());
    common::backup_into(&mut w.b, &w.base, &copy, FIXTURE_PASSWORD).await;
    let copied = w.b.ok("GET", &format!("{copy}/filings/excise/2026-01-01"), None).await;
    assert_eq!(boxed(&copied, "7").1, d("500"));
    let layer = &copied["excise"]["declarations"]["deductible"][0]["paid_layers"][0];
    assert!(layer["version_id"].is_string());
    let file_copy = layer["file"].as_str().unwrap();
    assert_ne!(file_copy, id);
    assert_eq!(w.b.call("DELETE", &format!("{copy}/files/{file_copy}"), None).await.0, StatusCode::CONFLICT);

    // A folder already in the trash on upgrade must not take its proof with it.
    let folder_id = folder["id"].as_str().unwrap();
    for sql in [
        "UPDATE files SET deleted_at=now()-interval '31 days' WHERE folder_id=$1",
        "UPDATE file_folders SET deleted_at=now()-interval '31 days' WHERE id=$1",
    ] {
        sqlx::query(sql).bind(folder_id.parse::<uuid::Uuid>().unwrap()).execute(&db).await.unwrap();
    }
    fiscenvo::trash::purge(&db).await.unwrap();
    let version = file["version_id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap();
    // Simulate a missing original in a restored archive. The replacement cannot prove the old purchase.
    for sql in
        ["UPDATE file_folders SET deleted_at=NULL WHERE id=$1", "UPDATE files SET deleted_at=NULL WHERE folder_id=$1"]
    {
        assert_eq!(
            sqlx::query(sql).bind(folder_id.parse::<uuid::Uuid>().unwrap()).execute(&db).await.unwrap().rows_affected(),
            1
        );
    }
    assert_eq!(
        sqlx::query("DELETE FROM file_versions WHERE id=$1").bind(version).execute(&db).await.unwrap().rows_affected(),
        1
    );
    let f = w.period("2026-01").await;
    assert_eq!(boxed(&f, "7").1, d("0"));
    assert!(f["checks"].as_array().unwrap().iter().any(|c| c["code"] == "excise_deduction_evidence_missing"));
}

#[tokio::test]
async fn a_stockpile_only_return_protects_the_item_and_opens_from_its_snapshot() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    movement(
        &mut w.b,
        &w.base,
        &w.energy,
        json!({"kind":"receipt","quantity":"20","unit_cost":"2","date":"2025-12-31"}),
    )
    .await;
    let jan = format!("{}/filings/excise/2026-01-01", w.base);
    let body = json!({"stockpile":[{"date":"2026-01-01","item_id":w.energy,
        "previous_duty":"4","excluded":"0","reason":"","audited":true}]});
    w.b.ok("PUT", &jan, Some(body)).await;
    let item = format!("{}/items/{}", w.base, w.energy);
    let mut body = w.b.ok("GET", &item, None).await;
    body["excise"] = Value::Null;
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let path = w.confirm("2026-01").await;

    // Queue the edit behind the approval. If the check ran before the lock,
    // both writes would succeed, breaking access to the approved schedule.
    let mut held = db.begin().await.unwrap();
    let holder = sqlx::query_scalar("SELECT pg_backend_pid() FROM companies WHERE id=$1::uuid FOR UPDATE")
        .bind(w.base.trim_start_matches("/api/companies/"))
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let mut tab = w.b.clone();
    let approve = tokio::spawn(async move { tab.ok("POST", &format!("{path}/approve"), None).await });
    common::wait_behind(&db, holder, 1).await;
    let mut tab = w.b.clone();
    let (url, change) = (item.clone(), body.clone());
    let edit = tokio::spawn(async move { tab.call("PUT", &url, Some(change)).await });
    common::wait_behind(&db, holder, 2).await;
    held.commit().await.unwrap();
    assert_eq!(approve.await.unwrap()["status"], "approved");
    let (status, error) = edit.await.unwrap();
    assert_eq!((status, error["error"].as_str()), (StatusCode::CONFLICT, Some("excise_filed")));

    let filed =
        w.b.ok("POST", &format!("{jan}/mark-filed"), Some(json!({"reference":"EX200-123","filed_at":"2026-02-05"})))
            .await;
    assert_eq!(boxed(&filed, "5").1, d("20"));
    let (status, error) = w.b.call("PUT", &item, Some(body)).await;
    assert_eq!((status, error["error"].as_str()), (StatusCode::CONFLICT, Some("excise_filed")));

    // A legacy archive can already lack the item. Reading and exporting still use the approved EX203D.
    sqlx::query("DELETE FROM items WHERE id=$1")
        .bind(w.energy.parse::<uuid::Uuid>().unwrap())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(w.period("2026-01").await["excise"], filed["excise"]);
    let doc = w.b.ok("GET", &format!("{jan}/export"), None).await;
    assert_eq!(doc["figures"]["declarations"], filed["excise"]["declarations"]);
    assert_eq!(w.b.call("GET", &format!("{jan}/export?format=csv"), None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn disclosure_recalculates_excess_and_never_takes_box_seven_below_zero() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let jan = format!("{}/filings/excise/2026-01-01", w.base);
    w.b.ok("PUT", &jan, Some(json!({"adjustments":{"7":"1000"}}))).await;
    let filed = w.file("2026-01", "2026-02-05").await;
    assert_eq!(num(&filed["excise"]["carried_forward"]), d("1000"));
    let path = format!("{jan}/disclosures");
    let row =
        |b: &str, amount: &str| json!({"aware_on":"2026-02-06","reason":"Correction","rows":[{"box":b,"vat":amount}]});
    let up = w.b.ok("POST", &path, Some(row("3", "20000"))).await;
    assert_eq!(num(&up["after"]["payable"]), d("19000"));
    assert!(up["after"]["carried_forward"].is_null());
    let submit = json!({"reference":"EX-01","submitted_on":"2026-02-10"});
    let vd = format!("{}/disclosures/{}", w.base, up["id"].as_str().unwrap());
    w.b.ok("POST", &format!("{vd}/approve"), None).await;
    let saved = w.b.ok("POST", &format!("{vd}/submit"), Some(submit.clone())).await;
    assert!(saved["after"]["carried_forward"].is_null());
    let down = w.b.ok("POST", &path, Some(row("7", "19000.01"))).await;
    assert_eq!(num(&down["after"]["carried_forward"]), d("0.01"));
    assert_eq!(w.b.call("POST", &path, Some(row("7", "-1000.01"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Two proposed corrections each fit separately. Recheck the latest submitted balance under the filing lock.
    let mut paths = Vec::new();
    for change in ["-600", "-1000"] {
        let vd = w.b.ok("POST", &path, Some(row("7", change))).await;
        let vd = format!("{}/disclosures/{}", w.base, vd["id"].as_str().unwrap());
        w.b.ok("POST", &format!("{vd}/approve"), None).await;
        paths.push(format!("{vd}/submit"));
    }
    w.b.ok("POST", &paths[0], Some(submit.clone())).await;
    // The second one's figures moved with the first: approved again first, where the rebased box 7 is refused.
    let (status, err) = w.b.call("POST", &paths[1], Some(submit)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("disclosure_changed")), "{err}");
    let approve = paths[1].replace("/submit", "/approve");
    assert_eq!(w.b.call("POST", &approve, None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.period("2026-01").await["excise"], filed["excise"]);
}

#[tokio::test]
async fn rounding_cutover_keeps_pre_upgrade_closures_and_subsequent_approvals() {
    use time::macros::date;
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    // Model companies that originally upgraded with and without a closed ledger. No live rows are changed.
    sqlx::raw_sql(r#"
        CREATE TEMP TABLE companies (id int, created_at timestamptz DEFAULT '2025-01-01',
            books_closed_until date, excise_half_up_from date) ON COMMIT DROP;
        CREATE TEMP TABLE filings (company_id int, kind text, status text, period_start date, period_end date) ON COMMIT DROP;
        CREATE TEMP TABLE audit_log (id serial, company_id int, action text, created_at timestamptz, details jsonb) ON COMMIT DROP;
        CREATE TEMP TABLE _sqlx_migrations (version bigint, installed_on timestamptz) ON COMMIT DROP;
        INSERT INTO _sqlx_migrations VALUES (97, '2026-07-01');
        INSERT INTO companies (id, books_closed_until, excise_half_up_from) VALUES
            (1, '2026-03-31', NULL), (2, '2026-03-31', '2026-06-01'), (3, '2026-03-31', NULL),
            (4, '2026-05-31', '2026-02-01'), (5, '2026-03-31', NULL), (6, NULL, NULL);
        INSERT INTO audit_log (company_id,action,created_at,details) VALUES
            (3,'ledger.books_closed','2026-08-01','{"from":null, "until":"2026-03-31"}'),
            (4,'ledger.books_closed','2026-08-01','{"from":"2026-03-31", "until":"2026-05-31"}');
        INSERT INTO filings VALUES (2,'excise','filed','2026-05-01','2026-05-31'),
            (5,'excise','approved','2026-03-01','2026-03-31');
    "#).execute(&mut *tx).await.unwrap();
    let migrations = sqlx::migrate!();
    for migration in migrations.iter().filter(|m| m.description == "excise closed rounding") {
        sqlx::raw_sql(migration.sql.clone()).execute(&mut *tx).await.unwrap();
    }
    let cutoffs: Vec<Option<time::Date>> =
        sqlx::query_scalar("SELECT excise_half_up_from FROM companies ORDER BY id").fetch_all(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    let april = Some(date!(2026 - 04 - 01));
    assert_eq!(cutoffs, [april, Some(date!(2026 - 06 - 01)), None, april, Some(date!(2026 - 03 - 01)), None]);
    let juice = fiscenvo::excise::ExciseItem {
        category: "sweetened".into(),
        volume_l: Some(d("0.355")),
        sugar_g: Some(d("6")),
        evidence_from: april,
        ..Default::default()
    };
    let day = date!(2026 - 03 - 31);
    assert_eq!(
        fiscenvo::excise::unit_tax(&juice, day, cutoffs[0].is_none_or(|from| day >= from)) * d("10000"),
        d("2804")
    );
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

/// Excise goods ordered abroad: the receipt says whether the company imports them (box 1, due with the month's return)
/// or their excise is paid; those received without an answer are listed by the return.
#[tokio::test]
async fn an_order_from_abroad_says_who_pays_the_excise() {
    let Some(mut w) = warehouse("2026-10-01").await else { return };
    let order = json!({ "supplier": { "name": "Kraft Getraenke GmbH", "country": "DE" }, "issue_date": "2026-09-01",
        "currency": "AED", "lines": [{ "item_id": w.energy, "description": "Energy", "quantity": "1300",
        "unit_code": "H87", "unit_price": "2", "tax_category": "S" }] });
    let po = w.b.ok("POST", &format!("{}/purchase-orders", w.base), Some(order)).await;
    let id = po["id"].as_str().unwrap().to_string();
    let url = format!("{}/purchase-orders/{id}", w.base);
    w.b.ok("POST", &format!("{url}/mark-sent"), None).await;
    let receive = format!("{url}/receive");
    let line = |date: &str, qty: &str, excise: Option<&str>| {
        json!({ "date": date, "location_id": w.main,
                "lines": [{ "line": 0, "quantity": qty, "excise": excise, "permit_no": excise.map(|_| "IMP-9") }] })
    };
    // Before the registration nothing is asked.
    let (early, bare) = (line("2026-09-20", "100", None), line("2026-11-03", "1000", None));
    let (odd, import) = (line("2026-11-03", "1000", Some("production")), line("2026-11-03", "1000", Some("import")));
    let paid = line("2026-11-04", "200", Some("duty_paid"));
    w.b.ok("POST", &receive, Some(early)).await;
    for (body, code) in [(bare, "required"), (odd, "invalid")] {
        let (status, err) = w.b.call("POST", &receive, Some(body)).await;
        assert_eq!((status, err["fields"]["lines.0.excise"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some(code)));
    }
    w.b.ok("POST", &receive, Some(import)).await;
    w.b.ok("POST", &receive, Some(paid)).await;
    // 1,000 cans at a designated price of AED 10: half of it is excise.
    let november = w.period("2026-11").await;
    assert_eq!(boxed(&november, "1"), (d("10000"), d("5000")));
    let listed = |f: &Value| {
        let checks = f["checks"].as_array().unwrap();
        checks.iter().find(|c| c["code"] == "excise_foreign_receipts").map(|c| c["refs"].clone())
    };
    assert_eq!(listed(&november), None);
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-09-01",
        "activities": ["importer", "warehouse_keeper"], "export_evidence": true });
    w.b.ok("PUT", &format!("{}/excise/settings", w.base), Some(settings)).await;
    assert_eq!(listed(&w.period("2026-09").await), Some(json!([id])));
}

/// The return asks about every receipt of its period, however many orders came after the order it is on.
#[tokio::test]
async fn the_return_checks_receipts_on_old_orders() {
    let Some(mut w) = warehouse("2026-10-01").await else { return };
    let orders = format!("{}/purchase-orders", w.base);
    let mut old = Vec::new();
    for day in ["2026-09-01", "2026-09-30", "2026-08-31"] {
        let order = json!({ "supplier": { "name": "Kraft Getraenke GmbH", "country": "DE" }, "issue_date": "2026-08-01",
            "currency": "AED", "lines": [{ "item_id": w.energy, "description": "Energy", "quantity": "1000",
            "unit_code": "H87", "unit_price": "2", "tax_category": "S" }] });
        let id = w.b.ok("POST", &orders, Some(order)).await["id"].as_str().unwrap().to_string();
        w.b.ok("POST", &format!("{orders}/{id}/mark-sent"), None).await;
        let receipt = json!({ "date": day, "location_id": w.main, "lines": [{ "line": 0, "quantity": "1000" }] });
        w.b.ok("POST", &format!("{orders}/{id}/receive"), Some(receipt)).await;
        old.push(id);
    }
    for _ in 0..1000 {
        let order = json!({ "supplier": { "name": "Office Mart" }, "issue_date": "2026-09-02", "currency": "AED",
            "lines": [{ "description": "Pens", "quantity": "1", "unit_code": "C62", "unit_price": "1", "tax_category": "S" }] });
        w.b.ok("POST", &orders, Some(order)).await;
    }
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-09-01",
        "activities": ["importer", "warehouse_keeper"], "export_evidence": true });
    w.b.ok("PUT", &format!("{}/excise/settings", w.base), Some(settings)).await;
    let september = w.period("2026-09").await;
    let checks = september["checks"].as_array().unwrap();
    let mut listed: Vec<&str> = checks.iter().find(|c| c["code"] == "excise_foreign_receipts").unwrap()["refs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap())
        .collect();
    listed.sort();
    let mut first_and_last = [old[0].as_str(), old[1].as_str()];
    first_and_last.sort();
    assert_eq!(listed, first_and_last);
}

/// A batch a producer makes is owed to nobody: its cost is absorbed in 5180, against the materials in 5100.
#[tokio::test]
async fn production_is_not_owed_to_a_supplier() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let juice = json!({ "category": "sweetened", "retail_price": "3", "volume_l": "1", "sugar_g": "9" });
    let juice = item(&mut w.b, &w.base, "Nectar 1 l", "N1", juice).await;
    let sugar = json!({ "name": "Sugar", "item_type": "G", "unit_code": "KGM", "price": "9", "track_stock": true });
    let sugar = w.b.ok("POST", &format!("{}/items", w.base), Some(sugar)).await["id"].as_str().unwrap().to_string();
    let used = json!({ "kind": "adjustment", "date": "2026-10-03", "quantity": "-100", "reason": "Batch 7" });
    let opening = json!({ "kind": "opening", "date": "2026-10-01", "quantity": "100", "unit_cost": "8" });
    for body in [opening, used] {
        w.b.ok("POST", &format!("{}/items/{sugar}/movements", w.base), Some(body)).await;
    }
    let batch = json!({ "kind": "receipt", "date": "2026-10-03", "quantity": "1000", "unit_cost": "1",
                        "excise": "production", "location_id": w.main });
    let mut billed = batch.clone();
    billed["expense_id"] = json!(w.main);
    let path = format!("{}/items/{juice}/movements", w.base);
    let (status, err) = w.b.call("POST", &path, Some(billed)).await;
    assert_eq!((status, err["fields"]["expense_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    w.b.ok("POST", &path, Some(batch)).await;
    let tb = w.b.ok("GET", &format!("{}/ledger/reports/trial-balance?as_of=2026-10-31", w.base), None).await;
    let of = |code: &str| {
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
        row.map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
    };
    // Stock: 1,000 and the excise of 1,000 litres at AED 1.09.
    assert_eq!((of("2000"), of("5100"), of("5180")), (d("0"), d("800"), d("-1000")), "{tb}");
    assert_eq!((of("1200"), of("2150"), of("5150")), (d("2090"), d("-1090"), d("0")), "{tb}");
}

/// The rate rises from 0.80 to 1.09 a litre on 1 January. 100 bottles sent from one mainland warehouse to another on 31
/// December and received on 2 January are the company's stock on the day (Executive Regulation Art. 11): 100 × 0.29 = 29,
/// as had they stayed.
#[tokio::test]
async fn stock_on_its_way_between_warehouses_is_in_the_stockpile() {
    let Some(mut w) = warehouse("2025-12-01").await else { return };
    let drink = json!({ "category": "sweetened", "retail_price": "3", "volume_l": "1" });
    let (moved, still) = (
        item(&mut w.b, &w.base, "Moved", "M1", drink.clone()).await,
        item(&mut w.b, &w.base, "Still", "S1", drink).await,
    );
    for id in [&moved, &still] {
        let receipt = json!({ "kind": "receipt", "quantity": "100", "unit_cost": "1", "date": "2025-12-10", "location_id": w.main });
        movement(&mut w.b, &w.base, id, receipt).await;
    }
    let stock = format!("{}/stock", w.base);
    let shop = w.b.ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Shop", "code": "SH" }))).await;
    let body = json!({ "from_location_id": w.main, "to_location_id": shop["id"], "lines": [{ "item_id": moved, "quantity": "100" }] });
    let transfer = w.b.ok("POST", &format!("{stock}/transfers"), Some(body)).await;
    let path = format!("{stock}/transfers/{}", transfer["id"].as_str().unwrap());
    w.b.ok("POST", &format!("{path}/send"), Some(json!({ "date": "2025-12-31" }))).await;
    w.b.ok("POST", &format!("{path}/receive"), Some(json!({ "date": "2026-01-02" }))).await;
    let row = |id: &str| json!({ "date": "2026-01-01", "item_id": id, "previous_duty": "0.80", "excluded": "0", "reason": "", "audited": true });
    let jan = format!("{}/filings/excise/2026-01-01", w.base);
    let r = w.b.ok("PUT", &jan, Some(json!({ "stockpile": [row(&moved), row(&still)] }))).await;
    let lines = r["excise"]["declarations"]["stockpile"].as_array().unwrap();
    for l in lines {
        assert_eq!((num(&l["on_hand"]), num(&l["tax"])), (d("100"), d("29.00")), "{l}");
        assert_eq!(l["average_stock"], lines[0]["average_stock"], "{l}");
    }
    assert_eq!(boxed(&r, "5").1, d("58.00"));
}

/// Ten cans left the zone with their invoice: 10 x 5 of tax. The invoice credited and re-issued with the same cans releases
/// nothing again: January's box 3 and what is owed stay at 50, and the month of the correction has none.
#[tokio::test]
async fn a_re_issued_invoice_releases_nothing_again() {
    let Some(mut w) = warehouse("2026-01-01").await else { return };
    let receipt = json!({"kind":"receipt","date":"2026-01-01","quantity":"100","unit_cost":"3","location_id":w.zone,"excise":"import"});
    movement(&mut w.b, &w.base, &w.energy, receipt).await;
    let sale = w.sale("2026-01-10", &w.energy, "10", &w.zone);
    let path = w.issue(sale).await;
    let out = w.b.ok("POST", &format!("{path}/reissue"), Some(json!({}))).await;
    let copy = out["draft"]["id"].as_str().unwrap();
    w.b.ok("POST", &format!("{}/invoices/{copy}/issue", w.base), None).await;
    assert_eq!(boxed(&w.period("2026-01").await, "3").1, d("50"));
    let today = fiscenvo::invoices::today().to_string();
    if !today.starts_with("2026-01") {
        assert_eq!(boxed(&w.period(&today[..7]).await, "3").1, d("0"));
    }
    let bs = w.b.ok("GET", &format!("{}/ledger/reports/balance-sheet?as_of={today}", w.base), None).await;
    assert_eq!(line(&bs["liabilities"], "2150"), d("50"));
    let item = w.b.ok("GET", &format!("{}/items/{}", w.base, w.energy), None).await;
    assert_eq!(num(&item["stock"]["on_hand"]), d("90"));

    // Ten more go to Toronto on 10 February. Its invoice is corrected on paper too, on two lines, and the proof entered on the
    // copy, with the day they left: no excise is due on them.
    let export = w.export("2026-02-10", &w.energy, "10", &w.zone);
    let path = w.issue(export).await;
    let mut copy = w.b.ok("POST", &format!("{path}/reissue"), Some(json!({}))).await["draft"].clone();
    let line = copy["lines"][0].clone();
    copy["lines"] = json!([line, line]);
    for half in [0, 1] {
        copy["lines"][half]["quantity"] = json!("5");
    }
    let url = format!("{}/invoices/{}", w.base, copy["id"].as_str().unwrap());
    w.b.ok("PUT", &url, Some(copy)).await;
    let issued = w.b.ok("POST", &format!("{url}/issue"), None).await;
    assert_eq!(issued["moves_goods"], json!(false), "{issued}");
    assert_eq!(issued["export_deadline"], "2026-05-11", "90 days from the first one");
    assert_eq!(boxed(&w.period("2026-02").await, "3").1, d("50"));
    w.proof(&url, "2026-02-12").await;
    assert_eq!(boxed(&w.period("2026-02").await, "3").1, d("0"));
}
