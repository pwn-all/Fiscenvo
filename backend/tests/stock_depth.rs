//! Inventory depth end to end: batches with expiry dates and serial numbers through receipt → transfer →
//! sale → return, first expiry first out and expiry alerts, serial uniqueness (also two sales at once), bins
//! and counts per batch; per-location costing and landed costs with the ledger, kits and assembly costs,
//! closed periods; excise goods with batches. `DATABASE_URL_TEST=postgres://… cargo test --test stock_depth`
//! (skipped when unset).

mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn num(v: &Value) -> Decimal {
    v.as_str().map(|s| s.parse().unwrap()).or_else(|| v.as_i64().map(Decimal::from)).unwrap_or_default()
}

fn line(lines: &Value, code: &str) -> Decimal {
    lines.as_array().unwrap().iter().find(|l| l["code"] == code).map(|l| num(&l["amount"])).unwrap_or_default()
}

/// A date `days` from today (UAE), YYYY-MM-DD.
fn from_today(days: i64) -> String {
    (fiscenvo::invoices::today() + time::Duration::days(days)).to_string()
}

async fn company(app: &axum::Router, who: &str) -> (Browser, String) {
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(app);
    ceo.register("Aisha", &format!("{who}-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    (ceo, format!("/api/companies/{cid}"))
}

async fn setup() -> Option<axum::Router> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    Some(app(AppState::new(db, test_config(url))))
}

async fn customer(ceo: &mut Browser, base: &str) -> String {
    ceo.ok(
        "POST",
        &format!("{base}/customers"),
        Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                      "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A draft invoice of one stock line `(item, quantity, lots)` at a location.
async fn draft(
    ceo: &mut Browser,
    base: &str,
    cust: &str,
    date: &str,
    location: &str,
    line: (&str, &str, Value),
) -> String {
    let (item, qty, lots) = line;
    ceo.ok(
        "POST",
        &format!("{base}/invoices"),
        Some(json!({ "kind": "invoice", "customer_id": cust, "issue_date": date, "currency": "AED", "payment_means": "30",
                      "transaction_flags": "00000000", "location_id": location,
                      "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "300490", "quantity": qty, "unit_code": "H87",
                                  "unit_price": "100", "tax_category": "S", "item_id": item, "lots": lots }] })),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A credit note for returned goods (VAT Law Art. 61(1)(d)) of one line of `invoice`.
async fn returned(ceo: &mut Browser, base: &str, invoice: &str, date: &str, qty: &str, lots: Value) -> Value {
    let cn = ceo.ok("POST", &format!("{base}/invoices/{invoice}/credit-note"), None).await;
    let mut input = cn.clone();
    input["issue_date"] = json!(date);
    input["lines"][0]["quantity"] = json!(qty);
    input["lines"][0]["lots"] = lots;
    input["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    let url = format!("{base}/invoices/{}", cn["id"].as_str().unwrap());
    ceo.ok("PUT", &url, Some(input)).await;
    ceo.ok("POST", &format!("{url}/issue"), None).await
}

fn lots_of(v: &Value) -> Vec<(String, String, String)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|l| {
            let s = |k: &str| l[k].as_str().unwrap_or("").to_string();
            (s("lot"), s("bin"), num(&l["quantity"]).normalize().to_string())
        })
        .collect()
}

#[tokio::test]
async fn batches_serials_bins_and_expiry() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "lots").await;
    let stock = format!("{base}/stock");
    let cust = customer(&mut ceo, &base).await;

    // --- Bins inside locations ------------------------------------------------------------------
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let wh = ceo
        .ok(
            "PUT",
            &format!("{stock}/locations/{main}"),
            Some(json!({ "name": "Warehouse", "bins": ["A-01", " A-02", "A-01"] })),
        )
        .await;
    assert_eq!(wh["bins"], json!(["A-01", "A-02"]));
    let shop =
        ceo.ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Shop", "bins": ["S-1"] }))).await["id"]
            .as_str()
            .unwrap()
            .to_string();

    // --- Batches with expiry dates ----------------------------------------------------------------
    let med = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(
                json!({ "name": "Paracetamol 500", "sku": "PCM500", "item_type": "G", "unit_code": "H87", "price": "12",
                          "hs_code": "300490", "track_stock": true, "tracking": "batch" }),
            ),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mv = format!("{base}/items/{med}/movements");
    let receipt = |lots: Value| json!({ "kind": "receipt", "date": "2026-11-02", "quantity": "12", "unit_cost": "5", "location_id": main, "lots": lots });
    let field = |r: &(StatusCode, Value), f: &str| (r.0, r.1["fields"][f].as_str().map(str::to_string));
    let r = ceo.call("POST", &mv, Some(receipt(json!([])))).await;
    assert_eq!(
        field(&r, "lots"),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required".into())),
        "a batch item names its batches"
    );
    let r = ceo.call("POST", &mv, Some(receipt(json!([{ "lot": "B1", "quantity": "12", "bin": "Z-9" }])))).await;
    assert_eq!(field(&r, "lots.0.bin"), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid".into())));
    let r = ceo.call("POST", &mv, Some(receipt(json!([{ "lot": "B1", "quantity": "5" }])))).await;
    assert_eq!(field(&r, "lots"), (StatusCode::UNPROCESSABLE_ENTITY, Some("mismatch".into())));
    let (expired, soon, late) = (from_today(-5), from_today(10), from_today(200));
    ceo.ok(
        "POST",
        &mv,
        Some(receipt(json!([
            { "lot": "B-EXP", "quantity": "2", "expiry": expired, "bin": "A-01" },
            { "lot": "B-SOON", "quantity": "4", "expiry": soon, "bin": "A-01" },
            { "lot": "B-LATE", "quantity": "6", "expiry": late, "bin": "A-02" }
        ]))),
    )
    .await;
    let r = ceo.call("POST", &mv, Some(receipt(json!([{ "lot": "B-SOON", "quantity": "12", "expiry": late }])))).await;
    assert_eq!(
        field(&r, "lots.0.expiry"),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid".into())),
        "one batch, one expiry"
    );

    // A purchase order received with its batch.
    let po = ceo
        .ok(
            "POST",
            &format!("{base}/purchase-orders"),
            Some(json!({ "supplier": { "name": "Gulf Pharma", "country": "AE" }, "issue_date": "2026-11-01", "location_id": main,
                          "lines": [{ "item_id": med, "description": "Paracetamol 500", "quantity": "5", "unit_code": "H87",
                                      "unit_price": "6", "tax_category": "S" }] })),
        )
        .await;
    let po_url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{po_url}/mark-sent"), None).await;
    let r = ceo
        .call("POST", &format!("{po_url}/receive"), Some(json!({ "date": "2026-11-03", "receive_all": true })))
        .await;
    assert_eq!(field(&r, "lines.0.lots"), (StatusCode::UNPROCESSABLE_ENTITY, Some("required".into())));
    let pk = from_today(100);
    ceo.ok(
        "POST",
        &format!("{po_url}/receive"),
        Some(json!({ "date": "2026-11-03", "lines": [{ "line": 0, "quantity": "5",
                     "lots": [{ "lot": "B-PO", "quantity": "5", "expiry": pk, "bin": "A-02" }] }] })),
    )
    .await;

    // First expiry first out: never the expired batch.
    let today = from_today(0);
    let fefo =
        ceo.ok("GET", &format!("{stock}/fefo?item_id={med}&location_id={main}&quantity=7&date={today}"), None).await;
    assert_eq!(
        lots_of(&fefo["lots"]),
        vec![("B-SOON".into(), "A-01".into(), "4".into()), ("B-PO".into(), "A-02".into(), "3".into())]
    );
    assert_eq!(fefo["unallocated"], "0");

    // Put-away: two units of B-LATE from A-02 to A-01.
    let r = ceo
        .call(
            "POST",
            &mv,
            Some(json!({ "kind": "move", "date": "2026-11-04", "quantity": "2", "location_id": main, "to_bin": "Q" })),
        )
        .await;
    assert_eq!(field(&r, "to_bin"), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid".into())));
    let moved = ceo
        .ok(
            "POST",
            &mv,
            Some(json!({ "kind": "move", "date": "2026-11-04", "quantity": "2", "location_id": main, "to_bin": "A-01",
                         "lots": [{ "lot": "B-LATE", "quantity": "2" }] })),
        )
        .await;
    assert_eq!(moved["stock"]["on_hand"], "17", "a move changes no quantity");

    // --- Transfer with its batch: resolved when sent --------------------------------------------
    let tr = ceo
        .ok(
            "POST",
            &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": main, "to_location_id": shop,
                          "lines": [{ "item_id": med, "quantity": "3", "lots": [{ "lot": "B-LATE", "quantity": "3" }], "to_bin": "S-1" }] })),
        )
        .await;
    let tr_url = format!("{stock}/transfers/{}", tr["id"].as_str().unwrap());
    let sent = ceo.ok("POST", &format!("{tr_url}/send"), Some(json!({ "date": "2026-11-05" }))).await;
    assert_eq!(
        lots_of(&sent["lines"][0]["lots"]),
        vec![("B-LATE".into(), "A-01".into(), "2".into()), ("B-LATE".into(), "A-02".into(), "1".into())]
    );
    ceo.ok("POST", &format!("{tr_url}/receive"), Some(json!({ "date": "2026-11-06" }))).await;

    // --- Sales: unnamed batches first expiry first out; a named one must be there ----------------
    let inv = draft(&mut ceo, &base, &cust, "2026-11-10", &shop, (&med, "2", json!([]))).await;
    let sold = ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    assert_eq!(lots_of(&sold["lines"][0]["lots"]), vec![("B-LATE".into(), "S-1".into(), "2".into())]);
    let main_sale =
        draft(&mut ceo, &base, &cust, "2026-11-12", &main, (&med, "3", json!([{ "lot": "B-SOON", "quantity": "3" }])))
            .await;
    ceo.ok("POST", &format!("{base}/invoices/{main_sale}/issue"), None).await;
    let short =
        draft(&mut ceo, &base, &cust, "2026-11-13", &main, (&med, "5", json!([{ "lot": "B-SOON", "quantity": "5" }])))
            .await;
    let r = ceo.call("POST", &format!("{base}/invoices/{short}/issue"), None).await;
    assert_eq!(field(&r, "lines.0.lots.0.lot"), (StatusCode::UNPROCESSABLE_ENTITY, Some("short".into())));

    // A return brings the batch back to the shop.
    returned(&mut ceo, &base, &inv, "2026-11-14", "1", json!([{ "lot": "B-LATE", "quantity": "1", "bin": "S-1" }]))
        .await;
    let trace = ceo.ok("GET", &format!("{stock}/lots/trace?item_id={med}&lot=B-LATE"), None).await;
    let kinds: Vec<(&str, String)> = trace["movements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["kind"].as_str().unwrap(), num(&m["quantity"]).normalize().to_string()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("return", "1".into()),
            ("sale", "-2".into()),
            ("transfer", "3".into()),
            ("transfer", "-2".into()),
            ("transfer", "-1".into()),
            ("move", "2".into()),
            ("move", "-2".into()),
            ("receipt", "6".into())
        ]
    );
    // Sent from two bins: a row for each.
    let bins: Vec<Option<&str>> =
        trace["movements"].as_array().unwrap()[2..5].iter().map(|m| m["bin"].as_str()).collect();
    assert_eq!(bins, [Some("S-1"), Some("A-01"), Some("A-02")]);
    assert_eq!(trace["on_hand"], "5");
    let item = ceo.ok("GET", &format!("{base}/items/{med}"), None).await;
    let at = |loc: &str, bin: &str, lot: &str| {
        item["stock"]["lots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["location_id"] == loc && l["bin"] == bin && l["lot"] == lot)
            .map(|l| num(&l["quantity"]))
    };
    assert_eq!(
        (at(&main, "A-02", "B-LATE"), at(&shop, "S-1", "B-LATE"), at(&main, "A-01", "B-LATE")),
        (Some(d("3")), Some(d("2")), None)
    );

    // --- Expiry report and the bell ---------------------------------------------------------------
    let report = ceo.ok("GET", &format!("{stock}/expiry?days=30"), None).await;
    let rows: Vec<(&str, i64, String)> = report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (r["lot"].as_str().unwrap(), r["days_left"].as_i64().unwrap(), num(&r["quantity"]).normalize().to_string())
        })
        .collect();
    assert_eq!(rows, vec![("B-EXP", -5, "2".into()), ("B-SOON", 10, "1".into())]);
    assert_eq!(ceo.ok("GET", &format!("{base}/notifications?notices=true"), None).await["expiring"], 2);
    let (status, csv) = ceo.call("GET", &format!("{stock}/expiry?days=30&format=csv"), None).await;
    assert!(status == StatusCode::OK && csv.as_str().unwrap().contains("B-SOON"), "{csv}");
    let lots = ceo.ok("GET", &format!("{stock}/lots?item_id={med}"), None).await["lots"].clone();
    assert_eq!(lots.as_array().unwrap().len(), 4, "B-EXP, B-LATE, B-PO, B-SOON");

    // --- A count per bin and batch: a found batch is added and approved -------------------------
    let count = ceo
        .ok(
            "POST",
            &format!("{stock}/counts"),
            Some(json!({ "location_id": shop, "date": "2026-11-20", "item_ids": [med] })),
        )
        .await;
    assert_eq!((count["lines"][0]["lot"].as_str(), count["lines"][0]["bin"].as_str()), (Some("B-LATE"), Some("S-1")));
    let count_url = format!("{stock}/counts/{}", count["id"].as_str().unwrap());
    let r =
        ceo.call("PUT", &count_url, Some(json!({ "lines": [{ "item_id": med, "bin": "S-1", "counted": "1" }] }))).await;
    assert_eq!(field(&r, "lines.0.lot"), (StatusCode::UNPROCESSABLE_ENTITY, Some("required".into())));
    ceo.ok(
        "PUT",
        &count_url,
        Some(json!({ "lines": [{ "item_id": med, "bin": "S-1", "lot": "B-LATE", "counted": "1" },
                               { "item_id": med, "bin": "S-1", "lot": "B-FOUND", "counted": "1" }] })),
    )
    .await;
    ceo.ok("POST", &format!("{count_url}/submit"), None).await;
    let approved = ceo.ok("POST", &format!("{count_url}/approve"), None).await;
    assert_eq!(approved["movements"].as_array().unwrap().len(), 2);
    let trace = ceo.ok("GET", &format!("{stock}/lots/trace?item_id={med}&lot=B-FOUND"), None).await;
    assert_eq!((trace["on_hand"].as_str(), trace["places"][0]["bin"].as_str()), (Some("1"), Some("S-1")));

    // --- Serial numbers: unique, in stock to leave, traceable ------------------------------------
    let laptop = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(
                json!({ "name": "Laptop X1", "item_type": "G", "unit_code": "H87", "price": "4000", "hs_code": "847130",
                          "track_stock": true, "tracking": "serial", "barcode": "6291234567890" }),
            ),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let lmv = format!("{base}/items/{laptop}/movements");
    let serials = |list: &[&str]| json!(list.iter().map(|s| json!({ "lot": s, "quantity": "1" })).collect::<Vec<_>>());
    let lr = |q: &str, lots: Value| json!({ "kind": "receipt", "date": "2026-11-03", "quantity": q, "unit_cost": "3000", "location_id": main, "lots": lots });
    ceo.ok("POST", &lmv, Some(lr("3", serials(&["SN-1", "SN-2", "SN-3"])))).await;
    let r = ceo.call("POST", &lmv, Some(lr("1", serials(&["SN-1"])))).await;
    assert_eq!(field(&r, "lots.0.lot"), (StatusCode::UNPROCESSABLE_ENTITY, Some("duplicate".into())));
    let r = ceo.call("POST", &lmv, Some(lr("2", serials(&["SN-9"])))).await;
    assert_eq!(field(&r, "lots"), (StatusCode::UNPROCESSABLE_ENTITY, Some("mismatch".into())));
    let none = draft(&mut ceo, &base, &cust, "2026-11-15", &main, (&laptop, "1", json!([]))).await;
    let r = ceo.call("POST", &format!("{base}/invoices/{none}/issue"), None).await;
    assert_eq!(field(&r, "lines.0.lots"), (StatusCode::UNPROCESSABLE_ENTITY, Some("required".into())));
    // Two sales of SN-1 at the same moment: one goes through.
    let a = draft(&mut ceo, &base, &cust, "2026-11-15", &main, (&laptop, "1", serials(&["SN-1"]))).await;
    let b = draft(&mut ceo, &base, &cust, "2026-11-15", &main, (&laptop, "1", serials(&["SN-1"]))).await;
    let mut tab = ceo.clone();
    let (ua, ub) = (format!("{base}/invoices/{a}/issue"), format!("{base}/invoices/{b}/issue"));
    let (ra, rb) = tokio::join!(ceo.call("POST", &ua, None), tab.call("POST", &ub, None));
    let codes = [ra.0, rb.0];
    assert!(codes.contains(&StatusCode::OK) && codes.contains(&StatusCode::UNPROCESSABLE_ENTITY), "{ra:?} {rb:?}");
    let (sold_one, lost) = if ra.0 == StatusCode::OK { (a, rb) } else { (b, ra) };
    assert_eq!(lost.1["fields"]["lines.0.lots.0.lot"], "not_in_stock");
    returned(&mut ceo, &base, &sold_one, "2026-11-16", "1", serials(&["SN-1"])).await;
    let trace = ceo.ok("GET", &format!("{stock}/lots/trace?item_id={laptop}&lot=SN-1"), None).await;
    let kinds: Vec<&str> = trace["movements"].as_array().unwrap().iter().map(|m| m["kind"].as_str().unwrap()).collect();
    assert_eq!((kinds, trace["on_hand"].as_str()), (vec!["return", "sale", "receipt"], Some("1")));
    let r = ceo
        .call(
            "PUT",
            &format!("{base}/items/{laptop}"),
            Some(json!({ "name": "Laptop X1", "item_type": "G", "track_stock": true, "tracking": "none" })),
        )
        .await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("stock_on_hand")));

    // --- Scanning: a serial, a GS1 DataMatrix string, the till -----------------------------------
    let found = ceo.ok("GET", &format!("{stock}/lookup?code=SN-2"), None).await;
    assert_eq!(
        (found["matches"][0]["item_id"].as_str(), found["matches"][0]["lot"].as_str()),
        (Some(laptop.as_str()), Some("SN-2"))
    );
    let gs1 = ceo.ok("GET", &format!("{stock}/lookup?code=(01)06291234567890(21)SN-3"), None).await;
    assert_eq!(
        (gs1["matches"][0]["item_id"].as_str(), gs1["matches"][0]["lot"].as_str()),
        (Some(laptop.as_str()), Some("SN-3"))
    );
    let till = ceo.ok("GET", &format!("{base}/pos/scan?code=B-PO"), None).await;
    assert_eq!(
        (till["matches"][0]["item_id"].as_str(), till["matches"][0]["lot"].as_str()),
        (Some(med.as_str()), Some("B-PO"))
    );
    let plain = ceo.ok("GET", &format!("{stock}/lookup?code=PCM500"), None).await;
    assert!(plain["matches"][0]["lot"].is_null());
}

#[tokio::test]
async fn costing_landed_costs_kits_assembly_and_locks() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "cost").await;
    let stock = format!("{base}/stock");
    let cust = customer(&mut ceo, &base).await;
    let reports = format!("{base}/ledger/reports");
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let shop = ceo.ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Shop" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let item = |name: &str, extra: Value| {
        let mut body = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721", "track_stock": true });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        body
    };
    let create = async |ceo: &mut Browser, body: Value| {
        ceo.ok("POST", &format!("{base}/items"), Some(body)).await["id"].as_str().unwrap().to_string()
    };
    let receive = async |ceo: &mut Browser, id: &str, loc: &str, date: &str, qty: &str, cost: &str| {
        ceo.ok(
            "POST",
            &format!("{base}/items/{id}/movements"),
            Some(json!({ "kind": "receipt", "date": date, "quantity": qty, "unit_cost": cost, "location_id": loc })),
        )
        .await["movements"][0]["source_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // 1200 always equals the stock valuation.
    let books_agree = async |ceo: &mut Browser, as_of: &str| {
        let bs = ceo.ok("GET", &format!("{reports}/balance-sheet?as_of={as_of}"), None).await;
        let val = ceo.ok("GET", &format!("{stock}/valuation?date={as_of}"), None).await;
        assert_eq!(
            line(&bs["assets"], "1200"),
            num(&val["total_value"]),
            "1200 is the valuation on {as_of}: {bs} {val}"
        );
        val
    };

    // --- Per-location costing from 1 November ------------------------------------------------------
    let opts = ceo
        .ok(
            "PUT",
            &format!("{stock}/options"),
            Some(json!({ "location_costing_from": "2026-11-01", "expiry_warning_days": 45 })),
        )
        .await;
    assert_eq!(
        (opts["location_costing_from"].as_str(), opts["expiry_warning_days"].as_i64()),
        (Some("2026-11-01"), Some(45))
    );
    let tiles = create(&mut ceo, item("Tiles", json!({ "weight": "2" }))).await;
    let r_main = receive(&mut ceo, &tiles, &main, "2026-11-02", "10", "10").await;
    let r_shop = receive(&mut ceo, &tiles, &shop, "2026-11-02", "10", "20").await;

    // --- Landed costs: freight (VAT recoverable, not cost) and customs duty (import VAT not cost) ---
    let expense = async |ceo: &mut Browser, body: Value| {
        let mut e = json!({ "date": "2026-11-05", "supplier_name": "Gulf Freight", "supplier_country": "AE",
                            "description": "Freight", "category": "other", "currency": "AED", "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        ceo.ok("POST", &format!("{base}/expenses"), Some(e)).await["id"].as_str().unwrap().to_string()
    };
    let freight = expense(&mut ceo, json!({ "net_amount": "100", "vat_amount": "5", "treatment": "standard" })).await;
    let duty = expense(
        &mut ceo,
        json!({ "net_amount": "40", "vat_amount": "52", "treatment": "import_goods", "customs": "paid_at_customs",
                 "supplier_name": "Dubai Customs", "description": "Customs duty" }),
    )
    .await;
    let list = ceo.ok("GET", &format!("{stock}/landed-costs/expenses"), None).await["expenses"].clone();
    let avail = |id: &str| list.as_array().unwrap().iter().find(|e| e["id"] == id).map(|e| num(&e["available"]));
    assert_eq!((avail(&freight), avail(&duty)), (Some(d("100")), Some(d("40"))), "recoverable VAT is never cost");
    let lc = format!("{stock}/landed-costs");
    let body = |expense: &str, method: &str| json!({ "expense_id": expense, "charge": "freight", "method": method, "movement_ids": [r_main, r_shop] });
    let mut preview = body(&freight, "weight");
    preview["preview"] = json!(true);
    let (status, p) = ceo.call("POST", &lc, Some(preview)).await;
    assert_eq!(
        (status, p["lines"][0]["amount"].as_str(), p["lines"][1]["amount"].as_str()),
        (StatusCode::OK, Some("50.00"), Some("50.00"))
    );
    assert!(ceo.ok("GET", &lc, None).await.as_array().unwrap().is_empty(), "a preview saves nothing");
    let by_value = ceo.ok("POST", &lc, Some(body(&freight, "value"))).await;
    assert_eq!(
        (
            by_value["number"].as_str(),
            by_value["date"].as_str(),
            by_value["lines"][0]["amount"].as_str(),
            by_value["lines"][1]["amount"].as_str()
        ),
        (Some("LC-00001"), Some("2026-11-02"), Some("33.33"), Some("66.67"))
    );
    let mut more = body(&freight, "quantity");
    more["amount"] = json!("1");
    let r = ceo.call("POST", &lc, Some(more)).await;
    assert_eq!(
        (r.0, r.1["fields"]["amount"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "fully allocated"
    );
    let mut duty_body = body(&duty, "quantity");
    duty_body["charge"] = json!("duty");
    let duty_lc = ceo.ok("POST", &lc, Some(duty_body)).await;

    // A sale at the shop costs the shop's average with its landed costs: (200 + 66.67 + 20) / 10.
    let inv = draft(&mut ceo, &base, &cust, "2026-11-08", &shop, (&tiles, "1", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let pl = ceo.ok("GET", &format!("{reports}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(line(&pl["lines"], "5000"), d("28.67"), "{pl}");
    assert_eq!(line(&pl["lines"], "7900"), Decimal::ZERO, "freight and duty moved into stock: {pl}");
    let val = books_agree(&mut ceo, "2026-11-30").await;
    let avg = |loc: &str| {
        val["rows"].as_array().unwrap().iter().find(|r| r["location_id"] == loc).map(|r| num(&r["average"]))
    };
    assert_eq!((avg(&main), avg(&shop)), (Some(d("15.3330")), Some(d("28.6670"))), "{val}");
    // A transfer carries the main location's cost to the shop and posts nothing.
    let tr = ceo
        .ok("POST", &format!("{stock}/transfers"), Some(json!({ "from_location_id": main, "to_location_id": shop, "lines": [{ "item_id": tiles, "quantity": "3" }] })))
        .await;
    let tr_url = format!("{stock}/transfers/{}", tr["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{tr_url}/send"), Some(json!({ "date": "2026-11-09" }))).await;
    ceo.ok("POST", &format!("{tr_url}/receive"), Some(json!({ "date": "2026-11-10" }))).await;
    let val = books_agree(&mut ceo, "2026-11-30").await;
    assert_eq!(val["total_value"], "411.33", "a transfer changes no value: {val}");
    // On the way: 3 of the 10 worth 153.33 took 46.00 along, 15.3333 each, not the company's 411.33 / 19.
    let val = books_agree(&mut ceo, "2026-11-09").await;
    let way = val["rows"].as_array().unwrap().iter().find(|r| r["location_id"].is_null()).unwrap();
    assert_eq!(["quantity", "average", "value"].map(|k| num(&way[k])), [d("3"), d("15.3333"), d("46")], "{val}");
    let (status, csv) = ceo.call("GET", &format!("{stock}/valuation?date=2026-11-09&format=csv"), None).await;
    let csv = csv.as_str().unwrap();
    let way = csv.lines().find(|l| l.contains("In transit"));
    assert!(status == StatusCode::OK && way.is_some_and(|l| l.contains("15.3333")), "{csv}");
    // Cancelling the duty takes it back out of stock and the sale's cost.
    ceo.ok("POST", &format!("{lc}/{}/cancel", duty_lc["id"].as_str().unwrap()), None).await;
    let pl = ceo.ok("GET", &format!("{reports}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!((line(&pl["lines"], "5000"), line(&pl["lines"], "7900")), (d("26.67"), d("40")), "{pl}");
    books_agree(&mut ceo, "2026-11-30").await;

    // --- Kits: sold as one line, issuing their components ----------------------------------------
    let tea = create(&mut ceo, item("Tea", json!({ "tracking": "batch" }))).await;
    let box_ = create(&mut ceo, item("Gift box", json!({}))).await;
    let card = create(&mut ceo, item("Card", json!({}))).await;
    receive(&mut ceo, &box_, &main, "2026-11-03", "10", "2").await;
    receive(&mut ceo, &card, &main, "2026-11-03", "10", "1").await;
    let kit = |components: Value| {
        json!({ "name": "Gift set", "item_type": "G", "unit_code": "H87", "price": "30", "hs_code": "482020",
                                          "track_stock": false, "components": components })
    };
    let r = ceo.call("POST", &format!("{base}/items"), Some(kit(json!([{ "item_id": tea, "quantity": "1" }])))).await;
    assert_eq!(
        (r.0, r.1["fields"]["components.0.item_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")),
        "no batches in a kit"
    );
    let gift =
        create(&mut ceo, kit(json!([{ "item_id": box_, "quantity": "1" }, { "item_id": card, "quantity": "2" }])))
            .await;
    let inv = draft(&mut ceo, &base, &cust, "2026-11-11", &main, (&gift, "2", json!([]))).await;
    let issued = ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    assert_eq!(issued["lines"][0]["components"][1]["quantity"], "2", "the kit is frozen on the invoice");
    let on_hand = async |ceo: &mut Browser, id: &str| {
        num(&ceo.ok("GET", &format!("{base}/items/{id}"), None).await["stock"]["on_hand"])
    };
    assert_eq!((on_hand(&mut ceo, &box_).await, on_hand(&mut ceo, &card).await), (d("8"), d("6")));
    let postings = ceo.ok("GET", &format!("{base}/ledger/postings?from=2026-11-11&to=2026-11-11"), None).await;
    let cogs: Decimal = postings
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["source_id"] == inv.as_str())
        .flat_map(|p| p["lines"].as_array().unwrap().clone())
        .filter(|l| l["account"] == "5000")
        .map(|l| num(&l["debit"]))
        .sum();
    assert_eq!(cogs, d("8"), "2 boxes at 2 and 4 cards at 1");
    let mut edit = ceo.ok("GET", &format!("{base}/items/{gift}"), None).await;
    edit["components"] = json!([{ "item_id": box_, "quantity": "3" }]);
    ceo.ok("PUT", &format!("{base}/items/{gift}"), Some(edit)).await;
    assert_eq!(on_hand(&mut ceo, &box_).await, d("8"), "a past sale keeps its kit");
    let mut c = ceo.ok("GET", &format!("{base}/items/{box_}"), None).await;
    c["tracking"] = json!("batch");
    let r = ceo.call("PUT", &format!("{base}/items/{box_}"), Some(c)).await;
    assert_eq!((r.0, r.1["fields"]["tracking"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("in_kit")));

    // --- Assembly: components at cost plus labour; disassembly; cancel ----------------------------
    let hamper = create(
        &mut ceo,
        item(
            "Hamper",
            json!({ "components": [{ "item_id": box_, "quantity": "1" }, { "item_id": card, "quantity": "1" }] }),
        ),
    )
    .await;
    let asm = format!("{stock}/assemblies");
    let made = ceo
        .ok(
            "POST",
            &asm,
            Some(
                json!({ "item_id": hamper, "quantity": "3", "date": "2026-11-12", "labour": "6", "location_id": main }),
            ),
        )
        .await;
    assert_eq!(
        (made["number"].as_str(), made["total_cost"].as_str(), made["unit_cost"].as_str()),
        (Some("AS-00001"), Some("15.00"), Some("5.00")),
        "3 boxes at 2 + 3 cards at 1 + 6 labour"
    );
    let h = ceo.ok("GET", &format!("{base}/items/{hamper}"), None).await;
    assert_eq!((h["stock"]["on_hand"].as_str(), h["stock"]["value"].as_str()), (Some("3"), Some("15.00")));
    let pl = ceo.ok("GET", &format!("{reports}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(line(&pl["lines"], "5180"), d("-6"), "labour absorbed into stock: {pl}");
    let apart = ceo
        .ok("POST", &asm, Some(json!({ "kind": "disassembly", "item_id": hamper, "quantity": "1", "date": "2026-11-13", "location_id": main })))
        .await;
    let values: Vec<&str> =
        apart["components"].as_array().unwrap().iter().map(|c| c["value"].as_str().unwrap()).collect();
    assert_eq!(values, vec!["3.33", "1.67"], "5 shared by what a box (2) and a card (1) are worth");
    ceo.ok("POST", &format!("{asm}/{}/cancel", apart["id"].as_str().unwrap()), None).await;
    assert_eq!(on_hand(&mut ceo, &hamper).await, d("3"));
    // A serial-numbered finished item: once it is sold, its assembly cannot be undone.
    let numbered = create(
        &mut ceo,
        item("Engraved hamper", json!({ "tracking": "serial", "components": [{ "item_id": box_, "quantity": "1" }] })),
    )
    .await;
    let one = json!({ "item_id": numbered, "quantity": "1", "date": "2026-11-14", "location_id": main });
    let r = ceo.call("POST", &asm, Some(one.clone())).await;
    assert_eq!((r.0, r.1["fields"]["lots"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let mut one = one;
    one["lots"] = json!([{ "lot": "H-1", "quantity": "1" }]);
    let made_one = ceo.ok("POST", &asm, Some(one)).await;
    let sold = draft(
        &mut ceo,
        &base,
        &cust,
        "2026-11-15",
        &main,
        (&numbered, "1", json!([{ "lot": "H-1", "quantity": "1" }])),
    )
    .await;
    ceo.ok("POST", &format!("{base}/invoices/{sold}/issue"), None).await;
    let r = ceo.call("POST", &format!("{asm}/{}/cancel", made_one["id"].as_str().unwrap()), None).await;
    assert_eq!((r.0, r.1["fields"]["lots.0.lot"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("not_in_stock")));
    books_agree(&mut ceo, "2026-11-30").await;

    // --- Closed periods: nothing dated in them changes --------------------------------------------
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    let locked = |r: (StatusCode, Value)| {
        assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{r:?}")
    };
    locked(
        ceo.call(
            "POST",
            &format!("{base}/items/{tiles}/movements"),
            Some(json!({ "kind": "receipt", "date": "2026-11-20", "quantity": "1", "unit_cost": "1" })),
        )
        .await,
    );
    let late =
        expense(&mut ceo, json!({ "date": "2026-12-01", "net_amount": "10", "vat_amount": "0", "treatment": "zero" }))
            .await;
    let mut dated = body(&late, "quantity");
    dated["date"] = json!("2026-11-20");
    locked(ceo.call("POST", &lc, Some(dated)).await);
    locked(ceo.call("POST", &format!("{lc}/{}/cancel", by_value["id"].as_str().unwrap()), None).await);
    locked(ceo.call("POST", &asm, Some(json!({ "item_id": hamper, "quantity": "1", "date": "2026-11-25" }))).await);
    locked(ceo.call("POST", &format!("{asm}/{}/cancel", made["id"].as_str().unwrap()), None).await);
    locked(ceo.call("PUT", &format!("{stock}/options"), Some(json!({ "location_costing_from": "2026-11-15" }))).await);
    locked(ceo.call("PUT", &format!("{stock}/options"), Some(json!({ "location_costing_from": null }))).await);
    ceo.ok(
        "PUT",
        &format!("{stock}/options"),
        Some(json!({ "location_costing_from": "2026-11-01", "expiry_warning_days": 20 })),
    )
    .await;
    let tr = ceo
        .ok("POST", &format!("{stock}/transfers"), Some(json!({ "from_location_id": main, "to_location_id": shop, "lines": [{ "item_id": tiles, "quantity": "1" }] })))
        .await;
    locked(
        ceo.call(
            "POST",
            &format!("{stock}/transfers/{}/send", tr["id"].as_str().unwrap()),
            Some(json!({ "date": "2026-11-20" })),
        )
        .await,
    );
    // After the lock everything still works, and the books still agree.
    let r = ceo
        .call(
            "POST",
            &lc,
            Some(json!({ "expense_id": late, "charge": "freight", "method": "quantity", "movement_ids": [r_shop] })),
        )
        .await;
    locked(r); // by default on the receipt's date, which is closed: the user dates it later
    let ok = ceo
        .ok("POST", &lc, Some(json!({ "expense_id": late, "charge": "freight", "method": "quantity", "movement_ids": [r_shop], "date": "2026-12-02" })))
        .await;
    assert_eq!(ok["lines"][0]["amount"], "10.00");
    books_agree(&mut ceo, "2026-12-31").await;
}

#[tokio::test]
async fn excise_goods_and_lots() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "excise").await;
    let stock = format!("{base}/stock");
    let settings = json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01",
                           "activities": ["importer"], "export_evidence": true });
    ceo.ok("PUT", &format!("{base}/excise/settings"), Some(settings)).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let energy = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Volt Energy", "sku": "VOLT", "item_type": "G", "unit_code": "H87", "price": "30", "hs_code": "220299",
                          "track_stock": true, "tracking": "batch", "excise": { "category": "energy", "retail_price": "10" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Imported with its batch: excise due (box 1), 10 × 5, as without batches.
    ceo.ok(
        "POST",
        &format!("{base}/items/{energy}/movements"),
        Some(json!({ "kind": "receipt", "date": "2026-11-03", "quantity": "10", "unit_cost": "4", "excise": "import", "location_id": main,
                     "lots": [{ "lot": "E1", "quantity": "10", "expiry": "2027-10-01" }] })),
    )
    .await;
    let f = ceo.ok("GET", &format!("{base}/filings/excise/2026-11-01"), None).await;
    let b1 = f["excise"]["boxes"].as_array().unwrap().iter().find(|x| x["box"] == "1").unwrap().clone();
    assert_eq!((num(&b1["value"]), num(&b1["tax"])), (d("100"), d("50")), "{b1}");
    // Excise goods are never kit components nor assembled: their production and use are excise events.
    let r = ceo
        .call(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Party pack", "item_type": "G", "price": "90", "track_stock": false,
                          "components": [{ "item_id": energy, "quantity": "6" }] })),
        )
        .await;
    assert_eq!(
        (r.0, r.1["fields"]["components.0.item_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    let r = ceo
        .call(
            "POST",
            &format!("{stock}/assemblies"),
            Some(json!({ "item_id": energy, "quantity": "1", "components": [] })),
        )
        .await;
    assert_eq!((r.0, r.1["fields"]["item_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    // A duty-paid sale takes the batch first expiry first out and changes no excise figure.
    let cust = customer(&mut ceo, &base).await;
    let inv = draft(&mut ceo, &base, &cust, "2026-11-10", &main, (&energy, "4", json!([]))).await;
    let sold = ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    assert_eq!(lots_of(&sold["lines"][0]["lots"]), vec![("E1".into(), String::new(), "4".into())]);
    let after = ceo.ok("GET", &format!("{base}/filings/excise/2026-11-01"), None).await;
    assert_eq!(after["excise"]["boxes"], f["excise"]["boxes"]);
    let faf = ceo.ok("GET", &format!("{base}/faf/excise/check?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(faf["stock"]["ok"], true, "{faf}");
}

/// IAS 2.10–11, 2.34: freight that arrives after most of the goods were sold belongs to every unit of the
/// receipt; the units sold carry their share into cost of sales, the one still held its own, and a later
/// receipt none. The purchase behind it keeps at least that cost.
#[tokio::test]
async fn landed_cost_after_sales_and_its_purchase() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "landed").await;
    let stock = format!("{base}/stock");
    let reports = format!("{base}/ledger/reports");
    let cust = customer(&mut ceo, &base).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let tiles = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Tiles", "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721", "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let receive = async |ceo: &mut Browser, date: &str, qty: &str| {
        let body = json!({ "kind": "receipt", "date": date, "quantity": qty, "unit_cost": "10", "location_id": main });
        ceo.ok("POST", &format!("{base}/items/{tiles}/movements"), Some(body)).await["movements"][0]["source_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let first = receive(&mut ceo, "2026-11-02", "10").await;
    let inv = draft(&mut ceo, &base, &cust, "2026-11-03", &main, (&tiles, "9", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    receive(&mut ceo, "2026-11-04", "100").await;
    let purchase = json!({ "date": "2026-11-05", "supplier_name": "Gulf Freight", "supplier_country": "AE", "description": "Freight",
                           "category": "other", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard",
                           "recoverable_percent": "100" });
    let freight =
        ceo.ok("POST", &format!("{base}/expenses"), Some(purchase.clone())).await["id"].as_str().unwrap().to_string();
    let lc = ceo
        .ok(
            "POST",
            &format!("{stock}/landed-costs"),
            Some(json!({ "expense_id": freight, "charge": "freight", "method": "quantity", "movement_ids": [first], "date": "2026-11-05" })),
        )
        .await;
    assert_eq!(lc["amount"], "100.00");
    // 1 of the 10 units is held: 10 joins the 101 units on hand, 90 is cost of the 9 sold.
    let val = ceo.ok("GET", &format!("{stock}/valuation?date=2026-11-30"), None).await;
    assert_eq!(num(&val["total_value"]), d("1020"), "{val}");
    let bs = ceo.ok("GET", &format!("{reports}/balance-sheet?as_of=2026-11-30"), None).await;
    assert_eq!(line(&bs["assets"], "1200"), num(&val["total_value"]), "1200 is the valuation");
    let pl = ceo.ok("GET", &format!("{reports}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!((line(&pl["lines"], "5000"), line(&pl["lines"], "7900")), (d("180"), Decimal::ZERO), "{pl}");

    // The purchase cannot drop below what the landed cost took, nor become a capital purchase or a credit note.
    let url = format!("{base}/expenses/{freight}");
    for change in [
        json!({ "net_amount": "60" }),
        json!({ "capitalize": true, "useful_life_months": 36 }),
        json!({ "credit_note": true }),
    ] {
        let mut edit = purchase.clone();
        edit.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        let r = ceo.call("PUT", &url, Some(edit)).await;
        assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("landed_cost")), "{change}: {r:?}");
    }
    let mut edit = purchase.clone();
    edit["notes"] = json!("Invoice 77");
    ceo.ok("PUT", &url, Some(edit)).await;
    // Nor be deleted: its freight would stay in stock, owed to nobody.
    let r = ceo.call("DELETE", &url, None).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("landed_cost")), "{r:?}");
    let worth = async |ceo: &mut Browser| {
        num(&ceo.ok("GET", &format!("{stock}/valuation?date=2026-11-30"), None).await["total_value"])
    };
    assert_eq!(worth(&mut ceo).await, d("1020"));
    ceo.ok("POST", &format!("{stock}/landed-costs/{}/cancel", lc["id"].as_str().unwrap()), None).await;
    let mut edit = purchase;
    edit["net_amount"] = json!("60");
    ceo.ok("PUT", &url, Some(edit)).await;
    assert_eq!(ceo.call("DELETE", &url, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(worth(&mut ceo).await, d("1010"), "101 units at 10");
}

/// A landed cost is split once, on its date (IAS 2.10–11, 2.34): units oversold and given back are the receipt's
/// again, a same-day sale and return changes nothing, a write-off before it is gone. 1200 stays the stock register,
/// and cancelling it puts the books back exactly as they were.
#[tokio::test]
async fn landed_cost_split_once_and_cancelled_exactly() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "landedonce").await;
    let stock = format!("{base}/stock");
    let reports = format!("{base}/ledger/reports");
    let cust = customer(&mut ceo, &base).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let tiles = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Tiles", "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721", "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mv = format!("{base}/items/{tiles}/movements");
    let body =
        json!({ "kind": "receipt", "date": "2026-11-02", "quantity": "10", "unit_cost": "10", "location_id": main });
    let first = ceo.ok("POST", &mv, Some(body)).await["movements"][0]["source_id"].as_str().unwrap().to_string();
    // 15 sold of 10, 10 returned, 1 written off; 4 sold and returned on one day: 4 of the receipt's units held.
    let sell = async |ceo: &mut Browser, date: &str, qty: &str| {
        let inv = draft(ceo, &base, &cust, date, &main, (&tiles, qty, json!([]))).await;
        ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
        inv
    };
    let inv = sell(&mut ceo, "2026-11-03", "15").await;
    returned(&mut ceo, &base, &inv, "2026-11-04", "10", json!([])).await;
    let out = json!({ "kind": "adjustment", "date": "2026-11-05", "quantity": "-1", "reason": "Broken", "location_id": main });
    ceo.ok("POST", &mv, Some(out)).await;
    let inv = sell(&mut ceo, "2026-11-06", "4").await;
    returned(&mut ceo, &base, &inv, "2026-11-06", "4", json!([])).await;
    let books = async |ceo: &mut Browser| {
        let bs = ceo.ok("GET", &format!("{reports}/balance-sheet?as_of=2026-11-30"), None).await;
        let val = ceo.ok("GET", &format!("{stock}/valuation?date=2026-11-30"), None).await;
        let pl = ceo.ok("GET", &format!("{reports}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
        assert_eq!(line(&bs["assets"], "1200"), num(&val["total_value"]), "1200 is the stock register: {bs} {val}");
        (num(&val["total_value"]), line(&pl["lines"], "5000"), line(&pl["lines"], "7900"))
    };
    let before = books(&mut ceo).await;
    assert_eq!(before.0, d("40"), "4 units at 10");
    let purchase = json!({ "date": "2026-11-07", "supplier_name": "Gulf Freight", "supplier_country": "AE", "description": "Freight",
                           "category": "other", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard",
                           "recoverable_percent": "100" });
    let freight = ceo.ok("POST", &format!("{base}/expenses"), Some(purchase)).await["id"].as_str().unwrap().to_string();
    let lc = ceo
        .ok(
            "POST",
            &format!("{stock}/landed-costs"),
            Some(json!({ "expense_id": freight, "charge": "freight", "method": "quantity", "movement_ids": [first], "date": "2026-11-07" })),
        )
        .await;
    let with = books(&mut ceo).await;
    assert_eq!(with, (d("80"), before.1 + d("60"), Decimal::ZERO), "40 joins the 4 units, 60 is cost of the 6 gone");
    ceo.ok("POST", &format!("{stock}/landed-costs/{}/cancel", lc["id"].as_str().unwrap()), None).await;
    assert_eq!(books(&mut ceo).await, (before.0, before.1, d("100")), "as before; the freight is the purchase's again");
}

/// The split on a landed cost's date follows the receipt's units: a backorder filled by the receipt and returned
/// before it brings back the receipt's own units (all its freight is stock); units returned together go back
/// oldest first, so the next sale takes the older receipt's (its freight is cost of sales).
#[tokio::test]
async fn landed_cost_backorders_and_returned_layers() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "landedback").await;
    let stock = format!("{base}/stock");
    let reports = format!("{base}/ledger/reports");
    let cust = customer(&mut ceo, &base).await;
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let item = async |ceo: &mut Browser, name: &str| {
        let body = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721", "track_stock": true });
        ceo.ok("POST", &format!("{base}/items"), Some(body)).await["id"].as_str().unwrap().to_string()
    };
    let receive = async |ceo: &mut Browser, item: &str, date: &str, qty: &str| {
        let body = json!({ "kind": "receipt", "date": date, "quantity": qty, "unit_cost": "10", "location_id": main });
        ceo.ok("POST", &format!("{base}/items/{item}/movements"), Some(body)).await["movements"][0]["source_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let sell = async |ceo: &mut Browser, item: &str, date: &str, qty: &str| {
        let inv = draft(ceo, &base, &cust, date, &main, (item, qty, json!([]))).await;
        ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
        inv
    };
    let books = async |ceo: &mut Browser| {
        let val = ceo.ok("GET", &format!("{stock}/valuation?date=2026-11-30"), None).await;
        let pl = ceo.ok("GET", &format!("{reports}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
        (num(&val["total_value"]), line(&pl["lines"], "5000"))
    };
    let landed = async |ceo: &mut Browser, receipt: &str, date: &str| {
        let purchase = json!({ "date": date, "supplier_name": "Gulf Freight", "supplier_country": "AE", "description": "Freight",
                               "category": "other", "currency": "AED", "net_amount": "100", "vat_amount": "5",
                               "treatment": "standard", "recoverable_percent": "100" });
        let freight =
            ceo.ok("POST", &format!("{base}/expenses"), Some(purchase)).await["id"].as_str().unwrap().to_string();
        let before = books(ceo).await;
        let body = json!({ "expense_id": freight, "charge": "freight", "method": "quantity", "movement_ids": [receipt], "date": date });
        ceo.ok("POST", &format!("{stock}/landed-costs"), Some(body)).await;
        let after = books(ceo).await;
        (after.0 - before.0, after.1 - before.1)
    };

    // 10 sold before any were there, then received, then all returned: the 10 on hand are the receipt's.
    let tiles = item(&mut ceo, "Tiles").await;
    let inv = sell(&mut ceo, &tiles, "2026-11-02", "10").await;
    let receipt = receive(&mut ceo, &tiles, "2026-11-03", "10").await;
    returned(&mut ceo, &base, &inv, "2026-11-04", "10", json!([])).await;
    assert_eq!(landed(&mut ceo, &receipt, "2026-11-05").await, (d("100"), Decimal::ZERO), "all of it is stock");

    // 20 received in two receipts, all 20 sold and returned, then 10 sold: those are the first receipt's.
    let bricks = item(&mut ceo, "Bricks").await;
    let older = receive(&mut ceo, &bricks, "2026-11-02", "10").await;
    receive(&mut ceo, &bricks, "2026-11-03", "10").await;
    let inv = sell(&mut ceo, &bricks, "2026-11-04", "20").await;
    returned(&mut ceo, &base, &inv, "2026-11-05", "20", json!([])).await;
    sell(&mut ceo, &bricks, "2026-11-06", "10").await;
    assert_eq!(landed(&mut ceo, &older, "2026-11-07").await, (Decimal::ZERO, d("100")), "all of it is cost of sales");
}

/// Batches, serials and bins checked across the lines of one document, on count approval, on bin moves and on
/// partial refunds at the till.
#[tokio::test]
async fn lots_across_lines_counts_moves_and_refunds() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "lotlines").await;
    let stock = format!("{base}/stock");
    let field = |r: &(StatusCode, Value), f: &str| (r.0, r.1["fields"][f].as_str().map(str::to_string));
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    ceo.ok("PUT", &format!("{stock}/locations/{main}"), Some(json!({ "name": "Warehouse", "bins": ["A-1", "B-1"] })))
        .await;
    let item = async |ceo: &mut Browser, name: &str, tracking: &str| {
        let body = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "100", "hs_code": "851712",
                           "track_stock": true, "tracking": tracking });
        ceo.ok("POST", &format!("{base}/items"), Some(body)).await["id"].as_str().unwrap().to_string()
    };
    let phone = item(&mut ceo, "Phone", "serial").await;
    let serial = |s: &str| json!([{ "lot": s, "quantity": "1" }]);

    // --- One serial on two lines of a purchase order receipt: once only ----------------------------
    let po = ceo
        .ok(
            "POST",
            &format!("{base}/purchase-orders"),
            Some(json!({ "supplier": { "name": "Gulf Phones", "country": "AE" }, "issue_date": "2026-11-01", "location_id": main,
                          "lines": [{ "item_id": phone, "description": "Phone", "quantity": "1", "unit_code": "H87", "unit_price": "60", "tax_category": "S" },
                                    { "item_id": phone, "description": "Phone", "quantity": "1", "unit_code": "H87", "unit_price": "60", "tax_category": "S" }] })),
        )
        .await;
    let po_url = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{po_url}/mark-sent"), None).await;
    let lines = |a: &str, b: &str| json!({ "date": "2026-11-02", "lines": [{ "line": 0, "quantity": "1", "lots": serial(a) }, { "line": 1, "quantity": "1", "lots": serial(b) }] });
    let r = ceo.call("POST", &format!("{po_url}/receive"), Some(lines("SN-1", "SN-1"))).await;
    assert_eq!(field(&r, "lines.1.lots.0.lot"), (StatusCode::UNPROCESSABLE_ENTITY, Some("duplicate".into())));
    ceo.ok("POST", &format!("{po_url}/receive"), Some(lines("SN-1", "SN-2"))).await;

    // --- A count elsewhere cannot add a serial held at the warehouse, nor tracked units without a serial --
    let shop = ceo.ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Shop" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let count = ceo
        .ok(
            "POST",
            &format!("{stock}/counts"),
            Some(json!({ "location_id": shop, "date": "2026-11-03", "item_ids": [phone] })),
        )
        .await;
    let count_url = format!("{stock}/counts/{}", count["id"].as_str().unwrap());
    let sheet =
        json!({ "lines": [{ "item_id": phone, "counted": "2" }, { "item_id": phone, "lot": "SN-1", "counted": "1" }] });
    ceo.ok("PUT", &count_url, Some(sheet)).await;
    ceo.ok("POST", &format!("{count_url}/submit"), None).await;
    let r = ceo.call("POST", &format!("{count_url}/approve"), None).await;
    assert_eq!(field(&r, "lines.0.lots"), (StatusCode::UNPROCESSABLE_ENTITY, Some("required".into())), "{r:?}");
    assert_eq!(field(&r, "lines.1.lots.0.lot"), (StatusCode::UNPROCESSABLE_ENTITY, Some("duplicate".into())));
    let trace = ceo.ok("GET", &format!("{stock}/lots/trace?item_id={phone}&lot=SN-1"), None).await;
    assert_eq!(trace["on_hand"], "1", "nothing was approved");

    // --- Bins: lots never add up to more than the units; a move takes the units no bin names too ------
    let bolt = item(&mut ceo, "Bolt", "none").await;
    let bmv = format!("{base}/items/{bolt}/movements");
    let receipt = json!({ "kind": "receipt", "date": "2026-11-02", "quantity": "5", "unit_cost": "1", "location_id": main,
                          "lots": [{ "bin": "A-1", "quantity": "3" }] });
    ceo.ok("POST", &bmv, Some(receipt)).await;
    let kit = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Bolt pack", "item_type": "G", "unit_code": "H87", "price": "9", "hs_code": "731815",
                          "track_stock": true, "components": [{ "item_id": bolt, "quantity": "1" }] })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = ceo
        .call(
            "POST",
            &format!("{stock}/assemblies"),
            Some(json!({ "item_id": kit, "quantity": "1", "date": "2026-11-03", "location_id": main,
                          "lots": [{ "bin": "A-1", "quantity": "100" }] })),
        )
        .await;
    assert_eq!(field(&r, "lots"), (StatusCode::UNPROCESSABLE_ENTITY, Some("mismatch".into())));
    let moved = json!({ "kind": "move", "date": "2026-11-04", "quantity": "5", "location_id": main, "to_bin": "B-1" });
    ceo.ok("POST", &bmv, Some(moved)).await;
    let places = ceo.ok("GET", &format!("{base}/items/{bolt}"), None).await["stock"]["lots"].clone();
    assert_eq!(lots_of(&places), vec![(String::new(), "B-1".into(), "5".into())], "{places}");

    // --- Two partial refunds of a sale of two serials: each brings back the next one -------------------
    let pos = format!("{base}/pos");
    ceo.ok("POST", &format!("{pos}/sessions"), Some(json!({ "float": "0", "register": "Till 1" }))).await;
    let sale = ceo
        .ok(
            "POST",
            &format!("{pos}/sales"),
            Some(json!({ "lines": [{ "item_id": phone, "quantity": "2", "lots": [{ "lot": "SN-1", "quantity": "1" }, { "lot": "SN-2", "quantity": "1" }] }],
                          "payments": [{ "method": "cash", "amount": "210" }] })),
        )
        .await;
    let sale_id = sale["document"]["id"].as_str().unwrap().to_string();
    let refund = json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "cash" });
    let mut back = Vec::new();
    for _ in 0..2 {
        let r = ceo.ok("POST", &format!("{pos}/sales/{sale_id}/refund"), Some(refund.clone())).await;
        back.push(r["document"]["lines"][0]["lots"][0]["lot"].as_str().unwrap().to_string());
    }
    assert_eq!(back, vec!["SN-1", "SN-2"]);
    let r = ceo
        .call(
            "POST",
            &format!("{pos}/sales/{sale_id}/refund"),
            Some(json!({ "lines": [{ "line": 0, "quantity": "1", "lots": serial("SN-1") }], "method": "cash" })),
        )
        .await;
    assert_eq!(r.0, StatusCode::UNPROCESSABLE_ENTITY, "both are back: {r:?}");
}

/// Goods billed weeks before they arrive: the bill can still be chosen for the receipt after 200 later purchases, and
/// linked, its cost moves into stock and nothing is owed twice (IAS 2.10, 2.34).
#[tokio::test]
async fn an_old_bill_can_still_be_linked_to_a_receipt() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "old-bill").await;
    let buy = async |ceo: &mut Browser, date: &str, category: &str, net: &str| {
        let e = json!({ "date": date, "supplier_name": "Atlas", "supplier_country": "AE", "description": "Purchase",
                        "category": category, "currency": "AED", "net_amount": net, "vat_amount": "0", "treatment": "zero" });
        ceo.ok("POST", &format!("{base}/expenses"), Some(e)).await["id"].as_str().unwrap().to_string()
    };
    let goods = buy(&mut ceo, "2026-10-01", "cost_of_sales", "30000").await;
    for _ in 0..200 {
        buy(&mut ceo, "2026-10-02", "other", "1").await;
    }
    let available = async |ceo: &mut Browser| {
        let list = ceo.ok("GET", &format!("{base}/stock/landed-costs/expenses"), None).await["expenses"].clone();
        let list = list.as_array().unwrap().clone();
        assert_eq!(list.len(), 201, "every purchase with a cost");
        num(&list.iter().find(|e| e["id"] == goods.as_str()).expect("the oldest one too")["available"])
    };
    assert_eq!(available(&mut ceo).await, d("30000"));
    let item = json!({ "name": "Tiles", "item_type": "G", "unit_code": "H87", "price": "20", "currency": "AED",
                       "tax_category": "S", "hs_code": "690721", "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let receipt =
        json!({ "kind": "receipt", "date": "2026-10-15", "quantity": "3000", "unit_cost": "10", "expense_id": goods });
    ceo.ok("POST", &format!("{base}/items/{item}/movements"), Some(receipt)).await;
    assert_eq!(available(&mut ceo).await, d("0"));
    let bs = ceo.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of=2026-10-31"), None).await;
    assert_eq!((line(&bs["assets"], "1200"), line(&bs["liabilities"], "2000")), (d("30000"), d("0")), "{bs}");
}

/// IAS 2.33: each period is assessed anew. A sale dated back between a write-down and its reversal cuts what that
/// reversal restores, and a later write-down is still accepted.
#[tokio::test]
async fn a_backdated_sale_does_not_block_later_write_downs() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "nrv").await;
    let item = json!({ "name": "Coats", "item_type": "G", "unit_code": "H87", "price": "100", "hs_code": "300490",
                       "track_stock": true });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(item)).await["id"].as_str().unwrap().to_string();
    let moves = format!("{base}/items/{item}/movements");
    let opening = json!({ "kind": "opening", "date": "2026-03-01", "quantity": "10", "unit_cost": "50" });
    ceo.ok("POST", &moves, Some(opening)).await;
    let value = |date: &str, amount: &str| json!({ "kind": "value", "date": date, "quantity": "0", "value": amount, "reason": "NRV" });
    ceo.ok("POST", &moves, Some(value("2026-03-31", "-120"))).await;
    ceo.ok("POST", &moves, Some(value("2026-04-15", "120"))).await;
    let main = ceo.ok("GET", &format!("{base}/stock/locations"), None).await["default_location_id"].clone();
    let cust = customer(&mut ceo, &base).await;
    let sale =
        draft(&mut ceo, &base, &cust, "2026-04-10", main.as_str().unwrap(), (item.as_str(), "5", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    // 5 left of the 10 carried at 380: 190, and 60 of the loss restored: 250. Then 30 off.
    let after = ceo.ok("POST", &moves, Some(value("2026-06-30", "-30"))).await;
    assert_eq!(num(&after["stock"]["value"]), d("220"), "{after}");
    let (status, err) = ceo.call("POST", &moves, Some(value("2026-07-31", "31"))).await;
    assert_eq!(
        (status, err["fields"]["value"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("exceeds_writedown")),
        "the entry itself is still checked"
    );
}

/// 1200 Inventory and 5000 Cost of sales from 1 to `day` November 2026; 1200 is the stock valuation.
async fn stock_and_cost(ceo: &mut Browser, base: &str, day: &str) -> (Decimal, Decimal) {
    let reports = format!("{base}/ledger/reports");
    let bs = ceo.ok("GET", &format!("{reports}/balance-sheet?as_of={day}"), None).await;
    let pl = ceo.ok("GET", &format!("{reports}/profit-and-loss?from=2026-11-01&to={day}"), None).await;
    let val = ceo.ok("GET", &format!("{base}/stock/valuation?date={day}"), None).await;
    assert_eq!(line(&bs["assets"], "1200"), num(&val["total_value"]), "1200 is the valuation on {day}: {val}");
    (line(&bs["assets"], "1200"), line(&pl["lines"], "5000"))
}

async fn main_location(ceo: &mut Browser, base: &str) -> String {
    let list = ceo.ok("GET", &format!("{base}/stock/locations"), None).await;
    list["locations"][0]["id"].as_str().unwrap().to_string()
}

async fn stock_item(ceo: &mut Browser, base: &str, name: &str) -> String {
    let body = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "690721", "track_stock": true });
    ceo.ok("POST", &format!("{base}/items"), Some(body)).await["id"].as_str().unwrap().to_string()
}

/// 100 boards received at 10 are made into 100 desks before their bill (12 each) and 150 of freight arrive: the desks
/// carry both (IAS 2.10, 2.12), those in stock and those sold, and desks that come back bring their cost along.
#[tokio::test]
async fn finished_goods_carry_the_later_cost_of_their_components() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "desks").await;
    let stock = format!("{base}/stock");
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let (board, desk) = (stock_item(&mut ceo, &base, "Board").await, stock_item(&mut ceo, &base, "Desk").await);
    let order = json!({ "supplier": { "name": "Gulf Timber LLC", "trn": "100222333444003" }, "issue_date": "2026-11-01",
        "currency": "AED", "lines": [{ "item_id": board, "description": "Board", "quantity": "100", "unit_code": "H87",
        "unit_price": "10", "tax_category": "S" }] });
    let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
    let arrived = json!({ "date": "2026-11-05", "receive_all": true });
    let arrived = ceo.ok("POST", &format!("{po}/receive"), Some(arrived)).await;
    let receipt = arrived["receipts"][0]["movements"][0].clone();
    let made = json!({ "item_id": desk, "quantity": "100", "date": "2026-11-06", "location_id": main,
                       "components": [{ "item_id": board, "quantity": "100" }] });
    ceo.ok("POST", &format!("{stock}/assemblies"), Some(made)).await;
    let sold = draft(&mut ceo, &base, &cust, "2026-11-07", &main, (&desk, "50", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{sold}/issue"), None).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("500"), d("500")));
    let bill = json!({ "date": "2026-11-10", "document_number": "GT-1",
                       "lines": [{ "line": 0, "quantity": "100", "unit_price": "12" }] });
    ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("600"), d("600")), "half of the 200 each");
    let freight = json!({ "date": "2026-11-12", "supplier_name": "Gulf Freight", "supplier_country": "AE", "description": "Freight",
                          "category": "other", "currency": "AED", "net_amount": "150", "vat_amount": "7.50",
                          "treatment": "standard", "recoverable_percent": "100" });
    let freight = ceo.ok("POST", &format!("{base}/expenses"), Some(freight)).await;
    let landed = json!({ "expense_id": freight["id"], "charge": "freight", "method": "quantity", "movement_ids": [receipt],
                         "date": "2026-11-12" });
    ceo.ok("POST", &format!("{stock}/landed-costs"), Some(landed)).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("675"), d("675")), "and of the 150");
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-09").await, (d("500"), d("500")), "not before their day");
    // One item read alone is valued with what its components brought.
    let alone = ceo.ok("GET", &format!("{base}/items/{desk}"), None).await;
    assert_eq!(num(&alone["stock"]["value"]), d("675"), "{alone}");
    returned(&mut ceo, &base, &sold, "2026-11-20", "20", json!([])).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("945"), d("405")), "20 of the 50 at 13.50");
    returned(&mut ceo, &base, &sold, "2026-11-21", "30", json!([])).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("1350"), d("0")));
    // Days closed when the company was upgraded to these rules keep their figures: the desks at the 10 they were made at,
    // the 200 and 150 in cost of sales, and the 50 back at the average of 10.
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    sqlx::query("UPDATE companies SET ledger_rules2_from = $2::text::date WHERE id = $1::text::uuid")
        .bind(base.rsplit('/').next().unwrap())
        .bind("2026-12-01")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("1000"), d("350")));
}

/// 100 units billed at 10, half of them sold, then the supplier credits 200 of the price: 400 stay in stock and 400 are the
/// cost of sales (IAS 2.11, 2.34). The form offers the credit note with the receipts of its bill; it takes no positive amount,
/// covers no receipt, and stays while the goods hold it. Cancelled, the books are as before.
#[tokio::test]
async fn a_price_the_supplier_credits_comes_off_the_goods() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "rebate").await;
    let stock = format!("{base}/stock");
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let tiles = stock_item(&mut ceo, &base, "Tiles").await;
    let supplier = json!({ "name": "Gulf Timber LLC", "trn": "100222333444003" });
    let order = json!({ "supplier": supplier, "issue_date": "2026-11-01", "currency": "AED", "lines": [{ "item_id": tiles,
        "description": "Tiles", "quantity": "100", "unit_code": "H87", "unit_price": "10", "tax_category": "S" }] });
    let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
    let arrived = json!({ "date": "2026-11-05", "receive_all": true });
    let arrived = ceo.ok("POST", &format!("{po}/receive"), Some(arrived)).await;
    let receipt = arrived["receipts"][0]["movements"][0].clone();
    let bill = json!({ "date": "2026-11-05", "document_number": "GT-1" });
    ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await;
    let sold = draft(&mut ceo, &base, &cust, "2026-11-07", &main, (&tiles, "50", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{sold}/issue"), None).await;
    let note = |number: &str, original: &str| {
        json!({ "date": "2026-11-20", "due_date": "2026-12-20", "supplier_name": "Gulf Timber LLC", "supplier_trn": "100222333444003",
            "supplier_country": "AE", "credit_note": true, "document_number": number, "original_document": original,
            "description": "Volume rebate", "category": "cost_of_sales", "currency": "AED", "net_amount": "200", "vat_amount": "10",
            "treatment": "standard" })
    };
    let credit = ceo.ok("POST", &format!("{base}/expenses"), Some(note("CN-1", "GT-1"))).await;
    ceo.ok("POST", &format!("{base}/expenses"), Some(note("CN-2", "unknown"))).await;
    let before = (d("500"), d("100"));
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, before, "500 sold less both credits");
    let offered = ceo.ok("GET", &format!("{stock}/landed-costs/expenses"), None).await;
    let offered: Vec<&Value> =
        offered["expenses"].as_array().unwrap().iter().filter(|e| e["credit_note"] == true).collect();
    assert_eq!(offered.len(), 1, "{offered:?}");
    assert_eq!((&offered[0]["id"], num(&offered[0]["available"])), (&credit["id"], d("-200")));
    assert_eq!(offered[0]["movement_ids"], json!([receipt]));

    let landed = |amount: Option<&str>| {
        json!({ "expense_id": credit["id"], "charge": "other", "method": "value", "movement_ids": [receipt], "date": "2026-11-20",
                "amount": amount })
    };
    for amount in ["200", "-200.01", "0"] {
        let r = ceo.call("POST", &format!("{stock}/landed-costs"), Some(landed(Some(amount)))).await;
        let refused = (r.0, r.1["fields"]["amount"].as_str());
        assert_eq!(refused, (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")), "{amount}: {r:?}");
    }
    let wrong = json!({ "kind": "receipt", "date": "2026-11-21", "quantity": "1", "unit_cost": "10", "expense_id": credit["id"] });
    let r = ceo.call("POST", &format!("{base}/items/{tiles}/movements"), Some(wrong)).await;
    assert_eq!(
        (r.0, r.1["fields"]["expense_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "{r:?}"
    );
    let lc = ceo.ok("POST", &format!("{stock}/landed-costs"), Some(landed(None))).await;
    assert_eq!((num(&lc["amount"]), num(&lc["available"])), (d("-200"), Decimal::ZERO), "{lc}");
    // 500 - 100 in stock; 500 - 100, with the other credit note of 200 still on cost of sales.
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("400"), d("200")));
    let aged = ceo.ok("GET", &format!("{base}/ledger/reports/aged-payables?as_of=2026-11-30"), None).await;
    assert_eq!(num(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{aged}");
    let r = ceo.call("DELETE", &format!("{base}/expenses/{}", credit["id"].as_str().unwrap()), None).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("landed_cost")), "{r:?}");
    ceo.ok("POST", &format!("{stock}/landed-costs/{}/cancel", lc["id"].as_str().unwrap()), None).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, before);
}

/// 100 units billed at 10, all held, and a price credit of 200 applied to the unpaid bill: on the cash basis nothing is an
/// expense, 800 of goods are owed for (their VAT comes with the payments). Half of the 840 left paid, then the rest: the cost
/// of sales stays at nothing and 2000 goes down to it.
#[tokio::test]
async fn a_price_credit_on_an_unpaid_bill_is_no_cash_expense() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "cashrebate").await;
    let main = main_location(&mut ceo, &base).await;
    let tiles = stock_item(&mut ceo, &base, "Tiles").await;
    let expenses = format!("{base}/expenses");
    let purchase = |date: &str, number: &str, net: &str, vat: &str| {
        json!({ "date": date, "due_date": "2027-12-20", "supplier_name": "Gulf Timber LLC", "supplier_trn": "100222333444003",
            "supplier_country": "AE", "document_number": number, "description": "Tiles", "category": "cost_of_sales",
            "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard" })
    };
    let bill = ceo.ok("POST", &expenses, Some(purchase("2026-11-05", "GT-7", "1000", "50"))).await["id"].clone();
    let receipt = json!({ "kind": "receipt", "date": "2026-11-05", "quantity": "100", "unit_cost": "10", "expense_id": bill,
        "location_id": main });
    ceo.ok("POST", &format!("{base}/items/{tiles}/movements"), Some(receipt)).await;
    let mut note = purchase("2026-11-20", "CN-7", "200", "10");
    (note["credit_note"], note["original_document"]) = (json!(true), json!("GT-7"));
    let note = ceo.ok("POST", &expenses, Some(note)).await["id"].clone();
    let offered = ceo.ok("GET", &format!("{base}/stock/landed-costs/expenses"), None).await;
    let offered = offered["expenses"].as_array().unwrap().iter().find(|e| e["id"] == note).unwrap().clone();
    let landed = json!({ "expense_id": note, "charge": "other", "method": "value", "movement_ids": offered["movement_ids"],
        "date": "2026-11-20" });
    ceo.ok("POST", &format!("{base}/stock/landed-costs"), Some(landed)).await;
    let bill = format!("{expenses}/{}", bill.as_str().unwrap());
    ceo.ok("POST", &format!("{bill}/apply-credit"), Some(json!({ "credit_note_id": note }))).await;
    let today = fiscenvo::invoices::today().to_string();
    // 1200, 5000, 1300, 2000 and 1010.
    let books = async |b: &mut Browser, basis: &str| {
        let tb = format!("{base}/ledger/reports/trial-balance?as_of={today}&basis={basis}");
        let tb = b.ok("GET", &tb, None).await;
        assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
        let rows = tb["rows"].as_array().unwrap();
        ["1200", "5000", "1300", "2000", "1010"].map(|code| {
            let row = rows.iter().find(|r| r["code"] == code);
            row.map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
        })
    };
    assert_eq!(books(&mut ceo, "accrual").await, aed(["800", "0", "40", "-840", "0"]));
    assert_eq!(books(&mut ceo, "cash").await, aed(["800", "0", "0", "-800", "0"]));
    for right in [["800", "0", "20", "-400", "-420"], ["800", "0", "40", "0", "-840"]] {
        let paid = json!({ "date": today, "amount": "420", "allow_duplicate": true });
        ceo.ok("POST", &format!("{bill}/payments"), Some(paid)).await;
        assert_eq!(books(&mut ceo, "cash").await, aed(right));
    }
    assert_eq!(books(&mut ceo, "accrual").await, aed(["800", "0", "40", "0", "-840"]));
}

/// A supplier numbers its bills anew each year: two bills INV-1 with goods of their own. Its credit note for INV-1 names both,
/// so the form proposes the receipts of neither; the ones chosen take all of it.
#[tokio::test]
async fn a_credit_for_a_number_of_two_bills_proposes_no_receipts() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "twonumbers").await;
    let expenses = format!("{base}/expenses");
    let purchase = |date: &str, number: &str, net: &str, vat: &str| {
        json!({ "date": date, "due_date": "2027-12-20", "supplier_name": "Gulf Timber LLC", "supplier_trn": "100222333444003",
            "supplier_country": "AE", "document_number": number, "description": "Goods", "category": "cost_of_sales",
            "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard", "allow_duplicate": true })
    };
    let mut items = Vec::new();
    for (day, name) in [("2026-11-05", "Tiles"), ("2026-11-15", "Boards")] {
        let item = stock_item(&mut ceo, &base, name).await;
        let bill = ceo.ok("POST", &expenses, Some(purchase(day, "INV-1", "1000", "50"))).await["id"].clone();
        let receipt =
            json!({ "kind": "receipt", "date": day, "quantity": "100", "unit_cost": "10", "expense_id": bill });
        ceo.ok("POST", &format!("{base}/items/{item}/movements"), Some(receipt)).await;
        items.push(item);
    }
    let mut note = purchase("2026-11-20", "CN-1", "200", "10");
    (note["credit_note"], note["original_document"]) = (json!(true), json!("INV-1"));
    let note = ceo.ok("POST", &expenses, Some(note)).await["id"].clone();
    let offered = ceo.ok("GET", &format!("{base}/stock/landed-costs/expenses"), None).await;
    let offered = offered["expenses"].as_array().unwrap().iter().find(|e| e["id"] == note).unwrap().clone();
    assert_eq!((&offered["credit_note"], &offered["movement_ids"]), (&json!(true), &json!([])));
    let receipts = ceo.ok("GET", &format!("{base}/stock/receipts?q=Boards"), None).await;
    let landed = json!({ "expense_id": note, "charge": "other", "method": "value", "date": "2026-11-20",
        "movement_ids": [receipts["receipts"][0]["movement_id"]] });
    ceo.ok("POST", &format!("{base}/stock/landed-costs"), Some(landed)).await;
    for (item, value) in items.iter().zip(["1000", "800"]) {
        let shown = ceo.ok("GET", &format!("{base}/items/{item}"), None).await;
        assert_eq!(num(&shown["stock"]["value"]), d(value), "{shown}");
    }
}

/// Goods of an order left stock with their delivery note: credited, they come back at what they cost that day.
#[tokio::test]
async fn delivered_goods_come_back_at_the_cost_of_their_delivery() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "dncost").await;
    let cust = customer(&mut ceo, &base).await;
    let tiles = stock_item(&mut ceo, &base, "Tiles").await;
    let moves = format!("{base}/items/{tiles}/movements");
    let receipt = |date: &str, qty: &str, cost: &str| json!({ "kind": "receipt", "date": date, "quantity": qty, "unit_cost": cost });
    ceo.ok("POST", &moves, Some(receipt("2026-11-01", "10", "10"))).await;
    let order = json!({ "customer_id": cust, "issue_date": "2026-11-02", "currency": "AED", "payment_means": "30",
        "transaction_flags": "00000000", "lines": [{ "item_id": tiles, "description": "Tiles", "item_type": "G", "hs_code": "690721",
        "quantity": "10", "unit_code": "H87", "unit_price": "50", "tax_category": "S" }] });
    let order = ceo.ok("POST", &format!("{base}/sales-orders"), Some(order)).await;
    let order = format!("{base}/sales-orders/{}", order["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{order}/status"), Some(json!({ "status": "confirmed" }))).await;
    let deliver =
        |date: &str, qty: &str| json!({ "date": date, "deliver": true, "lines": [{ "line": 0, "quantity": qty }] });
    ceo.ok("POST", &format!("{order}/deliver"), Some(deliver("2026-11-03", "6"))).await;
    let invoice = ceo.ok("POST", &format!("{order}/invoice"), Some(json!({}))).await["invoice_id"].clone();
    let invoice = invoice.as_str().unwrap();
    let url = format!("{base}/invoices/{invoice}");
    let mut dated = ceo.ok("GET", &url, None).await;
    (dated["issue_date"], dated["due_date"]) = (json!("2026-11-03"), json!("2026-12-03"));
    ceo.ok("PUT", &url, Some(dated)).await;
    ceo.ok("POST", &format!("{url}/issue"), None).await;
    // 4 left at 10 and 4 more at 20: the next 4 leave at 15.
    ceo.ok("POST", &moves, Some(receipt("2026-11-04", "4", "20"))).await;
    ceo.ok("POST", &format!("{order}/deliver"), Some(deliver("2026-11-05", "4"))).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("60"), d("120")));
    returned(&mut ceo, &base, invoice, "2026-11-10", "6", json!([])).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("120"), d("60")), "6 at 10, not at 15");
}

/// A transfer decides which units a landed cost finds in stock, also with one average for the company: none is sent,
/// received or cancelled on a day the books are closed for.
#[tokio::test]
async fn a_transfer_never_changes_closed_books() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "trlock").await;
    let stock = format!("{base}/stock");
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let shop = ceo.ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Shop" }))).await["id"].clone();
    let tiles = stock_item(&mut ceo, &base, "Tiles").await;
    let mut receipts = Vec::new();
    for date in ["2026-11-01", "2026-11-03"] {
        let body = json!({ "kind": "receipt", "date": date, "quantity": "10", "unit_cost": "10", "location_id": main });
        let item = ceo.ok("POST", &format!("{base}/items/{tiles}/movements"), Some(body)).await;
        receipts.push(item["movements"][0]["source_id"].clone());
    }
    let sold = draft(&mut ceo, &base, &cust, "2026-11-04", &main, (&tiles, "10", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{sold}/issue"), None).await;
    let freight = json!({ "date": "2026-11-05", "supplier_name": "Gulf Freight", "supplier_country": "AE", "description": "Freight",
                          "category": "other", "currency": "AED", "net_amount": "100", "vat_amount": "5", "treatment": "standard",
                          "recoverable_percent": "100" });
    let freight = ceo.ok("POST", &format!("{base}/expenses"), Some(freight)).await;
    let landed = json!({ "expense_id": freight["id"], "charge": "freight", "method": "quantity", "movement_ids": [receipts[0]],
                         "date": "2026-11-05" });
    ceo.ok("POST", &format!("{stock}/landed-costs"), Some(landed)).await;
    let mut transfers = Vec::new();
    for quantity in ["1", "10"] {
        let body = json!({ "from_location_id": main, "to_location_id": shop, "lines": [{ "item_id": tiles, "quantity": quantity }] });
        let t = ceo.ok("POST", &format!("{stock}/transfers"), Some(body)).await;
        transfers.push(format!("{stock}/transfers/{}", t["id"].as_str().unwrap()));
    }
    let (sent, new) = (&transfers[0], &transfers[1]);
    ceo.ok("POST", &format!("{sent}/send"), Some(json!({ "date": "2026-11-29" }))).await;
    // The first receipt's 10 are sold with all its freight.
    let closed = (d("100"), d("200"));
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, closed);
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    for (url, body) in [
        (format!("{new}/send"), json!({ "date": "2026-11-02" })),
        (format!("{sent}/receive"), json!({ "date": "2026-11-30" })),
        (format!("{sent}/cancel"), json!({})),
    ] {
        let r = ceo.call("POST", &url, Some(body)).await;
        assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")), "{url}: {r:?}");
    }
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, closed);
    ceo.ok("POST", &format!("{sent}/receive"), Some(json!({ "date": "2026-12-01" }))).await;
    ceo.ok("POST", &format!("{new}/send"), Some(json!({ "date": "2026-12-01" }))).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, closed);
}

/// A purchase of freight allocated to one receipt.
async fn freight(ceo: &mut Browser, base: &str, date: &str, amount: &str, receipt: &Value) {
    let bill = json!({ "date": date, "supplier_name": "Gulf Freight", "supplier_country": "AE", "description": "Freight",
                       "category": "other", "currency": "AED", "net_amount": amount, "vat_amount": "0", "treatment": "zero",
                       "recoverable_percent": "100" });
    let bill = ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let landed = json!({ "expense_id": bill["id"], "charge": "freight", "method": "quantity", "movement_ids": [receipt],
                         "date": date });
    ceo.ok("POST", &format!("{base}/stock/landed-costs"), Some(landed)).await;
}

/// Two serials sold together, one returned: the freight that comes later for its receipt is stock.
#[tokio::test]
async fn freight_follows_the_serial_that_came_back() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "serialback").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let body = json!({ "name": "Scanner", "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "847190",
                       "track_stock": true, "tracking": "serial" });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(body)).await["id"].as_str().unwrap().to_string();
    let serial = |s: &str| json!({ "lot": s, "quantity": "1" });
    let mut first = Value::Null;
    for (date, s) in [("2026-11-01", "X"), ("2026-11-02", "Y")] {
        let body = json!({ "kind": "receipt", "date": date, "quantity": "1", "unit_cost": "100", "location_id": main,
                           "lots": [serial(s)] });
        let moves = ceo.ok("POST", &format!("{base}/items/{item}/movements"), Some(body)).await;
        if s == "X" {
            first = moves["movements"][0]["source_id"].clone();
        }
    }
    let both = (item.as_str(), "2", json!([serial("X"), serial("Y")]));
    let sold = draft(&mut ceo, &base, &cust, "2026-11-03", &main, both).await;
    ceo.ok("POST", &format!("{base}/invoices/{sold}/issue"), None).await;
    returned(&mut ceo, &base, &sold, "2026-11-04", "1", json!([serial("X")])).await;
    freight(&mut ceo, &base, "2026-11-05", "40", &first).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("140"), d("100")));
}

/// One scanner of a model sold on each of two invoices, the first of them corrected on paper: what comes back on a credit note
/// of the copy is the one sold there, not the other customer's.
#[tokio::test]
async fn a_serial_comes_back_on_the_invoice_that_sold_it() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "serialown").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let body = json!({ "name": "Scanner", "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "847190",
                       "track_stock": true, "tracking": "serial" });
    let item = ceo.ok("POST", &format!("{base}/items"), Some(body)).await["id"].as_str().unwrap().to_string();
    let serial = |s: &str| json!([{ "lot": s, "quantity": "1" }]);
    let invoices = format!("{base}/invoices");
    let mut sold = Vec::new();
    for s in ["S1", "S2"] {
        let receipt = json!({ "kind": "receipt", "date": from_today(-20), "quantity": "1", "unit_cost": "100", "location_id": main,
                              "lots": serial(s) });
        ceo.ok("POST", &format!("{base}/items/{item}/movements"), Some(receipt)).await;
        let sale = draft(&mut ceo, &base, &cust, &from_today(-10), &main, (&item, "1", serial(s))).await;
        ceo.ok("POST", &format!("{invoices}/{sale}/issue"), None).await;
        sold.push(sale);
    }
    let copy = ceo.ok("POST", &format!("{invoices}/{}/reissue", sold[0]), Some(json!({}))).await["draft"].clone();
    let copy = copy["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{invoices}/{copy}/issue"), None).await;
    let mut note = ceo.ok("POST", &format!("{invoices}/{copy}/credit-note"), None).await;
    let path = format!("{invoices}/{}", note["id"].as_str().unwrap());
    note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    note["lines"][0]["lots"] = serial("S2");
    let note = ceo.ok("PUT", &path, Some(note)).await;
    let (status, err) = ceo.call("POST", &format!("{path}/issue"), None).await;
    let found = (status, err["fields"]["lines.0.lots.0.lot"].as_str());
    assert_eq!(found, (StatusCode::UNPROCESSABLE_ENTITY, Some("not_sold")), "{err}");
    let mut own = note;
    own["lines"][0]["lots"] = serial("S1");
    ceo.ok("PUT", &path, Some(own)).await;
    ceo.ok("POST", &format!("{path}/issue"), None).await;
    returned(&mut ceo, &base, &sold[1], &from_today(0), "1", serial("S2")).await;
    let item = ceo.ok("GET", &format!("{base}/items/{item}"), None).await;
    assert_eq!(num(&item["stock"]["on_hand"]), d("2"));
}

/// 1.01 of freight for two units: 0.51 and 0.50, whoever holds them, and a credit note of the next month changes nothing.
#[tokio::test]
async fn an_odd_fils_is_shared_once() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "oddfils").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let tiles = stock_item(&mut ceo, &base, "Tiles").await;
    let two =
        json!({ "kind": "receipt", "date": "2026-11-01", "quantity": "2", "unit_cost": "10", "location_id": main });
    let receipt =
        ceo.ok("POST", &format!("{base}/items/{tiles}/movements"), Some(two)).await["movements"][0]["source_id"]
            .clone();
    let mut sales = Vec::new();
    for _ in 0..2 {
        let sold = draft(&mut ceo, &base, &cust, "2026-11-02", &main, (&tiles, "1", json!([]))).await;
        ceo.ok("POST", &format!("{base}/invoices/{sold}/issue"), None).await;
        sales.push(sold);
    }
    freight(&mut ceo, &base, "2026-11-03", "1.01", &receipt).await;
    returned(&mut ceo, &base, &sales[1], "2026-11-10", "1", json!([])).await;
    let closed = (d("10.50"), d("10.51"));
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, closed);
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-11-30" }))).await;
    returned(&mut ceo, &base, &sales[0], "2026-12-01", "1", json!([])).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, closed);
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-12-31").await, (d("21.01"), d("0")));

    // Two boards at 10, one of them in a desk: the bill at 10.505 and the freight of 1.01 are all in stock.
    let (mut ceo, base) = company(&app, "oddboards").await;
    let main = main_location(&mut ceo, &base).await;
    let (board, desk) = (stock_item(&mut ceo, &base, "Board").await, stock_item(&mut ceo, &base, "Desk").await);
    let order = json!({ "supplier": { "name": "Gulf Timber LLC", "trn": "100222333444003" }, "issue_date": "2026-11-01",
        "currency": "AED", "lines": [{ "item_id": board, "description": "Board", "quantity": "2", "unit_code": "H87",
        "unit_price": "10", "tax_category": "S" }] });
    let po = ceo.ok("POST", &format!("{base}/purchase-orders"), Some(order)).await;
    let po = format!("{base}/purchase-orders/{}", po["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{po}/mark-sent"), None).await;
    let arrived = json!({ "date": "2026-11-05", "receive_all": true });
    let arrived = ceo.ok("POST", &format!("{po}/receive"), Some(arrived)).await;
    let receipt = arrived["receipts"][0]["movements"][0].clone();
    let made = json!({ "item_id": desk, "quantity": "1", "date": "2026-11-06", "location_id": main,
                       "components": [{ "item_id": board, "quantity": "1" }] });
    ceo.ok("POST", &format!("{base}/stock/assemblies"), Some(made)).await;
    let bill = json!({ "date": "2026-11-10", "document_number": "GT-1",
                       "lines": [{ "line": 0, "quantity": "2", "unit_price": "10.505" }] });
    ceo.ok("POST", &format!("{po}/bill"), Some(bill)).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("21.01"), d("0")));
    freight(&mut ceo, &base, "2026-11-12", "1.01", &receipt).await;
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("22.02"), d("0")));
}

/// A company that moved in: its opening journal has the 45,000 of stock on 1200. Knives entered as opening stock that is in the
/// journal post nothing; boards entered without saying so count twice, which the valuation shows beside the books, until their
/// entry is corrected. Only opening stock can be in the journal.
#[tokio::test]
async fn stock_of_the_opening_journal_counts_once() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "movedstock").await;
    let (knife, board) = (stock_item(&mut ceo, &base, "Knife").await, stock_item(&mut ceo, &base, "Board").await);
    let journal = json!({ "date": "2026-09-30", "memo": "Opening balances",
                          "lines": [{ "account": "1200", "debit": "45000.00" }, { "account": "3100", "credit": "45000.00" }] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal)).await;
    let opening = |quantity: &str, cost: &str, in_journal: bool| json!({ "kind": "opening", "date": "2026-09-30", "quantity": quantity, "unit_cost": cost, "in_journal": in_journal });
    let entries = |item: &str| format!("{base}/items/{item}/movements");
    ceo.ok("POST", &entries(&knife), Some(opening("500", "60", true))).await;
    let made = ceo.ok("POST", &entries(&board), Some(opening("750", "20", false))).await;
    let report = ceo.ok("GET", &format!("{base}/stock/valuation?date=2026-12-31"), None).await;
    assert_eq!((num(&report["ledger"]), num(&report["total_value"])), (d("60000"), d("45000")), "{report}");
    let fix = json!({ "reason": "The journal has it", "replacement": opening("750", "20", true) });
    let entry = format!("{}/{}", entries(&board), entry_of(&made, "opening"));
    let fixed = ceo.ok("DELETE", &entry, Some(fix)).await;
    assert_eq!(fixed["entries"][entry_of(&fixed, "opening")]["in_journal"], true);
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["45000", "0", "-45000", "0", "0"]));
    let lost =
        json!({ "kind": "adjustment", "date": "2026-10-05", "quantity": "-1", "reason": "Broken", "in_journal": true });
    ceo.ok("POST", &entries(&knife), Some(lost)).await;
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["44940", "0", "-45000", "0", "60"]));
}

/// One credit note for a service and for kits another invoice sold: the kits' boards come back, whichever invoice it names
/// first, and no more of them than were sold.
#[tokio::test]
async fn kits_come_back_from_any_invoice_of_the_note() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "kitnotes").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let board = stock_item(&mut ceo, &base, "Board").await;
    let moves =
        json!({ "kind": "receipt", "date": "2026-11-01", "quantity": "10", "unit_cost": "40", "location_id": main });
    ceo.ok("POST", &format!("{base}/items/{board}/movements"), Some(moves)).await;
    let kit = json!({ "name": "Shelf kit", "item_type": "G", "unit_code": "H87", "price": "100", "hs_code": "940320",
                      "components": [{ "item_id": board, "quantity": "2" }] });
    let kit = ceo.ok("POST", &format!("{base}/items"), Some(kit)).await["id"].as_str().unwrap().to_string();
    let service = json!({ "description": "Fitting", "item_type": "S", "quantity": "2", "unit_code": "C62", "unit_price": "50",
                          "tax_category": "S" });
    let kits = json!({ "description": "Shelf kit", "item_type": "G", "hs_code": "940320", "quantity": "2", "unit_code": "H87",
                       "unit_price": "100", "tax_category": "S", "item_id": kit });
    let mut sold = Vec::new();
    for line in [&service, &kits] {
        let body = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2026-11-02", "currency": "AED",
                           "payment_means": "30", "transaction_flags": "00000000", "location_id": main, "lines": [line] });
        let id = ceo.ok("POST", &format!("{base}/invoices"), Some(body)).await["id"].as_str().unwrap().to_string();
        ceo.ok("POST", &format!("{base}/invoices/{id}/issue"), None).await;
        sold.push(id);
    }
    assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d("240"), d("160")), "two kits of two boards");
    let mut one = [service.clone(), kits.clone()];
    one.iter_mut().for_each(|l| l["quantity"] = json!("1"));
    for (first, second, left) in [(0, 1, ("320", "80")), (1, 0, ("400", "0"))] {
        let cn = ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", sold[first]), None).await;
        let url = format!("{base}/invoices/{}", cn["id"].as_str().unwrap());
        let mut note = cn.clone();
        note["issue_date"] = json!("2026-11-10");
        note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
        note["credit_note"]["references"] = json!([{ "invoice_id": sold[second] }]);
        note["lines"] = json!(one);
        ceo.ok("PUT", &url, Some(note)).await;
        ceo.ok("POST", &format!("{url}/issue"), None).await;
        assert_eq!(stock_and_cost(&mut ceo, &base, "2026-11-30").await, (d(left.0), d(left.1)), "{first} first");
    }
}

/// 1200 Inventory, 2000 Payables, 3100 Retained earnings, 5000 Cost of sales and 5100 Stock adjustments at the end of
/// 2026 (debits positive); 1200 is the stock valuation.
async fn stock_books(ceo: &mut Browser, base: &str) -> [Decimal; 5] {
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"], "{tb}");
    let rows = tb["rows"].as_array().unwrap();
    let balance = |code: &str| {
        let row = rows.iter().find(|r| r["code"] == code);
        row.map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
    };
    let val = ceo.ok("GET", &format!("{base}/stock/valuation?date=2026-12-31"), None).await;
    assert_eq!(balance("1200"), num(&val["total_value"]), "{val}");
    ["1200", "2000", "3100", "5000", "5100"].map(balance)
}

fn aed(amounts: [&str; 5]) -> [Decimal; 5] {
    amounts.map(d)
}

/// The latest movement of a kind on an item as it was answered.
fn entry_of(item: &Value, kind: &str) -> String {
    let list = item["movements"].as_array().unwrap();
    list.iter().find(|m| m["kind"] == kind).unwrap()["source_id"].as_str().unwrap().to_string()
}

/// Opening stock of 100 lamps typed at 400 instead of 40, found after 10 were sold: taken back and entered again, the books
/// are those of a company that was right at once (10 x 40 sold, 90 x 40 left). A write-down and an adjustment the same.
/// The item keeps who took back what and why.
#[tokio::test]
async fn a_wrong_stock_entry_is_taken_back() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "takeback").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let lamp = stock_item(&mut ceo, &base, "Lamp").await;
    let item = format!("{base}/items/{lamp}");
    let moves = format!("{item}/movements");
    let opening = |cost: &str| json!({ "kind": "opening", "date": "2026-12-01", "quantity": "100", "unit_cost": cost });
    let wrong = entry_of(&ceo.ok("POST", &moves, Some(opening("400"))).await, "opening");
    let sale = draft(&mut ceo, &base, &cust, "2026-12-05", &main, (&lamp, "10", json!([]))).await;
    let number = ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await["number"].clone();
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["36000", "0", "-40000", "4000", "0"]));

    let why = json!({ "reason": "40, not 400" });
    let r = ceo.call("DELETE", &format!("{moves}/{wrong}"), Some(json!({ "reason": " " }))).await;
    assert_eq!((r.0, r.1["fields"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let after = ceo.ok("DELETE", &format!("{moves}/{wrong}"), Some(why.clone())).await;
    assert_eq!(num(&after["stock"]["on_hand"]), d("-10"), "sold and not there for the moment");
    let kept = &after["taken_back"][0];
    assert_eq!(
        (num(&kept["quantity"]), num(&kept["value"]), &kept["taken_back"]["by"], &kept["taken_back"]["reason"]),
        (d("100"), d("40000"), &json!("Aisha"), &why["reason"])
    );
    let r = ceo.call("DELETE", &format!("{moves}/{wrong}"), Some(why.clone())).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("already_taken_back")));
    let right = entry_of(&ceo.ok("POST", &moves, Some(opening("40"))).await, "opening");
    let books = aed(["3600", "0", "-4000", "400", "0"]);
    assert_eq!(stock_books(&mut ceo, &base).await, books);
    assert_eq!(num(&ceo.ok("GET", &item, None).await["stock"]["average"]), d("40"));

    // A write-down of 90 was worked out on that stock: it goes first.
    let down = json!({ "kind": "value", "date": "2026-12-10", "quantity": "0", "value": "-90", "reason": "NRV" });
    let down = entry_of(&ceo.ok("POST", &moves, Some(down)).await, "value");
    let r = ceo.call("DELETE", &format!("{moves}/{right}"), Some(why.clone())).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("stock_written_down")));
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["3510", "0", "-4000", "400", "90"]));
    ceo.ok("DELETE", &format!("{moves}/{down}"), Some(why.clone())).await;
    assert_eq!(stock_books(&mut ceo, &base).await, books);

    // 5 broken instead of 3, put right in one step: 87 x 40 left, 3 x 40 lost.
    let broken = |n: &str| json!({ "kind": "adjustment", "date": "2026-12-12", "quantity": n, "reason": "Broken" });
    let five = entry_of(&ceo.ok("POST", &moves, Some(broken("-5"))).await, "adjustment");
    let fix = json!({ "reason": "Counted again", "replacement": broken("-3") });
    let after = ceo.ok("DELETE", &format!("{moves}/{five}"), Some(fix)).await;
    assert_eq!((num(&after["stock"]["on_hand"]), after["taken_back"].as_array().unwrap().len()), (d("87"), 3));
    let books = aed(["3480", "0", "-4000", "400", "120"]);
    assert_eq!(stock_books(&mut ceo, &base).await, books);

    // What the invoice sold is changed on the invoice.
    let r = ceo.call("DELETE", &format!("{moves}/{sale}"), Some(why.clone())).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("stock_document")));
    assert!(r.1["message"].as_str().unwrap().ends_with(number.as_str().unwrap()), "{}", r.1);

    // With corrections by adjusting entries only, the books keep the entry and its reversal, on its day.
    ceo.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "adjusting_entries_only": true }))).await;
    let receipt = json!({ "kind": "receipt", "date": "2026-12-15", "quantity": "10", "unit_cost": "60" });
    let receipt = entry_of(&ceo.ok("POST", &moves, Some(receipt)).await, "receipt");
    ceo.ok("DELETE", &format!("{moves}/{receipt}"), Some(why)).await;
    assert_eq!(stock_books(&mut ceo, &base).await, books);
    let posted = ceo.ok("GET", &format!("{base}/ledger/postings?from=2026-12-15&to=2026-12-15"), None).await;
    let mine = posted.as_array().unwrap().iter().filter(|p| p["source_id"] == receipt.as_str());
    let memos: Vec<&str> = mine.map(|p| p["memo"].as_str().unwrap()).collect();
    assert_eq!(memos.len(), 2, "{posted}");
    assert!(memos.iter().any(|m| m.starts_with("Reversal: ")), "{memos:?}");
}

/// A serial number sold keeps the entry it came in with; its cost is put right in one step, with the same numbers. One still
/// in stock goes and can come in again. A landed cost on a receipt is cancelled first.
#[tokio::test]
async fn a_stock_entry_other_documents_need_stays() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "takelots").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let phone = json!({ "name": "Phone", "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "851713",
                        "track_stock": true, "tracking": "serial" });
    let phone = ceo.ok("POST", &format!("{base}/items"), Some(phone)).await["id"].as_str().unwrap().to_string();
    let moves = format!("{base}/items/{phone}/movements");
    let receipt = |day: &str, cost: &str, serials: &[&str]| {
        let lots: Vec<Value> = serials.iter().map(|s| json!({ "lot": s, "quantity": "1" })).collect();
        json!({ "kind": "receipt", "date": day, "quantity": serials.len().to_string(), "unit_cost": cost, "lots": lots })
    };
    let two = entry_of(&ceo.ok("POST", &moves, Some(receipt("2026-12-01", "100", &["S1", "S2"]))).await, "receipt");
    let sale =
        draft(&mut ceo, &base, &cust, "2026-12-05", &main, (&phone, "1", json!([{ "lot": "S1", "quantity": "1" }])));
    let sale = sale.await;
    ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    let refused = async |ceo: &mut Browser, body: Value, code: &str| {
        let r = ceo.call("DELETE", &format!("{moves}/{two}"), Some(body)).await;
        assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some(code)), "{r:?}");
    };
    refused(&mut ceo, json!({ "reason": "Wrong cost" }), "stock_lot_used").await;
    let other = receipt("2026-12-01", "90", &["S2", "S3"]);
    refused(&mut ceo, json!({ "reason": "Wrong cost", "replacement": other }), "stock_lot_used").await;
    let fix = json!({ "reason": "Wrong cost", "replacement": receipt("2026-12-01", "90", &["S1", "S2"]) });
    ceo.ok("DELETE", &format!("{moves}/{two}"), Some(fix)).await;
    // One phone at 90 sold, one held, two owed.
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["90", "-180", "0", "90", "0"]));
    let third = entry_of(&ceo.ok("POST", &moves, Some(receipt("2026-12-07", "95", &["S3"]))).await, "receipt");
    ceo.ok("DELETE", &format!("{moves}/{third}"), Some(json!({ "reason": "Never came" }))).await;
    let third = entry_of(&ceo.ok("POST", &moves, Some(receipt("2026-12-08", "95", &["S3"]))).await, "receipt");

    let freight = json!({ "date": "2026-12-09", "supplier_name": "Gulf Freight", "supplier_country": "AE", "description": "Freight",
                          "category": "other", "currency": "AED", "net_amount": "5", "vat_amount": "0", "treatment": "zero" });
    let freight = ceo.ok("POST", &format!("{base}/expenses"), Some(freight)).await;
    let landed = json!({ "expense_id": freight["id"], "charge": "freight", "method": "quantity", "movement_ids": [third], "date": "2026-12-09" });
    let landed = ceo.ok("POST", &format!("{base}/stock/landed-costs"), Some(landed)).await;
    let r = ceo.call("DELETE", &format!("{moves}/{third}"), Some(json!({ "reason": "Never came" }))).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("stock_landed")));
    assert!(r.1["message"].as_str().unwrap().ends_with(landed["number"].as_str().unwrap()), "{}", r.1);
}

/// 10 lamps received and billed at 60 instead of 50, 4 of them sold. The bill corrected: 6 x 50 left, 4 x 50 sold. Deleted,
/// the goods are owed at the receipt's 60 again; the right bill of 450 is linked to them: 6 x 45 and 4 x 45. Reversed with a
/// copy at 400, the copy pays them: 6 x 40 and 4 x 40.
#[tokio::test]
async fn a_receipt_follows_its_bill_and_is_billed_again() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "rebill").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let lamp = stock_item(&mut ceo, &base, "Lamp").await;
    let moves = format!("{base}/items/{lamp}/movements");
    let expenses = format!("{base}/expenses");
    let bill = |net: &str| {
        json!({ "date": "2026-12-01", "supplier_name": "Lamps LLC", "supplier_country": "AE", "description": "Lamps",
                "category": "cost_of_sales", "currency": "AED", "net_amount": net, "vat_amount": "0", "treatment": "zero" })
    };
    let first = ceo.ok("POST", &expenses, Some(bill("600"))).await["id"].as_str().unwrap().to_string();
    let receipt =
        json!({ "kind": "receipt", "date": "2026-12-01", "quantity": "10", "unit_cost": "60", "expense_id": first });
    let receipt = entry_of(&ceo.ok("POST", &moves, Some(receipt)).await, "receipt");
    let sale = draft(&mut ceo, &base, &cust, "2026-12-03", &main, (&lamp, "4", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{sale}/issue"), None).await;
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["360", "0", "0", "240", "0"]));

    ceo.ok("PUT", &format!("{expenses}/{first}"), Some(bill("500"))).await;
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["300", "0", "0", "200", "0"]));
    let link = format!("{moves}/{receipt}/bill");
    let r = ceo.call("POST", &link, Some(json!({ "expense_id": first }))).await;
    assert_eq!((r.0, r.1["error"].as_str()), (StatusCode::CONFLICT, Some("receipt_billed")));

    assert_eq!(ceo.call("DELETE", &format!("{expenses}/{first}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["360", "-600", "0", "240", "0"]));
    let second = ceo.ok("POST", &expenses, Some(bill("450"))).await["id"].as_str().unwrap().to_string();
    let item = ceo.ok("POST", &link, Some(json!({ "expense_id": second }))).await;
    assert_eq!(item["entries"][&receipt]["bill"], second.as_str());
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["270", "0", "0", "180", "0"]));

    ceo.ok("POST", &format!("{expenses}/{second}/reverse"), Some(json!({ "replacement": bill("400") }))).await;
    assert_eq!(stock_books(&mut ceo, &base).await, aed(["240", "0", "0", "160", "0"]));
}

/// 1200 Inventory and 5000 Cost of sales of today, the first as the stock valuation says.
async fn books_now(ceo: &mut Browser, base: &str) -> (Decimal, Decimal) {
    let today = from_today(0);
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={today}"), None).await;
    let balance = |code: &str| {
        let row = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code);
        row.map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
    };
    let val = ceo.ok("GET", &format!("{base}/stock/valuation?date={today}"), None).await;
    assert_eq!(balance("1200"), num(&val["total_value"]), "{val}");
    (balance("1200"), balance("5000"))
}

/// Three at 100; one sold; two more at 250: (200 + 500) / 4 = 175 each; one more sold. Left 3 x 175 = 525, sold 100 + 175.
/// The first sale credited and re-issued with the same goods changes none of it: one unit left once, on its day, at 100.
/// Returned with a credit note of the copy it comes back at that 100. The second sale re-issued for two units instead of one
/// is no correction on paper: its unit comes back and two leave.
#[tokio::test]
async fn a_re_issued_invoice_leaves_the_goods_where_they_are() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "onpaper").await;
    let cust = customer(&mut ceo, &base).await;
    let main = main_location(&mut ceo, &base).await;
    let lamp = stock_item(&mut ceo, &base, "Lamp").await;
    let moves = format!("{base}/items/{lamp}/movements");
    let entry = |kind: &str, day: i64, quantity: &str, cost: &str| json!({ "kind": kind, "date": from_today(day), "quantity": quantity, "unit_cost": cost });
    ceo.ok("POST", &moves, Some(entry("opening", -20, "3", "100"))).await;
    let first = draft(&mut ceo, &base, &cust, &from_today(-15), &main, (&lamp, "1", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{first}/issue"), None).await;
    ceo.ok("POST", &moves, Some(entry("receipt", -10, "2", "250"))).await;
    let second = draft(&mut ceo, &base, &cust, &from_today(-5), &main, (&lamp, "1", json!([]))).await;
    ceo.ok("POST", &format!("{base}/invoices/{second}/issue"), None).await;
    let before = (d("525"), d("275"));
    assert_eq!(books_now(&mut ceo, &base).await, before);

    let out = ceo.ok("POST", &format!("{base}/invoices/{first}/reissue"), Some(json!({}))).await;
    let mut copy = out["draft"].clone();
    copy["purchase_order"] = json!("PO-7");
    let url = format!("{base}/invoices/{}", copy["id"].as_str().unwrap());
    ceo.ok("PUT", &url, Some(copy)).await;
    let issued = ceo.ok("POST", &format!("{url}/issue"), None).await;
    let note = format!("{base}/invoices/{}", out["credit_note"]["id"].as_str().unwrap());
    let note = ceo.ok("GET", &note, None).await;
    for doc in [&issued, &note] {
        assert_eq!((&doc["moves_goods"], &doc["dispatched_by"]), (&json!(false), &json!(first)), "{doc}");
    }
    assert_eq!(books_now(&mut ceo, &base).await, before);

    let copy = issued["id"].as_str().unwrap().to_string();
    let kept = json!({ "reason_code": "DL8.61.1.C" });
    let (status, err) = ceo.call("POST", &format!("{base}/invoices/{copy}/reissue"), Some(kept)).await;
    assert_eq!((status, &err["fields"]["reason_code"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid")), "{err}");
    returned(&mut ceo, &base, &copy, &from_today(0), "1", json!([])).await;
    assert_eq!(books_now(&mut ceo, &base).await, (d("625"), d("175")));

    let out = ceo.ok("POST", &format!("{base}/invoices/{second}/reissue"), Some(json!({}))).await;
    let mut copy = out["draft"].clone();
    copy["lines"][0]["quantity"] = json!("2");
    let url = format!("{base}/invoices/{}", copy["id"].as_str().unwrap());
    ceo.ok("PUT", &url, Some(copy)).await;
    let issued = ceo.ok("POST", &format!("{url}/issue"), None).await;
    assert_eq!((&issued["moves_goods"], &issued["dispatched_by"]), (&json!(true), &Value::Null));
    let item = ceo.ok("GET", &format!("{base}/items/{lamp}"), None).await;
    assert_eq!(num(&item["stock"]["on_hand"]), d("3"), "4, one back and two out");
}

/// Ten lamps at 50 received on paper and counted: eight are there, worth 400, and 100 is lost. The receipt then stays at ten,
/// also in a replacement; its price can still be put right: 8 x 60 = 480. What was entered after the count was approved, though
/// dated before it, was not counted and goes.
#[tokio::test]
async fn a_count_keeps_the_quantities_it_counted() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "counted").await;
    let main = main_location(&mut ceo, &base).await;
    let lamp = stock_item(&mut ceo, &base, "Lamp").await;
    let moves = format!("{base}/items/{lamp}/movements");
    let receipt = |day: i64, quantity: &str, cost: &str| json!({ "kind": "receipt", "date": from_today(day), "quantity": quantity, "unit_cost": cost });
    let ten = entry_of(&ceo.ok("POST", &moves, Some(receipt(-10, "10", "50"))).await, "receipt");
    let counts = format!("{base}/stock/counts");
    let new = json!({ "location_id": main, "date": from_today(-5), "item_ids": [lamp] });
    let count = ceo.ok("POST", &counts, Some(new)).await;
    let path = format!("{counts}/{}", count["id"].as_str().unwrap());
    ceo.ok("PUT", &path, Some(json!({ "lines": [{ "item_id": lamp, "counted": "8" }] }))).await;
    for step in ["submit", "approve"] {
        ceo.ok("POST", &format!("{path}/{step}"), None).await;
    }
    assert_eq!(books_now(&mut ceo, &base).await.0, d("400"));
    for body in [
        json!({ "reason": "Only eight came" }),
        json!({ "reason": "Only eight came", "replacement": receipt(-10, "8", "50") }),
    ] {
        let (status, err) = ceo.call("DELETE", &format!("{moves}/{ten}"), Some(body)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("stock_counted")), "{err}");
        assert!(err["message"].as_str().unwrap().ends_with(count["number"].as_str().unwrap()), "{err}");
    }
    let dearer = json!({ "reason": "The price was 60", "replacement": receipt(-10, "10", "60") });
    let item = ceo.ok("DELETE", &format!("{moves}/{ten}"), Some(dearer)).await;
    assert_eq!(books_now(&mut ceo, &base).await.0, d("480"));
    // Its replacement holds the counted units as well.
    let ten = entry_of(&item, "receipt");
    let (status, err) = ceo.call("DELETE", &format!("{moves}/{ten}"), Some(json!({ "reason": "Never came" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("stock_counted")), "{err}");
    let late = entry_of(&ceo.ok("POST", &moves, Some(receipt(-6, "3", "60"))).await, "receipt");
    assert_eq!(books_now(&mut ceo, &base).await.0, d("660"));
    ceo.ok("DELETE", &format!("{moves}/{late}"), Some(json!({ "reason": "Entered twice" }))).await;
    assert_eq!(books_now(&mut ceo, &base).await.0, d("480"));
}

/// One of ten lamps on a bill of 1,000 came in at 100, beside 100 of office services on another account. The services
/// corrected to 150: the lamp stays at 100, 900 of lamps are not in stock yet. Ten chairs on a bill of 100, corrected to 120,
/// cost 120, also once the receipt is corrected to another warehouse; only eight of them came: 8 x 12 = 96, and 24 is cost.
#[tokio::test]
async fn a_corrected_receipt_keeps_what_its_bill_charges() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "keepbill").await;
    let expenses = format!("{base}/expenses");
    let bill = |lines: Value| {
        json!({ "date": from_today(-10), "supplier_name": "Lamps LLC", "supplier_country": "AE", "description": "Goods",
                "currency": "AED", "treatment": "zero", "lines": lines })
    };
    let line = |what: &str, category: &str, net: &str| json!({ "description": what, "category": category, "net_amount": net, "vat_amount": "0", "treatment": "zero" });
    let receipt = |quantity: &str, cost: &str, bill: &str| json!({ "kind": "receipt", "date": from_today(-9), "quantity": quantity, "unit_cost": cost, "expense_id": bill });
    let lamp = stock_item(&mut ceo, &base, "Lamp").await;
    let two =
        |services: &str| bill(json!([line("Lamps", "cost_of_sales", "1000"), line("Cleaning", "office", services)]));
    let first = ceo.ok("POST", &expenses, Some(two("100"))).await["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/items/{lamp}/movements"), Some(receipt("1", "100", &first))).await;
    ceo.ok("PUT", &format!("{expenses}/{first}"), Some(two("150"))).await;
    assert_eq!(books_now(&mut ceo, &base).await, (d("100"), d("900")));

    let chair = stock_item(&mut ceo, &base, "Chair").await;
    let moves = format!("{base}/items/{chair}/movements");
    let chairs = |net: &str| bill(json!([line("Chairs", "cost_of_sales", net)]));
    let second = ceo.ok("POST", &expenses, Some(chairs("100"))).await["id"].as_str().unwrap().to_string();
    let ten = entry_of(&ceo.ok("POST", &moves, Some(receipt("10", "10", &second))).await, "receipt");
    ceo.ok("PUT", &format!("{expenses}/{second}"), Some(chairs("120"))).await;
    assert_eq!(books_now(&mut ceo, &base).await, (d("220"), d("900")));
    let shop = ceo.ok("POST", &format!("{base}/stock/locations"), Some(json!({ "name": "Shop" }))).await["id"].clone();
    let mut there = receipt("10", "10", &second);
    there["location_id"] = shop.clone();
    let fix = json!({ "reason": "They are in the shop", "replacement": there });
    let item = ceo.ok("DELETE", &format!("{moves}/{ten}"), Some(fix)).await;
    assert_eq!(books_now(&mut ceo, &base).await, (d("220"), d("900")));
    let mut eight = receipt("8", "10", &second);
    eight["location_id"] = shop;
    let fix = json!({ "reason": "Two never came", "replacement": eight });
    ceo.ok("DELETE", &format!("{moves}/{}", entry_of(&item, "receipt")), Some(fix)).await;
    assert_eq!(books_now(&mut ceo, &base).await, (d("196"), d("924")));
}

/// A shortage of one lamp at 50 of this January cannot be moved into last December, whose Corporate Tax return is approved:
/// nothing changes, and the entry stays where it was.
#[tokio::test]
async fn a_replaced_entry_stays_out_of_an_approved_corporate_tax_return() {
    let Some(app) = setup().await else { return };
    let (mut ceo, base) = company(&app, "ctentry").await;
    let year = fiscenvo::invoices::today().year();
    let (december, january) = (format!("{}-12-31", year - 1), format!("{year}-01-01"));
    let lamp = stock_item(&mut ceo, &base, "Lamp").await;
    let moves = format!("{base}/items/{lamp}/movements");
    let opening =
        json!({ "kind": "opening", "date": format!("{}-12-01", year - 1), "quantity": "10", "unit_cost": "50" });
    ceo.ok("POST", &moves, Some(opening)).await;
    let short = |day: &str| json!({ "kind": "adjustment", "date": day, "quantity": "-1", "reason": "Broken" });
    let one = entry_of(&ceo.ok("POST", &moves, Some(short(&january))).await, "adjustment");
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    let approved = "INSERT INTO filings (company_id, kind, period_start, period_end, due_date, status, data) \
                    VALUES ($1::uuid, 'ct', make_date($2, 1, 1), make_date($2, 12, 31), make_date($2 + 1, 9, 30), 'approved', '\\x')";
    let cid = base.rsplit('/').next().unwrap();
    sqlx::query(approved).bind(cid).bind(year - 1).execute(&db).await.unwrap();
    let fix = json!({ "reason": "Broken in December", "replacement": short(&december) });
    let (status, err) = ceo.call("DELETE", &format!("{moves}/{one}"), Some(fix)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("ct_return_approved")), "{err}");
    let item = ceo.ok("GET", &format!("{base}/items/{lamp}"), None).await;
    assert_eq!((entry_of(&item, "adjustment"), item["movements"].as_array().unwrap().len()), (one.clone(), 2));
    let mut dropped = short(&january);
    dropped["reason"] = json!("Dropped");
    let fix = json!({ "reason": "It was dropped", "replacement": dropped });
    ceo.ok("DELETE", &format!("{moves}/{one}"), Some(fix)).await;
    sqlx::query("DELETE FROM filings WHERE company_id = $1::uuid").bind(cid).execute(&db).await.unwrap();
    assert_eq!(books_now(&mut ceo, &base).await.0, d("450"));
}
