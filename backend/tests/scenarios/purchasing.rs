//! Scenario: a trading company buys 100 units of a stock item on one purchase order and is billed in three parts as
//! the goods arrive (B089), one bill at a price within the tolerance, one for more than arrived (held from payment, still
//! in the books); a manual journal waits for approval (B092). After each phase both trial balances balance, stock equals
//! 1200, open bills plus receipts not billed yet equal 2000, and the VAT return's box 9 equals 1300.

use rust_decimal::Decimal;
use serde_json::json;

use crate::support::*;

async fn stock_order(co: &mut Co, service: bool) -> String {
    let orders = co.p("purchase-orders");
    let items = co.p("items");
    let u = &mut co.owner;
    let item =
        u.post(&items, json!({"name":"Part", "item_type":"G","unit_code":"H87","price":"25","track_stock":true})).await;
    let mut lines = Vec::new();
    if service {
        lines.push(
            json!({"description":"Consulting","quantity":"1","unit_code":"HUR","unit_price":"100","tax_category":"Z"}),
        );
    }
    lines.push(json!({"item_id":item["id"],"description":"Part","quantity":"100","unit_code":"H87","unit_price":"10","tax_category":"Z"}));
    let po=u.post(&orders,json!({"supplier":{"name":"Hardware Trading","trn":"100222333444003"},"issue_date":"2026-03-01","currency":"AED","lines":lines})).await;
    let path = format!("{orders}/{}", id(&po));
    u.post(&format!("{path}/mark-sent"), json!({})).await;
    path
}

fn quantity(on: &str, q: &str) -> serde_json::Value {
    json!({"date":on,"lines":[{"line":0,"quantity":q}]})
}

/// A purchase is owed from the day it is booked: until the supplier's invoice arrives its goods wait as received and not
/// billed, and money paid on it before is an advance. The aged report, account 2000 and the close agree on both sides.
#[tokio::test]
async fn a_bill_is_payable_from_the_day_it_is_booked() {
    let Some(mut co) = Co::start("Ali", profile("Late Bills LLC", "فواتير متأخرة", "100123456700003")).await
    else {
        return;
    };
    let order = stock_order(&mut co, false).await;
    let base = co.base.clone();
    let u = &mut co.owner;
    // 100 units at 10 arrive in October; their invoice, dated in October, in November.
    u.post(&format!("{order}/receive"), quantity("2026-10-20", "100")).await;
    let billed = json!({ "date": "2026-10-28", "document_number": "HT-9" });
    let mut bill = u.post(&format!("{order}/bill"), billed).await["expense"].clone();
    bill["received_on"] = json!("2026-11-04");
    u.put(&format!("{base}/expenses/{}", id(&bill)), bill).await;
    let owed = || Expect { unbilled: dec("1000"), ..Default::default() };
    check_books(u, &base, "2026-10-31", "goods here, invoice to come", owed()).await;
    check_books(u, &base, "2026-11-04", "invoice here", Expect::default()).await;
    // 300 paid in October on an invoice of 1,050 received in November.
    let rent = json!({ "date": "2026-10-15", "received_on": "2026-11-10", "due_date": "2026-11-30", "supplier_name": "Creek Rentals",
        "supplier_country": "AE", "document_number": "CR-1", "description": "Forklift", "category": "rent", "currency": "AED",
        "net_amount": "1000", "vat_amount": "50", "treatment": "standard" });
    let rent = u.post(&format!("{base}/expenses"), rent).await;
    let paid = json!({ "date": "2026-10-25", "amount": "300", "method": "bank_transfer" });
    u.post(&format!("{base}/expenses/{}/payments", id(&rent)), paid).await;
    let t = check_books(u, &base, "2026-10-31", "paid ahead", owed()).await;
    assert_eq!(t.get("2000"), dec("-700"), "1,000 of goods less 300 paid ahead");
    let aged = u.get(&format!("{base}/ledger/reports/aged-payables?as_of=2026-10-31")).await;
    let kinds: Vec<&str> = aged["items"].as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap()).collect();
    assert_eq!((kinds, d(&aged["reconciliation"]["difference"])), (vec!["advance"], Decimal::ZERO), "{aged}");
    let close = u.get(&format!("{base}/close/2026-10-31")).await;
    let check = close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "payables_difference").unwrap().clone();
    assert_eq!(check["ok"], true, "{check}");
    let t = check_books(u, &base, "2026-11-10", "both invoices here", Expect::default()).await;
    assert_eq!(t.get("2000"), dec("-1750"), "1,000 and 1,050 less 300");
}

#[tokio::test]
async fn stock_clears_only_the_units_on_each_bill() {
    let Some(mut co) = Co::start("Ali", profile("Stock Trading LLC", "ستوك للتجارة", "100123456700003")).await
    else {
        return;
    };
    let order = stock_order(&mut co, false).await;
    let base = co.base.clone();
    let u = &mut co.owner;
    let bill = format!("{order}/bill");
    u.post(&format!("{order}/receive"), quantity("2026-03-02", "100")).await;
    u.post(&bill, quantity("2026-03-03", "40")).await;
    let partial = || Expect { unbilled: dec("600"), ..Default::default() };
    let t = check_books(u, &base, "2026-03-03", "forty billed", partial()).await;
    assert_eq!((t.get("1200"), t.get("5000"), t.get("2000")), (dec("1000"), dec("0"), dec("-1000")));
    u.post(&bill, quantity("2026-04-04", "60")).await;
    assert_eq!(tb(u, &base, "2026-03-31").await.get("5000"), dec("0"));
    let t = check_books(u, &base, "2026-04-04", "all billed", Expect::default()).await;
    assert_eq!((t.get("5000"), t.get("2000")), (dec("0"), dec("-1000")));
}

#[tokio::test]
async fn two_bills_ahead_of_stock_clear_their_own_receipt_shares() {
    let Some(mut co) = Co::start("Leila", profile("Early Trading LLC", "إيرلي للتجارة", "100123456700003")).await
    else {
        return;
    };
    let order = stock_order(&mut co, false).await;
    let base = co.base.clone();
    let u = &mut co.owner;
    let bill = format!("{order}/bill");
    let receive = format!("{order}/receive");
    u.post(&bill, quantity("2026-03-02", "20")).await;
    u.post(&bill, quantity("2026-03-03", "30")).await;
    u.post(&receive, quantity("2026-03-04", "10")).await;
    let t = tb(u, &base, "2026-03-04").await;
    assert_eq!((t.get("1250"), t.get("5000")), (dec("400"), dec("0")), "40 billed units on their way");
    u.post(&receive, quantity("2026-03-05", "90")).await;
    let t =
        check_books(u, &base, "2026-03-05", "half billed", Expect { unbilled: dec("500"), ..Default::default() }).await;
    assert_eq!((t.get("5000"), t.get("2000")), (dec("0"), dec("-1000")));
    u.post(&bill, quantity("2026-03-06", "50")).await;
    check_books(u, &base, "2026-03-06", "all billed", Expect::default()).await;
}

#[tokio::test]
async fn stock_links_commit_with_the_matching_document() {
    let Some(mut co) = Co::start("Amin", profile("Parts LLC", "قطع للتجارة", "100123456700003")).await else {
        return;
    };
    for ahead in [false, true] {
        let order = stock_order(&mut co, false).await;
        let u = &mut co.owner;
        let mut bill = quantity("2026-03-04", "100");
        bill["document_number"] = json!(if ahead { "B-2" } else { "B-1" });
        let receive = quantity("2026-03-03", "100");
        if ahead {
            u.post(&format!("{order}/bill"), bill.clone()).await;
        }
        let po = u.post(&format!("{order}/receive"), receive).await;
        if !ahead {
            u.post(&format!("{order}/bill"), bill).await;
        }
        // PostgreSQL records the writing transaction on each row. Neither row
        // should become visible while the other is waiting for a second commit.
        let together: bool = sqlx::query_scalar(
            "SELECT m.xmin=p.xmin FROM stock_movements m JOIN purchase_orders p
            ON p.company_id=m.company_id WHERE p.id=$1::uuid AND m.id=$2::uuid",
        )
        .bind(id(&po))
        .bind(po["receipts"][0]["movements"][0].as_str().unwrap())
        .fetch_one(&co.db)
        .await
        .unwrap();
        assert!(together, "the receipt link and order must commit together, billed ahead={ahead}");
    }
}

#[tokio::test]
async fn freight_of_three_fils_is_shared_across_six_receipts() {
    let Some(mut co) = Co::start("Dina", profile("Freight LLC", "الشحن", "100123456700003")).await else { return };
    let order = stock_order(&mut co, false).await;
    let (u, base) = (&mut co.owner, &co.base);
    for _ in 0..6 {
        u.post(&format!("{order}/receive"), quantity("2026-03-02", "1")).await;
    }
    u.post(&format!("{order}/bill"), quantity("2026-03-03", "6")).await;
    let freight=u.post(&format!("{base}/expenses"),json!({"date":"2026-03-03","supplier_name":"Freight Co",
        "description":"Freight","category":"other","currency":"AED","net_amount":"0.03","vat_amount":"0","treatment":"out_of_scope"})).await;
    let receipts = u.get(&format!("{base}/stock/receipts")).await;
    let ids: Vec<_> = receipts["receipts"].as_array().unwrap().iter().map(|x| &x["movement_id"]).collect();
    assert_eq!(ids.len(), 6);
    let landed = u
        .post(
            &format!("{base}/stock/landed-costs"),
            json!({"date":"2026-03-03","expense_id":freight["id"],
        "charge":"freight","method":"quantity","movement_ids":ids}),
        )
        .await;
    let values: Vec<_> = landed["lines"].as_array().unwrap().iter().map(|x| d(&x["amount"])).collect();
    assert!(values.iter().all(|x| *x >= Decimal::ZERO), "{values:?}");
    assert_eq!(values.iter().sum::<Decimal>(), dec("0.03"));
    let t = check_books(u, base, "2026-03-03", "landed freight", Expect::default()).await;
    assert_eq!(t.get("1200"), dec("60.03"));
}

#[tokio::test]
async fn cash_clears_the_paid_share_of_goods_and_freight() {
    let Some(mut co) = Co::start("Dina", profile("Freight LLC", "الشحن للتجارة", "100123456700003")).await
    else {
        return;
    };
    let order = stock_order(&mut co, false).await;
    let base = co.base.clone();
    let u = &mut co.owner;
    let po = u.post(&format!("{order}/receive"), quantity("2026-03-02", "100")).await;
    let bill = u.post(&format!("{order}/bill"), quantity("2026-03-03", "100")).await;
    let freight = u
        .post(
            &format!("{base}/expenses"),
            json!({"date":"2026-03-03","supplier_name":"Freight Co","description":"Delivery","category":"other",
        "currency":"AED","net_amount":"100","vat_amount":"0","treatment":"out_of_scope","due_date":"2026-03-31"}),
        )
        .await;
    u.post(
        &format!("{base}/stock/landed-costs"),
        json!({"expense_id":freight["id"],"method":"quantity","charge":"freight","date":"2026-03-03",
        "movement_ids":[po["receipts"][0]["movements"][0]]}),
    )
    .await;
    let payments = |e: &serde_json::Value| format!("{base}/expenses/{}/payments", id(e));
    let goods = payments(&bill["expense"]);
    let fees = payments(&freight);
    let pay = |date: &str, amount: &str| json!({"date":date,"amount":amount,"method":"bank_transfer"});
    u.post(&goods, pay("2026-03-04", "100")).await;
    u.post(&fees, pay("2026-03-04", "10")).await;
    let t = tb_basis(u, &base, "2026-03-04", "cash").await;
    assert_eq!((t.get("5000"), t.get("7900"), t.get("2000")), (dec("0"), dec("0"), dec("-990")));
    let paid = u.post(&goods, pay("2026-03-05", "900")).await;
    u.post(&fees, pay("2026-03-05", "90")).await;
    let t = tb_basis(u, &base, "2026-03-05", "cash").await;
    assert_eq!((t.get("5000"), t.get("7900"), t.get("2000")), (dec("0"), dec("0"), dec("0")));
    let last = paid["payments"].as_array().unwrap().iter().find(|p| d(&p["amount"]) == dec("900")).unwrap();
    u.ok("DELETE", &format!("{goods}/{}", id(last)), None).await;
    let t = tb_basis(u, &base, "2026-03-05", "cash").await;
    assert_eq!((t.get("5000"), t.get("2000")), (dec("0"), dec("-900")));
    check_books(u, &base, "2026-03-05", "part-paid stock", Expect::default()).await;
}

#[tokio::test]
async fn one_fils_is_cleared_once_across_receipts_and_freight() {
    let Some(mut co) = Co::start("Yara", profile("Cables LLC", "الكابلات", "100123456700003")).await else {
        return;
    };
    let order = stock_order(&mut co, false).await;
    let mixed = stock_order(&mut co, true).await;
    let (u, base) = (&mut co.owner, &co.base);
    let po = u.post(&format!("{order}/receive"), quantity("2026-03-02", "1")).await;
    u.post(&format!("{order}/receive"), quantity("2026-03-03", "1")).await;
    let purchase = u.post(&format!("{order}/bill"), quantity("2026-03-04", "2")).await;
    let bill = &purchase["expense"];
    let other = u
        .post(
            &format!("{base}/expenses"),
            json!({"date":"2026-03-04","due_date":"2026-03-31",
        "supplier_name":"Parts","description":"Part and freight","category":"other","currency":"AED",
        "net_amount":"20","vat_amount":"0","treatment":"out_of_scope"}),
        )
        .await;
    let movements = format!("{base}/items/{}/movements", po["lines"][0]["item_id"].as_str().unwrap());
    u.post(
        &movements,
        json!({"kind":"receipt","date":"2026-03-04","quantity":"1","unit_cost":"10","expense_id":other["id"]}),
    )
    .await;
    u.post(
        &format!("{base}/stock/landed-costs"),
        json!({"date":"2026-03-04","expense_id":other["id"],
        "method":"quantity","charge":"freight","movement_ids":[po["receipts"][0]["movements"][0]]}),
    )
    .await;
    for (date, amount, outstanding) in [("2026-03-05", "1.01", "-37.98"), ("2026-03-06", "18.99", "0")] {
        for e in [bill, &other] {
            u.post(
                &format!("{base}/expenses/{}/payments", id(e)),
                json!({"date":date,"amount":amount,"method":"bank_transfer"}),
            )
            .await;
        }
        let t = tb_basis(u, base, date, "cash").await;
        assert_eq!((t.get("5000"), t.get("7900"), t.get("2000")), (dec("0"), dec("0"), dec(outstanding)));
    }
    check_books(u, base, "2026-03-06", "shared clearing", Expect::default()).await;
    // Two equal costs on different accounts. The last line absorbs the odd fils.
    u.post(
        &format!("{mixed}/receive"),
        json!({"date":"2026-03-07","lines":[{"line":0,"quantity":"1"},{"line":1,"quantity":"10"}]}),
    )
    .await;
    let mix = u.post(&format!("{mixed}/bill"), json!({"date":"2026-03-08"})).await;
    u.post(
        &format!("{base}/expenses/{}/payments", id(&mix["expense"])),
        json!({"date":"2026-03-09","amount":"1.01","method":"bank_transfer"}),
    )
    .await;
    let t = tb_basis(u, base, "2026-03-09", "cash").await;
    assert_eq!((t.get("5000"), t.get("7900"), t.get("2000")), (dec("0"), dec("0.51"), dec("-99.50")));
}

#[tokio::test]
async fn stock_clears_the_purchase_line_that_received_the_goods() {
    let Some(mut co) = Co::start("Hala", profile("Mixed Trading LLC", "ميكس للتجارة", "100123456700003")).await
    else {
        return;
    };
    let order = stock_order(&mut co, true).await;
    let u = &mut co.owner;
    u.post(
        &format!("{order}/receive"),
        json!({"date":"2026-03-03","lines":[{"line":0,"quantity":"1"},{"line":1,"quantity":"100"}]}),
    )
    .await;
    u.post(&format!("{order}/bill"), json!({"date":"2026-03-04"})).await;
    let t = check_books(u, &co.base, "2026-03-04", "goods and consulting", Expect::default()).await;
    assert_eq!((t.get("1200"), t.get("5000"), t.get("7900")), (dec("1000"), dec("0"), dec("100")));
}

#[tokio::test]
async fn a_purchase_cost_is_available_for_stock_only_once() {
    let Some(mut co) = Co::start("Aida", profile("Manual Trading LLC", "تجارة يدوية", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let mut other = co.member("Nour", "accountant", None).await;
    let u = &mut co.owner;
    let item = u
        .post(
            &format!("{base}/items"),
            json!({"name":"Gears","item_type":"G","unit_code":"H87","price":"25","track_stock":true}),
        )
        .await;
    let path = format!("{base}/items/{}/movements", id(&item));
    let body = |amount: &str| {
        json!({"date":"2026-03-03","supplier_name":"Parts Trading","description":"Gears","category":"cost_of_sales",
        "currency":"AED","net_amount":amount,"vat_amount":"0","treatment":"out_of_scope"})
    };
    let bill = u.post(&format!("{base}/expenses"), body("1000")).await;
    let receipt =
        json!({"kind":"receipt","date":"2026-03-03","quantity":"100","unit_cost":"10","expense_id":bill["id"]});
    let (a, b) = tokio::join!(u.call("POST", &path, Some(receipt.clone())), other.call("POST", &path, Some(receipt)));
    let mut codes = [a.0.as_u16(), b.0.as_u16()];
    codes.sort();
    assert_eq!(codes, [201, 422], "only one receipt can consume this cost");
    // The receipt took the whole bill: corrected, it is what the goods cost.
    let edit = format!("{base}/expenses/{}", id(&bill));
    for amount in ["500", "999.99", "1000"] {
        u.put(&edit, body(amount)).await;
        let t = check_books(u, &base, "2026-03-31", "one receipt", Expect::default()).await;
        assert_eq!((t.get("5000"), t.get("1200"), t.get("2000")), (dec("0"), dec(amount), dec("0")));
    }
    // One line paid for two receipts at 10 and 20: which of them a lower bill is for, nobody but the user can say.
    let bill = u.post(&format!("{base}/expenses"), body("1100")).await;
    for (quantity, cost) in [("50", "10"), ("30", "20")] {
        let receipt =
            json!({"kind":"receipt","date":"2026-03-04","quantity":quantity,"unit_cost":cost,"expense_id":bill["id"]});
        u.post(&path, receipt).await;
    }
    let edit = format!("{base}/expenses/{}", id(&bill));
    let err = u.fails(axum::http::StatusCode::CONFLICT, "PUT", &edit, Some(body("900"))).await;
    assert_eq!(err["error"], "landed_cost");
    let t = check_books(u, &base, "2026-03-31", "two receipts", Expect::default()).await;
    assert_eq!((t.get("5000"), t.get("1200")), (dec("0"), dec("2100")));
}

#[tokio::test]
async fn billed_goods_keep_their_cost_until_delivery_or_order_closure() {
    let Some(mut co) = Co::start("Farah", profile("Delivery LLC", "التوصيل", "100123456700003")).await else {
        return;
    };
    let order = stock_order(&mut co, false).await;
    let (u, base) = (&mut co.owner, &co.base);
    let bill = u.post(&format!("{order}/bill"), quantity("2026-03-02", "100")).await;
    let expense = &bill["expense"]["id"];
    let po = u.post(&format!("{order}/receive"), quantity("2026-03-03", "40")).await;
    let movements = format!("{base}/items/{}/movements", po["lines"][0]["item_id"].as_str().unwrap());
    let receipt = json!({"kind":"receipt","date":"2026-03-04","quantity":"60","unit_cost":"10","expense_id":expense});
    let freight = json!({"date":"2026-03-04","expense_id":expense,"amount":"600","method":"quantity","preview":true,
        "charge":"freight","movement_ids":[po["receipts"][0]["movements"][0]]});
    let landed = format!("{base}/stock/landed-costs");
    let extra = u.call("POST", &landed, Some(freight)).await.0;
    let manual = u.call("POST", &movements, Some(receipt.clone())).await.0;
    assert_eq!((manual.as_u16(), extra.as_u16()), (422, 422), "the next 60 units already claim this cost");
    let choices = u.get(&format!("{landed}/expenses")).await;
    let entry = choices["expenses"].as_array().unwrap().iter().find(|e| e["id"] == *expense).unwrap();
    assert_eq!(d(&entry["available"]), dec("0"));
    u.post(&format!("{order}/close"), json!({})).await;
    u.post(&movements, receipt).await;
    // The 60 not delivered were on their way until the order was closed, today.
    let today = crate::support::today().to_string();
    let t = check_books(u, base, &today, "short delivery closed", Expect::default()).await;
    let held = [t.get("1250"), t.get("5000"), t.get("1200"), t.get("2000")];
    assert_eq!(held, ["0", "0", "1000", "-1000"].map(dec));
}

#[tokio::test]
async fn an_empty_delivery_never_receives_the_order() {
    let Some(mut co) = Co::start("Maryam", profile("Supplies LLC", "التوريدات", "100123456700003")).await
    else {
        return;
    };
    let order = stock_order(&mut co, false).await;
    let u = &mut co.owner;
    let url = format!("{order}/receive");
    for body in [
        json!({"lines":[]}),
        json!({}),
        quantity("2026-03-02", "0"),
        json!({"receive_all":true,"lines":[{"line":0,"quantity":"1"}]}),
    ] {
        let err = u.fails(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "POST", &url, Some(body)).await;
        assert!(err["fields"]["lines"].is_string());
    }
    assert_eq!(u.get(&order).await["receipts"], json!([]));
    let po = u.post(&url, json!({"date":"2026-03-02","receive_all":true})).await;
    assert_eq!(po["status"], "received");
    assert_eq!(d(&po["lines"][0]["received"]), dec("100"));
    assert_eq!(stock_value(u, &co.base, "2026-03-02").await, dec("1000"));
}

async fn purchase_debit(u: &mut User, base: &str, amount: &str) -> String {
    let a = u.post(&format!("{base}/bank/accounts"), json!({"name":"Operating"})).await;
    u.post(
        &format!("{base}/bank/accounts/{}/import", id(&a)),
        json!({"content":format!("Date,Description,Amount\n2026-03-08,Supply,-{amount}\n")}),
    )
    .await;
    let list = u.get(&format!("{base}/bank/transactions?account_id={}", id(&a))).await;
    format!("{base}/bank/transactions/{}", id(&list["items"][0]))
}

#[tokio::test]
async fn settled_bill_stays_posted_when_an_edit_needs_approval() {
    let Some(mut co) = Co::start("Fara", profile("Supplies LLC", "التوريدات", "100123456700003")).await else {
        return;
    };
    let mut staff = co.member("Zain", "accountant", None).await;
    let base = co.base.clone();
    let u = &mut co.owner;
    u.put(&format!("{base}/expense-approvals/settings"), json!({"enabled":true})).await;
    let bill=staff.post(&format!("{base}/expenses"),json!({"date":"2026-03-05","supplier_name":"Supply","description":"Office services",
        "category":"office","currency":"AED","net_amount":"1000","vat_amount":"50","treatment":"standard","due_date":"2026-03-20"})).await;
    let path = format!("{base}/expenses/{}", id(&bill));
    let bank = purchase_debit(u, &base, "1050").await;
    let link = json!({"links":[{"kind":"expense","id":bill["id"]}]});
    u.post(&format!("{path}/approve"), json!({})).await;
    u.post(&format!("{bank}/match"), link).await;
    let mut edit = staff.get(&path).await;
    edit["notes"] = json!("Filing note");
    let err = staff.fails(axum::http::StatusCode::CONFLICT, "PUT", &path, Some(edit)).await;
    assert_eq!(err["error"], "bill_has_payments");
    let kept = u.get(&path).await;
    assert!(kept["approval"].is_null());
    assert_eq!(kept["payments"].as_array().unwrap().len(), 1);
    check_books(u, &base, "2026-03-31", "settled and approved", Expect::default()).await;
    u.post(&format!("{bank}/reset"), json!({})).await;
    let mut free = staff.get(&path).await;
    free["notes"] = json!("Ready for review");
    assert_eq!(staff.put(&path, free).await["approval"], "pending");
    u.fails(
        axum::http::StatusCode::CONFLICT,
        "POST",
        &format!("{bank}/match"),
        Some(json!({"links":[{"kind":"expense","id":bill["id"]}]})),
    )
    .await;
}

#[tokio::test]
async fn immediate_purchase_keeps_the_matched_bank_settlement() {
    let Some(mut co) = Co::start("Zara", profile("Supply LLC", "التوريدات", "100123456700003")).await else {
        return;
    };
    let base = co.base.clone();
    let u = &mut co.owner;
    let input = json!({"date":"2026-03-08","supplier_name":"Supply","description":"Stationery","category":"office","currency":"AED","net_amount":"100","vat_amount":"5","treatment":"standard"});
    let expense = u.post(&format!("{base}/expenses"), input).await;
    let path = format!("{base}/expenses/{}", id(&expense));
    let bank = purchase_debit(u, &base, "105").await;
    let lease = fiscenvo::try_lock(&co.db, &format!("bank-doc:{}", id(&expense))).await.unwrap().unwrap();
    let (status, err) = u.call("PUT", &path, Some(expense.clone())).await;
    lease.release().await;
    assert_eq!((status, err["error"].as_str()), (axum::http::StatusCode::CONFLICT, Some("expense_changed")));
    u.post(&format!("{bank}/match"), json!({"links":[{"kind":"expense","id":expense["id"]}]})).await;
    let mut edit = u.get(&path).await;
    for changes in [
        json!({"net_amount":"200","vat_amount":"10"}),
        json!({"due_date":"2026-03-20"}),
        json!({"date":"2026-03-07"}),
        json!({"payment_method":"cash"}),
    ] {
        let mut next = edit.clone();
        next.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        let err = u.fails(axum::http::StatusCode::CONFLICT, "PUT", &path, Some(next)).await;
        assert_eq!(err["error"], "reconciled");
    }
    edit["notes"] = json!("Filed");
    u.put(&path, edit).await;
    check_books(u, &base, "2026-03-31", "matched purchase unchanged", Expect::default()).await;
    u.post(&format!("{bank}/reset"), json!({})).await;
    let mut free = u.get(&path).await;
    free["net_amount"] = json!("200");
    free["vat_amount"] = json!("10");
    u.put(&path, free).await;
}

#[tokio::test]
async fn applied_supplier_credit_keeps_its_rate_and_both_references() {
    let Some(mut co) = Co::start("Jana", profile("Purchases LLC", "المشتريات", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let u = &mut co.owner;
    let path = format!("{base}/expenses");
    let input = |credit: bool| {
        json!({"date":"2026-03-08","supplier_name":"Depot","description":"Office supplies","category":"office",
        "credit_note":credit,"document_number":if credit {"CN-1"} else {"B-1"},"currency":"EUR","exchange_rate":"4",
        "net_amount":"1000","vat_amount":"0","treatment":"out_of_scope","due_date":"2026-03-15"})
    };
    let bill = u.post(&path, input(false)).await;
    let credit = u.post(&path, input(true)).await;
    let apply = format!("{path}/{}/apply-credit", id(&bill));
    let paid = u.post(&apply, json!({"credit_note_id":credit["id"]})).await;
    for side in [&credit, &bill] {
        let doc = format!("{path}/{}", id(side));
        let current = u.get(&doc).await;
        for (k, v) in [("exchange_rate", "4.1"), ("supplier_name", "Other"), ("document_number", "Amended")] {
            let mut edit = current.clone();
            edit[k] = json!(v);
            let err = u.fails(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "PUT", &doc, Some(edit)).await;
            assert_eq!(err["fields"][k], "has_payments");
        }
    }
    let as_of = fiscenvo::invoices::today().to_string();
    assert_eq!(check_books(u, &base, &as_of, "paired credit", Expect::default()).await.get("2000"), dec("0"));
    u.ok("DELETE", &format!("{path}/{}/payments/{}", id(&bill), id(&paid["payments"][0])), None).await;
    let mut edit = input(true);
    edit["exchange_rate"] = json!("4.1");
    u.put(&format!("{path}/{}", id(&credit)), edit).await;
    u.post(&apply, json!({"credit_note_id":credit["id"]})).await;
    for side in [&credit, &bill] {
        assert_eq!(d(&u.get(&format!("{path}/{}", id(side))).await["open_balance"]), dec("0"));
    }
    let books = check_books(u, &base, &as_of, "corrected paired rate", Expect::default()).await;
    assert_eq!(books.get("2000"), dec("0"));
    assert_eq!(books.get("7300"), dec("100"));
}

#[tokio::test]
async fn numbered_purchase_vouchers_keep_the_payment_they_prove() {
    let Some(mut co) = Co::start("Maha", profile("Stationery LLC", "القرطاسية", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let u = &mut co.owner;
    let input = json!({"date":"2026-03-03","description":"Office supplies","supplier_name":"Depot","category":"office",
        "currency":"AED","net_amount":"100","vat_amount":"0","treatment":"out_of_scope","payment_method":"cash"});
    let bought = u.post(&format!("{base}/expenses"), input.clone()).await;
    let path = format!("{base}/expenses/{}", id(&bought));
    let voucher = format!("{path}/voucher?format=json");
    let proof = u.get(&voucher).await;
    assert_eq!(proof["number"], "PV-00001");
    for changes in [
        json!({"credit_note":true,"net_amount":"50"}),
        json!({"supplier_name":"Different"}),
        json!({"paid_at":"2026-03-04"}),
        json!({"payment_method":"bank_transfer"}),
    ] {
        let mut next = input.clone();
        next.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        let err = u.fails(axum::http::StatusCode::CONFLICT, "PUT", &path, Some(next)).await;
        assert_eq!(err["error"], "voucher_locked");
    }
    let mut memo = input.clone();
    memo["notes"] = json!("Checked");
    u.put(&path, memo).await;
    assert_eq!(u.get(&voucher).await, proof);
    let mut replacement = input.clone();
    replacement["credit_note"] = json!(true);
    replacement["net_amount"] = json!("50");
    let reversed = u.post(&format!("{path}/reverse"), json!({"replacement":replacement})).await;
    let fresh = u.get(&format!("{base}/expenses/{}/voucher?format=json", id(&reversed["replacement"]))).await;
    assert_eq!((fresh["number"].as_str(), d(&fresh["amount"])), (Some("RV-00001"), dec("50")));
    let mut delayed = input;
    delayed["payment_method"] = json!("bank_transfer");
    delayed["due_date"] = json!("2026-03-12");
    let bill = u.post(&format!("{base}/expenses"), delayed).await;
    let path = format!("{base}/expenses/{}", id(&bill));
    for n in ["20", "30"] {
        u.post(&format!("{path}/payments"), json!({"amount":n,"date":"2026-03-05","method":"cash"})).await;
    }
    let printed = u.get(&format!("{path}/voucher?format=json")).await;
    assert_eq!(d(&printed["documents"][0]["balance"]), dec("50"));
    let mut changed = u.get(&path).await;
    changed["net_amount"] = json!("150");
    u.fails(axum::http::StatusCode::CONFLICT, "PUT", &path, Some(changed.clone())).await;
    let first = format!("{path}/payments/{}", id(&changed["payments"][0]));
    u.fails(axum::http::StatusCode::CONFLICT, "DELETE", &first, None).await;
    u.ok("DELETE", &format!("{path}/payments/{}", id(&changed["payments"][1])), None).await;
    u.ok("DELETE", &first, None).await;
}

#[tokio::test]
async fn order_billed_in_parts_with_matching_and_approvals() {
    let Some(mut co) =
        Co::start("Omar Haddad", profile("Falcon Trading LLC", "فالكون للتجارة ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let mut sara = co.member("Sara Ali", "admin", None).await;
    let u = &mut co.owner;
    u.put(
        &p("tax-settings"),
        json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
    )
    .await;
    u.put(
        &p("approvals/settings"),
        json!({ "journals": { "enabled": true }, "matching": { "bill_on": "received", "quantity_tolerance_pct": "0", "price_tolerance_pct": "2" } }),
    )
    .await;
    let item = id(&u
        .post(&p("items"), json!({ "name": "Router AX3000", "item_type": "G", "unit_code": "H87", "price": "25", "track_stock": true }))
        .await);
    let po = id(&u
        .post(
            &p("purchase-orders"),
            json!({ "supplier": { "name": "Gulf Networks LLC", "trn": "100222333444003" }, "issue_date": "2026-11-01", "currency": "AED",
                    "lines": [{ "item_id": item, "description": "Router AX3000", "quantity": "100", "unit_code": "H87", "unit_price": "10", "tax_category": "S" }] }),
        )
        .await);
    let po = p(&format!("purchase-orders/{po}"));
    u.post(&format!("{po}/mark-sent"), json!({})).await;
    let receive = |q: &str, on: &str| json!({ "date": on, "lines": [{ "line": 0, "quantity": q }] });

    // Phase 1: 40 arrive (owed to the supplier until billed), then their bill.
    u.post(&format!("{po}/receive"), receive("40", "2026-11-03")).await;
    check_books(u, &base, "2026-11-03", "40 received", Expect { unbilled: dec("400"), ..Default::default() }).await;
    u.post(&format!("{po}/bill"), json!({ "date": "2026-11-04", "document_number": "GN-1" })).await;
    check_books(u, &base, "2026-11-04", "40 billed", Expect::default()).await;

    // Phase 2: 35 more, billed 1% above the order's price (within the 2% tolerance: matched); the difference goes to the units.
    u.post(&format!("{po}/receive"), receive("35", "2026-11-10")).await;
    let b2 = u
        .post(&format!("{po}/bill"), json!({ "date": "2026-11-11", "document_number": "GN-2", "lines": [{ "line": 0, "quantity": "35", "unit_price": "10.10" }] }))
        .await;
    assert_eq!(b2["purchase_order"]["bills"][1]["variances"], json!([]));
    let t = check_books(u, &base, "2026-11-11", "75 billed", Expect::default()).await;
    assert_eq!(
        (t.get("1200"), t.get("5000")),
        (dec("753.50"), dec("0")),
        "40 at 10 and 35 at the 10.10 billed for them, all still held"
    );

    // Phase 3: 25 arrive, the supplier bills 30: held from payment, but in the books like any bill.
    u.post(&format!("{po}/receive"), receive("25", "2026-11-17")).await;
    let b3 = u
        .post(
            &format!("{po}/bill"),
            json!({ "date": "2026-11-18", "document_number": "GN-3", "lines": [{ "line": 0, "quantity": "30" }] }),
        )
        .await;
    assert_eq!(
        (b3["purchase_order"]["status"].as_str(), b3["purchase_order"]["bills"][2]["hold"].as_str()),
        (Some("billed"), Some("pending"))
    );
    let t = check_books(u, &base, "2026-11-30", "100 received, 105 billed", Expect::default()).await;
    assert_eq!((t.get("1200"), t.get("2000")), (dec("1003.50"), dec("-1106.18")));
    let held = b3["expense"]["id"].as_str().unwrap().to_string();
    let decided = sara
        .post(&format!("{po}/bills/{held}/reject"), json!({ "comment": "5 units not delivered: credit note asked", "updated_at": b3["purchase_order"]["bills"][2]["hold_request"]["updated_at"] }))
        .await;
    assert_eq!(decided["status"], "rejected", "rejected keeps it held (disputed)");

    // A manual journal waits for an admin: not in the books until approved.
    let before = tb(u, &base, "2026-11-30").await;
    let mut omar = co.member("Omar Saleh", "accountant", None).await;
    let j = omar
        .call(
            "POST",
            &format!("{base}/ledger/journals"),
            Some(json!({ "date": "2026-11-30", "memo": "Freight accrual",
            "lines": [{ "account": "5000", "debit": "120" }, { "account": "2500", "credit": "120" }] })),
        )
        .await;
    assert_eq!(j.0, axum::http::StatusCode::ACCEPTED);
    let u = &mut co.owner;
    let t = check_books(u, &base, "2026-11-30", "journal pending", Expect::default()).await;
    assert_eq!((t.get("5000"), t.get("2500")), (before.get("5000"), before.get("2500")));
    let jid = j.1["id"].as_str().unwrap().to_string();
    sara.post(&format!("{base}/ledger/journals/{jid}/approve"), json!({})).await;
    let t = check_books(u, &base, "2026-11-30", "journal approved", Expect::default()).await;
    assert_eq!(t.get("2500"), dec("-120"));

    // The VAT return: the three bills' input tax, as booked in 1300.
    let filing = u.get(&format!("{base}/filings/vat/2026-11-01")).await;
    let (_, vat9, _) = vat_box(&filing, "9");
    assert_eq!((vat9, t.get("1300")), (dec("52.68"), dec("52.68")), "20.00 + 17.68 + 15.00");
    assert_eq!(t.get("1300") + t.get("2100"), vat9 - Decimal::ZERO);
}
