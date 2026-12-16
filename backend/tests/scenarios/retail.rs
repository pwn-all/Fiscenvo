//! Scenario 3, a Dubai shop: excise goods imported with their digital tax stamps, two till sessions with
//! cash, a card terminal (the probe plugin), US dollars and euros, offline sales sent later, refunds, the X
//! and Z reports and cash over and short. The books are checked after every sale and refund.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::post;
use fiscenvo::plugins::manifest;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

const PROBE: &[u8] = include_bytes!("../fixtures/probe.wasm");
/// A publisher on the instance's trusted list.
const TRUSTED: [u8; 32] = [21u8; 32];

/// The card terminal behind the probe plugin (`pay.probe.test/terminal/{op}`): it answers `answer`.
async fn fake_terminal() -> (SocketAddr, Arc<Mutex<Value>>) {
    let answer = Arc::new(Mutex::new(json!({})));
    let a = answer.clone();
    let router = axum::Router::new().route(
        "/terminal/{op}",
        post(move |Path(op): Path<String>| {
            let a = a.clone();
            async move {
                if op == "list" {
                    return axum::Json(json!([{ "id": "V400m-1", "name": "Counter / الكاونتر" }]));
                }
                axum::Json(a.lock().unwrap().clone())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, answer)
}

/// The probe plugin as a card-terminal provider, signed by the trusted publisher.
fn terminal_package() -> Value {
    let perms = ["pos.terminal", "net:pay.probe.test", "secrets.store"];
    let mut permissions = vec![json!({ "id": "ui.extend", "required": true, "reason": "Buttons" })];
    permissions.extend(perms.iter().map(|p| json!({ "id": p, "reason": "Card terminal" })));
    let mut m = json!({
        "id": "test.fiscenvo.probe", "name": "Probe", "version": "1.0.0",
        "publisher": { "name": "Tests", "key": manifest::public_key(&TRUSTED) },
        "description": { "en": "Card terminal", "ar": "جهاز الدفع" },
        "permissions": permissions,
        "settings": [{ "key": "script", "type": "string", "label": { "en": "Script" } },
                     { "key": "token", "type": "secret", "label": { "en": "Token" } }],
        "actions": [{ "id": "run", "context": "dashboard", "label": { "en": "Run", "ar": "تشغيل" } }],
        "widgets": [], "provides": { "terminal": { "currencies": ["AED"], "refunds": true } },
    });
    m["publisher"]["key"] = json!(manifest::public_key(&TRUSTED));
    json!(manifest::sign(&serde_json::to_vec(&m).unwrap(), PROBE, &TRUSTED))
}

fn uuid(n: u32) -> String {
    format!("0192f000-0000-7000-8000-{n:012}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dubai_shop_sells_at_the_till() {
    let (addr, answer) = fake_terminal().await;
    let Some(mut co) = Co::start_with(
        "سالم الكعبي",
        profile("Al Souq Al Kabir Trading LLC", "السوق الكبير للتجارة ذ.م.م", "100123456700003"),
        |cfg| {
            cfg.plugins.trusted = vec![manifest::decode_key(&manifest::public_key(&TRUSTED)).unwrap()];
            cfg.plugins.test_hosts = vec![("pay.probe.test".into(), addr)];
        },
    )
    .await
    else {
        return;
    };
    let base = co.base.clone();
    let now = today().to_string();
    let pos = co.p("pos");
    let set = |a: Value| *answer.lock().unwrap() = a;
    co.owner
        .put(
            &co.p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    let mut till = co.member("Tariq Al Balushi", "cashier", None).await;
    let mut acc = co.member("Omar Haddad", "accountant", Some(json!({ "pos": "none", "bank": "view" }))).await;

    // --- Who reaches what: the cashier only the till, the accountant not the till ------------------------
    for path in ["invoices", "items", "ledger/reports/trial-balance", "expenses", "stock/valuation"] {
        let (status, _) = till.call("GET", &co.p(path), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "a cashier reached {path}");
    }
    let err = acc.fails(StatusCode::FORBIDDEN, "GET", &pos, None).await;
    assert_eq!(err["error"], "area_restricted", "{err}");
    let err = acc.fails(StatusCode::FORBIDDEN, "POST", &co.p("bank/accounts"), Some(json!({ "name": "x" }))).await;
    assert_eq!(err["error"], "area_restricted", "{err}");

    // --- Phase 1: the catalogue, opening stock, excise goods imported, stamps ---------------------------
    let item = |name: &str, name_ar: &str, price: &str, barcode: &str| {
        json!({ "name": name, "name_ar": name_ar, "item_type": "G", "hs_code": "09012100", "unit_code": "H87",
                "price": price, "currency": "AED", "tax_category": "S", "track_stock": true, "category": "Grocery",
                "barcode": barcode })
    };
    let coffee = acc.post(&co.p("items"), item("Arabic coffee 500 g", "قهوة عربية", "40", "6291100000011")).await;
    let dates = acc.post(&co.p("items"), item("Khalas dates 1 kg", "تمر خلاص", "30", "6291100000028")).await;
    let (coffee, dates) = (coffee["id"].as_str().unwrap().to_string(), dates["id"].as_str().unwrap().to_string());
    for (id, qty, cost) in [(&coffee, "50", "22"), (&dates, "40", "15")] {
        let opening = json!({ "kind": "opening", "date": "2026-10-01", "quantity": qty, "unit_cost": cost });
        acc.post(&co.p(&format!("items/{id}/movements")), opening).await;
    }
    co.owner
        .put(
            &co.p("excise/settings"),
            json!({ "registered": true, "trn": "100234567800003", "registered_from": "2026-01-01", "activities": ["importer"] }),
        )
        .await;
    let excise_item = |name: &str, price: &str, excise: Value| {
        json!({ "name": name, "item_type": "G", "hs_code": "220299", "unit_code": "H87", "price": price,
                "currency": "AED", "tax_category": "S", "track_stock": true, "category": "Tobacco & drinks", "excise": excise })
    };
    let volt = acc
        .post(
            &co.p("items"),
            excise_item("Volt Energy 250 ml", "10", json!({ "category": "energy", "retail_price": "10" })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cigs = excise_item(
        "Falcon Gold 20s",
        "24",
        json!({ "category": "cigarettes", "retail_price": "24", "content": "20", "stamps": true }),
    );
    let cigs = acc.post(&co.p("items"), cigs).await["id"].as_str().unwrap().to_string();
    // The import bill (Oman, reverse charge), unpaid: the receipts it brings in are billed by it. Due years ahead of
    // today (a payment date already passed would make it a purchase paid then).
    let due = (today() + time::Duration::days(1500)).to_string();
    let bill = acc
        .post(
            &co.p("expenses"),
            json!({ "date": "2026-10-02", "supplier_name": "Gulf Beverages LLC", "supplier_country": "OM",
                    "document_number": "GB-4471", "description": "48 Volt Energy, 20 Falcon Gold", "category": "cost_of_sales",
                    "currency": "AED", "net_amount": "312", "vat_amount": "15.60", "treatment": "import_goods",
                    "customs": "reverse_charge", "permit_no": "IMP-2026-118", "paid_at": due }),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let receive = |qty: &str, cost: &str| {
        json!({ "kind": "receipt", "date": "2026-10-02", "quantity": qty, "unit_cost": cost, "excise": "import",
                "permit_no": "IMP-2026-118", "expense_id": bill })
    };
    acc.post(&co.p(&format!("items/{volt}/movements")), receive("48", "4")).await;
    let batch =
        acc.post(&co.p(&format!("items/{cigs}/movements")), receive("20", "6")).await["movements"][0]["source_id"]
            .as_str()
            .unwrap()
            .to_string();
    acc.post(
        &co.p("expenses"),
        json!({ "date": "2026-10-03", "supplier_name": "Crane Authentication", "supplier_country": "AE",
                "description": "10 digital tax stamps", "category": "tax_stamps", "currency": "AED",
                "net_amount": "0.84", "vat_amount": "0", "treatment": "out_of_scope", "recoverable_percent": "0" }),
    )
    .await;
    let stamps = co.p("excise/stamps");
    let range = |first: &str, last: &str, cost: &str| {
        json!({ "item_id": cigs, "movement_id": batch, "first": first, "last": last, "order_ref": "DTS-77",
                "date": "2026-10-03", "cost": cost })
    };
    acc.post(&stamps, range("AE000000001", "AE000000010", "0.84")).await;
    let t = check_books(&mut co.owner, &base, &now, "stock in", Expect::default()).await;
    // Excise capitalised: 48 × (4 + 5) and 20 × (6 + 12) + the stamps' 0.84, with the opening stock.
    assert_eq!(t.get("1200"), dec("1100") + dec("600") + dec("432") + dec("360.84"), "{:?}", t.bal);
    assert_eq!(t.get("2000"), dec("-312"), "the import bill is owed");
    let oct = check_vat(&mut co.owner, &base, "2026-10-01", "2026-10-31", "October imports").await;
    assert_eq!(vat_box(&oct, "6").1, dec("15.60"), "import VAT, reverse charge");
    let excise = co.owner.get(&co.p("faf/excise/check?from=2026-10-01&to=2026-10-31")).await;
    assert_eq!(excise["ok"], true, "{excise}");

    // --- Phase 2: the till: currencies at today's rates, the card terminal --------------------------------
    co.owner
        .put(
            &co.p("pos/settings"),
            json!({ "prefix": "SQ-", "cashier_max_discount": "10", "cashier_refunds": true,
                    "currencies": [{ "code": "USD", "rate": "3.6725", "date": now }, { "code": "EUR", "rate": "4", "date": now }] }),
        )
        .await;
    let install = co
        .owner
        .post(
            &co.p("plugins"),
            json!({ "package": terminal_package(), "accept_risks": true,
                    "granted": ["ui.extend", "pos.terminal", "net:pay.probe.test", "secrets.store"] }),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let terminals = till.get(&format!("{pos}/terminals")).await;
    assert_eq!(terminals[0]["id"], "V400m-1", "{terminals}");

    // --- Phase 3: session 1 -------------------------------------------------------------------------------
    let s1 = till.post(&format!("{pos}/sessions"), json!({ "float": "500", "device": "till-1" })).await;
    let sid1 = s1["id"].as_str().unwrap().to_string();
    let sale = |lines: Value, payments: Value| json!({ "lines": lines, "payments": payments, "device": "till-1" });
    let line = |id: &str, qty: &str| json!({ "item_id": id, "quantity": qty });
    let books = async |u: &mut User, phase: &str| {
        check_books(u, &base, &today().to_string(), phase, Expect::default()).await;
    };

    // A: 2 coffee (5% off) + 1 dates: 76 + 30 = 106 + 5.30 VAT = 111.30, cash 120.
    let a = till
        .post(
            &format!("{pos}/sales"),
            sale(
                json!([{ "item_id": coffee, "quantity": "2", "discount_percent": "5" }, line(&dates, "1")]),
                json!([{ "method": "cash", "amount": "120" }]),
            ),
        )
        .await;
    assert_eq!(
        (a["document"]["totals"]["tax_inclusive"].as_str(), a["change"].as_str()),
        (Some("111.30"), Some("8.70"))
    );
    let sale_a = a["document"]["id"].as_str().unwrap().to_string();
    books(&mut co.owner, "sale A").await;

    // B: 1 coffee on the card terminal: 42.00 approved.
    let op = uuid(1);
    set(json!({ "status": "approved", "transaction_id": "T-1", "amount": "42.00", "currency": "AED",
                "reference": "PSP-1", "card": "VISA •••• 4242" }));
    let tx = till
        .post(
            &format!("{pos}/terminal/sale"),
            json!({ "operation": op, "install": install, "terminal": "V400m-1", "amount": "42.00" }),
        )
        .await;
    assert_eq!(tx["status"], "approved", "{tx}");
    let b = till
        .post(
            &format!("{pos}/sales"),
            sale(
                json!([line(&coffee, "1")]),
                json!([{ "method": "card", "amount": "42.00", "terminal": { "operation": op } }]),
            ),
        )
        .await;
    assert_eq!(b["document"]["payments"][0]["reference"], "PSP-1");
    let sale_b = b["document"]["id"].as_str().unwrap().to_string();
    let err = till
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &format!("{pos}/sales"),
            Some(sale(
                json!([line(&coffee, "1")]),
                json!([{ "method": "card", "amount": "42.00", "terminal": { "operation": op } }]),
            )),
        )
        .await;
    assert_eq!(err["error"], "terminal_used");
    books(&mut co.owner, "sale B").await;

    // C: 3 dates = 94.50, paid with USD 30 (= AED 110.18): AED 15.68 back.
    let c = till
        .post(
            &format!("{pos}/sales"),
            sale(json!([line(&dates, "3")]), json!([{ "method": "cash", "amount": "30", "currency": "USD" }])),
        )
        .await;
    assert_eq!((c["change"].as_str(), c["foreign"][0]["value"].as_str()), (Some("15.68"), Some("110.18")));
    let sale_c = c["document"]["id"].as_str().unwrap().to_string();
    books(&mut co.owner, "sale C").await;

    // D: a receipt in euros for a tourist: 1 dates = EUR 7.50 + 0.38 VAT = 7.88, EUR 10 cash.
    let mut eur = sale(json!([line(&dates, "1")]), json!([{ "method": "cash", "amount": "10" }]));
    eur["currency"] = json!("EUR");
    let eur = till.post(&format!("{pos}/sales"), eur).await;
    assert_eq!(
        (
            eur["document"]["currency"].as_str(),
            eur["document"]["totals"]["tax_inclusive"].as_str(),
            eur["change"].as_str()
        ),
        (Some("EUR"), Some("7.88"), Some("2.12"))
    );
    books(&mut co.owner, "sale D (EUR)").await;

    // E: 10 packs of cigarettes, all stamped; an 11th is refused until more stamps are recorded.
    till.post(
        &format!("{pos}/sales"),
        sale(json!([line(&cigs, "10")]), json!([{ "method": "cash", "amount": "300" }])),
    )
    .await;
    let err = till
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &format!("{pos}/sales"),
            Some(sale(json!([line(&cigs, "1")]), json!([{ "method": "cash", "amount": "30" }]))),
        )
        .await;
    assert_eq!(err["error"], "stamps_missing", "{err}");
    books(&mut co.owner, "cigarettes").await;
    acc.post(&stamps, range("AE000000011", "AE000000020", "0.84")).await;
    let e = till
        .post(
            &format!("{pos}/sales"),
            sale(json!([line(&cigs, "1"), line(&volt, "2")]), json!([{ "method": "cash", "amount": "50" }])),
        )
        .await;
    assert_eq!(e["document"]["totals"]["tax_inclusive"], "46.20", "24 + 20 + 2.20 VAT");
    books(&mut co.owner, "stamps added").await;

    // Offline: two sales queued while the network was down, sent in order; the first sent twice.
    let st = till.get(&pos).await;
    let next = st["session"]["next_receipt"].as_u64().unwrap() as u32;
    let sold_at = fiscenvo::rfc3339(time::OffsetDateTime::now_utc() - time::Duration::seconds(30));
    let offline = |seq: u32, item: &str, price: &str, cash: &str| {
        json!({ "lines": [{ "item_id": item, "quantity": "1", "unit_price": price }],
                "payments": [{ "method": "cash", "amount": cash }], "device": "till-1",
                "offline": { "seq": seq, "sold_at": sold_at }, "client_id": uuid(100 + seq) })
    };
    let f1 = till.post(&format!("{pos}/sales"), offline(next, &coffee, "40", "42")).await;
    let again = till.post(&format!("{pos}/sales"), offline(next, &coffee, "40", "42")).await;
    assert_eq!(again["document"]["id"], f1["document"]["id"], "a retried sync is the same receipt");
    let f2 = till.post(&format!("{pos}/sales"), offline(next + 1, &volt, "10", "20")).await;
    assert_eq!((f1["offline"].as_bool(), f2["offline"].as_bool()), (Some(true), Some(true)));
    books(&mut co.owner, "offline sales").await;

    // Refunds: one coffee of sale A in cash; sale B back to its card through the terminal.
    let r = till
        .post(
            &format!("{pos}/sales/{sale_a}/refund"),
            json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "cash" }),
        )
        .await;
    assert_eq!(r["document"]["totals"]["tax_inclusive"], "39.90");
    books(&mut co.owner, "cash refund").await;
    let rop = uuid(2);
    set(json!({ "status": "approved", "transaction_id": "R-1", "amount": "42.00", "currency": "AED" }));
    till.post(&format!("{pos}/terminal/refund"), json!({ "operation": rop, "sale_id": sale_b, "amount": "42.00" }))
        .await;
    let r = till
        .post(
            &format!("{pos}/sales/{sale_b}/refund"),
            json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "card", "terminal": { "operation": rop },
                    "client_id": uuid(3) }),
        )
        .await;
    assert_eq!(r["document"]["kind"], "credit_note");
    books(&mut co.owner, "card refund").await;

    // X report, cash out to the bank, then close 1.50 short in dirhams.
    let (status, pdf) = till.call("GET", &format!("{pos}/sessions/{sid1}/report"), None).await;
    assert!(status.is_success() && pdf.as_str().is_some_and(|p| p.starts_with("%PDF")), "the X report");
    till.post(
        &format!("{pos}/sessions/{sid1}/cash"),
        json!({ "kind": "out", "amount": "100", "reason": "To the safe" }),
    )
    .await;
    let x = till.get(&pos).await["session"]["report"].clone();
    let drawer = |cur: &str| {
        x["drawers"].as_array().unwrap().iter().find(|d| d["currency"] == cur).unwrap_or_else(|| panic!("{x}"))["expected"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // The AED drawer as the report counts it; the dollars and euros taken in cash.
    let (aed, usd, eur) = (drawer("AED"), drawer("USD"), drawer("EUR"));
    assert_eq!((usd.as_str(), eur.as_str()), ("30.00", "7.88"), "{x}");
    let counted = (dec(&aed) - dec("1.50")).to_string();
    let closed = till
        .post(
            &format!("{pos}/sessions/{sid1}/close"),
            json!({ "counted": counted, "note": "Short at handover",
                    "counted_foreign": [{ "currency": "USD", "amount": usd }, { "currency": "EUR", "amount": eur }] }),
        )
        .await;
    let z = &closed["report"];
    assert_eq!((z["difference"].as_str(), z["offline"].as_u64()), (Some("-1.50"), Some(2)), "{z}");
    assert_eq!((z["sales"].as_u64(), z["refunds"].as_u64()), (Some(8), Some(2)), "{z}");
    let (status, pdf) = till.call("GET", &format!("{pos}/sessions/{sid1}/report"), None).await;
    assert!(status.is_success() && pdf.as_str().is_some_and(|p| p.starts_with("%PDF")), "the Z report");
    let t = check_books(&mut co.owner, &base, &now, "session 1 closed", Expect::default()).await;
    assert_eq!(t.get("7350"), dec("1.50"), "the shortfall is a cost");

    // --- Phase 4: session 2: a card keyed in, dollars, a refund of a session 1 sale; 2.00 over -------------
    let s2 = till.post(&format!("{pos}/sessions"), json!({ "float": "300", "device": "till-1" })).await;
    let sid2 = s2["id"].as_str().unwrap().to_string();
    assert_ne!(s2["series"], s1["series"], "a series per register session");
    till.post(&format!("{pos}/sales"), sale(json!([line(&volt, "6")]), json!([{ "method": "card", "amount": "63" }])))
        .await;
    books(&mut co.owner, "session 2 card").await;
    let g = till
        .post(
            &format!("{pos}/sales"),
            sale(json!([line(&coffee, "1")]), json!([{ "method": "cash", "amount": "20", "currency": "USD" }])),
        )
        .await;
    assert_eq!(g["change"], "31.45", "USD 20 = AED 73.45 for 42.00");
    books(&mut co.owner, "session 2 dollars").await;
    till.post(
        &format!("{pos}/sales/{sale_c}/refund"),
        json!({ "lines": [{ "line": 0, "quantity": "1" }], "method": "cash" }),
    )
    .await;
    books(&mut co.owner, "session 2 refund").await;
    let x = till.get(&pos).await["session"]["report"].clone();
    let aed = x["drawers"].as_array().unwrap().iter().find(|d| d["currency"] == "AED").unwrap()["expected"].clone();
    let usd = x["drawers"].as_array().unwrap().iter().find(|d| d["currency"] == "USD").unwrap()["expected"].clone();
    let closed = till
        .post(
            &format!("{pos}/sessions/{sid2}/close"),
            json!({ "counted": (d(&aed) + dec("2")).to_string(), "counted_foreign": [{ "currency": "USD", "amount": usd }] }),
        )
        .await;
    assert_eq!(closed["report"]["difference"], "2.00");
    let t = check_books(&mut co.owner, &base, &now, "session 2 closed", Expect::default()).await;
    assert_eq!(t.get("7350"), dec("-0.50"), "1.50 short, then 2.00 over");
    // Every unit sold or returned moved stock once: coffee 50 − 2 − 1 − 1 (offline) − 1 + 1 + 1 back = 47.
    let on_hand = |v: &Value| v["stock"]["on_hand"].as_str().unwrap().to_string();
    assert_eq!(on_hand(&acc.get(&co.p(&format!("items/{coffee}"))).await), "47");
    assert_eq!(on_hand(&acc.get(&co.p(&format!("items/{cigs}"))).await), "9");

    // --- The VAT of the open period: the till's sales are in it, the return still reconciles -----------------
    let start = format!("{}-01", &now[..7]);
    let (y, m) = (today().year(), today().month());
    let month_end = time::Date::from_calendar_date(y, m, time::util::days_in_month(m, y)).unwrap().to_string();
    let summary = acc.get(&co.p(&format!("reports/vat?from={start}&to={month_end}"))).await;
    assert!(d(&summary["boxes"]["box1_standard"]["vat"]) > Decimal::ZERO, "{summary}");
    let f = check_vat(&mut co.owner, &base, &start, &month_end, "the open month").await;
    assert_eq!(vat_box(&f, "1b").1, d(&summary["boxes"]["box1_standard"]["vat"]), "the summary and the return agree");
    assert_eq!(f["status"], "open", "not filed");
}

/// A release into the company's own stock includes duty while in transit and after receipt (IAS 2.11).
#[tokio::test]
async fn excise_on_a_transfer_stays_with_the_units_in_transit() {
    let Some(mut co) = Co::start("Owner", profile("Falcon Drinks LLC", "", "100123456700003")).await else { return };
    let base = co.base.clone();
    co.owner
        .put(
            &co.p("excise/settings"),
            json!({"registered":true,"registered_from":"2026-01-01",
        "trn":"100234567800003","activities":["importer","warehouse_keeper"]}),
        )
        .await;
    co.owner.put(&co.p("stock/options"), json!({"location_costing_from":"2026-01-01"})).await;
    let locations = co.p("stock/locations");
    let main = id(&co.owner.get(&locations).await["locations"][0]);
    let zone = id(&co.owner.post(&locations, json!({"name":"Bonded","designated_zone":"DZ-0033"})).await);
    let item=id(&co.owner.post(&co.p("items"),json!({"name":"Energy drink","item_type":"G","hs_code":"220299",
        "unit_code":"H87","price":"10","tax_category":"S","track_stock":true,"excise":{"category":"energy","retail_price":"10"}})).await);
    let receipts = co.p(&format!("items/{item}/movements"));
    let transfers = co.p("stock/transfers");
    let mut books = Expect::default();
    for (date, received, total) in [("2026-01-01", "2026-01-02", "800"), ("2026-01-03", "2026-01-03", "1600")] {
        co.owner.post(&receipts,json!({"kind":"receipt","date":date,"quantity":"100","unit_cost":"3","location_id":zone,"excise":"import"})).await;
        books.unbilled += dec("300");
        let t = co
            .owner
            .post(
                &transfers,
                json!({"from_location_id":zone,"to_location_id":main,
            "lines":[{"item_id":item,"quantity":"100"}]}),
            )
            .await;
        let tr = format!("{transfers}/{}", id(&t));
        co.owner.post(&format!("{tr}/send"), json!({"date":date})).await;
        let sent = check_books(&mut co.owner, &base, date, "sent", books).await;
        assert_eq!(sent.get("1200"), dec(total));
        assert_eq!(sent.get("5150"), Decimal::ZERO);
        co.owner.post(&format!("{tr}/receive"), json!({"date":received})).await;
        let arrived = check_books(&mut co.owner, &base, received, "received", books).await;
        assert_eq!(arrived.get("1200"), dec(total));
        assert_eq!(arrived.get("5150"), Decimal::ZERO);
    }
    let tb = check_books(&mut co.owner, &base, "2026-01-31", "month end", books).await;
    assert_eq!(tb.get("2150"), dec("-1000"));

    // Returning half to the zone removes its duty when those units arrive.
    let transfer = co
        .owner
        .post(
            &transfers,
            json!({
                "from_location_id": main, "to_location_id":zone, "lines":[{"item_id":item,"quantity":"100"}]
            }),
        )
        .await;
    let tr = format!("{transfers}/{}", id(&transfer));
    co.owner.post(&format!("{tr}/send"), json!({"date":"2026-02-01"})).await;
    let sent = check_books(&mut co.owner, &base, "2026-02-01", "sent to zone", books).await;
    assert_eq!(sent.get("1200"), dec("1600"));
    co.owner.post(&format!("{tr}/receive"), json!({"date":"2026-02-02"})).await;
    let arrived = check_books(&mut co.owner, &base, "2026-02-02", "received in zone", books).await;
    assert_eq!(arrived.get("1200"), dec("1100"));
    assert_eq!(arrived.get("5150"), Decimal::ZERO);
    assert_eq!(arrived.get("2150"), dec("-500"));
}
