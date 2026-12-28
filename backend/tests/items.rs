//! End-to-end test of the catalogue, AI-assisted item entry and inventory.
//! `DATABASE_URL_TEST=postgres://… cargo test --test items` (skipped when unset).

mod common;

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::http::StatusCode;
use axum::routing::post;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

/// Fake Claude: catalogue suggestions for the item reader; for the agent chat it calls `create_item`
/// once, then answers in text. Every request body is recorded.
async fn fake_claude() -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let s = seen.clone();
    let router = axum::Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            s.lock().unwrap().push(body.clone());
            async move {
                let text = |t: String| json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": t }] });
                if body["system"].as_str().unwrap_or_default().contains("catalogue items") {
                    return Json(text(
                        json!({ "items": [
                            { "name": "Dell Latitude 7450", "description": "14-inch business laptop", "sku": "LAT7450", "item_type": "G",
                              "unit_code": "H87", "price": "4,799.00", "currency": "AED", "tax_category": "S", "hs_code": "8471.30",
                              "cost": null, "confidence": "high" },
                            { "name": "Laptop setup", "description": null, "sku": null, "item_type": "S", "unit_code": "HUR",
                              "price": "150", "currency": "AED", "tax_category": "S", "hs_code": null, "cost": null, "confidence": "medium" }
                        ], "notes": "Prices exclude VAT" })
                        .to_string(),
                    ));
                }
                let last = body["messages"].as_array().unwrap().last().unwrap().clone();
                let answered = last["content"].as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"));
                if answered {
                    return Json(text("Added the gift box to the catalogue.".into()));
                }
                Json(json!({ "stop_reason": "tool_use", "content": [{ "type": "tool_use", "id": "t1", "name": "create_item",
                    "input": { "name": "Gift box", "item_type": "G", "hs_code": "481910", "price": 25, "unit_code": "H87", "track_stock": true } }] }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, seen)
}

#[tokio::test]
async fn catalogue_ai_and_inventory() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let (claude_url, claude) = fake_claude().await;
    let mut cfg = test_config(url);
    cfg.ai_anthropic_url = claude_url;
    let app = app(AppState::new(db.clone(), cfg));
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
    let items = format!("{base}/items");

    // --- Catalogue: validation, create, search, update, archive ---------------------------------
    let (status, err) = ceo
        .call(
            "POST",
            &items,
            Some(json!({ "name": "Consulting", "item_type": "S", "track_stock": true, "hs_code": "12" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["fields"]["track_stock"], "invalid", "services carry no stock");
    assert_eq!(err["fields"]["hs_code"], "invalid");
    let consulting = ceo
        .ok("POST", &items, Some(json!({ "name": "Consulting", "item_type": "S", "unit_code": "hur", "price": "500" })))
        .await;
    assert_eq!((consulting["unit_code"].as_str(), consulting["tax_category"].as_str()), (Some("HUR"), Some("S")));
    let laptop = ceo
        .ok(
            "POST",
            &items,
            Some(json!({ "name": "Laptop 14", "sku": "LAP-14", "item_type": "G", "unit_code": "H87", "price": "4500",
                          "hs_code": "8471.30.00", "cost": "100", "track_stock": true, "reorder_level": "12" })),
        )
        .await;
    assert_eq!(laptop["hs_code"], "84713000");
    let laptop_id = laptop["id"].as_str().unwrap().to_string();
    let found = ceo.ok("GET", &format!("{items}?q=lap-14"), None).await;
    assert_eq!(found.as_array().unwrap().len(), 1, "search matches the SKU");
    let mut edit = consulting.clone();
    edit["price"] = json!("550");
    edit["archived"] = json!(true);
    let edited = ceo.ok("PUT", &format!("{items}/{}", consulting["id"].as_str().unwrap()), Some(edit)).await;
    assert_eq!(edited["price"], "550");
    let names =
        |v: &Value| v.as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(names(&ceo.ok("GET", &items, None).await), ["Laptop 14"], "archived items leave the list");
    assert_eq!(names(&ceo.ok("GET", &format!("{items}?archived=true"), None).await), ["Consulting"]);

    // --- AI-assisted entry: suggestions are validated, then saved in bulk ------------------------
    let (status, err) = ceo.call("POST", &format!("{items}/suggest"), Some(json!({ "text": "Dell laptops" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::FORBIDDEN, Some("ai_disabled")));
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let (status, err) = ceo.call("POST", &format!("{items}/suggest"), Some(json!({ "text": "Dell laptops" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("ai_not_configured")));
    ceo.ok(
        "PUT",
        &format!("{base}/ai"),
        Some(json!({ "provider": "anthropic", "api_key": "sk-test", "consent": true })),
    )
    .await;
    let s = ceo
        .ok(
            "POST",
            &format!("{items}/suggest"),
            Some(json!({ "text": "We sell Dell Latitude 7450 at 5,039 incl. VAT and setup at 150/h" })),
        )
        .await;
    let sug = s["suggestions"].as_array().unwrap();
    assert_eq!(sug.len(), 2);
    assert_eq!(sug[0]["item"]["price"], "4799.00");
    assert_eq!(sug[0]["item"]["hs_code"], "847130");
    assert_eq!(sug[0]["errors"], json!({}));
    assert_eq!(s["notes"], "Prices exclude VAT");
    let prompt = claude.lock().unwrap().last().unwrap()["messages"][0]["content"].to_string();
    assert!(prompt.contains("Dell Latitude 7450 at 5,039") && prompt.contains("is VAT registered"), "{prompt}");
    let (status, err) =
        ceo.call("POST", &format!("{items}/bulk"), Some(json!({ "items": [sug[0]["item"], { "name": "" }] }))).await;
    assert_eq!((status, err["fields"]["items.1.name"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let saved =
        ceo.ok("POST", &format!("{items}/bulk"), Some(json!({ "items": [sug[0]["item"], sug[1]["item"]] }))).await;
    assert_eq!(saved.as_array().unwrap().len(), 2);

    // --- Inventory: opening, receipt, sale through an invoice, credit note, adjustment ----------
    let mv = format!("{items}/{laptop_id}/movements");
    let (status, err) =
        ceo.call("POST", &mv, Some(json!({ "kind": "receipt", "date": "2026-11-15", "quantity": "5" }))).await;
    assert_eq!((status, err["fields"]["unit_cost"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    ceo.ok("POST", &mv, Some(json!({ "kind": "opening", "date": "2026-11-01", "quantity": "10", "unit_cost": "100" })))
        .await;
    let after = ceo
        .ok("POST", &mv, Some(json!({ "kind": "receipt", "date": "2026-11-15", "quantity": "5", "unit_cost": "130" })))
        .await;
    assert_eq!((after["stock"]["on_hand"].as_str(), after["stock"]["average"].as_str()), (Some("15"), Some("110.00")));
    assert_eq!(after["stock"]["value"], "1650.00");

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
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-01", "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000",
                          "lines": [{ "description": "Laptop 14", "item_type": "G", "hs_code": "84713000", "quantity": "3", "unit_code": "H87",
                                      "unit_price": "4500", "tax_category": "S", "item_id": laptop_id }] })),
        )
        .await;
    assert_eq!(draft["lines"][0]["item_id"], laptop_id.as_str());
    let item = ceo.ok("GET", &format!("{items}/{laptop_id}"), None).await;
    assert_eq!(item["stock"]["on_hand"], "15", "drafts do not move stock");
    let inv = ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    let item = ceo.ok("GET", &format!("{items}/{laptop_id}"), None).await;
    assert_eq!(item["stock"]["on_hand"], "12");
    let sale = &item["movements"][0];
    assert_eq!(
        (sale["kind"].as_str(), sale["value"].as_str()),
        (Some("sale"), Some("-330.00")),
        "COGS at the 110 average"
    );
    assert_eq!(sale["date"], "2026-12-01");
    assert_eq!(item["stock"]["low"], true, "at the reorder level");
    let stock = ceo.ok("GET", &format!("{base}/stock"), None).await;
    assert_eq!(stock["low_stock"][0]["name"], "Laptop 14");
    assert_eq!(stock["total_value"], "1320.00");

    let cn = ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", inv["id"].as_str().unwrap()), None).await;
    let mut cn_input = cn.clone();
    cn_input["lines"][0]["quantity"] = json!("1");
    // A fixed date: the draft defaults to today, which would tie with the adjustment below.
    cn_input["issue_date"] = json!("2026-12-05");
    cn_input["credit_note"]["reason_code"] = json!("DL8.61.1.D"); // goods returned: only these restock
    ceo.ok("PUT", &format!("{base}/invoices/{}", cn["id"].as_str().unwrap()), Some(cn_input)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", cn["id"].as_str().unwrap()), None).await;
    let (status, err) =
        ceo.call("POST", &mv, Some(json!({ "kind": "adjustment", "date": "2026-12-11", "quantity": "-2" }))).await;
    assert_eq!((status, err["fields"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let item = ceo
        .ok(
            "POST",
            &mv,
            Some(
                json!({ "kind": "adjustment", "date": "2026-12-11", "quantity": "-2", "reason": "Damaged in storage" }),
            ),
        )
        .await;
    let kinds: Vec<&str> = item["movements"].as_array().unwrap().iter().map(|m| m["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["adjustment", "return", "sale", "receipt", "opening"]);
    assert_eq!((item["stock"]["on_hand"].as_str(), item["stock"]["value"].as_str()), (Some("11"), Some("1210.00")));

    // --- Agent tools go through the registry ---------------------------------------------------
    let chat = ceo.ok("POST", &format!("{base}/chats"), Some(json!({ "message": "Add a gift box at 25 AED" }))).await;
    let card = &chat["messages"][1]["actions"][0];
    assert_eq!((card["tool"].as_str(), card["ok"].as_bool()), (Some("create_item"), Some(true)), "{chat}");
    let gift = ceo.ok("GET", &format!("{items}?q=gift"), None).await;
    assert_eq!((gift[0]["price"].as_str(), gift[0]["track_stock"].as_bool()), (Some("25"), Some(true)));
    let tools: Vec<String> = claude.lock().unwrap().last().unwrap()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    for t in ["search_items", "create_item", "suggest_items", "get_stock", "record_stock_receipt", "adjust_stock"] {
        assert!(tools.iter().any(|x| x == t), "{t} offered to accountants");
    }

    // --- Permissions: viewers read the catalogue and stock but change nothing -------------------
    let invite = ceo
        .ok(
            "POST",
            &format!("{base}/invitations"),
            Some(json!({ "email": format!("viewer-{run}@falcon.ae"), "role": "viewer" })),
        )
        .await;
    let mut viewer = Browser::new(&app);
    viewer.register("Vera", &format!("viewer-{run}@falcon.ae"), pw).await;
    viewer.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(viewer.ok("GET", &format!("{items}/{laptop_id}"), None).await["stock"]["on_hand"], "11");
    viewer.ok("GET", &format!("{base}/stock"), None).await;
    for (method, path, body) in [
        ("POST", items.clone(), json!({ "name": "X" })),
        ("PUT", format!("{items}/{laptop_id}"), json!({ "name": "X" })),
        ("POST", mv.clone(), json!({ "kind": "adjustment", "date": "2026-12-11", "quantity": "1", "reason": "x" })),
        ("POST", format!("{items}/suggest"), json!({ "text": "x" })),
        ("POST", format!("{items}/bulk"), json!({ "items": [{ "name": "X" }] })),
    ] {
        assert_eq!(viewer.call(method, &path, Some(body)).await.0, StatusCode::FORBIDDEN, "{method} {path}");
    }

    let nrv = ceo
        .ok(
            "POST",
            &items,
            Some(json!({"name":"Samples","track_stock":true,"item_type":"G","unit_code":"H87","hs_code":"847130"})),
        )
        .await;
    let moves = format!("{items}/{}/movements", nrv["id"].as_str().unwrap());
    ceo.ok("POST", &moves, Some(json!({"kind":"opening","date":"2026-01-01","quantity":"10","unit_cost":"50"}))).await;
    let adjust = |value: &str| json!({"kind":"value","date":"2026-01-02","value":value,"reason":"NRV"});
    let after = ceo.ok("POST", &moves, Some(adjust("-120"))).await;
    assert_eq!(after["stock"]["value"], "380.00");
    // The valuation as at a day before the write-down keeps the cost.
    let report = ceo.ok("GET", &format!("{base}/stock/valuation?date=2026-01-01"), None).await;
    let row = report["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Samples").unwrap();
    assert_eq!(row["value"].as_str().unwrap().parse::<f64>().unwrap(), 500.0);
    assert_eq!(ceo.call("POST", &moves, Some(adjust("120.01"))).await.1["fields"]["value"], "exceeds_writedown");
    ceo.ok("POST", &moves, Some(adjust("120"))).await;
    ceo.ok("POST", &moves, Some(json!({"kind":"adjustment","quantity":"-10","date":"2026-01-03","reason":"Issue"})))
        .await;

    // --- Key rotation keeps items and movements readable ---------------------------------------
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let item = ceo.ok("GET", &format!("{items}/{laptop_id}"), None).await;
    assert_eq!((item["name"].as_str(), item["stock"]["on_hand"].as_str()), (Some("Laptop 14"), Some("11")));
}

/// Stock shapes the cost of every later sale: once a VAT period is filed, nothing dated before its end
/// moves stock, tracking never goes off with history behind it, and turning it on (or a new catalogue
/// cost) may not change a filed period.
#[tokio::test]
async fn stock_history_stays_and_filed_periods_hold() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("hist-{run}@falcon.ae"), "correct horse battery staple").await;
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
    let item = |name: &str, tracked: bool| json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "50", "hs_code": "852852", "cost": "15", "track_stock": tracked });
    let widget =
        ceo.ok("POST", &format!("{base}/items"), Some(item("Widget", true))).await["id"].as_str().unwrap().to_string();
    let gadget =
        ceo.ok("POST", &format!("{base}/items"), Some(item("Gadget", false))).await["id"].as_str().unwrap().to_string();
    let movements = format!("{base}/items/{widget}/movements");
    let receipt = |date: &str| json!({ "kind": "receipt", "date": date, "quantity": "10", "unit_cost": "20" });
    let first = ceo.ok("POST", &movements, Some(receipt("2026-03-02"))).await["movements"][0]["source_id"].clone();
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                          "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    for (id, date) in [(&widget, "2026-03-10"), (&gadget, "2026-03-12")] {
        let draft = ceo
            .ok(
                "POST",
                &format!("{base}/invoices"),
                Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED",
                              "payment_means": "30", "transaction_flags": "00000000",
                              "lines": [{ "description": "Goods", "item_type": "G", "hs_code": "852852", "quantity": "2", "unit_code": "H87",
                                          "unit_price": "50", "tax_category": "S", "item_id": id }] })),
            )
            .await;
        ceo.ok("POST", &format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap()), None).await;
    }
    // Desks made of boards that were never received: two boards at their catalogue cost.
    let board =
        ceo.ok("POST", &format!("{base}/items"), Some(item("Board", true))).await["id"].as_str().unwrap().to_string();
    let desk = ceo.ok("POST", &format!("{base}/items"), Some(item("Desk", true))).await["id"].clone();
    let made = json!({ "item_id": desk, "quantity": "1", "date": "2026-03-05", "components": [{ "item_id": board, "quantity": "2" }] });
    ceo.ok("POST", &format!("{base}/stock/assemblies"), Some(made)).await;
    let march = format!("{base}/filings/vat/2026-03-01");
    for check in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{march}/confirm"), Some(json!({ "item": check }))).await;
    }
    ceo.ok("POST", &format!("{march}/approve"), None).await;
    ceo.ok("POST", &format!("{march}/mark-filed"), Some(json!({ "reference": "FTA-VAT-3", "filed_at": "2026-04-20" })))
        .await;

    // February is not filed, but a receipt there would re-cost March's sale.
    let (status, err) = ceo.call("POST", &movements, Some(receipt("2026-02-20"))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    ceo.ok("POST", &movements, Some(receipt("2026-04-02"))).await;
    // The receipt of March cannot be taken back any more: its sale was costed with it.
    let taken = format!("{movements}/{}", first.as_str().unwrap());
    let (status, err) = ceo.call("DELETE", &taken, Some(json!({ "reason": "Never came" }))).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    assert!(err["message"].as_str().unwrap().contains("adjustment"), "it names the way left: {err}");
    // Tracking stays on while there is history: off, its stock and cost of sales would vanish.
    let mut w = ceo.ok("GET", &format!("{base}/items/{widget}"), None).await;
    w["track_stock"] = json!(false);
    let (status, err) = ceo.call("PUT", &format!("{base}/items/{widget}"), Some(w.clone())).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("stock_history")));
    // A new catalogue cost that values nothing already sold is fine.
    w["track_stock"] = json!(true);
    w["cost"] = json!("18");
    ceo.ok("PUT", &format!("{base}/items/{widget}"), Some(w)).await;
    // Another cost of a board would change what March's desk took out of stock.
    let mut b = ceo.ok("GET", &format!("{base}/items/{board}"), None).await;
    b["cost"] = json!("18");
    let (status, err) = ceo.call("PUT", &format!("{base}/items/{board}"), Some(b)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    // Stamps are part of the stock's cost: dated in February they would reach March's cost of sales.
    let packs = json!({ "name": "Packs", "item_type": "G", "unit_code": "H87", "price": "30", "hs_code": "240220", "track_stock": true,
                        "excise": { "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true } });
    let packs = ceo.ok("POST", &format!("{base}/items"), Some(packs)).await;
    let stamps =
        json!({ "item_id": packs["id"], "date": "2026-02-20", "first": "AE001", "last": "AE100", "cost": "84" });
    let (status, err) = ceo.call("POST", &format!("{base}/excise/stamps"), Some(stamps)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
    // Turning tracking on for an item sold in March would post cost of sales into it.
    let mut g = ceo.ok("GET", &format!("{base}/items/{gadget}"), None).await;
    g["track_stock"] = json!(true);
    let (status, err) = ceo.call("PUT", &format!("{base}/items/{gadget}"), Some(g)).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("period_locked")));
}
