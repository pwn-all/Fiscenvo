//! Scenario 1: a Dubai trading company's month (November 2026, monthly VAT). Quote → sales order → deposit →
//! partial deliveries with serials and batches → invoices from the deliveries → an online (Stripe) payment and
//! bank transfers; purchase order → receipt → landed costs → supplier bill → payment batch (maker-checker) →
//! the bank; a return, a credit note in USD, a stock count, the VAT return filed and the books closed. The
//! ledger invariants are checked after every phase.

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn a_second_cutover_cannot_double_the_opening() {
    let Some(mut co) = Co::start("Owner", profile("Falcon Trading LLC", "", "100123456700003")).await else { return };
    let u = &mut co.owner;
    let path = format!("{}/migrate", co.base);
    u.put(
        &format!("{}/tax-settings", co.base),
        json!({"vat_period_months":3, "vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
    )
    .await;
    let xml = r#"<ENVELOPE>
        <LEDGER NAME="Oasis"><PARENT>Sundry Debtors</PARENT></LEDGER>
        <LEDGER NAME="Sales"><PARENT>Sales Accounts</PARENT></LEDGER>
        <VOUCHER VCHTYPE="Sales"><DATE>20260610</DATE><VOUCHERNUMBER>S1</VOUCHERNUMBER><PARTYLEDGERNAME>Oasis</PARTYLEDGERNAME>
            <LEDGERENTRIES.LIST><LEDGERNAME>Oasis</LEDGERNAME><AMOUNT>-1000</AMOUNT>
                <BILLALLOCATIONS.LIST><NAME>S1</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>-1000</AMOUNT></BILLALLOCATIONS.LIST>
            </LEDGERENTRIES.LIST>
            <LEDGERENTRIES.LIST><LEDGERNAME>Sales</LEDGERNAME><AMOUNT>1000</AMOUNT></LEDGERENTRIES.LIST>
        </VOUCHER>
    </ENVELOPE>"#;
    for (date, expected) in [("2026-06-30", StatusCode::OK), ("2026-07-01", StatusCode::CONFLICT)] {
        let run = id(&u.post(&path, json!({"source":"tally", "cutover":date})).await);
        let preview = u.post(&format!("{path}/{run}/tally"), json!({"xml":xml})).await;
        let (status, result) = u.call("POST", &format!("{path}/{run}/import"), Some(json!({}))).await;
        let books = check_books(u, &co.base, date, "opening receivables", Expect::default()).await;
        assert_eq!(books.get("1100"), dec("1000"));
        assert_eq!(status, expected, "{result}");
        assert_eq!(preview["report"]["blocking"].as_array().unwrap().is_empty(), expected == StatusCode::OK);
    }
    check_vat(u, &co.base, "2026-04-01", "2026-06-30", "imported sales stay out of VAT").await;
}

/// Stripe as the Payment Links flow uses it: one link, paid by the sessions in `paid`.
async fn fake_stripe(paid: Arc<Mutex<Vec<Value>>>) -> String {
    let stripe = axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri| {
        let paid = paid.clone();
        async move {
            let body = match (method.as_str(), uri.path()) {
                ("GET", "/v1/checkout/sessions") => json!({ "data": paid.lock().unwrap().clone(), "has_more": false }),
                ("POST", "/v1/prices") => json!({ "id": "price_1" }),
                ("POST", "/v1/payment_links") => json!({ "id": "plink_1", "url": "https://buy.stripe.com/test_1" }),
                ("POST", p) if p.starts_with("/v1/payment_links/") => json!({ "id": "plink_1", "active": false }),
                _ => json!({ "data": [] }),
            };
            axum::Json(body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, stripe).await.unwrap() });
    url
}

/// Sets the dates of a draft (as the editor would) and issues it.
async fn issue_on(u: &mut User, base: &str, doc: &str, issue_date: &str) -> Value {
    let url = format!("{base}/invoices/{doc}");
    let mut d = u.get(&url).await;
    d["issue_date"] = json!(issue_date);
    d["due_date"] = json!("2026-12-31");
    u.put(&url, d).await;
    u.post(&format!("{url}/issue"), json!({})).await
}

/// `n` serial numbers `SGS26-<from>`… as lot lines.
fn serials(from: u32, n: u32) -> Value {
    json!((from..from + n).map(|i| json!({ "lot": format!("SGS26-{i:04}"), "quantity": "1" })).collect::<Vec<_>>())
}

/// A bank statement (semicolon CSV, day-first dates) with running balances from `opening`.
fn statement(opening: Decimal, lines: &[(&str, &str, &str, &str)]) -> (String, Decimal) {
    let mut bal = opening;
    let mut csv = "Emirates NBD Account Statement\nAccount;AE950210000000693123456\n\n\
                   Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n"
        .to_string();
    for (date, text, reference, amount) in lines {
        let a = dec(amount);
        bal += a;
        let (debit, credit) =
            if a < Decimal::ZERO { ((-a).to_string(), String::new()) } else { (String::new(), a.to_string()) };
        csv += &format!("{date};{text};{reference};{debit};{credit};{bal}\n");
    }
    (csv, bal)
}

/// The statement line with reference `r`.
async fn line(u: &mut User, bank: &str, account: &str, r: &str) -> String {
    let lines = u.get(&format!("{bank}/transactions?account_id={account}&limit=500")).await;
    id(lines["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["reference"] == r)
        .unwrap_or_else(|| panic!("{r}: {lines}")))
}

async fn kit_component(u: &mut User, base: &str, name: &str) -> String {
    let path = format!("{base}/items");
    let item = id(&u
        .post(&path, json!({"name":name,"item_type":"G","unit_code":"H87","price":"25","cost":"10","track_stock":true}))
        .await);
    u.post(
        &format!("{path}/{item}/movements"),
        json!({"kind":"opening","date":"2026-03-01","quantity":"10","unit_cost":"10"}),
    )
    .await;
    item
}

async fn kit_order(u: &mut User, base: &str) -> (String, String, Value) {
    let customer = id(&u
        .post(
            &format!("{base}/customers"),
            json!({"kind":"business","name":"Oasis","legal_name":"Oasis LLC","trn":"100765432100003",
        "address":{"street":"Khalifa St","city":"Abu Dhabi","emirate":"AUH","country":"AE"}}),
        )
        .await);
    let a = kit_component(u, base, "First part").await;
    let kit = id(&u
        .post(
            &format!("{base}/items"),
            json!({"name":"Gift pack","item_type":"G","unit_code":"H87","price":"50","track_stock":false,
        "components":[{"item_id":a,"quantity":"2"}]}),
        )
        .await);
    let body = json!({"customer_id":customer,"issue_date":"2026-03-02","currency":"AED","payment_means":"30",
        "transaction_flags":"00000000","lines":[{"item_id":kit,"description":"Gift pack","item_type":"G","hs_code":"480256","quantity":"2",
        "unit_code":"H87","unit_price":"50","tax_category":"S"}]});
    (a, format!("{base}/items/{kit}"), body)
}

async fn return_kits(u: &mut User, base: &str, invoice: &str, qty: &str) -> Value {
    let mut cn = u.post(&format!("{base}/invoices/{invoice}/credit-note"), json!({})).await;
    let path = format!("{base}/invoices/{}", id(&cn));
    cn["issue_date"] = json!("2026-03-06");
    cn["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    cn["lines"][0]["quantity"] = json!(qty);
    u.put(&path, cn).await;
    u.post(&format!("{path}/issue"), json!({})).await
}

async fn on_hand(u: &mut User, base: &str, item: &str) -> Decimal {
    d(&u.get(&format!("{base}/items/{item}")).await["stock"]["on_hand"])
}

#[tokio::test]
async fn returns_use_the_sold_kit_after_its_definition_is_removed() {
    let Some(mut co) = Co::start("Ali", profile("Kit Trading LLC", "تجارة", "100123456700003")).await else {
        return;
    };
    let (u, base) = (&mut co.owner, &co.base);
    let (a, kit, mut invoice) = kit_order(u, base).await;
    invoice["kind"] = json!("invoice");
    let inv = id(&u.post(&format!("{base}/invoices"), invoice).await);
    u.post(&format!("{base}/invoices/{inv}/issue"), json!({})).await;
    assert_eq!(on_hand(u, base, &a).await, dec("6"));
    let mut item = u.get(&kit).await;
    item["components"] = json!([]);
    u.put(&kit, item).await;
    return_kits(u, base, &inv, "2").await;
    assert_eq!(on_hand(u, base, &a).await, dec("10"));
    let t = check_books(u, base, "2026-03-06", "kit returned after edit", Expect::default()).await;
    assert_eq!((t.get("1200"), t.get("5000")), (dec("100"), Decimal::ZERO));
}

#[tokio::test]
async fn returns_follow_each_kit_delivery_on_a_combined_invoice() {
    let Some(mut co) = Co::start("Ali", profile("Gift Trading LLC", "تجارة", "100123456700003")).await else {
        return;
    };
    let (u, base) = (&mut co.owner, &co.base);
    let (a, kit, order) = kit_order(u, base).await;
    let b = kit_component(u, base, "Second part").await;
    let orders = format!("{base}/sales-orders");
    let path = format!("{orders}/{}", id(&u.post(&orders, order).await));
    u.post(&format!("{path}/status"), json!({"status":"confirmed"})).await;
    let deliver = |date: &str| json!({"date":date,"deliver":true,"lines":[{"line":0,"quantity":"1"}]});
    u.post(&format!("{path}/deliver"), deliver("2026-03-03")).await;
    let mut item = u.get(&kit).await;
    item["components"] = json!([{"item_id":b,"quantity":"3"}]);
    u.put(&kit, item).await;
    // Same day: one invoice bills deliveries of one date of supply (VAT Decree-Law Art. 25).
    u.post(&format!("{path}/deliver"), deliver("2026-03-03")).await;
    let inv = id(&u.post(&format!("{path}/invoice"), json!({})).await);
    let issued = issue_on(u, base, &inv, "2026-03-05").await;
    assert_eq!(d(&issued["totals"]["tax_inclusive"]), dec("105"));
    assert_eq!((on_hand(u, base, &a).await, on_hand(u, base, &b).await), (dec("8"), dec("7")));
    // Half a unit from the second delivery is included in each credit.
    return_kits(u, base, &inv, "1.5").await;
    assert_eq!((on_hand(u, base, &a).await, on_hand(u, base, &b).await), (dec("10"), dec("8.5")));
    return_kits(u, base, &inv, "0.5").await;
    assert_eq!((on_hand(u, base, &a).await, on_hand(u, base, &b).await), (dec("10"), dec("10")));
    let t = check_books(u, base, "2026-03-06", "mixed kits returned", Expect::default()).await;
    assert_eq!((t.get("1200"), t.get("5000")), (dec("200"), Decimal::ZERO));
}

#[tokio::test]
async fn same_day_transfers_carry_cost_in_execution_order() {
    let Some(mut co) = Co::start("Ali", profile("Stock LLC", "مخزون", "100123456700003")).await else { return };
    let (u, base) = (&mut co.owner, &co.base);
    let locations = format!("{base}/stock/locations");
    let a = id(&u.get(&locations).await["locations"][0]);
    let b = id(&u.post(&locations, json!({"name":"Shop"})).await);
    let c = id(&u.post(&locations, json!({"name":"Outlet"})).await);
    u.put(&format!("{base}/stock/options"), json!({"location_costing_from":"2026-03-01"})).await;
    let item = id(&u
        .post(
            &format!("{base}/items"),
            json!({"name":"Part","item_type":"G","unit_code":"H87","price":"300","track_stock":true}),
        )
        .await);
    let moves = format!("{base}/items/{item}/movements");
    for (loc, cost) in [(&a, "200"), (&b, "100")] {
        u.post(&moves, json!({"kind":"opening","location_id":loc,"date":"2026-03-01","quantity":"1","unit_cost":cost}))
            .await;
    }
    u.post(&moves, json!({"kind":"adjustment","location_id":b,"date":"2026-03-02","quantity":"-1","reason":"Damaged"}))
        .await;
    let transfers = format!("{base}/stock/transfers");
    let draft = |from: &str, to: &str| json!({"from_location_id":from,"to_location_id":to,"lines":[{"item_id":item,"quantity":"1"}]});
    let bc = id(&u.post(&transfers, draft(&b, &c)).await);
    let ab = id(&u.post(&transfers, draft(&a, &b)).await);
    for tr in [&ab, &bc] {
        for step in ["send", "receive"] {
            u.post(&format!("{transfers}/{tr}/{step}"), json!({"date":"2026-03-03"})).await;
        }
    }
    let val = u.get(&format!("{base}/stock/valuation?date=2026-03-03&location={c}")).await;
    assert_eq!(d(&val["total_value"]), dec("200"));
    let t = check_books(u, base, "2026-03-03", "two same-day transfers", Expect::default()).await;
    assert_eq!((t.get("1200"), t.get("5000"), t.get("5100")), (dec("200"), Decimal::ZERO, dec("100")));
}

#[tokio::test]
async fn trading_company_month() {
    let paid = Arc::new(Mutex::new(Vec::new()));
    let stripe = fake_stripe(paid.clone()).await;
    let Some(mut co) = Co::start_with(
        "عائشة المنصوري",
        profile(
            "Al Noor Electronics & Foodstuff Trading LLC",
            "النور للإلكترونيات وتجارة المواد الغذائية ذ.م.م",
            "100123456700003",
        ),
        |cfg| {
            cfg.stripe_api_url = stripe;
            cfg.plugins.key = None; // Stripe Payment Links (one completed session pays the link)
        },
    )
    .await
    else {
        return;
    };
    let base = co.base.clone();
    let today = today().to_string();
    let bank = co.p("bank");
    let stock = co.p("stock");

    // --- Phase 0: the company, its team and opening balances (31 October) -----------------------------------
    co.owner
        .put(
            &co.p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    // Khalid approves payments; Omar keeps the books but only views the bank; Fatima audits, without sales.
    let mut khalid = co.member("خالد الهاشمي", "admin", None).await;
    let mut omar = co.member("عمر حداد", "accountant", Some(json!({ "bank": "view" }))).await;
    let mut fatima = co.member("فاطمة الزهراء", "viewer", Some(json!({ "sales": "none" }))).await;
    let restricted = fatima.fails(StatusCode::FORBIDDEN, "GET", &co.p("invoices"), None).await;
    assert_eq!(restricted["error"], "area_restricted");
    fatima.get(&co.p("ledger/reports/trial-balance")).await;

    let acc = co
        .owner
        .post(
            &format!("{bank}/accounts"),
            json!({ "name": "Emirates NBD Current", "bank": "Emirates NBD", "iban": "AE950210000000693123456",
                    "bic": "EBILAEAD", "opening_balance": "150000", "opening_date": "2026-11-01" }),
        )
        .await;
    let (acc_id, acc_code) = (id(&acc), acc["ledger_code"].as_str().unwrap().to_string());
    co.owner
        .post(
            &co.p("ledger/journals"),
            json!({ "date": "2026-10-31", "memo": "Opening balance: paid-up capital",
                    "lines": [{ "account": acc_code, "debit": "150000" }, { "account": "3000", "credit": "150000" }] }),
        )
        .await;
    let item = |name: &str, desc: &str, sku: &str, hs: &str, price: &str, cost: &str, tracking: &str| {
        json!({ "name": name, "description": desc, "sku": sku, "item_type": "G", "unit_code": "H87", "price": price,
                "hs_code": hs, "cost": cost, "track_stock": true, "tracking": tracking, "tax_category": "S" })
    };
    let phone = id(&omar
        .post(
            &co.p("items"),
            item(
                "Samsung Galaxy S26 256GB",
                "Samsung Galaxy S26 256GB هاتف",
                "SGS26",
                "851713",
                "3500",
                "2400",
                "serial",
            ),
        )
        .await);
    let dates = id(&omar
        .post(
            &co.p("items"),
            item("Medjool dates 5 kg", "تمر مجدول ممتاز 5 كغ", "MDJ5", "080410", "120", "70", "batch"),
        )
        .await);
    let charger = id(&omar
        .post(
            &co.p("items"),
            item("USB-C charger 45W", "شاحن USB-C بقوة 45 واط", "CHG45", "850440", "45", "20", "none"),
        )
        .await);
    omar.post(
        &co.p(&format!("items/{dates}/movements")),
        json!({ "kind": "opening", "date": "2026-10-31", "quantity": "300", "unit_cost": "70",
                "lots": [{ "lot": "DT-2610", "quantity": "300", "expiry": "2029-10-31" }] }),
    )
    .await;
    omar.post(
        &co.p(&format!("items/{charger}/movements")),
        json!({ "kind": "opening", "date": "2026-10-31", "quantity": "100", "unit_cost": "20" }),
    )
    .await;
    let espresso = id(&omar
        .post(
            &co.p("items"),
            item(
                "De'Longhi Dedica espresso machine",
                "ماكينة إسبريسو ديلونجي",
                "DLD685",
                "851671",
                "1900",
                "1200",
                "none",
            ),
        )
        .await);
    let customer = |name: &str, ar: &str, trn: Option<&str>, city: &str, emirate: Option<&str>, country: &str| {
        json!({ "kind": "business", "name": name, "legal_name": name, "legal_name_ar": ar, "trn": trn, "tin": trn.map(|t| &t[..10]), "email": "ap@example.ae",
                "address": { "street": "King Faisal Rd", "city": city, "emirate": emirate, "region": city, "country": country } })
    };
    let oasis = id(&omar
        .post(
            &co.p("customers"),
            customer(
                "Oasis Trading Est",
                "مؤسسة الواحة للتجارة",
                Some("100765432100003"),
                "Abu Dhabi",
                Some("AUH"),
                "AE",
            ),
        )
        .await);
    let horizon = id(&omar
        .post(
            &co.p("customers"),
            customer("Gulf Horizon Trading Co", "شركة الأفق الخليجي للتجارة", None, "Riyadh", None, "SA"),
        )
        .await);
    check_books(&mut omar, &base, &today, "opening balances", Expect::default()).await;

    // --- Phase 1: purchase order → receipt with serials → landed costs (owed until billed) -------------------
    let samsung = omar
        .post(
            &co.p("suppliers"),
            json!({ "name": "Samsung Gulf Electronics FZE", "trn": "100345678900003", "email": "ar@samsung-gulf.ae",
                    "country": "AE", "iban": "AE580260001015333439201", "bic": "EBILAEAD" }),
        )
        .await;
    let po = omar
        .post(
            &co.p("purchase-orders"),
            json!({ "supplier": { "name": "Samsung Gulf Electronics FZE", "trn": "100345678900003", "email": "ar@samsung-gulf.ae" },
                    "issue_date": "2026-11-01", "expected_date": "2026-11-02", "currency": "AED",
                    "lines": [{ "item_id": phone, "description": "Samsung Galaxy S26 256GB", "quantity": "10", "unit_code": "H87",
                                "unit_price": "2400", "tax_category": "S" }] }),
        )
        .await;
    let po_url = co.p(&format!("purchase-orders/{}", id(&po)));
    omar.post(&format!("{po_url}/mark-sent"), json!({})).await;
    omar.post(
        &format!("{po_url}/receive"),
        json!({ "date": "2026-11-02", "lines": [{ "line": 0, "quantity": "10", "lots": serials(1, 10) }] }),
    )
    .await;
    let unbilled = |x: &str| Expect { unbilled: dec(x), ..Expect::default() };
    check_books(&mut omar, &base, &today, "goods received, not billed", unbilled("24000")).await;

    // Freight to bring them in (paid from the bank on its date) goes into their cost.
    let freight = id(&omar
        .post(
            &co.p("expenses"),
            json!({ "date": "2026-11-04", "supplier_name": "Aramex Emirates LLC", "supplier_trn": "100456789000003",
                    "document_number": "AWB-55231", "description": "Inbound freight, Jebel Ali → Al Quoz", "category": "other",
                    "currency": "AED", "net_amount": "400", "vat_amount": "20", "treatment": "standard" }),
        )
        .await);
    let receipts = omar.get(&format!("{stock}/receipts")).await;
    let receipt =
        receipts["receipts"].as_array().unwrap().iter().find(|r| r["item_id"] == phone.as_str()).unwrap().clone();
    let lc = omar
        .post(
            &format!("{stock}/landed-costs"),
            json!({ "expense_id": freight, "charge": "freight", "method": "quantity", "movement_ids": [receipt["movement_id"]] }),
        )
        .await;
    assert_eq!(lc["lines"][0]["amount"], "400.00", "{lc}");
    check_books(&mut omar, &base, &today, "landed costs", unbilled("24000")).await;

    // --- Phase 2: quote → sales order → deposit (2400) ----------------------------------------------------------
    let order_lines = json!([
        { "description": "Samsung Galaxy S26 256GB", "item_type": "G", "hs_code": "851713", "quantity": "10", "unit_code": "H87",
          "unit_price": "3500", "tax_category": "S", "item_id": phone },
        { "description": "Medjool dates 5 kg", "item_type": "G", "hs_code": "080410", "quantity": "200", "unit_code": "H87",
          "unit_price": "120", "tax_category": "S", "item_id": dates },
        { "description": "Device setup and staff training", "item_type": "S", "quantity": "1", "unit_code": "C62",
          "unit_price": "1500", "tax_category": "S" }
    ]);
    let quote = omar
        .post(
            &co.p("quotes"),
            json!({ "customer_id": oasis, "issue_date": "2026-11-02", "due_date": "2026-11-30", "currency": "AED",
                    "payment_means": "30", "transaction_flags": "00000000", "lines": order_lines }),
        )
        .await;
    let so = omar.post(&co.p(&format!("quotes/{}/order", id(&quote))), json!({})).await["order_id"]
        .as_str()
        .unwrap()
        .to_string();
    let o = co.p(&format!("sales-orders/{so}"));
    omar.post(&format!("{o}/status"), json!({ "status": "confirmed" })).await;
    let dep = omar.post(&format!("{o}/deposit"), json!({ "percent": "20" })).await["invoice_id"]
        .as_str()
        .unwrap()
        .to_string();
    let dep_doc = issue_on(&mut omar, &base, &dep, "2026-11-03").await;
    assert_eq!(
        (dep_doc["totals"]["tax_exclusive"].as_str(), dep_doc["totals"]["tax_inclusive"].as_str()),
        (Some("12100.00"), Some("12705.00"))
    );
    check_books(&mut omar, &base, &today, "deposit invoiced", unbilled("24000")).await;

    // --- Phase 3: partial deliveries with serials and batches → invoices -----------------------------------------
    let dn1 = omar
        .post(
            &format!("{o}/deliver"),
            json!({ "date": "2026-11-05", "deliver": true, "lines": [
                { "line": 0, "quantity": "6", "lots": serials(1, 6) },
                { "line": 1, "quantity": "120", "lots": [{ "lot": "DT-2610", "quantity": "120" }] } ] }),
        )
        .await;
    assert_eq!(dn1["status"], "delivered", "{dn1}");
    let inv1 = omar.post(&format!("{o}/invoice"), json!({})).await["invoice_id"].as_str().unwrap().to_string();
    let inv1_doc = issue_on(&mut omar, &base, &inv1, "2026-11-06").await;
    // 6 × 3,500 + 120 × 120 + 1,500 − 12,100 advance = 24,800 net.
    assert_eq!(inv1_doc["totals"]["tax_inclusive"], "26040.00", "{inv1_doc}");
    assert_eq!(inv1_doc["supply_date"], "2026-11-05");
    check_books(&mut omar, &base, &today, "first delivery invoiced", unbilled("24000")).await;

    let dn2 = omar
        .post(
            &format!("{o}/deliver"),
            json!({ "date": "2026-11-12", "deliver": true, "lines": [
                { "line": 0, "quantity": "4", "lots": serials(7, 4) },
                { "line": 1, "quantity": "80", "lots": [{ "lot": "DT-2610", "quantity": "80" }] } ] }),
        )
        .await;
    assert_eq!(dn2["status"], "delivered", "{dn2}");
    let inv2 = omar.post(&format!("{o}/invoice"), json!({})).await["invoice_id"].as_str().unwrap().to_string();
    let inv2_doc = issue_on(&mut omar, &base, &inv2, "2026-11-13").await;
    assert_eq!(inv2_doc["totals"]["tax_inclusive"], "24780.00", "{inv2_doc}");
    let order = omar.get(&o).await;
    assert_eq!((order["delivered"].as_str(), order["invoiced"].as_str()), (Some("full"), Some("full")), "{order}");
    check_books(&mut omar, &base, &today, "order delivered and invoiced", unbilled("24000")).await;

    // --- Phase 4: the supplier's bill (paid later through a batch) --------------------------------------------
    let billed =
        omar.post(&format!("{po_url}/bill"), json!({ "date": "2026-11-08", "document_number": "SGE-INV-7781" })).await;
    let bill = id(&billed["expense"]);
    let bill_url = co.p(&format!("expenses/{bill}"));
    let mut b = omar.get(&bill_url).await;
    (b["paid_at"], b["payment_method"]) = (json!("2030-12-31"), json!("bank_transfer"));
    let b = omar.put(&bill_url, b).await;
    assert_eq!(b["totals"]["total_aed"], "25200.00");
    check_books(&mut omar, &base, &today, "supplier bill", Expect::default()).await;

    // Espresso machines from Italy, in EUR: received at the order's rate, billed (reverse charge), paid later.
    let eur = omar
        .post(
            &co.p("purchase-orders"),
            json!({ "supplier": { "name": "De'Longhi Appliances S.r.l.", "country": "IT", "email": "export@delonghi.it" },
                    "issue_date": "2026-11-09", "currency": "EUR", "exchange_rate": "4.0123",
                    "lines": [{ "item_id": espresso, "description": "De'Longhi Dedica EC685", "quantity": "5", "unit_code": "H87",
                                "unit_price": "300", "tax_category": "S" }] }),
        )
        .await;
    let eur_url = co.p(&format!("purchase-orders/{}", id(&eur)));
    omar.post(&format!("{eur_url}/mark-sent"), json!({})).await;
    omar.post(&format!("{eur_url}/receive"), json!({ "date": "2026-11-14", "receive_all": true })).await;
    check_books(&mut omar, &base, &today, "EUR goods received", unbilled("6018.45")).await;
    // The bill takes the rate of its day of supply (Decree-Law Art. 69). In this example the order rate still holds.
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate) \
                 VALUES ('cbuae', '2026-11-14', 'EUR', 'AED', 4.0123) ON CONFLICT DO NOTHING",
    )
    .execute(&co.db)
    .await
    .unwrap();
    let billed =
        omar.post(&format!("{eur_url}/bill"), json!({ "date": "2026-11-15", "document_number": "DL-2026-8841", "supply_date":"2026-11-14", "permit_no":"DXB-8841" })).await;
    assert_eq!(
        (billed["expense"]["treatment"].as_str(), billed["expense"]["vat_amount"].as_str()),
        (Some("import_goods"), Some("75.00"))
    );
    assert_eq!(billed["expense"]["fx_source"]["date"], "2026-11-14");
    assert_eq!(billed["expense"]["customs"], "reverse_charge");
    assert_eq!(billed["expense"]["permit_no"], "DXB-8841");
    let eur_bill = co.p(&format!("expenses/{}", id(&billed["expense"])));
    let mut b = omar.get(&eur_bill).await;
    (b["paid_at"], b["payment_method"]) = (json!("2030-12-31"), json!("bank_transfer"));
    omar.put(&eur_bill, b).await;
    check_books(&mut omar, &base, &today, "EUR bill", Expect::default()).await;

    // --- Phase 5: a USD export (zero rated) and its credit note; a USD purchase (reverse charge) --------------
    let usd = omar
        .post(
            &co.p("invoices"),
            json!({ "kind": "invoice", "customer_id": horizon, "issue_date": "2026-11-18", "due_date": "2026-12-18",
                    "currency": "USD", "exchange_rate": "3.6725", "payment_means": "30", "transaction_flags": "00000001",
                    "lines": [{ "description": "USB-C charger 45W", "item_type": "G", "hs_code": "850440", "quantity": "60",
                                "unit_code": "H87", "unit_price": "12", "tax_category": "Z", "item_id": charger }] }),
        )
        .await;
    let usd_id = id(&usd);
    omar.post(&co.p(&format!("invoices/{usd_id}/issue")), json!({})).await;
    let cn = omar.post(&co.p(&format!("invoices/{usd_id}/credit-note")), json!({})).await;
    let cn_url = co.p(&format!("invoices/{}", id(&cn)));
    let mut c = cn.clone();
    c["issue_date"] = json!("2026-11-25");
    c["credit_note"]["reason_code"] = json!("DL8.61.1.C");
    c["lines"] = json!([{ "description": "Volume discount 10%", "item_type": "G", "hs_code": "850440", "quantity": "1",
                          "unit_code": "H87", "unit_price": "72", "tax_category": "Z" }]);
    omar.put(&cn_url, c).await;
    omar.post(&format!("{cn_url}/issue"), json!({})).await;
    omar.post(
        &co.p("expenses"),
        json!({ "date": "2026-11-10", "supplier_name": "Shopify International Ltd", "supplier_country": "IE",
                "document_number": "SHOP-118822", "description": "Online store subscription", "category": "software",
                "currency": "USD", "exchange_rate": "3.6725", "net_amount": "299", "vat_amount": "14.95",
                "treatment": "reverse_charge" }),
    )
    .await;
    check_books(&mut omar, &base, &today, "USD sale, credit note and purchase", Expect::default()).await;

    // --- Phase 6: a return (serial back in stock), credit applied; the online payment ------------------------------
    let ret = omar.post(&co.p(&format!("invoices/{inv1}/credit-note")), json!({})).await;
    let ret_url = co.p(&format!("invoices/{}", id(&ret)));
    let mut r = ret.clone();
    r["issue_date"] = json!("2026-11-09");
    r["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    let phone_line = r["lines"].as_array().unwrap().iter().find(|l| l["item_id"] == phone.as_str()).unwrap().clone();
    let mut back = phone_line.clone();
    back["quantity"] = json!("1");
    back["lots"] = json!([{ "lot": "SGS26-0003", "quantity": "1" }]);
    let mut boxes = r["lines"].as_array().unwrap().iter().find(|l| l["item_id"] == dates.as_str()).unwrap().clone();
    boxes["quantity"] = json!("2");
    boxes["lots"] = json!([{ "lot": "DT-2610", "quantity": "2" }]);
    r["lines"] = json!([back, boxes]);
    omar.put(&ret_url, r).await;
    let returned = omar.post(&format!("{ret_url}/issue"), json!({})).await;
    assert_eq!(returned["totals"]["tax_inclusive"], "3927.00", "{returned}");
    let trace = omar.get(&format!("{stock}/lots/trace?item_id={phone}&lot=SGS26-0003")).await;
    assert_eq!(trace["on_hand"], "1", "the returned phone is back: {trace}");
    let trace = omar.get(&format!("{stock}/lots/trace?item_id={dates}&lot=DT-2610")).await;
    assert_eq!(trace["on_hand"], "102", "300 − 200 delivered + 2 returned: {trace}");
    // Issued against an unpaid invoice, the credit note settles that much of it.
    assert_eq!(returned["payments"][0]["applied_with"], inv1.as_str(), "{returned}");
    assert_eq!(omar.get(&co.p(&format!("invoices/{inv1}"))).await["totals"]["due"], "22113.00");

    co.owner.put(&co.p("payment-settings"), json!({ "provider": "stripe", "secret_key": "rk_test_123" })).await;
    let link = omar.post(&co.p(&format!("invoices/{inv2}/payment-link")), json!({})).await;
    assert_eq!(link["online_payment"]["active"], true, "{link}");
    paid.lock()
        .unwrap()
        .push(json!({ "id": "cs_1", "payment_link": "plink_1", "payment_status": "paid", "status": "complete",
        "amount_total": 2_478_000, "currency": "aed", "payment_intent": "pi_1", "created": 1_794_823_200 }));
    assert_eq!(omar.post(&co.p("payments/sync"), json!({})).await["recorded"], 1);
    let inv2_paid = omar.get(&co.p(&format!("invoices/{inv2}"))).await;
    assert_eq!(
        (inv2_paid["payment_status"].as_str(), inv2_paid["payments"][0]["date"].as_str()),
        (Some("paid"), Some("2026-11-16"))
    );
    check_books(&mut omar, &base, &today, "return and online payment", Expect::default()).await;

    // --- Phase 7: stock count with a shortage --------------------------------------------------------------
    let main = omar.get(&format!("{stock}/locations")).await["locations"][0]["id"].as_str().unwrap().to_string();
    let count = omar
        .post(&format!("{stock}/counts"), json!({ "location_id": main, "date": "2026-11-26", "item_ids": [charger] }))
        .await;
    assert_eq!(count["lines"][0]["expected"], "40", "{count}");
    let count_url = format!("{stock}/counts/{}", id(&count));
    omar.put(&count_url, json!({ "lines": [{ "item_id": charger, "counted": "38" }] })).await;
    omar.post(&format!("{count_url}/submit"), json!({})).await;
    omar.fails(StatusCode::FORBIDDEN, "POST", &format!("{count_url}/approve"), Some(json!({}))).await;
    khalid.post(&format!("{count_url}/approve"), json!({})).await;
    let t = check_books(&mut omar, &base, &today, "stock count", Expect::default()).await;
    assert_eq!(t.get("5100"), dec("40"), "two chargers short at AED 20");

    // --- Phase 8: the November statement, reconciled (Omar only views the bank) ------------------------------
    let (csv, closing) = statement(
        dec("150000"),
        &[
            ("03/11/2026", "TT FROM OASIS TRADING EST ADVANCE", "TT-1103", "12705.00"),
            ("04/11/2026", "ARAMEX EMIRATES AWB-55231", "DD-1104", "-420.00"),
            ("10/11/2026", "SHOPIFY* SUBSCRIPTION USD 299.00", "CARD-1110", "-1098.08"),
            ("17/11/2026", "STRIPE PAYOUT PO-8812", "STR-1117", "24780.00"),
            ("20/11/2026", "TT FROM OASIS TRADING EST INV", "TT-1120", "22113.00"),
            ("30/11/2026", "MONTHLY ACCOUNT FEE", "FEE-1130", "-52.50"),
        ],
    );
    let import = json!({ "content": csv, "filename": "enbd-november.csv" });
    let denied = omar
        .fails(StatusCode::FORBIDDEN, "POST", &format!("{bank}/accounts/{acc_id}/import"), Some(import.clone()))
        .await;
    assert_eq!(denied["error"], "area_restricted");
    let imported = co.owner.post(&format!("{bank}/accounts/{acc_id}/import"), import).await;
    assert_eq!(imported["imported"], 6, "{imported}");
    let m = |kind: &str, id: &str| json!({ "links": [{ "kind": kind, "id": id }] });
    for (r, body) in
        [("TT-1103", m("invoice", &dep)), ("DD-1104", m("expense", &freight)), ("TT-1120", m("invoice", &inv1))]
    {
        let l = line(&mut co.owner, &bank, &acc_id, r).await;
        co.owner.post(&format!("{bank}/transactions/{l}/match"), body).await;
    }
    let shopify = co.owner.get(&co.p("expenses")).await;
    let shopify = id(shopify.as_array().unwrap().iter().find(|e| e["document_number"] == "SHOP-118822").unwrap());
    let l = line(&mut co.owner, &bank, &acc_id, "CARD-1110").await;
    co.owner.post(&format!("{bank}/transactions/{l}/match"), m("expense", &shopify)).await;
    // The card payment was booked when Stripe reported it: the payout is already in the books.
    let l = line(&mut co.owner, &bank, &acc_id, "STR-1117").await;
    co.owner.post(&format!("{bank}/transactions/{l}/ignore"), json!({ "ignored": true })).await;
    let l = line(&mut co.owner, &bank, &acc_id, "FEE-1130").await;
    co.owner
        .post(&format!("{bank}/transactions/{l}/categorise"), json!({ "account": "7100", "note": "Account fee" }))
        .await;
    assert_eq!(closing, dec("208027.42"));
    check_bank(&mut omar, &base, &acc_id, &today, closing, "November reconciled").await;
    check_books(&mut omar, &base, &today, "November reconciled", Expect::default()).await;

    // --- Phase 9: the November VAT return: prepared, reconciled, approved and filed; the books closed ---------------
    let f = check_vat(&mut omar, &base, "2026-11-01", "2026-11-30", "November VAT").await;
    // Dubai: 12,100 + 24,800 + 23,600 − 3,740 returned = 56,760; export 2,644.20 − 264.42; Shopify services in
    // box 3, imported Italian machines in box 6. Both are self-assessed and recoverable in box 10.
    assert_eq!(vat_box(&f, "1b"), (dec("56760"), dec("2838"), Decimal::ZERO));
    assert_eq!(vat_box(&f, "4").0, dec("2379.78"));
    assert_eq!(vat_box(&f, "3"), (dec("1098.08"), dec("54.90"), Decimal::ZERO));
    assert_eq!(vat_box(&f, "6"), (dec("6018.45"), dec("300.92"), Decimal::ZERO));
    assert_eq!(vat_box(&f, "10").1, dec("355.82"));
    assert_eq!(vat_box(&f, "9").1, dec("1220"), "the phones' bill and the freight");
    assert_eq!(vat_box(&f, "14").1, dec("1618"));
    omar.fails(StatusCode::FORBIDDEN, "POST", &co.p("filings/vat/2026-11-01/approve"), Some(json!({}))).await;
    let filed = file_vat(&mut co.owner, &base, "2026-11-01", "FTA-VAT-202611-0042", "2026-12-10").await;
    assert_eq!(filed["status"], "filed");
    khalid.put(&co.p("ledger/settings"), json!({ "books_closed_until": "2026-11-30" })).await;
    let late = omar
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &co.p("expenses"),
            Some(json!({ "date": "2026-11-28", "supplier_name": "DEWA", "supplier_trn": "100222333444003", "document_number": "DW-1128",
                         "description": "Electricity", "category": "utilities", "currency": "AED", "net_amount": "800",
                         "vat_amount": "40", "treatment": "standard" })),
        )
        .await;
    assert_eq!(late["error"], "period_locked");
    let late = omar
        .fails(
            StatusCode::CONFLICT,
            "POST",
            &co.p(&format!("invoices/{usd_id}/payments")),
            Some(json!({ "date": "2026-11-29", "amount": "100", "method": "30" })),
        )
        .await;
    assert_eq!(late["error"], "period_locked");
    check_books(&mut omar, &base, &today, "VAT filed, books closed", Expect::default()).await;

    // --- Phase 10: the supplier is paid through a batch (maker-checker), the bank shows its debit ---------------
    co.owner.put(&co.p("payment-batches/settings"), json!({ "approval_threshold_aed": "10000" })).await;
    let due = omar.get(&co.p(&format!("payment-batches/bills?account_id={acc_id}"))).await;
    let row = due["bills"].as_array().unwrap().iter().find(|b| b["id"] == bill.as_str()).unwrap().clone();
    assert_eq!(
        (row["amount"].as_str(), row["ready"].as_bool(), row["supplier_id"].as_str()),
        (Some("25200.00"), Some(true), Some(id(&samsung).as_str()))
    );
    let batches = co.p("payment-batches");
    let batch =
        omar.post(&batches, json!({ "account_id": acc_id, "execution_date": today, "expense_ids": [bill] })).await;
    let batch_id = id(&batch);
    assert_eq!(batch["status"], "pending", "above the owner's amount: {batch}");
    omar.fails(StatusCode::FORBIDDEN, "POST", &format!("{batches}/{batch_id}/approve"), None).await;
    khalid.post(&format!("{batches}/{batch_id}/approve"), json!({})).await;
    let (status, xml) = khalid.call("GET", &format!("{batches}/{batch_id}/file?format=pain001"), None).await;
    assert!(status.is_success() && xml.as_str().unwrap().contains("<CtrlSum>25200.00</CtrlSum>"), "{xml}");
    khalid.post(&format!("{batches}/{batch_id}/mark-sent"), json!({})).await;
    check_books(&mut omar, &base, &today, "batch sent, not yet paid", Expect::default()).await;
    let day = today.split('-').rev().collect::<Vec<_>>().join("/");
    let (csv, closing) = statement(closing, &[(&day, "BULK PAYMENT PAY-00001 SAMSUNG GULF", "BULK-1", "-25200.00")]);
    co.owner
        .post(&format!("{bank}/accounts/{acc_id}/import"), json!({ "content": csv, "filename": "enbd-today.csv" }))
        .await;
    let l = line(&mut co.owner, &bank, &acc_id, "BULK-1").await;
    let sugg = co.owner.get(&format!("{bank}/transactions/{l}/suggestions")).await;
    assert_eq!((sugg[0]["kind"].as_str(), sugg[0]["id"].as_str()), (Some("batch"), Some(batch_id.as_str())), "{sugg}");
    co.owner.post(&format!("{bank}/transactions/{l}/match"), m("batch", &batch_id)).await;
    assert_eq!(omar.get(&format!("{batches}/{batch_id}")).await["status"], "paid");
    // Matched by mistake and undone: the bill is owed again, the batch sent; then matched for good.
    co.owner.post(&format!("{bank}/transactions/{l}/reset"), json!({})).await;
    assert_eq!(omar.get(&format!("{batches}/{batch_id}")).await["status"], "sent");
    check_books(&mut omar, &base, &today, "batch match undone", Expect::default()).await;
    co.owner.post(&format!("{bank}/transactions/{l}/match"), m("batch", &batch_id)).await;
    check_bank(&mut omar, &base, &acc_id, &today, closing, "supplier paid").await;
    let t = check_books(&mut omar, &base, &today, "supplier paid", Expect::default()).await;
    assert_eq!(t.get("2000"), dec("-6018.45"), "only the Italian bill is still owed (net: its VAT is self-assessed)");
    assert_eq!(t.get("2400"), Decimal::ZERO, "the advance was deducted in full");
    // What is still open: the Saudi customer's USD 648 at 3.6725.
    assert_eq!(t.get("1100"), dec("2379.78"));
    // December's payments leave the filed November return as it was approved.
    let after = omar.get(&co.p("filings/vat/2026-11-01")).await;
    assert_eq!((after["vat"].clone(), after["changed_since_approval"].as_bool()), (f["vat"].clone(), Some(false)));

    // --- Phase 11: chargers given away as trade samples, a deemed supply (Decree-Law Art. 11) at cost (Art. 37): ----
    // the stock leaves at cost, only the VAT is booked, nothing is owed; its value and VAT are in this month's box 1.
    let gift = omar
        .post(
            &co.p("invoices"),
            json!({ "kind": "invoice", "customer_id": oasis, "issue_date": today, "transaction_flags": "01000000",
                    "lines": [{ "description": "USB-C charger 45W, trade samples (at cost)", "item_type": "G", "hs_code": "850440",
                                "quantity": "10", "unit_code": "H87", "unit_price": "20", "tax_category": "S", "item_id": charger }] }),
        )
        .await;
    let gift = omar.post(&co.p(&format!("invoices/{}/issue", id(&gift))), json!({})).await;
    assert_eq!((gift["deemed"].as_bool(), d(&gift["totals"]["due"])), (Some(true), Decimal::ZERO), "{gift}");
    let given = check_books(&mut omar, &base, &today, "trade samples given away", Expect::default()).await;
    let moved = |code: &str| given.get(code) - t.get(code);
    assert_eq!((moved("7900"), moved("2100"), moved("1100")), (dec("10"), dec("-10"), Decimal::ZERO));
    assert_eq!((moved("5000"), moved("1200"), moved("4000")), (dec("200"), dec("-200"), Decimal::ZERO));
    let now = crate::support::today();
    let (start, end) = (now.replace_day(1).unwrap(), now.replace_day(now.month().length(now.year())).unwrap());
    let f = check_vat(&mut omar, &base, &start.to_string(), &end.to_string(), "deemed supply").await;
    assert_eq!(vat_box(&f, "1b"), (dec("200"), dec("10"), Decimal::ZERO));

    // --- Phase 12: the 28 chargers left written down to net realisable value, half of it reversed (IAS 2.33) ----
    let moves = co.p(&format!("items/{charger}/movements"));
    let nrv = |value: &str| json!({ "kind": "value", "date": today, "value": value, "reason": "NRV review" });
    omar.post(&moves, nrv("-56")).await;
    omar.post(&moves, nrv("28")).await;
    let valued = check_books(&mut omar, &base, &today, "stock written down", Expect::default()).await;
    let moved = |code: &str| valued.get(code) - given.get(code);
    assert_eq!((moved("5100"), moved("1200")), (dec("28"), dec("-28")));
}

struct InternalSale {
    co: Co,
    group: String,
    buyer: String,
    /// The buyer as the seller's customer, and its own customer.
    inside: String,
    outside: String,
    /// The seller's products and the buyer's.
    sources: Vec<String>,
    items: Vec<String>,
}

impl InternalSale {
    /// Each product sells for 100. The two companies have distinct item ids for the same SKU.
    async fn new(costs: &[&str], delivery: bool, bill_date: &str) -> Option<Self> {
        let (a, b) = ("100123456700003", "100765432100003");
        let mut co = Co::start("Owner", profile("Seller LLC", "", a)).await?;
        let seller = &co.base;
        let u = &mut co.owner;
        let buyer = id(&u.post("/api/companies", json!({"profile":profile("Buyer LLC","",b)})).await["company"]);
        let group = id(&u.post("/api/groups", json!({"name":"Trading","companies":[co.cid,buyer]})).await);
        let buyer = format!("/api/companies/{buyer}");
        let contact = |name: &str, trn: &str| {
            json!({"kind":"business","name":name,"legal_name":name,"trn":trn,
            "address":{"street":"Street","city":"Dubai","country":"AE","emirate":"DXB"}})
        };
        let inside = id(&u.post(&format!("{seller}/customers"), contact("Buyer LLC", b)).await);
        let outside = id(&u.post(&format!("{buyer}/customers"), contact("Client LLC", "100999888700003")).await);
        let (mut sources, mut items, mut lines) = (vec![], vec![], vec![]);
        for (i, cost) in costs.iter().enumerate() {
            let item = json!({"name":format!("Scanner {i}"),"sku":format!("SCAN-{i}"),"item_type":"G","unit_code":"H87","hs_code":"847130","price":"100","track_stock":true});
            let a_item = id(&u.post(&format!("{seller}/items"), item.clone()).await);
            items.push(id(&u.post(&format!("{buyer}/items"), item).await));
            u.post(
                &format!("{seller}/items/{a_item}/movements"),
                json!({"date":"2026-03-01","kind":"opening","quantity":"1","unit_cost":cost}),
            )
            .await;
            lines.push(Self::line(&a_item));
            sources.push(a_item);
        }
        let invoices = format!("{seller}/invoices");
        if delivery {
            let notes = format!("{seller}/delivery-notes");
            let note = id(&u
                .post(
                    &notes,
                    json!({"customer_id":inside,"date":"2026-03-02",
                "lines":[{"item_id":lines[0]["item_id"],"quantity":"1"}]}),
                )
                .await);
            u.post(&format!("{notes}/{note}/deliver"), json!({})).await;
            lines[0]["order_line"] = json!({"id":note,"line":0});
        }
        let invoice = id(&u
            .post(
                &invoices,
                json!({"customer_id":inside,"issue_date":"2026-03-02","kind":"invoice",
                "currency":"AED","payment_means":"30","lines":lines}),
            )
            .await);
        let issued = u.post(&format!("{invoices}/{invoice}/issue"), json!({})).await;
        let bill=id(&u.post(&format!("{buyer}/expenses"),json!({"date":bill_date,"supplier_trn":a,"supplier_country":"AE","supplier_name":"Seller LLC",
            "document_number":issued["number"],"description":"Scanners","category":"cost_of_sales","currency":"AED","net_amount":(100*costs.len()).to_string(),"vat_amount":(5*costs.len()).to_string(),
            "treatment":"standard","recoverable_percent":"100","due_date":"2026-04-30"})).await);
        for b_item in &items {
            u.post(
                &format!("{buyer}/items/{b_item}/movements"),
                json!({"date":"2026-03-02","kind":"receipt","quantity":"1","unit_cost":"100","expense_id":bill}),
            )
            .await;
        }
        Some(Self { co, group, buyer, inside, outside, sources, items })
    }

    fn line(item: &str) -> Value {
        json!({"item_id":item,"description":"Scanner","item_type":"G","unit_code":"H87","hs_code":"847130","quantity":"1","unit_price":"100","tax_category":"S"})
    }

    async fn resell(&mut self, i: usize) {
        self.resell_on(i, "2026-04-01").await;
    }

    async fn resell_on(&mut self, i: usize, day: &str) {
        let url = format!("{}/invoices", self.buyer);
        let invoice=id(&self.co.owner.post(&url,json!({"customer_id":self.outside,"issue_date":day,"kind":"invoice","currency":"AED","payment_means":"30",
            "lines":[Self::line(&self.items[i])]})).await);
        self.co.owner.post(&format!("{url}/{invoice}/issue"), json!({})).await;
    }

    async fn profit(&mut self, from: &str, to: &str) -> Decimal {
        let p = self.co.owner.get(&format!("/api/groups/{}/report?kind=pl&from={from}&to={to}", self.group)).await;
        d(&p["totals"].as_array().unwrap().iter().find(|r| r["key"] == "net_profit").unwrap()["total"])
    }

    async fn account(&mut self, to: &str, code: &str) -> Decimal {
        let t = self.co.owner.get(&format!("/api/groups/{}/report?kind=tb&to={to}", self.group)).await;
        assert_eq!(d(&t["totals"][0]["total"]), Decimal::ZERO, "group trial balance");
        t["sections"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["code"] == code)
            .map_or(Decimal::ZERO, |row| d(&row["total"]))
    }
}

#[tokio::test]
async fn intercompany_margin_follows_the_billed_receipt_until_resale() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let (seller, buyer, parent) = (g.co.base.clone(), g.buyer.clone(), g.co.cid.clone());
    let buyer_id = buyer.rsplit('/').next().unwrap().to_string();
    let group = format!("/api/groups/{}", g.group);
    let settings =
        |month: u8| json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":month});
    let tax_group = |from: &str| json!({"parent":parent,"effective_from":from,"ownership":{buyer_id.clone():"100"}});
    let ct_profit = |r: &Value| {
        d(
            &r["schedule"]["profit_or_loss"].as_array().unwrap().iter().find(|l| l["key"] == "net_profit").unwrap()["amount"],
        )
    };
    for member in [&seller, &buyer] {
        g.co.owner.put(&format!("{member}/tax-settings"), settings(12)).await;
    }
    g.co.owner.put(&format!("{group}/tax-group"), tax_group("2026-01-01")).await;
    let tax = format!("{group}/corporate-tax?start=2026-01-01");
    let before = g.co.owner.get(&format!("{group}/report?kind=pl&from=2026-03-01&to=2026-03-31")).await;
    assert_eq!(before["mismatches"], json!([]));
    assert_eq!(g.profit("2026-03-01", "2026-03-31").await, dec("0"));
    let held = g.co.owner.get(&tax).await;
    assert_eq!(d(&held["result"]["accounting_income"]), dec("0"));
    assert_eq!(ct_profit(&held), dec("0"));
    check_books(&mut g.co.owner, &buyer, "2026-03-31", "held", Expect::default()).await;
    g.resell(0).await;
    assert_eq!(g.profit("2026-04-01", "2026-04-30").await, dec("20"));
    assert_eq!(g.profit("2026-03-01", "2026-04-30").await, dec("20"));
    let sold = g.co.owner.get(&tax).await;
    assert_eq!(d(&sold["result"]["accounting_income"]), dec("20"));
    assert_eq!(ct_profit(&sold), dec("20"));
    check_books(&mut g.co.owner, &buyer, "2026-04-30", "sold", Expect::default()).await;
    // With March year ends, the release belongs to the following period. If the
    // group formed only in April the March profit was never eliminated for CT.
    for member in [&seller, &buyer] {
        g.co.owner.put(&format!("{member}/tax-settings"), settings(3)).await;
    }
    let next = format!("{group}/corporate-tax?start=2026-04-01");
    for (from, expected) in [("2025-04-01", "20"), ("2026-04-01", "0")] {
        g.co.owner.put(&format!("{group}/tax-group"), tax_group(from)).await;
        let r = g.co.owner.get(&next).await;
        assert_eq!(d(&r["result"]["accounting_income"]), dec(expected));
        assert_eq!(ct_profit(&r), dec(expected));
        // The released margin counts for the member that sold the goods inside the group (CTGTGR1 example 29).
        let costs = |id: &str| {
            d(&r["members"].as_array().unwrap().iter().find(|m| m["company"] == id).unwrap()["eliminated_costs"])
        };
        assert_eq!((costs(&parent), costs(&buyer_id)), (dec(expected), dec("0")));
    }
    // A buyer that joined a group formed earlier bought the goods before it was a member: a third party's sale, never
    // deferred, so nothing is released on resale either (CT Law Art. 40(9); MD 301/2024 Art. 6(2)).
    let mut joined = tax_group("2025-04-01");
    joined["joined_on"] = json!({ buyer_id.clone(): "2026-04-01" });
    g.co.owner.put(&format!("{group}/tax-group"), joined).await;
    let r = g.co.owner.get(&next).await;
    assert_eq!((d(&r["result"]["accounting_income"]), ct_profit(&r)), (dec("0"), dec("0")), "{}", r["members"]);
}

#[tokio::test]
async fn intercompany_delivery_cost_follows_the_invoice() {
    let Some(mut g) = InternalSale::new(&["80"], true, "2026-03-02").await else { return };
    assert_eq!(g.account("2026-03-31", "1200").await, dec("80"));
    assert_eq!(g.profit("2026-03-01", "2026-03-31").await, dec("0"));
}

#[tokio::test]
async fn intercompany_clearing_waits_for_the_bill() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-04-02").await else { return };
    assert_eq!(g.profit("2026-03-01", "2026-03-31").await, dec("0"));
    assert_eq!(g.profit("2026-04-01", "2026-04-30").await, dec("0"));
    assert_eq!(g.account("2026-04-30", "1200").await, dec("80"));
}

#[tokio::test]
async fn intercompany_write_off_releases_margin_against_the_loss() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    g.co.owner
        .post(
            &format!("{}/items/{}/movements", g.buyer, g.items[0]),
            json!({"date":"2026-04-02","kind":"adjustment","quantity":"-1","reason":"Damaged"}),
        )
        .await;
    assert_eq!(g.account("2026-04-30", "1200").await, dec("0"));
    assert_eq!(g.account("2026-04-30", "5100").await, dec("80"));
    assert_eq!(g.profit("2026-04-01", "2026-04-30").await, dec("-80"));
}

#[tokio::test]
async fn intercompany_write_down_is_limited_to_group_cost() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let path = format!("{}/items/{}/movements", g.buyer, g.items[0]);
    // The local cost is 100. A write-down to zero loses 80 for the group, and a recovery
    // above group cost cannot bring back more than the group's original loss (IAS 2.33-34).
    for (date, change, stock, loss) in
        [("2026-03-10", "-100", "0", "80"), ("2026-03-15", "70", "70", "10"), ("2026-03-20", "20", "80", "0")]
    {
        g.co.owner.post(&path, json!({"date":date,"kind":"value","value":change,"reason":"NRV review"})).await;
        assert_eq!(g.account(date, "1200").await, dec(stock));
        assert_eq!(g.account(date, "5100").await, dec(loss));
        assert_eq!(g.profit("2026-03-01", date).await, -dec(loss));
    }
    g.resell(0).await;
    assert_eq!(g.account("2026-04-30", "1200").await, Decimal::ZERO);
    assert_eq!(g.profit("2026-04-01", "2026-04-30").await, dec("20"));
}

/// The buyer resells the scanner the day before its receipt from the other member is recorded: nothing is left in the
/// group's stock, and the group earned 100 - 80, also in its Tax Group.
#[tokio::test]
async fn intercompany_goods_resold_before_their_receipt_leave_nothing() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let settings = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12});
    for base in [&g.buyer, &g.co.base] {
        g.co.owner.put(&format!("{base}/tax-settings"), settings.clone()).await;
    }
    let url = format!("/api/groups/{}", g.group);
    let buyer = g.buyer.rsplit('/').next().unwrap();
    let tax_group = json!({"parent":g.co.cid,"effective_from":"2026-01-01","ownership":{(buyer):"100"}});
    g.co.owner.put(&format!("{url}/tax-group"), tax_group).await;
    g.resell_on(0, "2026-03-01").await;
    assert_eq!(g.account("2026-03-31", "1200").await, Decimal::ZERO);
    assert_eq!(g.account("2026-03-31", "5000").await, dec("80"));
    assert_eq!(g.profit("2026-03-01", "2026-03-31").await, dec("20"));
    let r = g.co.owner.get(&format!("{url}/corporate-tax?start=2026-01-01")).await;
    assert_eq!(d(&r["result"]["accounting_income"]), dec("20"));
}

/// A scanner that cost the group 80 is bought inside it for 100 and made into a desk sold at 150: the group earns 70, also in
/// its Tax Group, and holds nothing.
#[tokio::test]
async fn intercompany_goods_made_into_others_release_their_margin() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let settings = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12});
    for base in [&g.buyer, &g.co.base] {
        g.co.owner.put(&format!("{base}/tax-settings"), settings.clone()).await;
    }
    let url = format!("/api/groups/{}", g.group);
    let buyer_id = g.buyer.rsplit('/').next().unwrap();
    let tax_group = json!({"parent":g.co.cid,"effective_from":"2026-01-01","ownership":{(buyer_id):"100"}});
    g.co.owner.put(&format!("{url}/tax-group"), tax_group).await;
    let desk = json!({"name":"Desk","item_type":"G","unit_code":"H87","hs_code":"847130","price":"150","track_stock":true,
        "components":[{"item_id":g.items[0],"quantity":"1"}]});
    let desk = id(&g.co.owner.post(&format!("{}/items", g.buyer), desk).await);
    let order = json!({"kind":"assembly","item_id":desk,"quantity":"1","date":"2026-03-05"});
    g.co.owner.post(&format!("{}/stock/assemblies", g.buyer), order).await;
    assert_eq!(g.account("2026-03-31", "1200").await, dec("80"));
    assert_eq!(g.profit("2026-03-01", "2026-03-31").await, Decimal::ZERO);
    let mut line = InternalSale::line(&desk);
    line["unit_price"] = json!("150");
    let sale = json!({"customer_id":g.outside,"issue_date":"2026-04-01","kind":"invoice","currency":"AED","payment_means":"30",
        "lines":[line]});
    let invoice = id(&g.co.owner.post(&format!("{}/invoices", g.buyer), sale).await);
    g.co.owner.post(&format!("{}/invoices/{invoice}/issue", g.buyer), json!({})).await;
    assert_eq!(g.account("2026-04-30", "1200").await, Decimal::ZERO);
    assert_eq!(g.profit("2026-03-01", "2026-04-30").await, dec("70"));
    let r = g.co.owner.get(&format!("{url}/corporate-tax?start=2026-01-01")).await;
    assert_eq!(d(&r["result"]["accounting_income"]), dec("70"));
}

/// The buyer's customer brings the scanner back: the 20 the sale earned the group are held again and its stock is worth 80.
/// Then the buyer sends it back to the seller, both book it, and the group has the scanner at 80 and no loss.
#[tokio::test]
async fn intercompany_goods_that_come_back_leave_no_profit() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let (seller, buyer) = (g.co.base.clone(), g.buyer.clone());
    g.resell(0).await;
    assert_eq!(g.profit("2026-03-01", "2026-04-30").await, dec("20"));
    let returned = async |g: &mut InternalSale, base: &str, day: &str| {
        let u = &mut g.co.owner;
        let list = u.get(&format!("{base}/invoices")).await;
        let sale = list.as_array().unwrap().iter().find(|s| s["kind"] == "invoice").unwrap();
        let mut note = u.post(&format!("{base}/invoices/{}/credit-note", id(sale)), json!({})).await;
        let path = format!("{base}/invoices/{}", id(&note));
        (note["issue_date"], note["credit_note"]["reason_code"]) = (json!(day), json!("DL8.61.1.D"));
        u.put(&path, note).await;
        (sale["number"].clone(), u.post(&format!("{path}/issue"), json!({})).await["number"].clone())
    };
    returned(&mut g, &buyer, "2026-04-05").await;
    assert_eq!(g.account("2026-04-30", "1200").await, dec("80"));
    assert_eq!(g.profit("2026-03-01", "2026-04-30").await, Decimal::ZERO);

    let (number, note) = returned(&mut g, &seller, "2026-04-10").await;
    let credit = json!({"date":"2026-04-10","supplier_trn":"100123456700003","supplier_country":"AE","supplier_name":"Seller LLC",
        "document_number":note,"original_document":number,"credit_note":true,"description":"Scanner returned","category":"cost_of_sales",
        "currency":"AED","net_amount":"100","vat_amount":"5","treatment":"standard","recoverable_percent":"100","due_date":"2026-04-30"});
    g.co.owner.post(&format!("{buyer}/expenses"), credit).await;
    let gone = json!({"date":"2026-04-12","kind":"adjustment","quantity":"-1","reason":"Sent back"});
    g.co.owner.post(&format!("{buyer}/items/{}/movements", g.items[0]), gone).await;
    assert_eq!(g.account("2026-04-30", "1200").await, dec("80"));
    for code in ["5100", "IC"] {
        assert_eq!(g.account("2026-04-30", code).await, Decimal::ZERO, "{code}");
    }
    assert_eq!(g.profit("2026-03-01", "2026-04-30").await, Decimal::ZERO);
}

/// One credit note for a service of 50 and for the scanner of another invoice, both sold inside the group: whichever invoice
/// it names first, the scanner is back at the seller's 80 and the group lost nothing.
#[tokio::test]
async fn intercompany_goods_come_back_on_a_note_of_two_invoices() {
    for service_first in [true, false] {
        let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
        let (seller, buyer) = (g.co.base.clone(), g.buyer.clone());
        let u = &mut g.co.owner;
        let scanner = u.get(&format!("{seller}/invoices")).await[0].clone();
        let service = json!({"description":"Setup","item_type":"S","unit_code":"C62","quantity":"1","unit_price":"50","tax_category":"S"});
        let sale = json!({"customer_id":g.inside,"issue_date":"2026-03-02","kind":"invoice","currency":"AED","payment_means":"30",
            "lines":[service]});
        let sale = id(&u.post(&format!("{seller}/invoices"), sale).await);
        let setup = u.post(&format!("{seller}/invoices/{sale}/issue"), json!({})).await;
        let bought = |number: &Value, day: &str, net: &str, vat: &str| {
            json!({"date":day,"supplier_trn":"100123456700003","supplier_country":"AE","supplier_name":"Seller LLC","document_number":number,
                "description":"Scanner and setup","category":"cost_of_sales","currency":"AED","net_amount":net,"vat_amount":vat,
                "treatment":"standard","recoverable_percent":"100","due_date":"2026-04-30"})
        };
        u.post(&format!("{buyer}/expenses"), bought(&setup["number"], "2026-03-02", "50", "2.5")).await;
        let (first, second) = if service_first { (&setup, &scanner) } else { (&scanner, &setup) };
        let mut note = u.post(&format!("{seller}/invoices/{}/credit-note", id(first)), json!({})).await;
        let path = format!("{seller}/invoices/{}", id(&note));
        (note["issue_date"], note["credit_note"]["reason_code"]) = (json!("2026-04-10"), json!("DL8.61.1.D"));
        note["credit_note"]["references"] = json!([{"invoice_id":id(second)}]);
        note["lines"] = json!([service, InternalSale::line(&g.sources[0])]);
        u.put(&path, note).await;
        let note = u.post(&format!("{path}/issue"), json!({})).await["number"].clone();
        let mut credit = bought(&note, "2026-04-10", "150", "7.5");
        (credit["credit_note"], credit["original_document"]) = (json!(true), first["number"].clone());
        u.post(&format!("{buyer}/expenses"), credit).await;
        let gone = json!({"date":"2026-04-12","kind":"adjustment","quantity":"-1","reason":"Sent back"});
        u.post(&format!("{buyer}/items/{}/movements", g.items[0]), gone).await;
        assert_eq!(g.account("2026-04-30", "1200").await, dec("80"), "service first: {service_first}");
        assert_eq!(g.account("2026-04-30", "5100").await, Decimal::ZERO, "service first: {service_first}");
        assert_eq!(g.profit("2026-03-01", "2026-04-30").await, Decimal::ZERO, "service first: {service_first}");
    }
}

/// The buyer writes the scanner off on 31 March, the seller's credit note follows on 2 April: March lost the 80 it cost the
/// group, April has them back, and the two months together show nothing.
#[tokio::test]
async fn intercompany_goods_sent_back_over_a_quarter_end_add_up() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let (seller, buyer) = (g.co.base.clone(), g.buyer.clone());
    let u = &mut g.co.owner;
    let gone = json!({"date":"2026-03-31","kind":"adjustment","quantity":"-1","reason":"Sent back"});
    u.post(&format!("{buyer}/items/{}/movements", g.items[0]), gone).await;
    let sale = u.get(&format!("{seller}/invoices")).await[0].clone();
    let mut note = u.post(&format!("{seller}/invoices/{}/credit-note", id(&sale)), json!({})).await;
    let path = format!("{seller}/invoices/{}", id(&note));
    (note["issue_date"], note["credit_note"]["reason_code"]) = (json!("2026-04-02"), json!("DL8.61.1.D"));
    u.put(&path, note).await;
    let note = u.post(&format!("{path}/issue"), json!({})).await["number"].clone();
    let credit = json!({"date":"2026-04-02","supplier_trn":"100123456700003","supplier_country":"AE","supplier_name":"Seller LLC",
        "document_number":note,"original_document":sale["number"],"credit_note":true,"description":"Scanner returned","category":"cost_of_sales",
        "currency":"AED","net_amount":"100","vat_amount":"5","treatment":"standard","recoverable_percent":"100","due_date":"2026-04-30"});
    u.post(&format!("{buyer}/expenses"), credit).await;
    for (from, to, profit) in
        [("2026-03-01", "2026-03-31", "-80"), ("2026-04-01", "2026-04-30", "80"), ("2026-03-01", "2026-04-30", "0")]
    {
        assert_eq!(g.profit(from, to).await, dec(profit), "{from} to {to}");
    }
    assert_eq!(g.account("2026-04-30", "1200").await, dec("80"));
}

/// A second scanner, sold inside the group for 100 (cost 80), comes in at the order's 90; both are written down from 190 to
/// 160, and the bill then charges 100: 10 more, a loss of the buyer. The group's two scanners cost it 160 all along.
#[tokio::test]
async fn intercompany_bill_after_a_write_down_leaves_the_group_cost() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let (seller, buyer) = (g.co.base.clone(), g.buyer.clone());
    let u = &mut g.co.owner;
    let bought = json!({"date":"2026-03-03","kind":"receipt","quantity":"1","unit_cost":"80"});
    u.post(&format!("{seller}/items/{}/movements", g.sources[0]), bought).await;
    let sale = json!({"customer_id":g.inside,"issue_date":"2026-03-05","kind":"invoice","currency":"AED",
        "payment_means":"30","lines":[InternalSale::line(&g.sources[0])]});
    let invoice = id(&u.post(&format!("{seller}/invoices"), sale).await);
    let number = u.post(&format!("{seller}/invoices/{invoice}/issue"), json!({})).await["number"].clone();
    let mut line = InternalSale::line(&g.items[0]);
    line["unit_price"] = json!("90");
    let po = json!({"supplier":{"name":"Seller LLC","trn":"100123456700003"},"issue_date":"2026-03-05","currency":"AED",
        "lines":[line]});
    let order = format!("{buyer}/purchase-orders/{}", id(&u.post(&format!("{buyer}/purchase-orders"), po).await));
    u.post(&format!("{order}/mark-sent"), json!({})).await;
    u.post(&format!("{order}/receive"), json!({"date":"2026-03-05","lines":[{"line":0,"quantity":"1"}]})).await;
    let down = json!({"date":"2026-03-06","kind":"value","value":"-30","reason":"NRV review"});
    u.post(&format!("{buyer}/items/{}/movements", g.items[0]), down).await;
    let bill = json!({"date":"2026-03-10","document_number":number,
        "lines":[{"line":0,"quantity":"1","unit_price":"100"}]});
    u.post(&format!("{order}/bill"), bill).await;
    check_books(u, &buyer, "2026-03-31", "billed after the write-down", Expect::default()).await;
    assert_eq!(g.account("2026-03-31", "1200").await, dec("160"));
    assert_eq!(g.account("2026-03-31", "5100").await, Decimal::ZERO);
    assert_eq!(g.profit("2026-03-01", "2026-03-31").await, Decimal::ZERO);
}

#[tokio::test]
async fn intercompany_resale_releases_only_that_products_margin() {
    let Some(mut g) = InternalSale::new(&["80", "40"], false, "2026-03-02").await else { return };
    g.resell(1).await;
    assert_eq!(g.account("2026-04-30", "1200").await, dec("80"));
    assert_eq!(g.profit("2026-04-01", "2026-04-30").await, dec("60"));
}

#[tokio::test]
async fn intercompany_cost_in_the_tax_group_matches_its_statements() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    for base in [&g.buyer, &g.co.base] {
        g.co.owner
            .put(
                &format!("{base}/tax-settings"),
                json!({"vat_period_months":3, "vat_first_period_start":"2026-01-01","ct_year_end_month":12}),
            )
            .await;
    }
    let url = format!("/api/groups/{}", g.group);
    let buyer = g.buyer.rsplit('/').next().unwrap();
    g.co.owner
        .put(
            &format!("{url}/tax-group"),
            json!({"parent":g.co.cid,"effective_from":"2026-01-01","ownership":{(buyer):"100"}}),
        )
        .await;
    for profit in ["0", "20"] {
        if profit == "20" {
            g.resell(0).await;
        }
        let r = g.co.owner.get(&format!("{url}/corporate-tax?start=2026-01-01")).await;
        let line =
            r["schedule"]["profit_or_loss"].as_array().unwrap().iter().find(|row| row["key"] == "net_profit").unwrap();
        assert_eq!(d(&r["result"]["accounting_income"]), dec(profit));
        assert_eq!(d(&line["amount"]), dec(profit));
    }
}

/// A purchase from another member received in part: each receipt traces its share of the seller's cost and margin, the
/// part not received yet stays out of the group's profit and stock (in transit, an elimination difference), and the
/// next receipt brings it into the group's stock. Untraced, the receipt's credit to the buyer's cost was profit.
#[tokio::test]
async fn intercompany_margin_follows_a_part_received_bill() {
    let a = "100123456700003";
    let b = "100765432100003";
    let Some(mut co) = Co::start("Owner", profile("Seller LLC", "", a)).await else { return };
    let u = &mut co.owner;
    let buyer = id(&u.post("/api/companies", json!({"profile":profile("Buyer LLC","",b)})).await["company"]);
    let group = id(&u.post("/api/groups", json!({"name":"Trading","companies":[co.cid,buyer]})).await);
    let seller = co.base;
    let buyer = format!("/api/companies/{buyer}");
    let contact = json!({"kind":"business","name":"Buyer LLC","legal_name":"Buyer LLC","trn":b,
        "address":{"street":"Street","city":"Dubai","country":"AE","emirate":"DXB"}});
    let inside = id(&u.post(&format!("{seller}/customers"), contact).await);
    let product = json!({"name":"Scanner","sku":"SCAN","item_type":"G","unit_code":"H87","hs_code":"847130","price":"100","track_stock":true});
    let a_item = id(&u.post(&format!("{seller}/items"), product.clone()).await);
    let b_item = id(&u.post(&format!("{buyer}/items"), product).await);
    u.post(
        &format!("{seller}/items/{a_item}/movements"),
        json!({"date":"2026-03-01","kind":"opening","quantity":"2","unit_cost":"80"}),
    )
    .await;
    let sale = json!({"customer_id":inside,"issue_date":"2026-03-02","kind":"invoice","currency":"AED","payment_means":"30",
        "lines":[{"item_id":a_item,"description":"Scanner","item_type":"G","unit_code":"H87","hs_code":"847130","quantity":"2","unit_price":"100","tax_category":"S"}]});
    let invoice = id(&u.post(&format!("{seller}/invoices"), sale).await);
    let issued = u.post(&format!("{seller}/invoices/{invoice}/issue"), json!({})).await;
    let bill=id(&u.post(&format!("{buyer}/expenses"),json!({"date":"2026-03-02","supplier_trn":a,"supplier_country":"AE","supplier_name":"Seller LLC",
        "document_number":issued["number"],"description":"Scanners","category":"cost_of_sales","currency":"AED","net_amount":"200","vat_amount":"10",
        "treatment":"standard","recoverable_percent":"100","due_date":"2026-04-30"})).await);
    let receive = |date: &str| json!({"date":date,"kind":"receipt","quantity":"1","unit_cost":"100","expense_id":bill});
    u.post(&format!("{buyer}/items/{b_item}/movements"), receive("2026-03-02")).await;
    let pl = |from: &str, to: &str| format!("/api/groups/{group}/report?kind=pl&from={from}&to={to}");
    let profit =
        |p: &Value| d(&p["totals"].as_array().unwrap().iter().find(|r| r["key"] == "net_profit").unwrap()["total"]);
    // One scanner in the buyer's stock at the group's 80, the other on its way: nothing earned or spent.
    let march = u.get(&pl("2026-03-01", "2026-03-31")).await;
    assert_eq!(march["mismatches"], json!([]));
    assert_eq!(profit(&march), dec("0"));
    check_books(u, &buyer, "2026-03-31", "half received", Expect::default()).await;
    // The second one arrives: both in the group's stock, still nothing earned or spent.
    u.post(&format!("{buyer}/items/{b_item}/movements"), receive("2026-04-02")).await;
    assert_eq!(profit(&u.get(&pl("2026-04-01", "2026-04-30")).await), dec("0"));
    assert_eq!(profit(&u.get(&pl("2026-03-01", "2026-04-30")).await), dec("0"));
    check_books(u, &buyer, "2026-04-30", "all received", Expect::default()).await;
}

/// One receipt of ten scanners from another member, billed on one invoice or on two (4 + 6): each bill traces its
/// own units and amount of the shared receipt, so the margin deferred while the buyer holds them and released when
/// it resells three is the same either way, in the group statements and in the Tax Group.
#[tokio::test]
async fn intercompany_margin_follows_each_bill_of_a_shared_receipt() {
    let (a, b) = ("100123456700003", "100765432100003");
    for split in [&["10"][..], &["4", "6"]] {
        let Some(mut co) = Co::start("Owner", profile("Seller LLC", "", a)).await else { return };
        let u = &mut co.owner;
        let buyer_id = id(&u.post("/api/companies", json!({"profile":profile("Buyer LLC","",b)})).await["company"]);
        let group = id(&u.post("/api/groups", json!({"name":"Trading","companies":[co.cid,buyer_id]})).await);
        let (seller, buyer) = (co.base.clone(), format!("/api/companies/{buyer_id}"));
        for member in [&seller, &buyer] {
            let settings = json!({"vat_period_months":3,"vat_first_period_start":"2026-01-01","ct_year_end_month":12});
            u.put(&format!("{member}/tax-settings"), settings).await;
        }
        let tax_group = json!({"parent":co.cid,"effective_from":"2026-01-01","ownership":{buyer_id.clone():"100"}});
        u.put(&format!("/api/groups/{group}/tax-group"), tax_group).await;
        let contact = |name: &str, trn: &str| {
            json!({"kind":"business","name":name,"legal_name":name,"trn":trn,
            "address":{"street":"Street","city":"Dubai","country":"AE","emirate":"DXB"}})
        };
        let inside = id(&u.post(&format!("{seller}/customers"), contact("Buyer LLC", b)).await);
        let outside = id(&u.post(&format!("{buyer}/customers"), contact("Client LLC", "100999888700003")).await);
        let product = json!({"name":"Scanner","sku":"SCAN","item_type":"G","unit_code":"H87","hs_code":"847130","price":"100","track_stock":true});
        let a_item = id(&u.post(&format!("{seller}/items"), product.clone()).await);
        let b_item = id(&u.post(&format!("{buyer}/items"), product).await);
        let opening = json!({"date":"2026-03-01","kind":"opening","quantity":"10","unit_cost":"80"});
        u.post(&format!("{seller}/items/{a_item}/movements"), opening).await;
        let line = |item: &str, qty: &str| {
            json!({"item_id":item,"description":"Scanner","item_type":"G","unit_code":"H87","hs_code":"847130",
                "quantity":qty,"unit_price":"100","tax_category":"S"})
        };
        let mut numbers = vec![];
        for qty in split {
            let sale = json!({"customer_id":inside,"issue_date":"2026-03-02","kind":"invoice","currency":"AED",
                "payment_means":"30","lines":[line(&a_item, qty)]});
            let invoice = id(&u.post(&format!("{seller}/invoices"), sale).await);
            numbers.push(u.post(&format!("{seller}/invoices/{invoice}/issue"), json!({})).await["number"].clone());
        }
        let po = json!({"supplier":{"name":"Seller LLC","trn":a},"issue_date":"2026-03-01","currency":"AED",
            "lines":[line(&b_item, "10")]});
        let order = format!("{buyer}/purchase-orders/{}", id(&u.post(&format!("{buyer}/purchase-orders"), po).await));
        u.post(&format!("{order}/mark-sent"), json!({})).await;
        u.post(&format!("{order}/receive"), json!({"date":"2026-03-02","lines":[{"line":0,"quantity":"10"}]})).await;
        let report = |kind: &str, range: &str| format!("/api/groups/{group}/report?kind={kind}&{range}");
        let group_stock = async |u: &mut User, to: &str| {
            let t = u.get(&report("tb", &format!("to={to}"))).await;
            assert_eq!(d(&t["totals"][0]["total"]), Decimal::ZERO, "group trial balance");
            let lines = t["sections"][0]["lines"].as_array().unwrap().clone();
            lines.iter().find(|l| l["code"] == "1200").map_or(Decimal::ZERO, |row| d(&row["total"]))
        };
        let mut billed = Decimal::ZERO;
        for (qty, number) in split.iter().zip(&numbers) {
            let bill = json!({"date":"2026-03-03","document_number":number,"lines":[{"line":0,"quantity":qty}]});
            u.post(&format!("{order}/bill"), bill).await;
            // The buyer holds all ten at 100; only the units billed so far defer the seller's 20 a unit.
            billed += dec(qty);
            assert_eq!(group_stock(u, "2026-03-31").await, dec("1000") - dec("20") * billed, "{split:?} {qty}");
        }
        let profit =
            |p: &Value| d(&p["totals"].as_array().unwrap().iter().find(|r| r["key"] == "net_profit").unwrap()["total"]);
        let march = u.get(&report("pl", "from=2026-03-01&to=2026-03-31")).await;
        assert_eq!((march["mismatches"].clone(), profit(&march)), (json!([]), dec("0")), "{split:?}");
        let resale = json!({"customer_id":outside,"issue_date":"2026-04-01","kind":"invoice","currency":"AED",
            "payment_means":"30","lines":[line(&b_item, "3")]});
        let invoice = id(&u.post(&format!("{buyer}/invoices"), resale).await);
        u.post(&format!("{buyer}/invoices/{invoice}/issue"), json!({})).await;
        // Three resold at the buyer's cost: the group earns their 3 × 20 and still holds seven at 80.
        assert_eq!(profit(&u.get(&report("pl", "from=2026-04-01&to=2026-04-30")).await), dec("60"), "{split:?}");
        assert_eq!(group_stock(u, "2026-04-30").await, dec("560"), "{split:?}");
        let ct = u.get(&format!("/api/groups/{group}/corporate-tax?start=2026-01-01")).await;
        assert_eq!(d(&ct["result"]["accounting_income"]), dec("60"), "{split:?}");
        check_books(u, &buyer, "2026-04-30", "resold", Expect::default()).await;
    }
}

/// The seller corrects its invoice with a credit note and a copy after the buyer booked the scanner, and the buyer's bill then
/// names the copy: the scanner still cost the group 80, and nothing is earned until it is sold.
#[tokio::test]
async fn intercompany_goods_invoiced_again_keep_the_group_cost() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let (invoices, expenses) = (format!("{}/invoices", g.co.base), format!("{}/expenses", g.buyer));
    let u = &mut g.co.owner;
    let sale = id(&u.get(&invoices).await[0]);
    let copy = id(&u.post(&format!("{invoices}/{sale}/reissue"), json!({})).await["draft"]);
    let copy = u.post(&format!("{invoices}/{copy}/issue"), json!({})).await;
    let bill = id(&u.get(&expenses).await[0]);
    let bill = format!("{expenses}/{bill}");
    let mut named = u.get(&bill).await;
    named["document_number"] = copy["number"].clone();
    u.put(&bill, named).await;
    let today = fiscenvo::invoices::today().to_string();
    assert_eq!(g.account(&today, "1200").await, dec("80"));
    assert_eq!(g.profit("2026-03-01", &today).await, Decimal::ZERO);
}

/// The seller's invoice is corrected on paper while the buyer's bill keeps the first number, and the goods then come back on a
/// credit note of the copy: the group earned and lost nothing, and its scanner costs 80 again.
#[tokio::test]
async fn intercompany_goods_come_back_on_a_copy_of_their_invoice() {
    let Some(mut g) = InternalSale::new(&["80"], false, "2026-03-02").await else { return };
    let (buyer, today) = (g.buyer.clone(), fiscenvo::invoices::today().to_string());
    let invoices = format!("{}/invoices", g.co.base);
    let u = &mut g.co.owner;
    let sale = u.get(&invoices).await[0].clone();
    let copy = id(&u.post(&format!("{invoices}/{}/reissue", id(&sale)), json!({})).await["draft"]);
    u.post(&format!("{invoices}/{copy}/issue"), json!({})).await;
    let gone = json!({"date":today,"kind":"adjustment","quantity":"-1","reason":"Sent back"});
    u.post(&format!("{buyer}/items/{}/movements", g.items[0]), gone).await;
    let mut note = u.post(&format!("{invoices}/{copy}/credit-note"), json!({})).await;
    let path = format!("{invoices}/{}", id(&note));
    note["credit_note"]["reason_code"] = json!("DL8.61.1.D");
    u.put(&path, note).await;
    let note = u.post(&format!("{path}/issue"), json!({})).await["number"].clone();
    let credit = json!({"date":today,"supplier_trn":"100123456700003","supplier_country":"AE","supplier_name":"Seller LLC",
        "document_number":note,"original_document":sale["number"],"credit_note":true,"description":"Scanner returned","category":"cost_of_sales",
        "currency":"AED","net_amount":"100","vat_amount":"5","treatment":"standard","recoverable_percent":"100"});
    u.post(&format!("{buyer}/expenses"), credit).await;
    assert_eq!(g.account(&today, "1200").await, dec("80"));
    assert_eq!(g.profit("2026-03-01", &today).await, Decimal::ZERO);
}
