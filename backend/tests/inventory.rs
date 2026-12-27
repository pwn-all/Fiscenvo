//! Inventory across locations end to end: location balances, a transfer through transit, a sale from
//! the member's default location, a stock count approved into the ledger, reorder suggestions turned
//! into a purchase order and received at its location, and the valuation as at a date.
//! `DATABASE_URL_TEST=postgres://… cargo test --test inventory` (skipped when unset).

mod common;

use axum::http::StatusCode;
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

#[tokio::test]
async fn locations_transfers_counts_reorder_and_valuation() {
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
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let stock = format!("{base}/stock");
    let me = ceo.ok("GET", "/api/me", None).await["user"]["id"].as_str().unwrap().to_string();

    let paper = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper A4", "sku": "PA4", "item_type": "G", "unit_code": "H87", "price": "25", "hs_code": "480256",
                          "cost": "10", "track_stock": true,
                          "supplier": { "name": "Gulf Paper", "email": "orders@gulfpaper.ae", "country": "ae" } })),
        )
        .await;
    assert_eq!(paper["supplier"]["country"], "AE");
    let paper_id = paper["id"].as_str().unwrap().to_string();
    let item_url = format!("{base}/items/{paper_id}");

    // --- Locations: one main location for everything that exists, more added by admins ----------
    let locs = ceo.ok("GET", &format!("{stock}/locations"), None).await;
    assert_eq!(locs["locations"].as_array().unwrap().len(), 1);
    let main = locs["locations"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        (locs["locations"][0]["main"].as_bool(), locs["default_location_id"].as_str()),
        (Some(true), Some(main.as_str()))
    );
    let (status, err) = ceo.call("PUT", &format!("{stock}/locations/{main}"), Some(json!({ "archived": true }))).await;
    assert_eq!((status, err["fields"]["archived"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let shop = ceo
        .ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Dubai Mall shop", "code": "DXB" })))
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Opening stock without a location lands at the member's default: the main location.
    ceo.ok(
        "POST",
        &format!("{item_url}/movements"),
        Some(json!({ "kind": "opening", "date": "2026-11-01", "quantity": "100", "unit_cost": "10" })),
    )
    .await;

    // --- Transfer: draft → sent (in transit) → received ------------------------------------------
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": main, "to_location_id": main, "lines": [{ "item_id": paper_id, "quantity": "30" }] })),
        )
        .await;
    assert_eq!((status, err["fields"]["to_location_id"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let tr = ceo
        .ok(
            "POST",
            &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": main, "to_location_id": shop, "lines": [{ "item_id": paper_id, "quantity": "30" }] })),
        )
        .await;
    assert_eq!((tr["number"].as_str(), tr["status"].as_str()), (Some("TR-00001"), Some("draft")));
    let tr_url = format!("{stock}/transfers/{}", tr["id"].as_str().unwrap());
    assert_eq!(ceo.call("POST", &format!("{tr_url}/receive"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    ceo.ok("POST", &format!("{tr_url}/send"), Some(json!({ "date": "2026-11-05" }))).await;
    let item = ceo.ok("GET", &item_url, None).await;
    assert_eq!(item["stock"]["locations"][&main], "70");
    assert_eq!((item["stock"]["on_hand"].as_str(), item["stock"]["in_transit"].as_str()), (Some("100"), Some("30")));
    let (status, err) = ceo.call("POST", &format!("{tr_url}/receive"), Some(json!({ "date": "2026-11-04" }))).await;
    assert_eq!((status, err["fields"]["date"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")));
    ceo.ok("POST", &format!("{tr_url}/receive"), Some(json!({ "date": "2026-11-10" }))).await;
    assert_eq!(
        ceo.call("POST", &format!("{tr_url}/cancel"), Some(json!({}))).await.0,
        StatusCode::CONFLICT,
        "received is final"
    );

    // --- Valuation as at a date: in transit on the 6th, at the shop on the 10th ------------------
    let val = ceo.ok("GET", &format!("{stock}/valuation?date=2026-11-06"), None).await;
    assert_eq!((val["in_transit"].as_str(), val["total_value"].as_str()), (Some("300.00"), Some("1000.00")));
    let val = ceo.ok("GET", &format!("{stock}/valuation?date=2026-11-10&location={shop}"), None).await;
    assert_eq!((val["rows"][0]["quantity"].as_str(), val["total_value"].as_str()), (Some("30"), Some("300.00")));
    let (status, csv) = ceo.call("GET", &format!("{stock}/valuation?date=2026-11-06&format=csv"), None).await;
    let csv = csv.as_str().unwrap().to_string();
    assert!(status == StatusCode::OK && csv.contains("In transit") && csv.contains("Paper A4"), "{csv}");
    let (status, pdf) = ceo.call("GET", &format!("{stock}/valuation?format=pdf"), None).await;
    assert!(status == StatusCode::OK && pdf.as_str().unwrap().starts_with("%PDF"));

    // --- A sale leaves from the member's default location ---------------------------------------
    let settings = json!({ "member_locations": { me.clone(): shop } });
    ceo.ok("PUT", &format!("{stock}/settings"), Some(settings)).await;
    assert_eq!(ceo.ok("GET", &format!("{stock}/locations"), None).await["default_location_id"], shop.as_str());
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                          "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-11-12", "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000",
                          "lines": [{ "description": "Paper A4", "item_type": "G", "hs_code": "480256", "quantity": "5", "unit_code": "H87",
                                      "unit_price": "25", "tax_category": "S", "item_id": paper_id }] })),
        )
        .await;
    let inv = ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    assert_eq!(inv["location_id"], shop.as_str());
    let item = ceo.ok("GET", &item_url, None).await;
    assert_eq!(
        (item["stock"]["locations"][&shop].as_str(), item["stock"]["on_hand"].as_str()),
        (Some("25"), Some("95"))
    );

    // --- Stock count at the shop: variance approved into the ledger -----------------------------
    let acc_email = format!("acc-{run}@falcon.ae");
    let invite =
        ceo.ok("POST", &format!("{base}/invitations"), Some(json!({ "email": acc_email, "role": "accountant" }))).await;
    let mut acc = Browser::new(&app);
    acc.register("Omar", &acc_email, pw).await;
    acc.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(
        acc.call("POST", &format!("{stock}/locations"), Some(json!({ "name": "X" }))).await.0,
        StatusCode::FORBIDDEN
    );

    let count =
        acc.ok("POST", &format!("{stock}/counts"), Some(json!({ "location_id": shop, "date": "2026-11-15" }))).await;
    assert_eq!((count["number"].as_str(), count["full"].as_bool()), (Some("SC-00001"), Some(true)));
    assert_eq!(
        (count["lines"][0]["item_id"].as_str(), count["lines"][0]["expected"].as_str()),
        (Some(paper_id.as_str()), Some("25"))
    );
    let count_url = format!("{stock}/counts/{}", count["id"].as_str().unwrap());
    assert_eq!(
        acc.call("POST", &format!("{count_url}/submit"), None).await.0,
        StatusCode::UNPROCESSABLE_ENTITY,
        "nothing counted"
    );
    // Two people saving the same sheet at once: neither loses what the other counted.
    let mut tab = acc.clone();
    let (a, b) = tokio::join!(
        acc.call("PUT", &count_url, Some(json!({ "lines": [{ "item_id": paper_id, "counted": "23" }] }))),
        tab.call("PUT", &count_url, Some(json!({ "lines": [], "notes": "Shelf B done" })))
    );
    assert!(a.0.is_success() && b.0.is_success(), "{a:?} {b:?}");
    let counted = acc.ok("GET", &count_url, None).await;
    assert_eq!(
        (counted["lines"][0]["variance"].as_str(), counted["variance_value"].as_str()),
        (Some("-2"), Some("-20.00"))
    );
    // Another tab still sees the initial blank. It may neither clear nor overwrite a saved count.
    let set = |n: Option<&str>, seen: Option<&str>| json!({"lines":[{"item_id":paper_id,"counted":n,"previous_counted":seen}]});
    for stale in [set(None, None), set(Some("25"), None), set(Some("24"), Some("22"))] {
        let (status, err) = tab.call("PUT", &count_url, Some(stale)).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("count_changed")));
    }
    let blank = acc.ok("PUT", &count_url, Some(set(None, Some("23")))).await;
    assert!(blank["lines"][0]["counted"].is_null());
    let saved = acc.ok("PUT", &count_url, Some(set(Some("23"), None))).await;
    assert_eq!(saved["notes"], "Shelf B done");
    let submit = format!("{count_url}/submit");
    let stale = json!({"updated_at":counted["updated_at"]});
    assert_eq!(tab.call("POST", &submit, Some(stale)).await.0, StatusCode::CONFLICT);
    acc.ok("POST", &submit, Some(json!({"updated_at":saved["updated_at"]}))).await;
    assert_eq!(
        acc.call("POST", &format!("{count_url}/approve"), None).await.0,
        StatusCode::FORBIDDEN,
        "admins approve"
    );
    let (status, sheet) = acc.call("GET", &format!("{count_url}/sheet?format=csv"), None).await;
    assert!(
        status == StatusCode::OK && sheet.as_str().unwrap().contains(r#""Paper A4","PA4","H87","25","23","-2""#),
        "{sheet}"
    );
    let approved = ceo.ok("POST", &format!("{count_url}/approve"), None).await;
    assert_eq!((approved["status"].as_str(), approved["movements"].as_array().unwrap().len()), (Some("approved"), 1));
    assert_eq!(ceo.call("POST", &format!("{count_url}/approve"), None).await.0, StatusCode::CONFLICT, "only once");
    let item = ceo.ok("GET", &item_url, None).await;
    assert_eq!(
        (item["stock"]["locations"][&shop].as_str(), item["stock"]["value"].as_str()),
        (Some("23"), Some("930.00"))
    );
    let l = format!("{base}/ledger/reports");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-11-30"), None).await;
    assert_eq!(line(&bs["assets"], "1200"), Decimal::from(930), "1000 opening − 50 sold − 20 short: {bs}");
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-11-01&to=2026-11-30"), None).await;
    assert_eq!(line(&pl["lines"], "5100"), Decimal::from(20), "the shortfall is a stock adjustment: {pl}");

    // Movement history at the shop, newest first, with the shop's balance.
    let history = ceo.ok("GET", &format!("{item_url}/movements?location={shop}"), None).await;
    let kinds: Vec<(&str, &str)> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["kind"].as_str().unwrap(), m["location_on_hand"].as_str().unwrap()))
        .collect();
    assert_eq!(kinds, [("adjustment", "23"), ("sale", "25"), ("transfer", "30")]);

    // --- Reorder point at the shop → suggestion → purchase order to the preferred supplier ------
    let mut edit = ceo.ok("GET", &item_url, None).await;
    edit["reorder"] = json!([{ "location_id": shop, "level": "25", "quantity": "40" }]);
    let (status, err) = ceo
        .call(
            "PUT",
            &item_url,
            Some(json!({ "name": "Paper A4", "item_type": "G", "track_stock": true,
                                             "reorder": [{ "location_id": cid, "level": "1" }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["reorder.0.location_id"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid"))
    );
    ceo.ok("PUT", &item_url, Some(edit)).await;
    assert_eq!(ceo.ok("GET", &format!("{base}/dashboard"), None).await["low_stock"], 1);
    let sug = ceo.ok("GET", &format!("{stock}/reorder"), None).await["suggestions"].clone();
    assert_eq!(sug.as_array().unwrap().len(), 1);
    assert_eq!(
        (sug[0]["location_id"].as_str(), sug[0]["on_hand"].as_str(), sug[0]["quantity"].as_str()),
        (Some(shop.as_str()), Some("23"), Some("40"))
    );
    assert_eq!(sug[0]["supplier"]["name"], "Gulf Paper");

    let loose = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Toner", "item_type": "G", "hs_code": "844399", "track_stock": true })),
        )
        .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{stock}/reorder/orders"),
            Some(json!({ "lines": [{ "item_id": paper_id, "location_id": shop, "quantity": "40" },
                                   { "item_id": loose["id"], "quantity": "5" }] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["lines.1.supplier"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required"))
    );
    assert_eq!(
        ceo.ok("GET", &format!("{base}/purchase-orders"), None).await.as_array().unwrap().len(),
        0,
        "all or nothing"
    );
    let made = ceo
        .ok(
            "POST",
            &format!("{stock}/reorder/orders"),
            Some(json!({ "lines": [{ "item_id": paper_id, "location_id": shop, "quantity": "40" }] })),
        )
        .await;
    let po = &made["purchase_orders"];
    assert_eq!((po.as_array().unwrap().len(), po[0]["supplier_name"].as_str()), (1, Some("Gulf Paper")));
    let po_url = format!("{base}/purchase-orders/{}", po[0]["id"].as_str().unwrap());
    let order = ceo.ok("GET", &po_url, None).await;
    assert_eq!(
        (order["location_id"].as_str(), order["lines"][0]["unit_price"].as_str()),
        (Some(shop.as_str()), Some("10"))
    );
    let sug = ceo.ok("GET", &format!("{stock}/reorder"), None).await["suggestions"].clone();
    assert_eq!((sug[0]["on_order"].as_str(), sug[0]["quantity"].as_str()), (Some("40"), Some("0")), "already ordered");
    ceo.ok("POST", &format!("{po_url}/mark-sent"), None).await;
    // Two arrive and are billed: the rest of the partly billed order is still on order (B089).
    let two = json!({ "date": "2026-11-20", "lines": [{ "line": 0, "quantity": "2" }] });
    ceo.ok("POST", &format!("{po_url}/receive"), Some(two)).await;
    let billed = ceo.ok("POST", &format!("{po_url}/bill"), Some(json!({ "date": "2026-11-20" }))).await;
    assert_eq!(billed["purchase_order"]["status"], "partially_billed");
    let sug = ceo.ok("GET", &format!("{stock}/reorder"), None).await["suggestions"].clone();
    assert_eq!((sug[0]["on_hand"].as_str(), sug[0]["on_order"].as_str()), (Some("25"), Some("38")), "{sug}");
    // Billing the remaining quantity in advance leaves it on order until the goods actually arrive.
    let rest = json!({ "date": "2026-11-20", "lines":[{"line":0,"quantity":"38"}] });
    let billed = ceo.ok("POST", &format!("{po_url}/bill"), Some(rest)).await;
    assert_eq!(billed["purchase_order"]["status"], "billed");
    let sug = ceo.ok("GET", &format!("{stock}/reorder"), None).await["suggestions"].clone();
    assert_eq!(sug[0]["on_order"], "38");
    ceo.ok("POST", &format!("{po_url}/receive"), Some(json!({ "date": "2026-11-20", "receive_all": true }))).await;
    let item = ceo.ok("GET", &item_url, None).await;
    assert_eq!(item["stock"]["locations"][&shop], "63", "received where the order said");
    assert_eq!(ceo.ok("GET", &format!("{base}/dashboard"), None).await["low_stock"], 0);

    // --- Agent tools and key rotation -----------------------------------------------------------
    let tools = ["get_stock_valuation", "get_reorder_suggestions", "create_stock_transfer"];
    for t in tools {
        assert!(fiscenvo::registry::find(t).is_some(), "{t}");
    }
    ceo.ok("PUT", &format!("{stock}/locations/{main}"), Some(json!({ "name": "Jebel Ali warehouse" }))).await;
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let locs = ceo.ok("GET", &format!("{stock}/locations"), None).await;
    assert_eq!(locs["locations"][0]["name"], "Jebel Ali warehouse");
    let item = ceo.ok("GET", &item_url, None).await;
    assert_eq!((item["stock"]["on_hand"].as_str(), item["stock"]["value"].as_str()), (Some("133"), Some("1330.00")));
    let count = ceo.ok("GET", &count_url, None).await;
    assert_eq!(count["lines"][0]["counted"], "23");
}

/// A note on the invoice at `doc`, on its own date, with these lines and reason, issued.
async fn note(ceo: &mut Browser, doc: &str, kind: &str, date: &str, lines: Value, reason: &str) -> Value {
    let d = ceo.ok("POST", &format!("{doc}/{kind}"), None).await;
    let mut input = d.clone();
    input["issue_date"] = json!(date);
    input["lines"] = lines;
    input[kind.replace('-', "_")]["reason_code"] = json!(reason);
    let url = doc.rsplit_once('/').unwrap().0.to_string() + "/" + d["id"].as_str().unwrap();
    ceo.ok("PUT", &url, Some(input)).await;
    ceo.ok("POST", &format!("{url}/issue"), None).await
}

/// Debit notes and price-only credit notes leave stock alone; a receipt billed in a later period is owed
/// until then instead of turning that period's cost of sales negative; old transfers are never dropped.
#[tokio::test]
async fn notes_billed_receipts_and_old_transfers() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let item = |name: &str| json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "4000", "hs_code": "847130", "track_stock": true });
    let laptop =
        ceo.ok("POST", &format!("{base}/items"), Some(item("Laptop"))).await["id"].as_str().unwrap().to_string();
    let laptop_url = format!("{base}/items/{laptop}");
    ceo.ok(
        "POST",
        &format!("{laptop_url}/movements"),
        Some(json!({ "kind": "opening", "date": "2026-10-01", "quantity": "10", "unit_cost": "3000" })),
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
    let sold = |qty: &str, price: &str| {
        json!([{ "description": "Laptop", "item_type": "G", "hs_code": "847130", "quantity": qty, "unit_code": "H87",
                 "unit_price": price, "tax_category": "S", "item_id": laptop }])
    };
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-10-05", "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000", "lines": sold("2", "4000") }),
            ),
        )
        .await;
    let inv = draft["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let doc = format!("{base}/invoices/{inv}");
    let on_hand = |v: &Value| v["stock"]["on_hand"].as_str().unwrap().to_string();
    let dn = note(&mut ceo, &doc, "debit-note", "2026-10-06", sold("2", "250"), "DL8.61.1.C").await; // the price went up
    assert_eq!(dn["moves_goods"], false, "decided on issue and kept");
    assert_eq!(on_hand(&ceo.ok("GET", &laptop_url, None).await), "8", "a debit note sells nothing more");
    let cn = note(&mut ceo, &doc, "credit-note", "2026-10-07", sold("2", "100"), "DL8.61.1.C").await; // a discount afterwards
    assert_eq!(cn["moves_goods"], false);
    assert_eq!(on_hand(&ceo.ok("GET", &laptop_url, None).await), "8", "a price credit note takes nothing back");
    let back = note(&mut ceo, &doc, "credit-note", "2026-10-08", sold("1", "4000"), "DL8.61.1.D").await; // one laptop came back
    assert_eq!(back["moves_goods"], true);
    assert_eq!(on_hand(&ceo.ok("GET", &laptop_url, None).await), "9");
    let l = format!("{base}/ledger/reports");
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-10-01&to=2026-10-31"), None).await;
    assert_eq!(line(&pl["lines"], "5000"), Decimal::from(3000), "two sold, one returned: {pl}");

    // --- A receipt in August billed by a purchase in September -----------------------------------
    let monitor =
        ceo.ok("POST", &format!("{base}/items"), Some(item("Monitor"))).await["id"].as_str().unwrap().to_string();
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-09-05", "supplier_name": "Gulf IT", "supplier_country": "AE", "description": "Monitors",
                          "category": "cost_of_sales", "currency": "AED", "net_amount": "8000", "vat_amount": "0",
                          "treatment": "zero", "recoverable_percent": "100" })),
        )
        .await;
    ceo.ok(
        "POST",
        &format!("{base}/items/{monitor}/movements"),
        Some(json!({ "kind": "receipt", "date": "2026-08-28", "quantity": "4", "unit_cost": "2000", "expense_id": bill["id"] })),
    )
    .await;
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-08-01&to=2026-08-31"), None).await;
    assert_eq!(line(&pl["lines"], "5000"), Decimal::ZERO, "no negative cost of sales before the bill: {pl}");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-08-31"), None).await;
    assert_eq!(
        (line(&bs["assets"], "1200"), line(&bs["liabilities"], "2000")),
        (Decimal::from(8000), Decimal::from(8000)),
        "received, owed until billed"
    );
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-09-01&to=2026-09-30"), None).await;
    assert_eq!(line(&pl["lines"], "5000"), Decimal::ZERO, "the bill's cost went into stock: {pl}");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-09-30"), None).await;
    assert_eq!((line(&bs["assets"], "1200"), line(&bs["liabilities"], "2000")), (Decimal::from(8000), Decimal::ZERO));

    // --- Transfers beyond the newest thousand still count ----------------------------------------
    let main = ceo.ok("GET", &format!("{base}/stock/locations"), None).await["default_location_id"]
        .as_str()
        .unwrap()
        .to_string();
    let shop = ceo.ok("POST", &format!("{base}/stock/locations"), Some(json!({ "name": "Shop" }))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let transfer =
        json!({ "from_location_id": main, "to_location_id": shop, "lines": [{ "item_id": laptop, "quantity": "3" }] });
    let first = ceo.ok("POST", &format!("{base}/stock/transfers"), Some(transfer.clone())).await;
    let first = format!("{base}/stock/transfers/{}", first["id"].as_str().unwrap());
    ceo.ok("POST", &format!("{first}/send"), Some(json!({ "date": "2026-11-01" }))).await;
    ceo.ok("POST", &format!("{first}/receive"), Some(json!({ "date": "2026-11-02" }))).await;
    for _ in 0..1000 {
        ceo.ok("POST", &format!("{base}/stock/transfers"), Some(transfer.clone())).await; // drafts move nothing
    }
    let stock = ceo.ok("GET", &laptop_url, None).await["stock"].clone();
    assert_eq!((stock["locations"][&shop].as_str(), stock["locations"][&main].as_str()), (Some("3"), Some("6")));
}

/// Goods paid for in a filed period are reclassified when they arrive, in the open period; a link whose
/// clearing entry would land in a filed period is refused.
#[tokio::test]
async fn a_purchase_in_a_filed_period_settles_when_the_goods_arrive() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ceo-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let calendar = json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 });
    ceo.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let monitor = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Monitor", "item_type": "G", "unit_code": "H87", "price": "3000", "hs_code": "852852", "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Paid in advance in March; March is filed before the goods arrive.
    let bill = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(json!({ "date": "2026-03-10", "supplier_name": "Gulf IT", "supplier_country": "AE", "description": "Monitors",
                          "category": "cost_of_sales", "currency": "AED", "net_amount": "8000", "vat_amount": "0",
                          "treatment": "zero", "recoverable_percent": "100" })),
        )
        .await;
    let march = format!("{base}/filings/vat/2026-03-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{march}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{march}/approve"), None).await;
    ceo.ok("POST", &format!("{march}/mark-filed"), Some(json!({ "reference": "FTA-VAT-3", "filed_at": "2026-04-20" })))
        .await;
    let l = format!("{base}/ledger/reports");
    let filed_pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-03-01&to=2026-03-31"), None).await;
    let filed_bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-03-31"), None).await;

    let receipt = |date: &str| json!({ "kind": "receipt", "date": date, "quantity": "4", "unit_cost": "2000", "expense_id": bill["id"] });
    let movements = format!("{base}/items/{monitor}/movements");
    // Received in February, before a purchase in a filed month: the clearing would land in March.
    let (status, err) = ceo.call("POST", &movements, Some(receipt("2026-02-20"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    ceo.ok("POST", &movements, Some(receipt("2026-05-04"))).await;

    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-03-01&to=2026-03-31"), None).await;
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-03-31"), None).await;
    assert_eq!(
        (&pl["lines"], &bs["assets"], &bs["liabilities"]),
        (&filed_pl["lines"], &filed_bs["assets"], &filed_bs["liabilities"]),
        "the filed month is untouched"
    );
    let pl = ceo.ok("GET", &format!("{l}/profit-and-loss?from=2026-05-01&to=2026-05-31"), None).await;
    assert_eq!(line(&pl["lines"], "5000"), Decimal::from(-8000), "the cost moves into stock on arrival: {pl}");
    let bs = ceo.ok("GET", &format!("{l}/balance-sheet?as_of=2026-05-31"), None).await;
    assert_eq!((line(&bs["assets"], "1200"), line(&bs["liabilities"], "2000")), (Decimal::from(8000), Decimal::ZERO));
}

/// A transfer received while its FTA reference is entered: the receive read the transfer before the reference was
/// saved, so it would write the transfer back without it; it is refused instead (the version it read is gone).
#[tokio::test]
async fn a_receive_read_before_a_reference_was_saved_keeps_it() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else { return };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ref-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }, "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (base, stock) = (format!("/api/companies/{cid}"), format!("/api/companies/{cid}/stock"));
    let item = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper A4", "sku": "PA4", "item_type": "G", "unit_code": "H87", "price": "25",
                         "hs_code": "480256", "cost": "10", "track_stock": true })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let main =
        ceo.ok("GET", &format!("{stock}/locations"), None).await["locations"][0]["id"].as_str().unwrap().to_string();
    let shop =
        ceo.ok("POST", &format!("{stock}/locations"), Some(json!({ "name": "Shop", "code": "SHP" }))).await["id"]
            .as_str()
            .unwrap()
            .to_string();
    let opening = json!({ "kind": "opening", "date": "2026-11-01", "quantity": "100", "unit_cost": "10" });
    ceo.ok("POST", &format!("{base}/items/{item}/movements"), Some(opening)).await;
    let tr = ceo
        .ok(
            "POST",
            &format!("{stock}/transfers"),
            Some(json!({ "from_location_id": main, "to_location_id": shop, "lines": [{ "item_id": item, "quantity": "5" }] })),
        )
        .await;
    let id: uuid::Uuid = tr["id"].as_str().unwrap().parse().unwrap();
    let url = format!("{stock}/transfers/{id}");
    let sent = ceo.ok("POST", &format!("{url}/send"), Some(json!({ "date": "2026-11-05" }))).await;

    // The row held here: the reference is saved first, the receive read before it writes second.
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM stock_transfers WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *hold).await.unwrap();
    let (mut a, mut b) = (ceo.clone(), ceo.clone());
    let mut with_reference = sent.clone();
    with_reference["fta_reference"] = json!("DZ-7");
    let put = url.clone();
    let reference = tokio::spawn(async move { a.call("PUT", &put, Some(with_reference)).await });
    common::wait_blocked(&db, 1, "UPDATE stock_transfers").await;
    let receive = format!("{url}/receive");
    let received = tokio::spawn(async move { b.call("POST", &receive, Some(json!({ "date": "2026-11-06" }))).await });
    common::wait_blocked(&db, 2, "UPDATE stock_transfers").await;
    hold.commit().await.unwrap();
    assert_eq!(reference.await.unwrap().0, StatusCode::OK);
    let (status, err) = received.await.unwrap();
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("status")));
    let now = ceo.ok("GET", &url, None).await;
    assert_eq!((now["fta_reference"].as_str(), now["status"].as_str()), (Some("DZ-7"), Some("sent")));
    // Read again, it is received with the reference.
    let now = ceo.ok("POST", &format!("{url}/receive"), Some(json!({ "date": "2026-11-06" }))).await;
    assert_eq!((now["fta_reference"].as_str(), now["status"].as_str()), (Some("DZ-7"), Some("received")));
}
