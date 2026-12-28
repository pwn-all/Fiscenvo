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

/// A named household customer, one AED 100 item plus VAT, and a register on one device.
async fn shop() -> Option<(Co, String, Value)> {
    let mut co = Co::start("Fatima", profile("Sunrise Retail LLC", "الشروق للتجزئة", "100123456700003")).await?;
    let base = co.base.clone();
    let u = &mut co.owner;
    let item = u
        .post(
            &format!("{base}/items"),
            json!({"name":"Coffee","item_type":"S","unit_code":"C62",
        "price":"100","currency":"AED","tax_category":"S"}),
        )
        .await;
    let customer = u
        .post(
            &format!("{base}/customers"),
            json!({"kind":"individual","name":"Maryam",
        "address":{"street":"Al Wasl","city":"Dubai","emirate":"DXB","country":"AE"}}),
        )
        .await;
    let session = u.post(&format!("{base}/pos/sessions"), json!({"float":"0","device":"front"})).await;
    let sale = json!({"lines":[{"item_id":item["id"],"quantity":"1"}],"device":"front",
        "customer_id":customer["id"],"client_id":uuid::Uuid::now_v7(),"payments":[{"method":"cash","amount":"105"}]});
    Some((co, id(&session), sale))
}

#[tokio::test]
async fn till_quote_binds_the_price_before_the_card_charge() {
    let Some((mut co, _, mut sale)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let sales = format!("{base}/pos/sales");
    let list = u
        .post(
            &format!("{base}/price-lists"),
            json!({"name":"Wholesale","percent":"0",
        "items":[{"item_id":sale["lines"][0]["item_id"],"min_quantity":"10","price":"80"}]}),
        )
        .await;
    u.put(
        &format!("{base}/pos/settings"),
        json!({"prefix":"POS-","cashier_max_discount":"0","cashier_refunds":false,"price_list_id":list["id"]}),
    )
    .await;
    sale["lines"][0]["quantity"] = json!("10");
    sale["payments"] = json!([]);
    sale["preview"] = json!(true);
    let quote = u.post(&sales, sale.clone()).await;
    assert_eq!(d(&quote["total"]), dec("840"));
    assert_eq!(d(&quote["lines"][0]["unit_price"]), dec("80"));
    assert_eq!(u.get(&format!("{base}/pos")).await["session"]["next_receipt"], 1);
    // A changed price list cannot change what was already charged on this quote.
    u.put(&format!("{base}/price-lists/{}", id(&list)), json!({"name":"Wholesale","percent":"0"})).await;
    sale["preview"] = json!(false);
    sale["payments"] = json!([{"method":"card","amount":"840"}]);
    sale["quote"] = quote["quote"].clone();
    let mut altered = sale.clone();
    altered["lines"][0]["quantity"] = json!("11");
    let err = u.fails(StatusCode::CONFLICT, "POST", &sales, Some(altered)).await;
    assert_eq!(err["error"], "quote_changed");
    let paid = u.post(&sales, sale).await;
    assert_eq!(d(&paid["document"]["totals"]["tax_inclusive"]), dec("840"));
    assert_eq!(d(&paid["document"]["totals"]["tax_total"]), dec("40"));
    check_books(u, &base, &today().to_string(), "Quantity priced sale", Expect::default()).await;
}

#[tokio::test]
async fn offline_receipt_keeps_the_tax_charged_at_the_till() {
    let Some((mut co, _, mut sale)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let sales = format!("{base}/pos/sales");
    let item = format!("{base}/items/{}", sale["lines"][0]["item_id"].as_str().unwrap());
    sale["customer_id"] = Value::Null;
    sale["offline"] = json!({"seq":1,"sold_at":fiscenvo::rfc3339(time::OffsetDateTime::now_utc())});
    sale["lines"][0]["unit_price"] = json!("100");
    sale["lines"][0]["tax_category"] = json!("S");
    let mut changed = u.get(&item).await;
    changed["tax_category"] = json!("Z");
    u.put(&item, changed).await;
    let paid = u.post(&sales, sale.clone()).await;
    assert_eq!(d(&paid["document"]["totals"]["tax_total"]), dec("5"));
    assert_eq!(d(&paid["change"]), Decimal::ZERO);
    assert!(!paid["conflicts"].as_array().unwrap().is_empty());
    let mut forged = sale;
    forged["client_id"] = json!(uuid::Uuid::now_v7());
    forged["offline"]["seq"] = json!(2);
    forged["lines"][0]["tax_category"] = json!("E");
    forged["lines"][0]["exemption_code"] = json!("DL8.46.2");
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &sales, Some(forged)).await;
    assert_eq!(err["fields"]["lines.0.tax_category"], "invalid");
    check_books(u, &base, &today().to_string(), "Offline tax snapshot", Expect::default()).await;
}

#[tokio::test]
async fn refund_retries_require_the_same_original_and_payload() {
    let Some((mut co, _, mut order)) = shop().await else { return };
    let sales = co.p("pos/sales");
    let u = &mut co.owner;
    let a = u.post(&sales, order.clone()).await;
    order["client_id"] = json!(uuid::Uuid::now_v7());
    let b = u.post(&sales, order).await;
    let refund = |s: &Value| format!("{sales}/{}/refund", id(&s["document"]));
    let body = json!({"lines":[{"line":0,"quantity":"1"}],"method":"cash","client_id":uuid::Uuid::now_v7()});
    let recorded = u.post(&refund(&a), body.clone()).await;
    let replayed = u.post(&refund(&a), body.clone()).await;
    assert_eq!(recorded["document"]["id"], replayed["document"]["id"]);
    let mut changed = body.clone();
    changed["method"] = json!("card");
    for (sale, request) in [(&b, body.clone()), (&a, changed)] {
        let err = u.fails(StatusCode::CONFLICT, "POST", &refund(sale), Some(request)).await;
        assert_eq!(err["error"], "sale_conflict");
    }
    let mut new = body;
    new["client_id"] = json!(uuid::Uuid::now_v7());
    let other = u.post(&refund(&b), new).await;
    assert_ne!(other["document"]["id"], recorded["document"]["id"]);
}

#[tokio::test]
async fn a_sale_retry_cannot_move_to_the_reopened_register() {
    let Some((mut co, first, mut order)) = shop().await else { return };
    let pos = co.p("pos");
    let sales = format!("{pos}/sales");
    let u = &mut co.owner;
    order["session_id"] = json!(first);
    let a = u.post(&sales, order.clone()).await;
    u.post(&format!("{pos}/sessions/{first}/close"), json!({"counted":"105"})).await;
    u.post(&format!("{pos}/sessions"), json!({"float":"0","device":"front"})).await;
    let replayed = u.post(&sales, order.clone()).await;
    assert_eq!(a["document"]["id"], replayed["document"]["id"]);
    assert_eq!(u.get(&pos).await["session"]["next_receipt"], 1);
    order["client_id"] = json!(uuid::Uuid::now_v7());
    u.fails(StatusCode::CONFLICT, "POST", &sales, Some(order)).await;
    assert_eq!(u.get(&pos).await["session"]["next_receipt"], 1);
}

#[tokio::test]
async fn online_sale_honours_the_receipt_number_reserved_by_the_device() {
    let Some((mut co, session, mut sale)) = shop().await else { return };
    let sales = co.p("pos/sales");
    let u = &mut co.owner;
    sale["session_id"] = json!(session);
    sale["receipt_seq"] = json!(2);
    let err = u.fails(StatusCode::CONFLICT, "POST", &sales, Some(sale.clone())).await;
    assert_eq!(err["error"], "out_of_order");
    sale["receipt_seq"] = json!(1);
    let first = u.post(&sales, sale.clone()).await;
    assert!(!first["offline"].as_bool().unwrap());
    assert_eq!(first["document"]["id"], u.post(&sales, sale.clone()).await["document"]["id"]);
    sale["client_id"] = json!(uuid::Uuid::now_v7());
    let err = u.fails(StatusCode::CONFLICT, "POST", &sales, Some(sale)).await;
    assert_eq!(err["error"], "number_taken");
}

#[tokio::test]
async fn split_refunds_return_every_fils_on_large_quantities() {
    let Some((mut co, _, mut sale)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let item = format!("{base}/items/{}", sale["lines"][0]["item_id"].as_str().unwrap());
    let mut tiny = u.get(&item).await;
    tiny["price"] = json!("0.10");
    u.put(&item, tiny).await;
    sale["lines"][0]["quantity"] = json!("302");
    sale["payments"][0]["amount"] = json!("31.71");
    let sold = u.post(&format!("{base}/pos/sales"), sale.clone()).await;
    let url = format!("{base}/pos/sales/{}/refund", id(&sold["document"]));
    for (qty, total, tax) in [("1", "0.09", "0"), ("301", "31.62", "1.51")] {
        let mut r = json!({"preview":true,"method":"cash","lines":[{"line":0,"quantity":qty}]});
        let preview = u.post(&url, r.clone()).await;
        assert_eq!(d(&preview["total"]), dec(total));
        r["preview"] = json!(false);
        let back = u.post(&url, r).await;
        assert_eq!(d(&back["tenders"][0]["amount"]), dec(total));
        assert_eq!(d(&back["document"]["totals"]["tax_total"]), dec(tax));
    }
    // Two positive portions of ten fils would both post zero VAT. Refuse the
    // impossible split before any money is paid, but accept one credit for both.
    let mut tiny = u.get(&item).await;
    tiny["price"] = json!("0.05");
    u.put(&item, tiny).await;
    sale["lines"][0]["quantity"] = json!("2");
    sale["client_id"] = json!(uuid::Uuid::now_v7());
    sale["payments"][0]["amount"] = json!("0.11");
    let sold = u.post(&format!("{base}/pos/sales"), sale).await;
    let url = format!("{base}/pos/sales/{}/refund", id(&sold["document"]));
    for preview in [true, false] {
        let partial = json!({"preview":preview,"method":"cash","lines":[{"line":0,"quantity":"1"}]});
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &url, Some(partial)).await;
        assert_eq!(err["fields"]["lines"], "refund_together");
    }
    let full = u.post(&url, json!({"method":"cash","lines":[{"line":0,"quantity":"2"}]})).await;
    assert_eq!(d(&full["tenders"][0]["amount"]), dec("0.11"));
    assert_eq!(d(&full["document"]["totals"]["tax_total"]), dec("0.01"));
    let t = check_books(u, &base, &today().to_string(), "All units returned", Expect::default()).await;
    assert_eq!(t.get("4000"), Decimal::ZERO);
}

/// Two units at 101 with 50% off are 101 + 5.05. Returned one at a time they pay back 53.01 and 53.04, each with its half
/// of the discount, so the session's discount ends at zero. Goods given free come back for nothing, before or after what
/// was paid for.
#[tokio::test]
async fn refunds_keep_the_discount_apart_from_rounding() {
    let Some((mut co, _, mut sale)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let item = format!("{base}/items/{}", sale["lines"][0]["item_id"].as_str().unwrap());
    let mut priced = u.get(&item).await;
    priced["price"] = json!("101");
    u.put(&item, priced).await;
    let discounts = async |u: &mut User| d(&u.get(&format!("{base}/pos")).await["session"]["report"]["discounts"]);
    let back = async |u: &mut User, sold: &Value, line: usize| {
        let url = format!("{base}/pos/sales/{}/refund", id(&sold["document"]));
        u.post(&url, json!({"method":"cash","lines":[{"line":line,"quantity":"1"}]})).await["document"].clone()
    };
    sale["lines"][0]["quantity"] = json!("2");
    sale["lines"][0]["discount_percent"] = json!("50");
    sale["payments"][0]["amount"] = json!("106.05");
    let sold = u.post(&format!("{base}/pos/sales"), sale.clone()).await;
    assert_eq!(discounts(u).await, dec("101"));
    for (total, tax, left) in [("53.01", "2.52", "50.50"), ("53.04", "2.53", "0")] {
        let r = back(u, &sold, 0).await;
        assert_eq!((d(&r["totals"]["tax_inclusive"]), d(&r["totals"]["tax_total"])), (dec(total), dec(tax)));
        assert_eq!((d(&r["lines"][0]["unit_price"]), d(&r["lines"][0]["discount_percent"])), (dec("101"), dec("50")));
        assert_eq!(discounts(u).await, dec(left));
    }

    let mut priced = u.get(&item).await;
    priced["price"] = json!("100");
    u.put(&item, priced).await;
    let free = json!({"item_id":sale["lines"][0]["item_id"],"quantity":"1","discount_percent":"100"});
    sale["lines"] = json!([{"item_id":sale["lines"][0]["item_id"],"quantity":"1"}, free]);
    sale["payments"][0]["amount"] = json!("105");
    for order in [[0, 1], [1, 0]] {
        sale["client_id"] = json!(uuid::Uuid::now_v7());
        let sold = u.post(&format!("{base}/pos/sales"), sale.clone()).await;
        assert_eq!(discounts(u).await, dec("100"));
        for line in order {
            let r = back(u, &sold, line).await;
            let total = if line == 0 { "105" } else { "0" };
            assert_eq!(d(&r["totals"]["tax_inclusive"]), dec(total), "line {line} of {order:?}");
        }
        assert_eq!(discounts(u).await, Decimal::ZERO);
    }
    let t = check_books(u, &base, &today().to_string(), "Everything came back", Expect::default()).await;
    assert_eq!((t.get("4000"), t.get("1000")), (Decimal::ZERO, Decimal::ZERO));
}

#[tokio::test]
async fn foreign_returns_cannot_be_paid_in_dirham_points() {
    let Some((mut co, _, mut sale)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    u.put(&format!("{base}/pos/settings"),json!({"prefix":"POS-","cashier_max_discount":"0","cashier_refunds":true,
        "currencies":[{"code":"USD","rate":"3.6725","date":today().to_string()}],"loyalty":{"earn":"1","value":"0.05"}})).await;
    sale["currency"] = json!("USD");
    let paid = u.post(&format!("{base}/pos/sales"), sale).await;
    let url = format!("{base}/pos/sales/{}/refund", id(&paid["document"]));
    for preview in [true, false] {
        let r = json!({"preview":preview,"method":"loyalty","lines":[{"line":0,"quantity":"1"}]});
        let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &url, Some(r)).await;
        assert_eq!(err["fields"]["method"], "invalid");
    }
    let back = u.post(&url, json!({"method":"cash","lines":[{"line":0,"quantity":"1"}]})).await;
    assert_eq!(back["document"]["currency"], "USD");
    assert_eq!(d(&back["tenders"][0]["amount"]), d(&paid["document"]["totals"]["tax_inclusive"]));
}

async fn points_shop(earn: &str) -> Option<(Co, Value, String, Value)> {
    let (mut co, _, sale) = shop().await?;
    let settings = json!({"prefix":"POS-","cashier_max_discount":"0","cashier_refunds":true,
        "loyalty":{"earn":earn,"value":"0.05","expiry_months":12}});
    let url = co.p("pos/settings");
    co.owner.put(&url, settings.clone()).await;
    let points = co.p(&format!("pos/loyalty?customer={}", sale["customer_id"].as_str().unwrap()));
    Some((co, sale, points, settings))
}

#[tokio::test]
async fn points_spent_at_a_new_rate_release_the_carrying_amount() {
    let Some((mut co, mut order, points, mut settings)) = points_shop("1").await else { return };
    let base = co.base.clone();
    let sales = co.p("pos/sales");
    let u = &mut co.owner;
    u.post(&sales, order.clone()).await;
    let day = today().to_string();
    let before =
        check_books(u, &base, &day, "Earned at five fils", Expect { deposits: false, ..Default::default() }).await;
    // 105 points worth 5.25 on 100 net: 100 x 5.25 / 105.25 of the price is theirs (IFRS 15.74).
    assert_eq!(before.get("2400"), dec("-4.99"));
    settings["loyalty"]["value"] = json!("0.10");
    u.put(&format!("{base}/pos/settings"), settings).await;
    order["client_id"] = json!(uuid::Uuid::now_v7());
    order["payments"] = json!([{"method":"loyalty","amount":"10.50"},{"method":"cash","amount":"94.50"}]);
    u.post(&sales, order).await;
    assert_eq!(d(&u.get(&points).await["points"]), dec("94"));
    let after =
        check_books(u, &base, &day, "Spent at ten fils", Expect { deposits: false, ..Default::default() }).await;
    // Only the 94 newly issued points remain, worth 9.40: 100 x 9.40 / 109.40.
    assert_eq!(after.get("2400"), dec("-8.59"));
}

#[tokio::test]
async fn partial_returns_take_back_the_cumulative_points_earned() {
    let Some((mut co, mut order, points, _)) = points_shop("0.01").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    order["lines"][0]["quantity"] = json!("4");
    order["lines"][0]["discount_percent"] = json!("75");
    let sale = u.post(&format!("{base}/pos/sales"), order).await;
    assert_eq!(d(&u.get(&points).await["points"]), Decimal::ONE);
    let path = format!("{base}/pos/sales/{}/refund", id(&sale["document"]));
    for _ in 0..4 {
        u.post(&path, json!({"method":"cash","lines":[{"line":0,"quantity":"1"}]})).await;
    }
    assert_eq!(d(&u.get(&points).await["points"]), Decimal::ZERO);
    let t = check_books(u, &base, &today().to_string(), "All points returned", Expect::default()).await;
    assert_eq!(t.get("2400"), Decimal::ZERO);
}

#[tokio::test]
async fn pending_cash_returns_reserve_the_points_they_withdraw() {
    let Some((mut co, mut order, points, _)) = points_shop("1").await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let sales = format!("{base}/pos/sales");
    let sale = u.post(&sales, order.clone()).await;
    let path = format!("{sales}/{}/refund", id(&sale["document"]));
    let body = json!({"method":"cash","lines":[{"line":0,"quantity":"1"}],"client_id":uuid::Uuid::now_v7()});
    let credit = u.post(&path, body.clone()).await;
    // The register saved the credit note but has not finished issuing it yet.
    sqlx::query("UPDATE invoices SET status='draft', number=NULL WHERE id=$1::uuid")
        .bind(id(&credit["document"]))
        .execute(&co.db)
        .await
        .unwrap();
    assert_eq!(d(&u.get(&points).await["points"]), Decimal::ZERO);
    order["client_id"] = json!(uuid::Uuid::now_v7());
    order["payments"] = json!([{"method":"loyalty","amount":"5.25"},{"method":"cash","amount":"99.75"}]);
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &sales, Some(order)).await;
    assert_eq!(err["fields"]["payments"], "loyalty_balance");
    u.post(&path, body).await;
    let t = check_books(u, &base, &today().to_string(), "Resumed points withdrawal", Expect::default()).await;
    assert_eq!(t.get("2400"), Decimal::ZERO);
}

async fn marketplace_sale(u: &mut User, base: &str, buyer: &Value, notes: &str) -> String {
    let path = format!("{base}/invoices");
    let draft = u.post(&path,json!({"customer_id":buyer, "issue_date":"2026-03-01", "notes":notes,
        "lines":[{"description":"Delivery","quantity":"1","item_type":"S","unit_code":"C62","unit_price":"100","tax_category":"S"}]})).await;
    let url = format!("{path}/{}", id(&draft));
    u.post(&format!("{url}/issue"), json!({})).await;
    url
}

#[tokio::test]
async fn order_money_follows_only_a_unique_marketplace_order() {
    let Some((mut co, _, cart)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let buyer = &cart["customer_id"];
    let right = marketplace_sale(u, &base, buyer, "Amazon.ae order ABC-123 (id ABC-123).").await;
    let unrelated = marketplace_sale(u, &base, buyer, "Reference ABC-123").await;
    let other = marketplace_sale(u, &base, buyer, "noon order ABC-123").await;
    let one = marketplace_sale(u, &base, buyer, "Amazon.ae order XY-789").await;
    let two = marketplace_sale(u, &base, buyer, "Amazon.ae order XY-789").await;
    let import = u
        .post(
            &format!("{base}/marketplaces/import"),
            json!({
                "marketplace":"amazon","orders_invoiced":true,"reference":"AA1",
                "rows":[{"date":"2026-03-03","kind":"sale","order":"ABC-123","amount":"105"},
                        {"date":"2026-03-03","kind":"sale","order":"XY-789","amount":"105"}],
                "payouts":[{"date":"2026-03-04","amount":"210"}]
            }),
        )
        .await;
    assert_eq!(u.get(&right).await["payment_status"], "paid");
    for path in [unrelated, other, one, two] {
        assert!(u.get(&path).await["payments"].as_array().unwrap().is_empty());
    }
    let s = &import["settlement"];
    assert_eq!(s["payments"], 1);
    assert_eq!(d(&s["unbooked"]), dec("105"));
    let tb = check_books(u, &base, "2026-03-31", "Matched marketplace orders", Expect::default()).await;
    assert_eq!(tb.get("1160"), dec("105"));
}

#[tokio::test]
async fn fee_credit_uses_the_linked_expense_and_its_recovery() {
    let Some((mut co, _, _)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let fees = |date: &str, amount: &str, vat: &str| {
        json!({
            "marketplace":"noon","reference":date,"supplier_trn":"100234567800003",
            "rows":[{"date":date,"kind":"fee","amount":amount},{"date":date,"kind":"fee_vat","amount":vat}]
        })
    };
    let uri = format!("{base}/marketplaces/import");
    let mut january = fees("2026-01-05", "-100", "-5");
    january["fee_invoice"] = json!("NF-1");
    let booked = u.post(&uri, january).await;
    let expense = &booked["settlement"]["documents"][0]["id"];
    u.post(&uri, fees("2026-02-05", "-100", "-5")).await;
    let mut credit = fees("2026-03-05", "100", "5");
    let mut ambiguous = credit.clone();
    ambiguous["reference"] = json!("unallocated");
    credit["fee_expense_id"] = expense.clone();
    let preview = format!("{base}/marketplaces/preview");
    let plan = u.post(&preview, credit.clone()).await;
    assert_eq!(plan["recoverable"], true);
    assert_eq!(&plan["documents"][0]["original"], expense);
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &uri, Some(ambiguous)).await;
    assert_eq!(err["fields"]["fee_expense_id"], "required");
    // A previous import's fee belongs to the legal supplier on that invoice.
    let mut different_supplier = credit.clone();
    different_supplier["supplier_trn"] = json!("100234567801003");
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &preview, Some(different_supplier)).await;
    assert_eq!(err["fields"]["fee_expense_id"], "invalid");
    let saved = u.post(&uri, credit.clone()).await;
    let note = &saved["settlement"]["documents"][0];
    let actual = u.get(&format!("{base}/expenses/{}", id(note))).await;
    assert_eq!(actual["original_document"], "NF-1");
    assert_eq!(d(&actual["totals"]["recoverable_vat_aed"]), dec("-5"));
    assert_eq!(u.post(&uri, credit.clone()).await["duplicate"], true);
    credit["reference"] = json!("over-credit");
    u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &uri, Some(credit)).await;
    let t = check_books(u, &base, "2026-03-31", "Marketplace supplier credit", Expect::default()).await;
    assert_eq!(t.get("1300"), Decimal::ZERO);

    // VAT of 1,000.02 recovered at 50% is 500.01. Both partial credits
    // have an odd number of fils, so rounding their VAT independently takes back 500.02.
    let mut charge = fees("2026-03-10", "-20000.40", "-1000.02");
    charge["fee_invoice"] = json!("NF-3");
    let booked = u.post(&uri, charge).await;
    let fee_id = id(&booked["settlement"]["documents"][0]);
    let fee_path = format!("{base}/expenses/{fee_id}");
    let mut partial = u.get(&fee_path).await;
    partial["recoverable_percent"] = json!("50");
    let partial = u.put(&fee_path, partial).await;
    assert_eq!(d(&partial["totals"]["recoverable_vat_aed"]), dec("500.01"));
    for (date, net, vat, reversed) in
        [("2026-03-11", "0.20", "0.01", "-0.01"), ("2026-03-12", "20000.20", "1000.01", "-500.00")]
    {
        let mut note = fees(date, net, vat);
        note["fee_expense_id"] = json!(fee_id);
        let saved = u.post(&uri, note).await;
        let key = id(&saved["settlement"]["documents"][0]);
        let credit = u.get(&format!("{base}/expenses/{key}")).await;
        assert_eq!(d(&credit["totals"]["recoverable_vat_aed"]), dec(reversed));
    }
    let trial = check_books(u, &base, "2026-03-31", "Split fee credits", Expect::default()).await;
    assert_eq!(trial.get("1300"), Decimal::ZERO);

    // Independent platforms without a TRN can both use the generic importer.
    let mut small = fees("2026-04-04", "-200", "-10");
    small["marketplace"] = json!("other");
    small["supplier_name"] = json!("First Marketplace");
    small["supplier_trn"] = Value::Null;
    u.post(&uri, small).await;
    let mut independent = fees("2026-04-06", "200", "10");
    independent["marketplace"] = json!("other");
    independent["supplier_name"] = json!("Second Marketplace");
    independent["supplier_trn"] = Value::Null;
    let err = u.fails(StatusCode::UNPROCESSABLE_ENTITY, "POST", &preview, Some(independent)).await;
    assert_eq!(err["fields"]["fee_expense_id"], "required");
}

#[tokio::test]
async fn resumed_settlement_counts_only_the_money_actually_collected() {
    let Some((mut co, _, cart)) = shop().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    let invoice = marketplace_sale(u, &base, &cart["customer_id"], "Amazon.ae order ABC-123").await;
    let report = json!({"marketplace":"amazon","reference":"PAYOUT-34","orders_invoiced":true,
       "rows":[{"date":"2026-03-03","kind":"sale","order":"ABC-123","amount":"105"}],
       "payouts":[{"date":"2026-03-04","amount":"105"}]});
    let uri = format!("{base}/marketplaces/import");
    // A competing invoice edit commits after the plan is saved but before the payment can post.
    let mut gate = co.db.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar(
        "UPDATE invoices SET updated_at=updated_at+interval '1 second' WHERE id=$1::uuid RETURNING pg_backend_pid()",
    )
    .bind(invoice.rsplit('/').next().unwrap())
    .fetch_one(&mut *gate)
    .await
    .unwrap();
    let (interrupted, ()) = tokio::join!(u.call("POST", &uri, Some(report.clone())), async {
        crate::common::wait_behind(&co.db, holder, 1).await;
        gate.commit().await.unwrap();
    });
    assert_eq!(interrupted.0, StatusCode::CONFLICT);
    u.post(&format!("{invoice}/payments"), json!({"date":"2026-03-02","amount":"105","method":"30"})).await;
    let done = u.post(&uri, report.clone()).await;
    let s = &done["settlement"];
    assert_eq!(s["payments"], 0);
    assert_eq!(d(&s["unbooked"]), dec("105"));
    assert_eq!(d(&s["left"]), dec("-105"));
    assert_eq!(u.post(&uri, report).await["settlement"]["payments"], 0);
    let b = check_books(u, &base, "2026-03-31", "Independent settlement", Expect::default()).await;
    assert_eq!(b.get("1160"), Decimal::ZERO);
}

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
                    "currency": "AED", "net_amount": "312", "import_value": "792", "vat_amount": "39.60", "treatment": "import_goods",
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
    // Import value includes Excise of 48 × 5 + 20 × 12, paid separately from the supplier.
    assert_eq!(vat_box(&oct, "6").0, dec("792"));
    assert_eq!(vat_box(&oct, "6").1, dec("39.60"), "import VAT, reverse charge");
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
