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
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::migrate!().run(&db).await.unwrap();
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
    let counted = acc.ok("PUT", &count_url, Some(json!({ "lines": [{ "item_id": paper_id, "counted": "23" }] }))).await;
    assert_eq!(
        (counted["lines"][0]["variance"].as_str(), counted["variance_value"].as_str()),
        (Some("-2"), Some("-20.00"))
    );
    acc.ok("POST", &format!("{count_url}/submit"), None).await;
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
    ceo.ok("POST", &format!("{po_url}/receive"), Some(json!({ "date": "2026-11-20" }))).await;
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
