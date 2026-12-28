//! Scenario: a fit-out contractor (B151). A contract of AED 1,000,000 with a 10% advance recovered 10% a certificate
//! and 10% retention left off the tax invoices until released; a second contract with 5% retention taxed upfront; a
//! subcontractor's bill with 10% held back. After every phase both trial balances balance, receivables, payables and
//! advances agree with their control accounts, and the VAT return and the FAF reconcile with the books; retention
//! receivable and payable clear once released and paid.

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

fn order(customer: &str, price: &str, retention: Value) -> Value {
    json!({ "customer_id": customer, "issue_date": today().to_string(), "currency": "AED", "payment_means": "30",
            "transaction_flags": "00000000", "advance_recovery": "10", "retention": retention,
            "lines": [{ "description": "Fit-out works", "item_type": "S", "quantity": "1", "unit_code": "LS",
                        "unit_price": price, "tax_category": "S" }] })
}

#[tokio::test]
async fn contractor_bills_progress_with_retention() {
    let Some(mut co) =
        Co::start("Rashid Al Mazrouei", profile("Gulf Interiors LLC", "الخليج للديكور ذ.م.م", "100123456700003")).await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let month = today().replace_day(1).unwrap().to_string();
    let now = today().to_string();
    co.owner
        .put(
            &p("tax-settings"),
            json!({ "vat_period_months": 1, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 }),
        )
        .await;
    co.owner.post(&p("bank/accounts"), json!({ "name": "Emirates NBD", "opening_balance": "0" })).await;
    let u = &mut co.owner;
    let oasis = id(&u
        .post(
            &p("customers"),
            json!({ "kind": "business", "name": "Oasis Towers", "legal_name": "Oasis Towers LLC",
              "trn": "100765432100003", "tin": "1007654321",
              "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } }),
        )
        .await);
    let pay = |amount: &str| json!({ "date": now, "amount": amount, "method": "30" });
    let issue = |id: &str| format!("{base}/invoices/{id}/issue");

    // --- Contract 1: retention left off the tax invoices (on release) -------------------------------------
    let so = id(&u
        .post(&p("sales-orders"), order(&oasis, "1000000", json!({ "percent": "10", "vat": "on_release" })))
        .await);
    u.post(&p(&format!("sales-orders/{so}/status")), json!({ "status": "confirmed" })).await;
    let dep = u.post(&p(&format!("sales-orders/{so}/deposit")), json!({ "percent": "10" })).await;
    let dep = dep["invoice_id"].as_str().unwrap().to_string();
    u.post(&issue(&dep), json!({})).await;
    u.post(&p(&format!("invoices/{dep}/payments")), pay("105000")).await;
    let c1 = u.post(&p(&format!("sales-orders/{so}/invoice")), json!({ "percent": "30" })).await;
    let c1 = c1["invoice_id"].as_str().unwrap().to_string();
    let issued = u.post(&issue(&c1), json!({})).await;
    assert_eq!(
        (d(&issued["totals"]["tax_exclusive"]), d(&issued["totals"]["tax_total"])),
        (dec("240000"), dec("12000"))
    );
    u.post(&p(&format!("invoices/{c1}/payments")), pay("252000")).await;
    let t = check_books(u, &base, &now, "certificate 1", Expect::default()).await;
    assert_eq!((t.get("1105"), t.get("4000"), t.get("2400")), (dec("30000"), dec("-300000"), dec("-70000")));

    // The release: its own tax invoice; revenue is not booked twice.
    let rel = u.post(&p(&format!("invoices/{c1}/retention/release")), json!({})).await;
    let rel = rel["invoice_id"].as_str().unwrap().to_string();
    u.post(&issue(&rel), json!({})).await;
    u.post(&p(&format!("invoices/{rel}/payments")), pay("31500")).await;
    let t = check_books(u, &base, &now, "retention released", Expect::default()).await;
    assert_eq!((t.get("1105"), t.get("4000")), (Decimal::ZERO, dec("-300000")));

    // --- Contract 2: 5% retention taxed upfront ------------------------------------------------------
    let so2 =
        id(&u.post(&p("sales-orders"), order(&oasis, "100000", json!({ "percent": "5", "vat": "upfront" }))).await);
    u.post(&p(&format!("sales-orders/{so2}/status")), json!({ "status": "confirmed" })).await;
    let c2 = u.post(&p(&format!("sales-orders/{so2}/invoice")), json!({ "percent": "100" })).await;
    let c2 = c2["invoice_id"].as_str().unwrap().to_string();
    let issued = u.post(&issue(&c2), json!({})).await;
    assert_eq!((d(&issued["totals"]["tax_total"]), d(&issued["totals"]["due"])), (dec("5000"), dec("100000")));
    u.post(&p(&format!("invoices/{c2}/payments")), pay("100000")).await;
    let t = check_books(u, &base, &now, "upfront retention held", Expect::default()).await;
    assert_eq!(t.get("1105"), dec("5000"));
    // The aged receivables reconcile with 1100: the retention waits in 1105, and the statement shows it on its own line.
    let aged = u.get(&p(&format!("ledger/reports/aged-receivables?as_of={now}"))).await;
    assert_eq!(d(&aged["reconciliation"]["difference"]), Decimal::ZERO, "{}", aged["reconciliation"]);
    let st = u.get(&p(&format!("customers/{oasis}/statement?from={month}&to={now}"))).await;
    let acc = &st["accounts"][0];
    let held: Vec<Decimal> =
        acc["lines"].as_array().unwrap().iter().filter(|l| l["kind"] == "retention").map(|l| d(&l["amount"])).collect();
    assert_eq!((held, d(&acc["closing"])), (vec![dec("-5000")], Decimal::ZERO), "{acc}");
    u.post(&p(&format!("invoices/{c2}/retention/release")), json!({})).await;
    u.post(&p(&format!("invoices/{c2}/payments")), pay("5000")).await;
    let t = check_books(u, &base, &now, "upfront retention collected", Expect::default()).await;
    assert_eq!((t.get("1105"), t.get("1100")), (Decimal::ZERO, Decimal::ZERO));

    // --- A subcontractor's bill: 10% held in retention payable, released and paid ---------------------------
    let bill = json!({ "date": now, "supplier_name": "Al Futtaim MEP", "supplier_trn": "100222333400003", "supplier_country": "AE",
                       "document_number": "AFM-12", "description": "MEP works", "category": "cost_of_sales", "currency": "AED",
                       "net_amount": "100000", "vat_amount": "5000", "treatment": "standard", "recoverable_percent": "100",
                       "due_date": now });
    let b = id(&u.post(&p("expenses"), bill).await);
    u.post(&p(&format!("expenses/{b}/retention")), json!({ "percent": "10" })).await;
    u.post(&p(&format!("expenses/{b}/payments")), json!({ "date": now, "amount": "95000", "method": "bank_transfer" }))
        .await;
    let t = check_books(u, &base, &now, "subcontractor retention held", Expect::default()).await;
    assert_eq!((t.get("2010"), t.get("2000")), (dec("-10000"), Decimal::ZERO));
    u.post(&p(&format!("expenses/{b}/retention/release")), json!({})).await;
    u.post(&p(&format!("expenses/{b}/payments")), json!({ "date": now, "amount": "10000", "method": "bank_transfer" }))
        .await;
    let t = check_books(u, &base, &now, "subcontractor paid in full", Expect::default()).await;
    assert_eq!((t.get("2010"), t.get("2000")), (Decimal::ZERO, Decimal::ZERO));

    // The month's VAT return: the deposit, the certificate, the release and contract 2 once each (5,000 + 12,000 +
    // 1,500 + 5,000), the subcontractor's 5,000 recovered; it reconciles with the books and the FAF.
    let f = check_vat(u, &base, &month, &now, "the month").await;
    assert_eq!((vat_box(&f, "12").1, vat_box(&f, "13").1), (dec("23500"), dec("5000")));
    let _: Value = f;
}

async fn contract() -> Option<(Co, Value)> {
    let mut co = Co::start("Rashid", profile("Gulf Interiors LLC", "الخليج للديكور ذ.م.م", "100123456700003")).await?;
    let buyer = co
        .owner
        .post(
            &co.p("customers"),
            json!({"kind":"business","name":"Oasis Towers","legal_name":"Oasis Towers LLC","trn":"100765432100003",
        "legal_id_type":"TL","legal_id":"TL-127","legal_id_authority":"ADDED",
        "address":{"street":"Khalifa St","city":"Abu Dhabi","emirate":"AUH","country":"AE"}}),
        )
        .await;
    let input = order(&id(&buyer), "500", json!({"percent":"10","vat":"on_release"}));
    Some((co, input))
}

#[tokio::test]
async fn retention_release_fx() {
    let Some((mut co, mut input)) = contract().await else { return };
    input["currency"] = json!("EUR");
    input["exchange_rate"] = json!("4");
    input["lines"][0]["unit_price"] = json!("10000");
    let inv = co.p("invoices");
    let u = &mut co.owner;
    let original = id(&u.post(&inv, input.clone()).await);
    u.post(&format!("{inv}/{original}/issue"), json!({})).await;
    // A release line at its own rate, independent of the day's published FX cache.
    input.as_object_mut().unwrap().remove("retention");
    input["lines"][0]["retention_of"] = json!(original);
    input["lines"][0]["unit_price"] = json!("1000");
    input["exchange_rate"] = json!("4.2");
    let path = format!("{inv}/{}", id(&u.post(&inv, input).await));
    u.post(&format!("{path}/issue"), json!({})).await;
    let report = format!("{}/ledger/reports/fx", co.base);
    let r = u.get(&report).await;
    assert_eq!(d(&r["currencies"][0]["realised"]), dec("200"));
    assert_eq!(r["currencies"][0]["items"][0]["kind"], "retention_release");
    assert_eq!(tb(u, &co.base, &today().to_string()).await.get("7300"), dec("-200"));
    assert_eq!(tb_basis(u, &co.base, &today().to_string(), "cash").await.get("7300"), Decimal::ZERO);
    assert_eq!(d(&u.get(&format!("{report}?basis=cash")).await["total"]), Decimal::ZERO);
    u.put(&format!("{}/ledger/settings", co.base), json!({"basis":"cash"})).await;
    assert_eq!(u.get(&report).await["currencies"], json!([]));
    let report = format!("{report}?basis=accrual");
    let note = u.post(&format!("{path}/credit-note"), json!({})).await;
    u.post(&format!("{inv}/{}/issue", id(&note)), json!({})).await;
    assert_eq!(d(&u.get(&report).await["total"]), Decimal::ZERO);
}

#[tokio::test]
async fn release_bills_only_categories_still_held() {
    let Some((mut co, mut input)) = contract().await else { return };
    let inv = co.p("invoices");
    let u = &mut co.owner;
    let mut zero = input["lines"][0].clone();
    zero["tax_category"] = json!("Z");
    input["lines"].as_array_mut().unwrap().push(zero);
    let source = format!("{inv}/{}", id(&u.post(&inv, input).await));
    u.post(&format!("{source}/issue"), json!({})).await;
    let mut cn = u.post(&format!("{source}/credit-note"), json!({})).await;
    cn["lines"].as_array_mut().unwrap().retain(|l| l["tax_category"] == "S");
    let credit = format!("{inv}/{}", id(&cn));
    u.put(&credit, cn).await;
    u.post(&format!("{credit}/issue"), json!({})).await;
    let released = u.post(&format!("{source}/retention/release"), json!({})).await;
    let path = format!("{inv}/{}", released["invoice_id"].as_str().unwrap());
    let mut draft = u.get(&path).await;
    assert_eq!(d(&draft["totals"]["tax_total"]), Decimal::ZERO);
    assert_eq!(draft["lines"][0]["tax_category"], "Z");
    assert_eq!(d(&draft["lines"][0]["unit_price"]), dec("50"));
    draft["lines"][0]["tax_category"] = json!("S");
    let mut wrong = u.put(&path, draft).await;
    let refused = u.fails(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "POST", &format!("{path}/issue"), None).await;
    assert_eq!(refused["fields"]["lines.0.retention_of"], "out_of_range");
    wrong["lines"][0]["tax_category"] = json!("Z");
    u.put(&path, wrong).await;
    u.post(&format!("{path}/issue"), json!({})).await;
    let t = tb(u, &co.base, &today().to_string()).await;
    assert_eq!((t.get("1105"), t.get("2100"), t.get("1100")), (dec("0"), dec("0"), dec("500")));
}

#[tokio::test]
async fn a_retention_release_keeps_each_exemption_reason() {
    let Some((mut co, mut input)) = contract().await else { return };
    let line = input["lines"][0].clone();
    input["lines"] = ["DL8.46.2", "DL8.46.3"]
        .map(|reason| {
            let mut l = line.clone();
            l["tax_category"] = json!("E");
            l["exemption_code"] = json!(reason);
            l
        })
        .into_iter()
        .collect();
    let inv = co.p("invoices");
    let u = &mut co.owner;
    let source = format!("{inv}/{}", id(&u.post(&inv, input).await));
    u.post(&format!("{source}/issue"), json!({})).await;
    let released = u.post(&format!("{source}/retention/release"), json!({})).await;
    let path = format!("{inv}/{}", released["invoice_id"].as_str().unwrap());
    let draft = u.get(&path).await;
    let lines = draft["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    for (line, reason) in lines.iter().zip(["DL8.46.2", "DL8.46.3"]) {
        assert_eq!(line["exemption_code"], reason);
        assert_eq!(d(&line["unit_price"]), dec("50"));
    }
    u.post(&format!("{path}/issue"), json!({})).await;
    assert_eq!(tb(u, &co.base, &today().to_string()).await.get("1105"), Decimal::ZERO);
}

#[tokio::test]
async fn retention_rounding_never_exceeds_the_contract() {
    let Some((mut co, mut input)) = contract().await else { return };
    let line = input["lines"][0].clone();
    input["lines"] = ["S", "Z", "E", "O"]
        .map(|cat| {
            let mut l = line.clone();
            l["unit_price"] = json!(if cat == "O" { "0.01" } else { "2500.05" });
            l["tax_category"] = json!(cat);
            if cat == "E" {
                l["exemption_code"] = json!("DL8.46.2");
            }
            l
        })
        .into_iter()
        .collect();
    let draft = co.owner.post(&co.p("invoices"), input).await;
    assert_eq!(d(&draft["retention_totals"]["withheld"]), dec("750.02"));
    let path = co.p(&format!("invoices/{}", id(&draft)));
    co.owner.post(&format!("{path}/issue"), json!({})).await;
    let released = co.owner.post(&format!("{path}/retention/release"), json!({"amount":"0.02"})).await;
    let draft = co.owner.get(&co.p(&format!("invoices/{}", released["invoice_id"].as_str().unwrap()))).await;
    assert_eq!(d(&draft["totals"]["tax_exclusive"]), dec("0.02"));
}

#[tokio::test]
async fn upfront_retention_cannot_exceed_the_discounted_invoice() {
    let Some((mut co, mut input)) = contract().await else { return };
    let path = co.p("invoices");
    input["lines"][0]["unit_price"] = json!("1000");
    input["lines"][0]["tax_category"] = json!("Z");
    input["adjustments"] = json!([{"amount":"100","reason":"Discount","tax_category":"Z"}]);
    for pct in ["100", "90.01"] {
        input["retention"] = json!({"percent":pct,"vat":"upfront"});
        let err =
            co.owner.fails(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(input.clone())).await;
        assert_eq!(err["fields"]["retention.percent"], "out_of_range");
    }
    input["retention"]["percent"] = json!("90");
    let draft = co.owner.post(&path, input).await;
    co.owner.post(&format!("{path}/{}/issue", id(&draft)), json!({})).await;
    let t = tb(&mut co.owner, &co.base, &today().to_string()).await;
    assert_eq!((t.get("1105"), t.get("1100")), (dec("900"), Decimal::ZERO));
}

/// Retention of 100 whose VAT falls due within a month: with its release drafted it is still outstanding, in the report
/// and on the dashboard, and only marked as being invoiced; the release issued, it is gone from both.
#[tokio::test]
async fn a_release_draft_keeps_the_retention_outstanding() {
    let Some((mut co, mut input)) = contract().await else { return };
    let base = co.base.clone();
    let u = &mut co.owner;
    input["issue_date"] = json!((today() - time::Duration::days(340)).to_string());
    input["lines"][0]["unit_price"] = json!("1000");
    let inv = format!("{base}/invoices/{}", id(&u.post(&format!("{base}/invoices"), input).await));
    u.post(&format!("{inv}/issue"), json!({})).await;
    let outstanding = async |u: &mut User| {
        let r = u.get(&format!("{base}/reports/retention")).await;
        let row = &r["rows"][0];
        let bell = u.get(&format!("{base}/filings")).await;
        let reminded = bell["notices"].as_array().unwrap().iter().any(|n| n["code"] == "retention_vat_due");
        (d(&row["held"]), d(&row["being_invoiced"]), d(&row["released"]), d(&r["total_aed"]), reminded)
    };
    let zero = Decimal::ZERO;
    assert_eq!(outstanding(u).await, (dec("100"), zero, zero, dec("100"), true));
    let draft = u.post(&format!("{inv}/retention/release"), json!({})).await;
    let release = format!("{base}/invoices/{}", draft["invoice_id"].as_str().unwrap());
    assert_eq!(outstanding(u).await, (dec("100"), dec("100"), zero, dec("100"), true));
    let card = u.get(&inv).await["retention_totals"].clone();
    assert_eq!((d(&card["held"]), card["releasable"].as_bool()), (dec("100"), Some(false)));
    // Nothing is left for a second draft or a write-off.
    for action in ["release", "write-off"] {
        let path = format!("{inv}/retention/{action}");
        let err =
            u.fails(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "POST", &path, Some(json!({"amount":"1"}))).await;
        assert_eq!(err["fields"]["amount"], "out_of_range");
    }
    u.post(&format!("{release}/issue"), json!({})).await;
    assert_eq!(outstanding(u).await, (zero, zero, zero, zero, false), "no row is left");
}

/// USD 2 withheld at 3.6725 is 7.35 in 1105. The first release of USD 1 takes 3.67 and the last one the 3.68 left; its
/// credit note puts 3.68 back, and a write-off then takes it.
#[tokio::test]
async fn the_last_release_takes_the_dirhams_left_of_a_foreign_retention() {
    let Some((mut co, mut input)) = contract().await else { return };
    let base = co.base.clone();
    let inv = co.p("invoices");
    let now = today().to_string();
    let u = &mut co.owner;
    input["currency"] = json!("USD");
    input["exchange_rate"] = json!("3.6725");
    input["lines"][0]["unit_price"] = json!("20");
    let source = id(&u.post(&inv, input.clone()).await);
    u.post(&format!("{inv}/{source}/issue"), json!({})).await;
    assert_eq!(tb(u, &base, &now).await.get("1105"), dec("7.35"));
    input.as_object_mut().unwrap().remove("retention");
    input["lines"][0]["retention_of"] = json!(source);
    input["lines"][0]["unit_price"] = json!("1");
    let mut last = String::new();
    for left in ["3.68", "0"] {
        last = format!("{inv}/{}", id(&u.post(&inv, input.clone()).await));
        u.post(&format!("{last}/issue"), json!({})).await;
        assert_eq!(tb(u, &base, &now).await.get("1105"), dec(left));
    }
    // 3.67 of the receivable against 3.68 of the retention: the fils is an exchange difference.
    assert_eq!(tb(u, &base, &now).await.get("7300"), dec("0.01"));
    let note = u.post(&format!("{last}/credit-note"), json!({})).await;
    u.post(&format!("{inv}/{}/issue", id(&note)), json!({})).await;
    let t = tb(u, &base, &now).await;
    assert_eq!((t.get("1105"), t.get("7300")), (dec("3.68"), Decimal::ZERO));
    u.post(&format!("{inv}/{source}/retention/write-off"), json!({"amount":"1","reason":"Agreed"})).await;
    let t = tb(u, &base, &now).await;
    assert_eq!((t.get("1105"), t.get("6950")), (Decimal::ZERO, dec("3.68")));
}
