//! Budgets against actuals, and a group of two companies of one user consolidated with the sale
//! between them eliminated. Rules: docs/BUDGETS.md, docs/CONSOLIDATION.md.
mod common;

use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use serde_json::{Value, json};

const PW: &str = "correct horse battery staple";

async fn company(b: &mut Browser, name: &str, trn: &str) -> String {
    let profile = json!({
        "legal_name": name, "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": trn,
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.ok(
        "PUT",
        &format!("/api/companies/{cid}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12 })),
    )
    .await;
    cid
}

async fn sell(b: &mut Browser, cid: &str, name: &str, trn: &str, date: &str, net: &str) {
    let base = format!("/api/companies/{cid}");
    let customer = b
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": name, "legal_name": name, "trn": trn, "allow_duplicate": true,
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let d = b
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Goods", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": net, "tax_category": "S" }] })),
        )
        .await;
    b.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
}

async fn spend(b: &mut Browser, cid: &str, date: &str, net: &str, category: &str, supplier_trn: Option<&str>) {
    let vat = (net.parse::<f64>().unwrap() * 0.05).to_string();
    let mut e = json!({ "date": date, "supplier_name": "Supplier", "supplier_country": "AE", "description": "Cost",
                        "category": category, "currency": "AED", "net_amount": net, "vat_amount": vat,
                        "treatment": "standard", "recoverable_percent": "100" });
    if let Some(trn) = supplier_trn {
        e["supplier_trn"] = json!(trn);
    }
    b.ok("POST", &format!("/api/companies/{cid}/expenses"), Some(e)).await;
}

fn section<'a>(r: &'a Value, key: &str) -> &'a Value {
    r["sections"].as_array().unwrap().iter().find(|s| s["key"] == key).unwrap()
}

fn total<'a>(r: &'a Value, key: &str) -> &'a Value {
    r["totals"].as_array().unwrap().iter().find(|s| s["key"] == key).unwrap()
}

async fn trading_pair() -> Option<(Browser, String, String, String, Value)> {
    let url = std::env::var("DATABASE_URL_TEST").ok()?;
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let mut u = Browser::new(&app);
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    u.register("Aisha", &format!("pair-{run}@falcon.ae"), PW).await;
    let a = company(&mut u, "Falcon Trading LLC", "100123456700003").await;
    let b = company(&mut u, "Falcon Logistics LLC", "100765432100003").await;
    let g = u.ok("POST", "/api/groups", Some(json!({"name":"Falcon","companies":[a,b]}))).await;
    let a = format!("/api/companies/{a}");
    let client=u.ok("POST",&format!("{a}/customers"),Some(json!({"kind":"business","name":"Falcon Logistics LLC","legal_name":"Falcon Logistics LLC","trn":"100765432100003",
        "address":{"street":"Khalifa St","city":"Abu Dhabi","emirate":"AUH","country":"AE"}}))).await;
    Some((
        u,
        a,
        format!("/api/companies/{b}"),
        format!("/api/groups/{}", g["id"].as_str().unwrap()),
        client["id"].clone(),
    ))
}

#[tokio::test]
async fn unmatched_capital_bill() {
    let Some((mut u, _, b, g, _)) = trading_pair().await else { return };
    let bill = u
        .ok(
            "POST",
            &format!("{b}/expenses"),
            Some(json!({"date":"2025-12-31","supplier_name":"Falcon Trading LLC",
        "supplier_trn":"100123456700003","supplier_country":"AE","document_number":"OTHER","description":"Machine",
        "category":"office","currency":"AED","net_amount":"600000","vat_amount":"30000","treatment":"standard",
        "recoverable_percent":"100","capitalize":true,"useful_life_months":60})),
        )
        .await;
    let asset = format!("{b}/ledger/fixed-assets/{}", bill["id"].as_str().unwrap());
    u.ok("PUT", &asset, Some(json!({"in_use_from":"2026-01-01"}))).await;
    let client = u
        .ok(
            "POST",
            &format!("{b}/customers"),
            Some(json!({"kind":"business","name":"Oasis LLC","legal_name":"Oasis LLC",
        "trn":"100999888700003","address":{"street":"Khalifa St","city":"Abu Dhabi","emirate":"AUH","country":"AE"}})),
        )
        .await;
    let sale=u.ok("POST",&format!("{b}/invoices"),Some(json!({"kind":"invoice","customer_id":client["id"],
        "issue_date":"2026-02-01","currency":"AED","payment_means":"30","lines":[{"asset_id":bill["id"],"description":"Machine",
        "item_type":"G","hs_code":"870421","unit_code":"H87","quantity":"1","unit_price":"580000","tax_category":"S"}]}))).await;
    let invoice = format!("{b}/invoices/{}", sale["id"].as_str().unwrap());
    u.ok("POST", &format!("{invoice}/issue"), None).await;
    u.ok("POST", &format!("{invoice}/payments"), Some(json!({"date":"2026-02-01","amount":"609000","method":"30"})))
        .await;
    // January depreciation 10,000. Sale for 580,000 against a carrying value of 590,000.
    for (to, profit) in [("2026-01-31", "-10000.00"), ("2026-02-28", "-20000.00")] {
        let r = u.ok("GET", &format!("{g}/report?kind=pl&from=2026-01-01&to={to}"), None).await;
        assert_eq!(total(&r, "net_profit")["total"], profit, "{r}");
        assert_eq!(r["mismatches"], json!([]));
    }
    let cash = u.ok("GET", &format!("{g}/report?kind=pl&basis=cash&from=2026-01-01&to=2026-02-28"), None).await;
    assert_eq!(
        total(&cash, "net_profit")["total"].as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap(),
        rust_decimal::Decimal::from(580000)
    );
}

#[tokio::test]
async fn group_supply_date() {
    let Some((mut u, a, b, g, client)) = trading_pair().await else { return };
    let invoice=u.ok("POST",&format!("{a}/invoices"),Some(json!({"kind":"invoice","customer_id":client,"issue_date":"2026-01-05","supply_date":"2025-12-28","currency":"AED","payment_means":"30",
        "lines":[{"description":"Freight","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"1000","tax_category":"S"}]}))).await;
    let sale = u.ok("POST", &format!("{a}/invoices/{}/issue", invoice["id"].as_str().unwrap()), None).await;
    let bill=u.ok("POST",&format!("{b}/expenses"),Some(json!({"date":"2025-12-28","supplier_name":"Falcon Trading LLC","supplier_trn":"100123456700003","supplier_country":"AE","document_number":sale["number"],"description":"Freight",
        "category":"office","currency":"AED","net_amount":"1000","vat_amount":"50","treatment":"standard","recoverable_percent":"100","due_date":"2026-01-31"}))).await;
    let r = u.ok("GET", &format!("{g}/intercompany?as_of=2025-12-31"), None).await;
    assert_eq!(r["balances"][0]["receivable"], "1050.00");
    assert_eq!(r["balances"][0]["payable"], "1050.00");
    assert_eq!(r["documents"].as_array().unwrap().len(), 1);
    assert_eq!(r["documents"][0]["sale"], invoice["id"]);
    assert_eq!(r["documents"][0]["purchase"], bill["id"]);
}

#[tokio::test]
async fn group_closing_fx() {
    let Some((mut u, a, b, g, client)) = trading_pair().await else { return };
    let invoice=u.ok("POST",&format!("{a}/invoices"),Some(json!({"kind":"invoice","customer_id":client,"issue_date":"2026-01-05","currency":"EUR","exchange_rate":"4","payment_means":"30",
        "lines":[{"description":"Freight","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"1000","tax_category":"S"}]}))).await;
    let sale = u.ok("POST", &format!("{a}/invoices/{}/issue", invoice["id"].as_str().unwrap()), None).await;
    for (name, trn, number, net, vat) in [
        ("Falcon Trading LLC", "100123456700003", sale["number"].as_str().unwrap(), "1000", "50"),
        ("Other LLC", "100555666700003", "EXT", "100", "5"),
    ] {
        u.ok("POST",&format!("{b}/expenses"),Some(json!({"date":"2026-01-05","supplier_name":name,"supplier_trn":trn,"supplier_country":"AE","document_number":number,"description":"Freight",
            "category":"office","currency":"EUR","exchange_rate":"4","net_amount":net,"vat_amount":vat,"treatment":"standard","recoverable_percent":"100","due_date":"2026-02-28"}))).await;
    }
    for base in [&a, &b] {
        u.ok(
            "POST",
            &format!("{base}/ledger/fx-revaluations"),
            Some(json!({"date":"2026-01-31","rates":{"EUR":"4.2"}})),
        )
        .await;
    }
    // The run's day is closed under the earlier ledger rules in neither, one or both companies: the group is the same.
    let db = fiscenvo::db::connect(&std::env::var("DATABASE_URL_TEST").unwrap()).await.unwrap();
    for (seller, buyer) in [(false, false), (true, false), (false, true), (true, true)] {
        for (base, closed) in [(&a, seller), (&b, buyer)] {
            sqlx::query("UPDATE companies SET ledger_rules_from = $2::text::date, ledger_rules2_from = $2::text::date WHERE id = $1::text::uuid")
                .bind(base.strip_prefix("/api/companies/").unwrap())
                .bind(closed.then_some("2026-07-01"))
                .execute(&db)
                .await
                .unwrap();
        }
        // The outside bill only: EUR 100 at 4 and EUR 105 owed at 4.2.
        let pl = u.ok("GET", &format!("{g}/report?kind=pl&from=2026-01-01&to=2026-01-31"), None).await;
        assert_eq!(total(&pl, "net_profit")["total"], "-421.00", "{seller} {buyer}");
        for (day, due, external) in [("2026-01-31", "4410.00", "-441.00"), ("2026-02-01", "4200.00", "-420.00")] {
            let r = u.ok("GET", &format!("{g}/intercompany?as_of={day}"), None).await;
            assert_eq!(r["balances"][0]["receivable"], due);
            assert_eq!(r["balances"][0]["payable"], due);
            let t = u.ok("GET", &format!("{g}/report?kind=tb&to={day}"), None).await;
            let row = |code: &str| {
                section(&t, "accounts")["lines"].as_array().unwrap().iter().find(|x| x["code"] == code).unwrap()["total"]
                .clone()
            };
            assert_eq!(row("1100"), "0");
            assert_eq!(row("2000"), external);
            assert_eq!(total(&t, "balance")["total"], "0");
        }
    }
}

/// USD 10,500 between two members, booked at 3.6725 and 3.68, received at 3.66 and paid at 3.69: the group's bank falls by
/// 38,745 - 38,430 = 315.00, of which 1,840 - 1,836.25 = 3.75 is VAT. The other 311.25 is an exchange loss (IAS 21.45) of
/// the month it was settled in, on either basis, and nothing is left to reconcile.
#[tokio::test]
async fn settling_between_members_leaves_its_exchange_result() {
    let Some((mut u, a, b, g, client)) = trading_pair().await else { return };
    let invoice=u.ok("POST",&format!("{a}/invoices"),Some(json!({"kind":"invoice","customer_id":client,"issue_date":"2026-01-05","currency":"USD","exchange_rate":"3.6725","payment_means":"30",
        "lines":[{"description":"Freight","item_type":"S","quantity":"1","unit_code":"C62","unit_price":"10000","tax_category":"S"}]}))).await;
    let sale = format!("{a}/invoices/{}", invoice["id"].as_str().unwrap());
    let issued = u.ok("POST", &format!("{sale}/issue"), None).await;
    let bill=u.ok("POST",&format!("{b}/expenses"),Some(json!({"date":"2026-01-05","supplier_name":"Falcon Trading LLC","supplier_trn":"100123456700003","supplier_country":"AE",
        "document_number":issued["number"],"description":"Freight","category":"professional_fees","currency":"USD","exchange_rate":"3.68","net_amount":"10000","vat_amount":"500",
        "treatment":"standard","recoverable_percent":"100","due_date":"2026-02-28"}))).await;
    u.ok(
        "POST",
        &format!("{sale}/payments"),
        Some(json!({"date":"2026-02-10","amount":"10500","method":"30","rate":"3.66"})),
    )
    .await;
    u.ok(
        "POST",
        &format!("{b}/expenses/{}/payments", bill["id"].as_str().unwrap()),
        Some(json!({"date":"2026-02-12","amount":"10500","method":"bank_transfer","rate":"3.69"})),
    )
    .await;
    let number = |x: &Value| x.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    let amount = |x: &str| x.parse::<rust_decimal::Decimal>().unwrap();
    for (basis, from, to, profit, mismatch) in [
        ("accrual", "2026-01-01", "2026-02-28", "-311.25", None),
        ("cash", "2026-01-01", "2026-02-28", "-311.25", None),
        ("accrual", "2026-01-01", "2026-01-31", "0", Some("-75")),
        ("accrual", "2026-02-01", "2026-02-28", "-311.25", None),
    ] {
        let r = u.ok("GET", &format!("{g}/report?kind=pl&basis={basis}&from={from}&to={to}"), None).await;
        assert_eq!(number(&total(&r, "net_profit")["total"]), amount(profit), "{basis} {from} {to}: {r}");
        let found = r["mismatches"].as_array().unwrap().first().map(|m| number(&m["difference"]));
        assert_eq!(found, mismatch.map(amount), "{basis} {from} {to}: {r}");
    }
    for basis in ["accrual", "cash"] {
        let t = u.ok("GET", &format!("{g}/report?kind=tb&basis={basis}&to=2026-02-28"), None).await;
        let lines = section(&t, "accounts")["lines"].as_array().unwrap();
        let of = |code: &str| {
            lines.iter().find(|x| x["code"] == code).map_or_else(Default::default, |x| number(&x["total"]))
        };
        assert_eq!(
            ["7300", "IC", "1100", "2000", "1010"].map(of),
            ["311.25", "0", "0", "0", "-315"].map(amount),
            "{t}"
        );
    }
}

/// USD 10,500 between two members, booked, received and paid at 3.6725 by both. The seller has 500 of VAT in it, the buyer
/// none: 36,725.00 of sales against 38,561.25 of costs is 1,836.25 to reconcile, no exchange loss.
#[tokio::test]
async fn a_vat_difference_between_members_is_no_exchange_loss() {
    let Some((mut u, a, b, g, client)) = trading_pair().await else { return };
    let draft = json!({ "kind": "invoice", "customer_id": client, "issue_date": "2026-01-05", "currency": "USD",
        "exchange_rate": "3.6725", "payment_means": "30", "lines": [{ "description": "Freight", "item_type": "S",
        "quantity": "1", "unit_code": "C62", "unit_price": "10000", "tax_category": "S" }] });
    let invoice = u.ok("POST", &format!("{a}/invoices"), Some(draft)).await;
    let sale = format!("{a}/invoices/{}", invoice["id"].as_str().unwrap());
    let issued = u.ok("POST", &format!("{sale}/issue"), None).await;
    let bill = json!({ "date": "2026-01-05", "supplier_name": "Falcon Trading LLC", "supplier_trn": "100123456700003",
        "supplier_country": "AE", "document_number": issued["number"], "description": "Freight",
        "category": "professional_fees", "currency": "USD", "exchange_rate": "3.6725", "net_amount": "10500",
        "vat_amount": "0", "treatment": "zero", "recoverable_percent": "100", "due_date": "2026-02-28" });
    let bill = u.ok("POST", &format!("{b}/expenses"), Some(bill)).await;
    let paid = |method: &str| json!({ "date": "2026-02-10", "amount": "10500", "method": method, "rate": "3.6725" });
    u.ok("POST", &format!("{sale}/payments"), Some(paid("30"))).await;
    let bill = format!("{b}/expenses/{}/payments", bill["id"].as_str().unwrap());
    u.ok("POST", &bill, Some(paid("bank_transfer"))).await;
    let number = |x: &Value| x.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    let r = u.ok("GET", &format!("{g}/report?kind=pl&basis=accrual&from=2026-01-01&to=2026-02-28"), None).await;
    let found: Vec<_> = r["mismatches"].as_array().unwrap().iter().map(|m| number(&m["difference"])).collect();
    assert_eq!(found, ["-1836.25".parse().unwrap()], "{r}");
    let t = u.ok("GET", &format!("{g}/report?kind=tb&basis=accrual&to=2026-02-28"), None).await;
    let lines = section(&t, "accounts")["lines"].as_array().unwrap();
    let exchange = lines.iter().find(|x| x["code"] == "7300").map_or_else(Default::default, |x| number(&x["total"]));
    assert_eq!(exchange, rust_decimal::Decimal::ZERO, "{t}");
}

#[tokio::test]
async fn budgets_and_group_consolidation() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let (trn_a, trn_b, trn_out) = ("100123456700003", "100765432100003", "100555666700003");
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("group-{run}@falcon.ae"), PW).await;
    let a = company(&mut ceo, "Falcon Trading LLC", trn_a).await;
    let b = company(&mut ceo, "Falcon Logistics LLC", trn_b).await;

    // --- Budgets: drafted from last year's actuals, then compared ------------------------------
    sell(&mut ceo, &a, "Oasis LLC", trn_out, "2025-06-15", "1000").await;
    spend(&mut ceo, &a, "2025-06-20", "400", "rent", None).await;
    let budgets = format!("/api/companies/{a}/budgets");
    let plan = ceo
        .ok("POST", &budgets, Some(json!({ "name": "2026 plan", "start": "2026-01-01", "from_actuals_percent": "10" })))
        .await;
    assert_eq!(plan["is_default"], true, "the first budget of a year is its default");
    assert_eq!(plan["lines"]["4000"][5], "1100.00", "{plan}");
    assert_eq!(plan["lines"]["6100"][5], "440.00");
    assert_eq!((plan["income"].as_str(), plan["profit"].as_str()), (Some("1100.00"), Some("660.00")));
    let (status, err) = ceo
        .call("POST", &budgets, Some(json!({ "name": "Bad", "start": "2026-02-01", "lines": { "1010": [] } })))
        .await;
    assert_eq!(status.as_u16(), 422);
    assert_eq!(
        (err["fields"]["start"].as_str(), err["fields"]["lines.1010"].as_str()),
        (Some("not_year_start"), Some("invalid_account"))
    );

    // A second budget made the default takes over; editing keeps 12 months per account.
    let mut months = vec![json!("0"); 12];
    months[2] = json!("20000");
    let stretch = ceo
        .ok(
            "POST",
            &budgets,
            Some(json!({ "name": "Stretch", "start": "2026-01-01", "is_default": true, "lines": { "4000": months } })),
        )
        .await;
    let list = ceo.ok("GET", &budgets, None).await;
    let default: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["is_default"] == true)
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    assert_eq!(default, ["Stretch"]);

    // March 2026: A sells 10,000 to B (intercompany) and 5,000 outside; B books A's bill.
    sell(&mut ceo, &a, "Falcon Logistics LLC", trn_b, "2026-03-15", "10000").await;
    sell(&mut ceo, &a, "Oasis LLC", trn_out, "2026-03-16", "5000").await;
    spend(&mut ceo, &b, "2026-03-20", "10000", "professional_fees", Some(trn_a)).await;

    let r = ceo
        .ok(
            "GET",
            &format!("{budgets}/{}/report?view=month&month=3&basis=accrual", stretch["id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!((r["from"].as_str(), r["to"].as_str()), (Some("2026-03-01"), Some("2026-03-31")));
    let revenue = &r["totals"]["revenue"];
    assert_eq!((revenue["budget"].as_str(), revenue["actual"].as_str()), (Some("20000"), Some("15000.00")), "{r}");
    assert_eq!(
        (revenue["variance"].as_str(), revenue["variance_pct"].as_str(), revenue["adverse"].as_bool()),
        (Some("-5000.00"), Some("-25.0"), Some(true))
    );
    assert_eq!(r["monthly"].as_array().unwrap().len(), 12);
    let ytd = ceo.ok("GET", &format!("{budgets}/{}/report?view=year", plan["id"].as_str().unwrap()), None).await;
    let rent = ytd["lines"].as_array().unwrap().iter().find(|l| l["code"] == "6100").unwrap();
    assert_eq!(
        (rent["budget"].as_str(), rent["actual"].as_str(), rent["adverse"].as_bool()),
        (Some("440.00"), Some("0"), Some(false))
    );

    // --- Consolidation -----------------------------------------------------------------------
    let group = ceo
        .ok("POST", "/api/groups", Some(json!({ "name": "Falcon Group", "companies": [a, b], "year_end_month": 12 })))
        .await;
    let gid = group["id"].as_str().unwrap().to_string();
    let pl = ceo.ok("GET", &format!("/api/groups/{gid}/report?kind=pl&from=2026-01-01&to=2026-12-31"), None).await;
    let at = |day: &str| format!("/api/groups/{gid}/intercompany?as_of=2026-03-{day}");
    let r = ceo.ok("GET", &at("19"), None).await;
    assert_eq!(r["documents"].as_array().unwrap().len(), 1);
    assert_eq!(r["balances"][0]["receivable"], "10500.00");
    let r = ceo.ok("GET", &at("20"), None).await;
    let docs = r["documents"].as_array().unwrap();
    assert!(docs.iter().any(|d| d["purchase"].is_string() && d["sale"].is_null()));
    assert!(docs.iter().any(|d| d["sale"].is_string() && d["purchase"].is_null()));
    let rev = &section(&pl, "revenue")["subtotal"];
    assert_eq!(rev["amounts"], json!(["15000.00", "0"]), "{pl}");
    assert_eq!((rev["elimination"].as_str(), rev["total"].as_str()), (Some("-10000.00"), Some("5000.00")));
    let opex = &section(&pl, "operating_expenses")["subtotal"];
    assert_eq!((opex["amounts"][1].as_str(), opex["total"].as_str()), (Some("10000.00"), Some("0")));
    assert_eq!(total(&pl, "net_profit")["total"], "5000.00", "the group earned only the outside sale");
    assert_eq!(pl["mismatches"], json!([]));

    let bs = ceo.ok("GET", &format!("/api/groups/{gid}/report?kind=bs&to=2026-12-31"), None).await;
    assert_eq!(total(&bs, "total_assets")["total"], total(&bs, "liabilities_and_equity")["total"], "{bs}");
    let receivables =
        section(&bs, "assets")["lines"].as_array().unwrap().iter().find(|l| l["code"] == "1100").unwrap().clone();
    assert_eq!(receivables["elimination"], "-10500.00", "the intercompany receivable is gone");
    let tb = ceo.ok("GET", &format!("/api/groups/{gid}/report?kind=tb&to=2026-12-31"), None).await;
    assert_eq!(total(&tb, "balance")["total"], "0");

    // B forgets a second bill: the difference is reported and the group still balances.
    sell(&mut ceo, &a, "Falcon Logistics LLC", trn_b, "2026-04-02", "2000").await;
    let pl = ceo.ok("GET", &format!("/api/groups/{gid}/report?kind=pl&from=2026-01-01&to=2026-12-31"), None).await;
    assert_eq!(pl["mismatches"][0]["difference"], "2000.00", "{}", pl["mismatches"]);
    let tb = ceo.ok("GET", &format!("/api/groups/{gid}/report?kind=tb&to=2026-12-31"), None).await;
    assert_eq!(total(&tb, "balance")["total"], "0");

    // --- Access: only companies where the user is an Accountant or above --------------------
    let mut other = Browser::new(&app);
    other.register("Omar", &format!("other-{run}@falcon.ae"), PW).await;
    let c = company(&mut other, "Desert Rose LLC", "100999888700003").await;
    let invite = other
        .ok(
            "POST",
            &format!("/api/companies/{c}/invitations"),
            Some(json!({ "email": format!("group-{run}@falcon.ae"), "role": "viewer" })),
        )
        .await;
    ceo.ok("POST", "/api/invitations/accept", Some(json!({ "token": invite["token"] }))).await;
    let (status, err) =
        ceo.call("POST", "/api/groups", Some(json!({ "name": "With viewer", "companies": [a, c] }))).await;
    assert_eq!((status.as_u16(), err["fields"]["companies.1"].as_str()), (422, Some("accountant_required")));
    // Another user neither sees nor opens the group.
    assert_eq!(other.ok("GET", "/api/groups", None).await, json!([]));
    let (status, _) = other.call("GET", &format!("/api/groups/{gid}/report"), None).await;
    assert_eq!(status.as_u16(), 404);
    // The group is sealed: the database holds no readable name.
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT sealed FROM consolidation_groups WHERE id = $1::uuid")
        .bind(&gid)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!sealed.windows(6).any(|w| w == b"Falcon"));
    ceo.ok("DELETE", &format!("/api/groups/{gid}"), None).await;
    assert_eq!(ceo.ok("GET", "/api/groups", None).await, json!([]));
}

/// The first financial year runs from September of last year to this December: the server gives the web app its start and
/// the days a budget may begin on. A budget for its last twelve months is still edited once a change of the year end to
/// June is recorded.
#[tokio::test]
async fn budgets_follow_a_long_first_year_and_a_new_year_end() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("long-budget-{run}@falcon.ae"), PW).await;
    let base = format!("/api/companies/{}", company(&mut b, "Falcon Trading LLC", "100123456700003").await);
    let y = fiscenvo::invoices::today().year();
    let mut calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
        "ct_first_period_start": format!("{}-09-01", y - 1), "ct_first_period_end": format!("{y}-12-31") });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar.clone())).await;
    let settings = b.ok("GET", &format!("{base}/ledger/settings"), None).await;
    let year = json!({ "start": format!("{}-09-01", y - 1), "end": format!("{y}-12-31") });
    assert_eq!(settings["financial_year"], year);
    let starts =
        [format!("{}-01-01", y - 1), format!("{}-09-01", y - 1), format!("{y}-01-01"), format!("{}-01-01", y + 1)];
    assert_eq!(settings["budget_starts"], json!(starts));
    let to = fiscenvo::invoices::today();
    let report = b.ok("GET", &format!("{base}/ledger/reports/general-ledger?account=1010&to={to}"), None).await;
    assert_eq!(report["from"], year["start"], "a drill-down without a start");

    let budgets = format!("{base}/budgets");
    let plan = |name: &str| json!({ "name": name, "start": format!("{y}-01-01"), "is_default": true, "lines": {} });
    let made = b.ok("POST", &budgets, Some(plan("Second"))).await;
    assert_eq!(b.ok("GET", &budgets, None).await[0]["current"], true);
    calendar["ct_year_end_month"] = json!(6);
    calendar["ct_transition_period_start"] = json!(format!("{}-01-01", y + 1));
    calendar["ct_transition_period_end"] = json!(format!("{}-06-30", y + 1));
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let id = made["id"].as_str().unwrap();
    let edited = b.ok("PUT", &format!("{budgets}/{id}"), Some(plan("Second, edited"))).await;
    assert_eq!((&edited["name"], &edited["start"]), (&json!("Second, edited"), &json!(format!("{y}-01-01"))));
}

/// The owner of one company, and its id.
async fn alone(tag: &str) -> Option<(Browser, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut b = Browser::new(&app);
    b.register("Aisha", &format!("{tag}-{run}@falcon.ae"), PW).await;
    let cid = company(&mut b, "Falcon Trading LLC", "100123456700003").await;
    Some((b, cid))
}

/// 60,000 earned in the second half of 2025 and 40,000 from January to June 2026, a financial year of its own since the
/// year end moved to June. The budget from July 2026 takes the 40,000, March's in its March.
#[tokio::test]
async fn a_budget_from_last_year_takes_that_year_only() {
    let Some((mut b, a)) = alone("half-year").await else { return };
    let base = format!("/api/companies/{a}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 6,
        "ct_transition_period_start": "2026-01-01", "ct_transition_period_end": "2026-06-30" });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    sell(&mut b, &a, "Oasis LLC", "100555666700003", "2025-09-15", "60000").await;
    sell(&mut b, &a, "Oasis LLC", "100555666700003", "2026-03-15", "40000").await;
    let plan = json!({ "name": "From July", "start": "2026-07-01", "from_actuals_percent": "0" });
    let plan = b.ok("POST", &format!("{base}/budgets"), Some(plan)).await;
    assert_eq!(
        (plan["income"].as_str(), plan["lines"]["4000"][8].as_str()),
        (Some("40000.00"), Some("40000.00")),
        "{plan}"
    );
}

/// The first Tax Period runs from 15 March 2026: rent of 500 on 10 March is before it, 800 in April is the only cost to
/// April of its budget, as in the profit and loss.
#[tokio::test]
async fn a_budget_counts_from_the_first_day_of_its_year() {
    let Some((mut b, a)) = alone("mid-month").await else { return };
    let base = format!("/api/companies/{a}");
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2025-01-01", "ct_year_end_month": 12,
        "ct_first_period_start": "2026-03-15", "ct_first_period_end": "2026-12-31" });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    spend(&mut b, &a, "2026-03-10", "500", "rent", None).await;
    spend(&mut b, &a, "2026-04-20", "800", "rent", None).await;
    let plan = json!({ "name": "First year", "start": "2026-03-15", "lines": {} });
    let plan = b.ok("POST", &format!("{base}/budgets"), Some(plan)).await;
    let path = format!("{base}/budgets/{}/report?view=ytd&month=2", plan["id"].as_str().unwrap());
    let r = b.ok("GET", &path, None).await;
    assert_eq!((r["from"].as_str(), r["to"].as_str()), (Some("2026-03-15"), Some("2026-04-30")));
    let num = |v: &Value| v.as_str().unwrap().parse::<rust_decimal::Decimal>().unwrap();
    assert_eq!(num(&r["totals"]["operating_expenses"]["actual"]), rust_decimal::Decimal::from(800), "{r}");
    let pl = b.ok("GET", &format!("{base}/ledger/reports/profit-and-loss?to=2026-04-30"), None).await;
    assert_eq!(pl["from"], "2026-03-15");
    assert_eq!(num(&pl["net_profit"]), rust_decimal::Decimal::from(-800), "{pl}");
}

/// Two budgets of 2026 beside the default of 2025: with its default deleted, or made an ordinary one, the other of the
/// year is the default and the one shown.
#[tokio::test]
async fn a_year_keeps_a_default_budget() {
    let Some((mut b, a)) = alone("default").await else { return };
    let budgets = format!("/api/companies/{a}/budgets");
    let y = fiscenvo::invoices::today().year();
    let mut ids = Vec::new();
    for (name, year) in [("Last year", y - 1), ("Plan", y), ("Stretch", y)] {
        let plan = json!({ "name": name, "start": format!("{year}-01-01"), "lines": {} });
        ids.push(b.ok("POST", &budgets, Some(plan)).await["id"].as_str().unwrap().to_string());
    }
    let marked = async |b: &mut Browser, mark: &str| -> Vec<String> {
        let all = b.ok("GET", &budgets, None).await;
        let rows = all.as_array().unwrap().iter().filter(|x| x[mark] == true);
        rows.map(|x| x["name"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(marked(&mut b, "is_default").await, ["Plan", "Last year"]);
    let plan = json!({ "name": "Plan", "start": format!("{y}-01-01"), "is_default": false, "lines": {} });
    b.ok("PUT", &format!("{budgets}/{}", ids[1]), Some(plan)).await;
    assert_eq!(marked(&mut b, "is_default").await, ["Stretch", "Last year"]);
    b.ok("DELETE", &format!("{budgets}/{}", ids[2]), None).await;
    assert_eq!(marked(&mut b, "is_default").await, ["Plan", "Last year"]);
    assert_eq!(marked(&mut b, "current").await, ["Plan"]);
}
