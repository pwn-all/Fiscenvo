//! Tracking dimensions (B115) and income accounts per line (B116) end to end: definitions, defaults from items,
//! customers, suppliers, employees and locations, postings in the right dimension on both bases, reports by dimension
//! that add up to the company's to the fils, budgets of one value, the custom-report postings source, required and
//! archived values, another company's ids, and documents of earlier days posting as they did.
mod common;

use std::collections::BTreeMap;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn dec(v: &Value) -> Decimal {
    v.as_str().map(|s| s.parse().unwrap()).unwrap_or_default()
}

fn amount(lines: &Value, code: &str) -> Decimal {
    lines.as_array().unwrap().iter().filter(|l| l["code"] == code).map(|l| dec(&l["amount"])).sum()
}

/// The P&L columns of a by-dimension report, by value name ("" for the unassigned part).
fn columns(r: &Value) -> BTreeMap<String, Value> {
    let list = r["columns"].as_array().unwrap();
    list.iter().map(|c| (c["name"].as_str().unwrap_or_default().to_string(), c["report"].clone())).collect()
}

async fn company(b: &mut Browser) -> String {
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = b.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    format!("/api/companies/{cid}")
}

fn line(description: &str, price: &str, extra: Value) -> Value {
    let mut l = json!({ "description": description, "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": price, "tax_category": "S" });
    l.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    l
}

#[tokio::test]
async fn dimensions_and_income_accounts_end_to_end() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("dims-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let dims = format!("{base}/dimensions");

    // Definitions: two branches and two cost centres, the cost centre required on purchases.
    let branch = ceo
        .ok("POST", &dims, Some(json!({ "name": "Branch", "values": [{ "name": "Dubai" }, { "name": "Abu Dhabi" }] })))
        .await;
    let centre = ceo
        .ok(
            "POST",
            &dims,
            Some(json!({ "name": "Cost centre", "values": [{ "name": "Sales" }, { "name": "Admin" }],
                         "required_on": ["purchases"] })),
        )
        .await;
    let id = |d: &Value| d["id"].as_str().unwrap().to_string();
    let value = |d: &Value, i: usize| d["values"][i]["id"].as_str().unwrap().to_string();
    let (bid, dxb, auh) = (id(&branch), value(&branch, 0), value(&branch, 1));
    let (sales_cc, admin_cc) = (value(&centre, 0), value(&centre, 1));
    let (status, err) = ceo.call("POST", &dims, Some(json!({ "name": "branch" }))).await;
    assert_eq!((status, err["fields"]["name"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("taken")), "{err}");
    let one = |v: &str| json!({ v: "100" });

    // Income accounts of the company's own (B116) and an item selling to 4010, sold in Dubai by default.
    for (code, name) in [("4010", "Goods sales"), ("4020", "Service income")] {
        ceo.ok(
            "POST",
            &format!("{base}/ledger/accounts"),
            Some(json!({ "code": code, "name": name, "type": "income" })),
        )
        .await;
    }
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Bad", "item_type": "S", "unit_code": "C62", "price": "1", "sales_account": "6100" })),
        )
        .await;
    assert_eq!((status, err["fields"]["sales_account"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    let paper = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper A4", "sku": "PA4", "item_type": "G", "unit_code": "H87", "price": "25",
                         "hs_code": "480256", "cost": "10", "track_stock": true, "tax_category": "S",
                         "sales_account": "4010", "dims": one(&dxb) })),
        )
        .await;
    let paper = id(&paper);
    ceo.ok(
        "POST",
        &format!("{base}/items/{paper}/movements"),
        Some(json!({ "kind": "opening", "date": "2026-12-01", "quantity": "100", "unit_cost": "10" })),
    )
    .await;
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
                         "dims": one(&sales_cc) })),
        )
        .await;

    // An invoice: 10 reams (the item's account and branch, the customer's cost centre) and a service in Abu Dhabi.
    let mut goods = line(
        "Paper",
        "25",
        json!({ "item_id": paper, "quantity": "10", "item_type": "G", "hs_code": "480256", "unit_code": "H87" }),
    );
    goods["quantity"] = json!("10");
    let service = line("Installation", "750", json!({ "account": "4020", "dims": one(&auh) }));
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2027-01-10", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000", "lines": [goods, service] }),
            ),
        )
        .await;
    let inv = id(&draft);
    let issued = ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let lines = &issued["lines"];
    assert_eq!(lines[0]["account"], "4010", "{issued}");
    assert_eq!(lines[0]["dims"], json!({ dxb.clone(): "100", sales_cc.clone(): "100" }), "{issued}");
    assert_eq!((lines[1]["account"].as_str(), lines[1]["dims"][&auh].as_str()), (Some("4020"), Some("100")));
    // Paid in February: the cash basis books it then, shared by the lines like the accrual basis.
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv}/payments"),
        Some(json!({ "date": "2027-02-05", "amount": "1050", "method": "30" })),
    )
    .await;

    // A bill: rent shared 60/40 between the branches; without the required cost centre it is refused.
    let rent = |cc: Option<&str>| {
        let mut l = json!({ "description": "Rent", "category": "rent", "net_amount": "1000.01", "vat_amount": "50.00",
                            "treatment": "standard", "dims": { dxb.clone(): "60", auh.clone(): "40" } });
        if let Some(cc) = cc {
            l["dims"][cc] = json!("100");
        }
        l
    };
    let bill = |lines: Vec<Value>| {
        json!({ "date": "2027-01-15", "supplier_name": "Landlord LLC", "supplier_trn": "100222222200003",
                "supplier_country": "AE", "document_number": format!("R-{}", lines.len()), "description": "Rent January",
                "category": "rent", "currency": "AED", "treatment": "standard", "lines": lines,
                "payment_method": "bank_transfer" })
    };
    let utilities = json!({ "description": "Water", "category": "utilities", "net_amount": "200", "vat_amount": "10",
                            "treatment": "standard", "dims": { auh.clone(): "100", admin_cc.clone(): "100" } });
    let (status, err) =
        ceo.call("POST", &format!("{base}/expenses"), Some(bill(vec![rent(None), utilities.clone()]))).await;
    assert_eq!(
        (status, err["fields"]["lines.0.dims"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("required")),
        "{err}"
    );
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/expenses"),
            Some(bill(vec![json!({ "dims": { dxb.clone(): "60", auh.clone(): "39.99" } })])),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    ceo.ok("POST", &format!("{base}/expenses"), Some(bill(vec![rent(Some(&admin_cc)), utilities]))).await;

    // An accrual in Dubai by journal, and an unassigned one.
    let journal = |memo: &str, dims: Value| {
        json!({ "date": "2027-01-31", "memo": memo, "lines": [
            { "account": "6900", "debit": "300", "dims": dims }, { "account": "2500", "credit": "300" } ] })
    };
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("Marketing accrual", one(&dxb)))).await;
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(journal("Unassigned accrual", json!({})))).await;

    // A bank fee categorised to Abu Dhabi.
    let acc = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE070331234567890123456" })),
        )
        .await;
    ceo.ok(
        "POST",
        &format!("{base}/bank/accounts/{}/entries", id(&acc)),
        Some(json!({ "date": "2027-01-20", "amount": "-25", "description": "Bank fee", "account": "7100", "dims": one(&auh) })),
    )
    .await;

    // Payroll for an employee defaulted to Abu Dhabi: the run keeps that.
    let mut employee = json!({
        "name": "Ravi Kumar", "person_id": "12345678", "nationality": "IN", "designation": "Engineer", "joining_date": "2026-01-01",
        "routing_code": "803320101", "iban": "AE070331234567890123456",
        "basic": "6000", "housing": "2000", "transport": "500", "other_allowances": "0", "dims": one(&auh)
    });
    ceo.ok("POST", &format!("{base}/employees"), Some(employee.clone())).await;
    employee["name"] = json!("Lena Haddad");
    employee["person_id"] = json!("10000000000001");
    employee["dims"] = one(&dxb);
    ceo.ok("POST", &format!("{base}/employees"), Some(employee)).await;
    let payroll = ceo.ok("POST", &format!("{base}/payroll/runs"), Some(json!({ "month": "2027-01" }))).await;
    let rid = id(&payroll);
    ceo.approve_payroll(&format!("{base}/payroll/runs/{rid}")).await;
    ceo.ok("POST", &format!("{base}/payroll/runs/{rid}/paid"), Some(json!({ "date": "2027-01-28" }))).await;
    // One entry for the run as before: a salary line per branch, one line owed to the employees.
    let postings = ceo.ok("GET", &format!("{base}/ledger/postings?from=2027-01-01&to=2027-01-31"), None).await;
    let salaries: Vec<&Value> =
        postings.as_array().unwrap().iter().filter(|p| p["source"] == "payroll" && p["memo"] == "Salaries").collect();
    assert_eq!(salaries.len(), 1, "{salaries:?}");
    let on = |code: &str| salaries[0]["lines"].as_array().unwrap().iter().filter(|l| l["account"] == code).count();
    assert_eq!((on("6300"), on("2200")), (2, 1), "{}", salaries[0]);

    // Each branch's P&L, and the unassigned part, add up to the company's to the fils on both bases.
    let period = "from=2027-01-01&to=2027-03-31";
    for basis in ["accrual", "cash"] {
        let total = ceo.ok("GET", &format!("{base}/ledger/reports/profit-and-loss?{period}&basis={basis}"), None).await;
        let r = ceo
            .ok("GET", &format!("{base}/ledger/reports/by-dimension?dimension={bid}&{period}&basis={basis}"), None)
            .await;
        let cols = columns(&r);
        assert_eq!(cols.keys().cloned().collect::<Vec<_>>(), ["", "Abu Dhabi", "Dubai"], "{r}");
        for key in ["revenue", "cost_of_sales", "operating_expenses", "net_profit"] {
            let sum: Decimal = cols.values().map(|c| dec(&c[key])).sum();
            assert_eq!(sum, dec(&total[key]), "{basis} {key}: {r}");
        }
        let (dubai, abu_dhabi) = (&cols["Dubai"], &cols["Abu Dhabi"]);
        // Sales: 250 of paper in Dubai on 4010, 750 of service in Abu Dhabi on 4020, on both bases.
        assert_eq!(
            (amount(&dubai["lines"], "4010"), amount(&abu_dhabi["lines"], "4020")),
            (dec(&json!("250.00")), dec(&json!("750.00")))
        );
        // Rent 60/40 of 1,000.01 (the cash basis pays it on the day: the same).
        assert_eq!(
            (amount(&dubai["lines"], "6100"), amount(&abu_dhabi["lines"], "6100")),
            (dec(&json!("600.01")), dec(&json!("400.00"))),
            "{basis}"
        );
        assert_eq!(amount(&abu_dhabi["lines"], "7100"), dec(&json!("25.00")));
        assert!(
            amount(&abu_dhabi["lines"], "6300") > Decimal::ZERO && amount(&dubai["lines"], "6300") > Decimal::ZERO,
            "{r}"
        );
        if basis == "accrual" {
            // The cost of the stock sold lands in its line's branch; the accrual journal in Dubai.
            assert_eq!(amount(&dubai["lines"], "5000"), dec(&json!("100.00")), "{r}");
            assert_eq!(
                (amount(&dubai["lines"], "6900"), amount(&cols[""]["lines"], "6900")),
                (dec(&json!("300.00")), dec(&json!("300.00")))
            );
        }
        // A filter is the same column.
        let only = ceo
            .ok(
                "GET",
                &format!("{base}/ledger/reports/profit-and-loss?{period}&basis={basis}&dimension={bid}&value={dxb}"),
                None,
            )
            .await;
        assert_eq!(dec(&only["net_profit"]), dec(&dubai["net_profit"]));
    }
    // Trial balance: the columns add up to it account by account, and its totals are those of the books.
    let tb = ceo
        .ok("GET", &format!("{base}/ledger/reports/by-dimension?dimension={bid}&report=tb&as_of=2027-03-31"), None)
        .await;
    assert_eq!(tb["total"]["total_debit"], tb["total"]["total_credit"]);
    for row in tb["total"]["rows"].as_array().unwrap() {
        let net = |r: &Value| dec(&r["debit"]) - dec(&r["credit"]);
        let sum: Decimal = tb["columns"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| {
                c["report"]["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|x| x["code"] == row["code"])
                    .map(net)
                    .collect::<Vec<_>>()
            })
            .sum();
        assert_eq!(sum, net(row), "{}", row["code"]);
    }

    // The custom-report postings source groups by branch exactly as the P&L columns.
    let by = ceo.ok("GET", &format!("{base}/ledger/reports/by-dimension?dimension={bid}&{period}"), None).await;
    let cols = columns(&by);
    let pl_codes: Vec<&Value> = by["total"]["lines"].as_array().unwrap().iter().map(|l| &l["code"]).collect();
    let report = json!({ "name": "By branch", "source": "postings", "group_by": format!("dim.{bid}"),
                         "aggregates": [{ "func": "sum", "field": "net" }],
                         "filters": { "period": "custom", "from": "2027-01-01", "to": "2027-03-31", "account": pl_codes } });
    let grouped = ceo.ok("POST", &format!("{base}/custom-reports/preview"), Some(report)).await;
    for row in grouped["rows"].as_array().unwrap() {
        let name = row[0].as_str().unwrap_or_default().to_string();
        assert_eq!(-dec(&row[1]), dec(&cols[&name]["net_profit"]), "{name}: {grouped}");
    }

    // A budget for Dubai shows Dubai's actuals only.
    let budget = ceo
        .ok(
            "POST",
            &format!("{base}/budgets"),
            Some(json!({ "name": "Dubai 2027", "start": "2027-01-01", "value_id": dxb,
                         "lines": { "6100": vec!["500"; 12] } })),
        )
        .await;
    let vs = ceo.ok("GET", &format!("{base}/budgets/{}/report?view=month&month=1", id(&budget)), None).await;
    let rent_line = vs["lines"].as_array().unwrap().iter().find(|l| l["code"] == "6100").unwrap().clone();
    assert_eq!(
        (dec(&rent_line["budget"]), dec(&rent_line["actual"]), dec(&rent_line["variance"])),
        (dec(&json!("500")), dec(&json!("600.01")), dec(&json!("100.01"))),
        "{vs}"
    );
    assert!(
        vs["lines"].as_array().unwrap().iter().all(|l| l["code"] != "4020"),
        "Abu Dhabi's revenue is not Dubai's: {vs}"
    );

    // An archived value is refused on what is saved now; the earlier postings keep it.
    let mut archived = branch.clone();
    archived["values"][1]["archived"] = json!(true);
    ceo.ok("PUT", &format!("{dims}/{bid}"), Some(json!({ "name": "Branch", "values": archived["values"] }))).await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/invoices"),
            Some(
                json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2027-02-10", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [line("More", "10", json!({ "dims": one(&auh) }))] }),
            ),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["lines.0.dims"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("archived")),
        "{err}"
    );
    let after =
        columns(&ceo.ok("GET", &format!("{base}/ledger/reports/by-dimension?dimension={bid}&{period}"), None).await);
    assert_eq!(dec(&after["Abu Dhabi"]["revenue"]), dec(&json!("750.00")));

    // Another company's dimension and value: 404.
    let mut other = Browser::new(&app);
    other.register("Omar", &format!("dims-other-{run}@falcon.ae"), "correct horse battery staple").await;
    let other_base = company(&mut other).await;
    assert_eq!(
        other.call("PUT", &format!("{other_base}/dimensions/{bid}"), Some(json!({ "name": "X" }))).await.0,
        StatusCode::NOT_FOUND
    );
    let path = format!("{other_base}/ledger/reports/profit-and-loss?dimension={bid}&value={dxb}");
    assert_eq!(other.call("GET", &path, None).await.0, StatusCode::NOT_FOUND);
    let (status, err) = other
        .call(
            "POST",
            &format!("{other_base}/ledger/journals"),
            Some(json!({ "date": "2027-01-31", "memo": "x", "lines": [
                { "account": "6900", "debit": "1", "dims": one(&dxb) }, { "account": "2500", "credit": "1" } ] })),
        )
        .await;
    assert_eq!((status, err["fields"]["lines.0.dims"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
}

/// B116 gate: an item's sales account applies to documents issued from then on; an invoice issued before keeps posting
/// to sales (the books are derived again on every report, and a closed period must not move).
#[tokio::test]
async fn earlier_documents_keep_their_postings() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("dims-gate-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    ceo.ok(
        "POST",
        &format!("{base}/ledger/accounts"),
        Some(json!({ "code": "4010", "name": "Goods sales", "type": "income" })),
    )
    .await;
    let item = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Consulting", "item_type": "S", "unit_code": "HUR", "price": "100" })),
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
    let invoice = |date: &str| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": date, "currency": "AED", "payment_means": "30",
                "transaction_flags": "00000000", "lines": [line("Consulting", "100", json!({ "item_id": item["id"] }))] })
    };
    let first = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("2027-01-10"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", first["id"].as_str().unwrap()), None).await;
    let pl = |b: Value| (amount(&b["lines"], "4000"), amount(&b["lines"], "4010"));
    // Wide enough for the credit notes below, dated as their invoices or today.
    let path = format!("{base}/ledger/reports/profit-and-loss?from=2026-01-01&to=2030-12-31");
    let before = pl(ceo.ok("GET", &path, None).await);
    assert_eq!(before, (dec(&json!("100.00")), Decimal::ZERO));
    // The item gets a sales account now: the issued invoice keeps posting to 4000, a new one posts to 4010.
    let mut data = item.clone();
    data["sales_account"] = json!("4010");
    ceo.ok("PUT", &format!("{base}/items/{}", item["id"].as_str().unwrap()), Some(data)).await;
    assert_eq!(pl(ceo.ok("GET", &path, None).await), before);
    let second = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("2027-02-10"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", second["id"].as_str().unwrap()), None).await;
    assert_eq!(pl(ceo.ok("GET", &path, None).await), (dec(&json!("100.00")), dec(&json!("100.00"))));
    // A credit note of the first invoice takes its revenue back where that invoice booked it (4000), not where the
    // item's sales account points today; with a branch archived since, a note of an invoice in it is still issued.
    let branch = ceo
        .ok(
            "POST",
            &format!("{base}/dimensions"),
            Some(json!({ "name": "Branch", "values": [{ "name": "Old shop" }] })),
        )
        .await;
    let old_shop = branch["values"][0]["id"].as_str().unwrap().to_string();
    let mut third = invoice("2027-03-10");
    third["lines"][0]["dims"] = json!({ old_shop.clone(): "100" });
    let third = ceo.ok("POST", &format!("{base}/invoices"), Some(third)).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", third["id"].as_str().unwrap()), None).await;
    let mut archived = branch.clone();
    archived["values"][0]["archived"] = json!(true);
    let dims = format!("{base}/dimensions/{}", branch["id"].as_str().unwrap());
    ceo.ok("PUT", &dims, Some(json!({ "name": "Branch", "values": archived["values"] }))).await;
    for (inv, account) in [(&first, "4000"), (&third, "4010")] {
        let note = ceo.ok("POST", &format!("{base}/invoices/{}/credit-note", inv["id"].as_str().unwrap()), None).await;
        let issued = ceo.ok("POST", &format!("{base}/invoices/{}/issue", note["id"].as_str().unwrap()), None).await;
        assert_eq!(issued["lines"][0]["account"].as_str().unwrap_or("4000"), account, "{issued}");
    }
    let third_dims =
        &ceo.ok("GET", &format!("{base}/invoices/{}", third["id"].as_str().unwrap()), None).await["lines"][0];
    assert_eq!(third_dims["dims"], json!({ old_shop: "100" }));
    assert_eq!(pl(ceo.ok("GET", &path, None).await), (Decimal::ZERO, dec(&json!("100.00"))));
}

/// A required value binds what a member enters, never what the app makes for them: an invoice issued from a bank line
/// (one click, no line to fill in) takes the defaults, while a member's own invoice and bank line must name a value.
#[tokio::test]
async fn required_values_bind_members_not_the_app() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("dims-req-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let branch =
        json!({ "name": "Branch", "values": [{ "name": "Deira" }], "required_on": ["sales", "bank", "purchases"] });
    let branch = ceo.ok("POST", &format!("{base}/dimensions"), Some(branch)).await;
    // Reviewing a scan uses the same purchase form, including its required dimensions.
    let doc = ceo.ok("POST", &format!("{base}/documents"), Some(json!({
        "filename": "utilities.pdf", "file": "data:application/pdf;base64,JVBERi0xLjQKMSAwIG9iajw8Pj5lbmRvYmoKdHJhaWxlcjw8Pj4KJSVFT0YK"
    }))).await;
    let convert = format!("{base}/documents/{}/convert", doc["id"].as_str().unwrap());
    let mut bill = json!({"date":"2027-01-03","supplier_name":"Water Co","description":"Water",
        "category":"utilities","currency":"AED","net_amount":"200","vat_amount":"10","treatment":"standard"});
    let (status, err) = ceo.call("POST", &convert, Some(json!({"expense":bill}))).await;
    assert_eq!((status, err["fields"]["expense.dims"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    assert_eq!(ceo.ok("GET", &format!("{base}/expenses"), None).await, json!([]));
    let value = branch["values"][0]["id"].as_str().unwrap();
    bill["dims"] = json!({value:"100"});
    let saved = ceo.ok("POST", &convert, Some(json!({"expense":bill}))).await;
    assert_eq!(saved["expense"]["dims"], bill["dims"]);
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;
    let invoice = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2027-01-10", "currency": "AED",
                          "payment_means": "30", "transaction_flags": "00000000", "lines": [line("Consulting", "100", json!({}))] });
    let (status, err) = ceo.call("POST", &format!("{base}/invoices"), Some(invoice)).await;
    assert_eq!((status, err["fields"]["lines.0.dims"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));
    let acc = ceo
        .ok(
            "POST",
            &format!("{base}/bank/accounts"),
            Some(json!({ "name": "Current", "iban": "AE070331234567890123456" })),
        )
        .await;
    let entries = format!("{base}/bank/accounts/{}/entries", acc["id"].as_str().unwrap());
    let fee = json!({ "date": "2027-01-20", "amount": "-25", "description": "Bank fee", "account": "7100" });
    let (status, err) = ceo.call("POST", &entries, Some(fee)).await;
    assert_eq!((status, err["fields"]["dims"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")), "{err}");
    let money_in =
        ceo.ok("POST", &entries, Some(json!({ "date": "2027-01-21", "amount": "500", "description": "Fee" }))).await;
    let r = ceo
        .ok(
            "POST",
            &format!("{base}/bank/transactions/{}/invoice/issue", money_in["id"].as_str().unwrap()),
            Some(json!({ "customer_id": customer["id"], "description": "Consulting for a client abroad" })),
        )
        .await;
    assert_eq!(r["transaction"]["status"], "matched", "{r}");
}

/// What B115 left unassigned: a delivery note's cost of sales takes the item's values, frozen as the goods leave; a bank
/// rule and an expense claim's receipt name values (an unknown one is refused); an invoice re-issued after its branch
/// closed takes the defaults instead of being refused.
#[tokio::test]
async fn deliveries_rules_claims_and_reissues_carry_dimensions() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("dimsb-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let branch = json!({ "name": "Branch", "values": [{ "name": "Dubai" }, { "name": "Old shop" }] });
    let branch = ceo.ok("POST", &format!("{base}/dimensions"), Some(branch)).await;
    let value = |i: usize| branch["values"][i]["id"].as_str().unwrap().to_string();
    let (dxb, old) = (value(0), value(1));
    let unknown = uuid::Uuid::now_v7().to_string();
    let paper = ceo
        .ok(
            "POST",
            &format!("{base}/items"),
            Some(json!({ "name": "Paper A4", "sku": "PA4", "item_type": "G", "unit_code": "H87", "price": "25",
                         "hs_code": "480256", "cost": "10", "track_stock": true, "tax_category": "S",
                         "dims": { dxb.clone(): "100" } })),
        )
        .await;
    let paper = paper["id"].as_str().unwrap().to_string();
    let opening = json!({ "kind": "opening", "date": "2026-12-01", "quantity": "100", "unit_cost": "10" });
    ceo.ok("POST", &format!("{base}/items/{paper}/movements"), Some(opening)).await;
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" },
                         "dims": { dxb.clone(): "100" } })),
        )
        .await;

    // A delivery note's cost of sales (2 reams at 10) in the item's branch.
    let note = json!({ "customer_id": customer["id"], "date": "2026-12-05", "lines": [{ "item_id": paper, "quantity": "2" }] });
    let note = ceo.ok("POST", &format!("{base}/delivery-notes"), Some(note)).await;
    let nid = note["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/delivery-notes/{nid}/deliver"), Some(json!({}))).await;
    let postings = ceo.ok("GET", &format!("{base}/ledger/postings?from=2026-12-01&to=2026-12-31"), None).await;
    let cogs: Vec<&Value> = postings
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["source_id"] == nid.as_str())
        .flat_map(|p| p["lines"].as_array().unwrap())
        .filter(|l| l["account"] == "5000")
        .collect();
    assert_eq!(cogs.len(), 1, "{postings}");
    assert_eq!((dec(&cogs[0]["debit"]), &cogs[0]["dims"]), (Decimal::from(20), &json!({ dxb.clone(): "100" })));

    // A bank rule names active values of the company's.
    let rule = |dims: &str| json!({ "contains": "fee", "account": "7100", "dims": { dims: "100" } });
    let (status, err) = ceo.call("POST", &format!("{base}/bank/rules"), Some(rule(&unknown))).await;
    assert_eq!((status, err["fields"]["dims"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "{err}");
    let saved = ceo.ok("POST", &format!("{base}/bank/rules"), Some(rule(&dxb))).await;
    assert_eq!(saved["dims"], json!({ dxb.clone(): "100" }), "{saved}");

    // So does a receipt of an expense claim.
    let claim = ceo.ok("POST", &format!("{base}/claims"), Some(json!({ "title": "Taxi" }))).await;
    let receipts = format!("{base}/claims/{}/receipts", claim["id"].as_str().unwrap());
    let taxi = |dims: &str| {
        json!({ "date": "2026-12-03", "supplier_name": "Taxi", "amount": "52.50", "vat_amount": "0", "vat_document": "none",
                "category": "travel", "dims": { dims: "100" } })
    };
    let (status, err) = ceo.call("POST", &receipts, Some(taxi(&unknown))).await;
    assert_eq!((status, err["fields"]["dims"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")), "{err}");
    let claim = ceo.ok("POST", &receipts, Some(taxi(&dxb))).await;
    assert_eq!(claim["receipts"][0]["dims"], json!({ dxb.clone(): "100" }), "{claim}");

    // An invoice of the Old shop, closed since: credited and re-issued, the copy takes the customer's branch.
    let service = line("Consulting", "1000", json!({ "dims": { old.clone(): "100" } }));
    let inv = json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-06", "currency": "AED",
                      "payment_means": "30", "transaction_flags": "00000000", "lines": [service] });
    let inv = ceo.ok("POST", &format!("{base}/invoices"), Some(inv)).await;
    let iid = inv["id"].as_str().unwrap().to_string();
    ceo.ok("POST", &format!("{base}/invoices/{iid}/issue"), None).await;
    let mut values = branch["values"].clone();
    values[1]["archived"] = json!(true);
    let path = format!("{base}/dimensions/{}", branch["id"].as_str().unwrap());
    ceo.ok("PUT", &path, Some(json!({ "name": "Branch", "values": values }))).await;
    let out = ceo.ok("POST", &format!("{base}/invoices/{iid}/reissue"), Some(json!({}))).await;
    assert_eq!(out["draft"]["lines"][0]["dims"], json!({ dxb.clone(): "100" }), "{out}");
}

/// A dimension and a ledger account added at the same moment, both rewriting the sealed ledger settings: the second
/// waits for the first (the chart's lock) and reads its result, so both are kept.
#[tokio::test]
async fn a_dimension_and_an_account_added_at_once_both_stay() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("dims-race-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let cid = base.rsplit('/').next().unwrap().to_string();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("bank_accounts:{cid}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut other = ceo.clone();
    let account = json!({ "code": "4010", "name": "Goods sales", "type": "income" });
    let (dims, accounts) = (format!("{base}/dimensions"), format!("{base}/ledger/accounts"));
    let (dim, acc, ()) = tokio::join!(
        ceo.call("POST", &dims, Some(json!({ "name": "Branch", "values": [{ "name": "Dubai" }] }))),
        other.call("POST", &accounts, Some(account)),
        async {
            common::wait_blocked(&db, 2, "pg_advisory_xact_lock").await;
            tx.commit().await.unwrap();
        }
    );
    assert!(dim.0.is_success() && acc.0.is_success(), "{dim:?} {acc:?}");
    let dims = ceo.ok("GET", &format!("{base}/dimensions"), None).await;
    assert_eq!(dims.as_array().unwrap().len(), 1, "{dims}");
    let chart = ceo.ok("GET", &format!("{base}/ledger/accounts"), None).await;
    assert!(chart.to_string().contains("Goods sales"), "{chart}");
}

/// The Old shop is closed: a customer, a bank rule and a purchase that name it take every other change; naming it anew is
/// refused.
#[tokio::test]
async fn a_closed_branch_stays_on_what_names_it() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let app = app(AppState::new(fiscenvo::db::connect(&url).await.unwrap(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("dimsc-{run}@falcon.ae"), "correct horse battery staple").await;
    let base = company(&mut ceo).await;
    let branch = json!({ "name": "Branch", "values": [{ "name": "Dubai" }, { "name": "Old shop" }], "required_on": ["purchases"] });
    let branch = ceo.ok("POST", &format!("{base}/dimensions"), Some(branch)).await;
    let old = json!({ branch["values"][1]["id"].as_str().unwrap(): "100" });
    let customer = |name: &str| {
        json!({ "kind": "individual", "name": name, "dims": old, "email": "a@oasis.ae",
                "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } })
    };
    let rule = |text: &str| json!({ "contains": text, "account": "7100", "dims": old });
    let bill = |note: &str| {
        json!({ "date": "2026-12-03", "supplier_name": "Gulf Paper", "description": note, "category": "office", "currency": "AED",
                "net_amount": "100", "vat_amount": "0", "treatment": "exempt", "dims": old })
    };
    let mut made = Vec::new();
    for (path, body) in [("customers", customer("Oasis")), ("bank/rules", rule("fee")), ("expenses", bill("Paper"))] {
        let id = ceo.ok("POST", &format!("{base}/{path}"), Some(body)).await["id"].as_str().unwrap().to_string();
        made.push(format!("{base}/{path}/{id}"));
    }
    let mut values = branch["values"].clone();
    values[1]["archived"] = json!(true);
    let closed = json!({ "name": "Branch", "values": values, "required_on": ["purchases"] });
    ceo.ok("PUT", &format!("{base}/dimensions/{}", branch["id"].as_str().unwrap()), Some(closed)).await;
    for (path, body) in made.iter().zip([customer("Oasis Retail"), rule("bank fee"), bill("Paper, A3")]) {
        assert_eq!(ceo.ok("PUT", path, Some(body)).await["dims"], old, "{path}");
    }
    for (path, body) in [("customers", customer("New")), ("bank/rules", rule("new")), ("expenses", bill("New"))] {
        let (status, err) = ceo.call("POST", &format!("{base}/{path}"), Some(body)).await;
        assert_eq!(
            (status, err["fields"]["dims"].as_str()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("archived")),
            "{path}: {err}"
        );
    }

    // The rule still names the closed branch: tried or run, it books nothing and says why.
    let mut auto = rule("bank fee");
    auto["auto"] = json!(true);
    ceo.ok("PUT", &made[1], Some(auto.clone())).await;
    let acc = ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main" }))).await;
    let entries = format!("{base}/bank/accounts/{}/entries", acc["id"].as_str().unwrap());
    let fee =
        json!({ "date": fiscenvo::invoices::today().to_string(), "amount": "-50", "description": "Monthly bank fee" });
    let fee = ceo.ok("POST", &entries, Some(fee)).await["id"].clone();
    let tried = ceo.ok("POST", &format!("{base}/bank/rules/test"), Some(auto)).await;
    assert_eq!(
        (&tried["lines"][0]["refused"], &tried["lines"][0]["would"]),
        (&json!("archived"), &Value::Null),
        "{tried}"
    );
    let ran = ceo.ok("POST", &format!("{base}/bank/rules/apply"), None).await;
    assert_eq!(
        (&ran["rules"], &ran["refused"][0]["transaction_id"], &ran["refused"][0]["error"]),
        (&json!(0), &fee, &json!("archived")),
        "{ran}"
    );
}
