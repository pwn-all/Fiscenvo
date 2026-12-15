//! Scenario: a trading company with two shops (B115 tracking dimensions, B116 income accounts). Each shop is a stock
//! location with its branch as default, the goods sell from both on their own income account, the shared rent is
//! split 60/40, the staff are paid from both, and a bank fee belongs to one. After every phase the books keep their
//! invariants, and the branches plus the unassigned part add up to the company's P&L and trial balance, to the fils,
//! on both bases.

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::support::*;

/// The by-dimension report's columns add up to its total: P&L groups, and every account of the trial balance.
async fn columns_add_up(u: &mut User, base: &str, dimension: &str, to: &str, phase: &str) {
    for basis in ["accrual", "cash"] {
        let q = format!("dimension={dimension}&from=2027-01-01&to={to}&basis={basis}");
        let pl = u.get(&format!("{base}/ledger/reports/by-dimension?{q}")).await;
        for key in ["revenue", "cost_of_sales", "operating_expenses", "other_income", "net_profit"] {
            let sum: Decimal = pl["columns"].as_array().unwrap().iter().map(|c| d(&c["report"][key])).sum();
            assert_eq!(sum, d(&pl["total"][key]), "{phase} {basis}: {key}");
        }
        let tb = u.get(&format!("{base}/ledger/reports/by-dimension?{q}&report=tb&as_of={to}")).await;
        // Only income and expense lines carry a branch: stock, payables and the opening stock's equity stay unassigned.
        for c in tb["columns"].as_array().unwrap().iter().filter(|c| !c["value_id"].is_null()) {
            let rows = c["report"]["rows"].as_array().unwrap();
            assert!(rows.iter().all(|r| r["code"].as_str().unwrap() >= "4"), "{phase} {basis}: {c}");
        }
        let net = |r: &Value| d(&r["debit"]) - d(&r["credit"]);
        for row in tb["total"]["rows"].as_array().unwrap() {
            let sum: Decimal = tb["columns"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| c["report"]["rows"].as_array().unwrap().clone())
                .filter(|r| r["code"] == row["code"])
                .map(|r| net(&r))
                .sum();
            assert_eq!(sum, net(row), "{phase} {basis}: {}", row["code"]);
        }
    }
}

#[tokio::test]
async fn two_shops_one_company() {
    let Some(mut co) =
        Co::start("Fatima Al Zaabi", profile("Twin Shops Trading LLC", "المتجران للتجارة ذ.م.م", "100123456700003"))
            .await
    else {
        return;
    };
    let base = co.base.clone();
    let p = |path: &str| format!("{base}/{path}");
    let u = &mut co.owner;

    // --- Setup: the branch dimension, a shop per branch, an income account for goods -------------------------
    let branch = u
        .post(&p("dimensions"), json!({ "name": "Branch", "values": [{ "name": "Deira" }, { "name": "Marina" }] }))
        .await;
    let bid = id(&branch);
    let (deira, marina) = (branch["values"][0]["id"].clone(), branch["values"][1]["id"].clone());
    let tag = |v: &Value| json!({ v.as_str().unwrap(): "100" });
    let shop_d =
        u.post(&p("stock/locations"), json!({ "name": "Deira shop", "code": "DEI", "dims": tag(&deira) })).await;
    let shop_m =
        u.post(&p("stock/locations"), json!({ "name": "Marina shop", "code": "MAR", "dims": tag(&marina) })).await;
    u.post(&p("ledger/accounts"), json!({ "code": "4010", "name": "Shop sales", "type": "income" })).await;
    let acc = id(&u.post(&p("bank/accounts"), json!({ "name": "Current", "opening_balance": "0" })).await);
    let lamp = u
        .post(
            &p("items"),
            json!({ "name": "Desk lamp", "sku": "LAMP", "item_type": "G", "unit_code": "H87", "price": "200",
                    "hs_code": "940520", "cost": "80", "track_stock": true, "tax_category": "S", "sales_account": "4010" }),
        )
        .await;
    for shop in [&shop_d, &shop_m] {
        u.post(
            &p(&format!("items/{}/movements", id(&lamp))),
            json!({ "kind": "opening", "date": "2027-01-01", "quantity": "50", "unit_cost": "80", "location_id": shop["id"] }),
        )
        .await;
    }
    let walk_in = u
        .post(&p("customers"), json!({ "kind": "individual", "name": "Walk-in", "address": { "street": "Marina", "city": "Dubai", "emirate": "DXB", "country": "AE" } }))
        .await;
    check_books(u, &base, "2027-01-01", "setup", Expect::default()).await;

    // --- January: sales from each shop take its branch; the receipts post on the cash basis --------------------
    for (shop, qty, paid) in [(&shop_d, "3", "630"), (&shop_m, "5", "1050")] {
        let draft = u
            .post(
                &p("invoices"),
                json!({ "kind": "invoice", "customer_id": walk_in["id"], "issue_date": "2027-01-12", "currency": "AED",
                        "payment_means": "10", "transaction_flags": "00000000", "location_id": shop["id"],
                        "lines": [{ "description": "Desk lamp", "item_id": lamp["id"], "item_type": "G", "hs_code": "940520",
                                    "quantity": qty, "unit_code": "H87", "unit_price": "200", "tax_category": "S" }] }),
            )
            .await;
        let inv = u.post(&p(&format!("invoices/{}/issue", id(&draft))), json!({})).await;
        assert_eq!(inv["lines"][0]["account"], "4010");
        assert_eq!(inv["lines"][0]["dims"], json!({ shop["dims"].as_object().unwrap().keys().next().unwrap(): "100" }));
        u.post(
            &p(&format!("invoices/{}/payments", id(&inv))),
            json!({ "date": "2027-01-12", "amount": paid, "method": "10" }),
        )
        .await;
    }
    check_books(u, &base, "2027-01-31", "sales", Expect::default()).await;
    columns_add_up(u, &base, &bid, "2027-01-31", "sales").await;

    // --- The shared rent, 60/40; the staff of each shop; a bank fee in the Marina ------------------------------
    u.post(
        &p("expenses"),
        json!({ "date": "2027-01-20", "supplier_name": "Emaar Malls LLC", "supplier_trn": "100222333444003",
                "supplier_country": "AE", "document_number": "EM-1", "description": "Rent January", "category": "rent",
                "currency": "AED", "net_amount": "9999.99", "vat_amount": "500.00", "treatment": "standard",
                "payment_method": "bank_transfer",
                "dims": { deira.as_str().unwrap(): "60", marina.as_str().unwrap(): "40" } }),
    )
    .await;
    for (name, person, shop) in [("Sara", "11111111", &deira), ("Joseph", "22222222", &marina)] {
        u.post(
            &p("employees"),
            json!({ "name": name, "person_id": person, "nationality": "PH", "designation": "Sales", "joining_date": "2026-01-01",
                    "routing_code": "803320101", "iban": "AE070331234567890123456", "basic": "4000", "housing": "1000",
                    "transport": "300", "other_allowances": "0", "dims": tag(shop) }),
        )
        .await;
    }
    let run = u.post(&p("payroll/runs"), json!({ "month": "2027-01" })).await;
    u.post(&p(&format!("payroll/runs/{}/approve", id(&run))), json!({})).await;
    u.post(&p(&format!("payroll/runs/{}/paid", id(&run))), json!({ "date": "2027-01-28" })).await;
    u.post(
        &p(&format!("bank/accounts/{acc}/entries")),
        json!({ "date": "2027-01-29", "amount": "-35", "description": "Card terminal fee", "account": "7100", "dims": tag(&marina) }),
    )
    .await;
    let books =
        check_books(u, &base, "2027-01-31", "costs", Expect { payroll_clear: true, ..Default::default() }).await;
    columns_add_up(u, &base, &bid, "2027-01-31", "costs").await;

    // Deira: 600 of sales, 240 of cost, its rent share, Sara's pay; the Marina 1,000, 400, the rest of the rent, Joseph's, the fee.
    let by = u.get(&p(&format!("ledger/reports/by-dimension?dimension={bid}&from=2027-01-01&to=2027-01-31"))).await;
    let col =
        |name: &str| by["columns"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap()["report"].clone();
    let line = |c: &Value, code: &str| {
        c["lines"].as_array().unwrap().iter().filter(|l| l["code"] == code).map(|l| d(&l["amount"])).sum::<Decimal>()
    };
    let (dei, mar) = (col("Deira"), col("Marina"));
    assert_eq!((line(&dei, "4010"), line(&mar, "4010")), (dec("600.00"), dec("1000.00")));
    assert_eq!((line(&dei, "5000"), line(&mar, "5000")), (dec("240.00"), dec("400.00")));
    // 60% of 9,999.99 is 5,999.994: rounded, and the last value (the Marina) takes the rest.
    assert_eq!((line(&dei, "6100"), line(&mar, "6100")), (dec("5999.99"), dec("4000.00")));
    assert_eq!((line(&dei, "6300"), line(&mar, "6300")), (dec("5300.00"), dec("5300.00")));
    assert_eq!(line(&mar, "7100"), dec("35.00"));
    // The company's books are the same as without branches: sales on 4010, nothing left in 4000.
    assert_eq!((books.get("4010"), books.get("4000")), (dec("-1600.00"), Decimal::ZERO));
}
