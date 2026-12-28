//! Ledger end to end: derived postings from real documents, accrual vs cash basis, journals, fixed
//! assets, reports that balance, and key rotation.
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::Duration;

fn dec(v: &str) -> Decimal {
    v.parse().unwrap()
}

fn num(v: &Value) -> Decimal {
    v.as_str().map(dec).unwrap_or_default()
}

fn amount(lines: &Value, code: &str) -> Decimal {
    lines.as_array().unwrap().iter().find(|l| l["code"] == code).map(|l| num(&l["amount"])).unwrap_or_default()
}

fn assert_balanced(bs: &Value) {
    assert_eq!(num(&bs["total_assets"]), num(&bs["total_liabilities"]) + num(&bs["total_equity"]), "{bs}");
}

#[tokio::test]
async fn ledger_end_to_end() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ledger-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let l = format!("{base}/ledger");
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
                         "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await;

    // A year of support for 2027, invoiced and paid in December 2026: deferred revenue.
    let draft = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-15", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "period_start": "2027-01-01", "period_end": "2027-12-31",
                         "lines": [{ "description": "Support 2027", "item_type": "S", "quantity": "1", "unit_code": "C62",
                                     "unit_price": "12000", "tax_category": "S" }] })),
        )
        .await;
    let inv = draft["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv}/payments"),
        Some(json!({ "date": "2026-12-20", "amount": "12600", "method": "30" })),
    )
    .await;

    // Rent for 2027 paid on 20 Dec 2026; a laptop capitalised; a bill paid in January.
    let expense = |date: &str, net: &str, category: &str, extra: Value| {
        let mut e = json!({ "date": date, "supplier_name": "Supplier", "supplier_country": "AE", "description": "Cost",
                            "category": category, "currency": "AED", "net_amount": net, "vat_amount": "0",
                            "treatment": "zero", "recoverable_percent": "100" });
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        e
    };
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense(
            "2026-12-20",
            "120000",
            "rent",
            json!({ "service_start": "2027-01-01", "service_end": "2027-12-31" }),
        )),
    )
    .await;
    let laptop = ceo
        .ok(
            "POST",
            &format!("{base}/expenses"),
            Some(expense("2026-07-01", "7200", "office", json!({ "capitalize": true, "useful_life_months": 36 }))),
        )
        .await;
    ceo.ok(
        "POST",
        &format!("{base}/expenses"),
        Some(expense(
            "2026-12-28",
            "1000",
            "utilities",
            json!({ "paid_at": "2027-01-05", "payment_method": "cheque" }),
        )),
    )
    .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{base}/expenses"),
            Some(expense("2026-12-01", "10", "rent", json!({ "service_start": "2027-01-01" }))),
        )
        .await;
    assert_eq!((status, err["fields"]["service_end"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("required")));

    // Opening balance by journal; a mistaken journal is reversed, never deleted.
    ceo.ok(
        "POST",
        &format!("{l}/journals"),
        Some(json!({ "date": "2026-01-01", "memo": "Opening balance", "lines": [
            { "account": "1010", "debit": "200000" }, { "account": "3000", "credit": "200000" } ] })),
    )
    .await;
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{l}/journals"),
            Some(json!({ "date": "2026-02-01", "memo": "Bad", "lines": [
                { "account": "1010", "debit": "10" }, { "account": "3000", "credit": "9" } ] })),
        )
        .await;
    assert_eq!((status, err["fields"]["lines"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("unbalanced")));
    // The largest decimal on one line is refused as out of range: adding it to the other lines never overflows.
    let (status, err) = ceo
        .call(
            "POST",
            &format!("{l}/journals"),
            Some(json!({ "date": "2026-02-01", "memo": "Huge", "lines": [
                { "account": "1010", "debit": "1000" },
                { "account": "1010", "debit": "79228162514264337593543950335" },
                { "account": "3000", "credit": "1000" } ] })),
        )
        .await;
    assert_eq!(
        (status, err["fields"]["lines.1.debit"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range"))
    );
    let mistake = ceo
        .ok(
            "POST",
            &format!("{l}/journals"),
            Some(json!({ "date": "2026-03-01", "memo": "Mistake", "lines": [
                { "account": "6900", "debit": "500" }, { "account": "1010", "credit": "500" } ] })),
        )
        .await;
    let id = mistake["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{l}/journals/{id}/reverse"), Some(json!({ "date": "2026-03-01" }))).await;
    let (status, _) = ceo.call("POST", &format!("{l}/journals/{id}/reverse"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A van bought and sold, and the laptop's overlay (residual value).
    let van = ceo
        .ok(
            "POST",
            &format!("{l}/fixed-assets"),
            Some(json!({ "name": "Van", "acquired": "2026-01-10", "cost": "60000", "residual": "0", "useful_life_months": 60 })),
        )
        .await;
    let van_id = van["id"].as_str().unwrap();
    // Sold on an invoice (a supply with its VAT) and paid the same day: the register takes the disposal from it.
    let sale = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": "2026-12-31", "currency": "AED",
                         "payment_means": "30", "transaction_flags": "00000000",
                         "lines": [{ "description": "Van", "item_type": "G", "hs_code": "870421", "quantity": "1",
                                     "unit_code": "H87", "unit_price": "50000", "tax_category": "S", "asset_id": van_id }] })),
        )
        .await;
    let sale_id = sale["id"].as_str().unwrap();
    ceo.ok("POST", &format!("{base}/invoices/{sale_id}/issue"), None).await;
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{sale_id}/payments"),
        Some(json!({ "date": "2026-12-31", "amount": "52500", "method": "30" })),
    )
    .await;
    let laptop_id = laptop["id"].as_str().unwrap();
    ceo.ok("PUT", &format!("{l}/fixed-assets/{laptop_id}"), Some(json!({ "residual": "0", "name": "Laptop" }))).await;
    let register = ceo.ok("GET", &format!("{l}/fixed-assets"), None).await;
    let laptop_row = register.as_array().unwrap().iter().find(|a| a["source"] == "expense").unwrap();
    assert_eq!((laptop_row["name"].as_str(), num(&laptop_row["monthly_depreciation"])), (Some("Laptop"), dec("200")));

    // Accrual 2026: no support revenue, no rent; depreciation of laptop (6 months) and van (12 months).
    let pl = ceo.ok("GET", &format!("{l}/reports/profit-and-loss?from=2026-01-01&to=2026-12-31"), None).await;
    assert_eq!(num(&pl["revenue"]), Decimal::ZERO);
    assert_eq!(amount(&pl["lines"], "6100"), dec("0"));
    assert_eq!(amount(&pl["lines"], "6200"), dec("1000"), "billed in December, paid in January");
    assert_eq!(amount(&pl["lines"], "7200"), dec("13200.00"), "1,200 laptop + 12,000 van");
    assert_eq!(amount(&pl["lines"], "4100"), dec("2000.00"), "van sold above book value 48,000");
    assert_eq!((num(&pl["income_accrual_basis"]), num(&pl["income_cash_basis"])), (dec("2000"), dec("62000")));
    let pl27 = ceo.ok("GET", &format!("{l}/reports/profit-and-loss?from=2027-01-01&to=2027-12-31"), None).await;
    assert_eq!((num(&pl27["revenue"]), amount(&pl27["lines"], "6100")), (dec("12000"), dec("120000")));

    // Cash basis 2026: the money that moved.
    let cash =
        ceo.ok("GET", &format!("{l}/reports/profit-and-loss?from=2026-01-01&to=2026-12-31&basis=cash"), None).await;
    assert_eq!(num(&cash["revenue"]), dec("12000"));
    assert_eq!(amount(&cash["lines"], "6100"), dec("120000"));
    assert_eq!(amount(&cash["lines"], "7000"), dec("7200"), "capital purchase expensed when paid");
    assert_eq!(amount(&cash["lines"], "6200"), dec("0"), "the cheque cleared in January");

    for as_of in ["2026-06-30", "2026-12-31", "2027-12-31"] {
        let tb = ceo.ok("GET", &format!("{l}/reports/trial-balance?as_of={as_of}"), None).await;
        assert_eq!(tb["total_debit"], tb["total_credit"], "{as_of}");
        assert_balanced(&ceo.ok("GET", &format!("{l}/reports/balance-sheet?as_of={as_of}"), None).await);
        assert_balanced(&ceo.ok("GET", &format!("{l}/reports/balance-sheet?as_of={as_of}&basis=cash"), None).await);
    }
    let bs = ceo.ok("GET", &format!("{l}/reports/balance-sheet?as_of=2026-12-31"), None).await;
    assert_eq!(amount(&bs["assets"], "1400"), dec("120000"));
    assert_eq!(amount(&bs["liabilities"], "2400"), dec("12000"));
    assert_eq!(amount(&bs["liabilities"], "2000"), dec("1000"));
    let gl =
        ceo.ok("GET", &format!("{l}/reports/general-ledger?account=1400&from=2027-01-01&to=2027-03-31"), None).await;
    assert_eq!((num(&gl["opening"]), gl["lines"].as_array().unwrap().len()), (dec("120000"), 3));
    assert_eq!(
        (gl["lines"][0]["date"].as_str(), pl["to"].as_str()),
        (Some("2027-01-31"), Some("2026-12-31")),
        "ISO dates"
    );

    // Financial statements (B113, B114; docs/LEDGER.md "Financial statements").
    let st = |q: &str| format!("{l}/reports/statement?{q}");
    let row = |s: &Value, key: &str| -> Vec<Decimal> {
        let r = s["rows"].as_array().unwrap().iter().find(|r| r["key"] == key && r["kind"] != "heading");
        r.map(|r| r["amounts"].as_array().unwrap().iter().map(num).collect()).unwrap_or_default()
    };
    let lines = |s: &Value| -> Vec<(String, Decimal)> {
        let rows = s["rows"].as_array().unwrap().iter().filter(|r| r["kind"] != "heading");
        rows.map(|r| (r["key"].as_str().unwrap().to_string(), num(&r["amounts"][0]))).collect()
    };
    // (1) The fourth quarter by month: three columns and their total, each line adding up to the quarter to the fils.
    let q4 = "kind=profit_and_loss&from=2026-10-01&to=2026-12-31";
    let one = ceo.ok("GET", &st(q4), None).await;
    let months = ceo.ok("GET", &st(&format!("{q4}&columns=month")), None).await;
    let keys: Vec<&str> = months["columns"].as_array().unwrap().iter().map(|c| c["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["period", "period", "period", "total"]);
    assert_eq!(
        (months["columns"][1]["from"].as_str(), months["columns"][1]["to"].as_str()),
        (Some("2026-11-01"), Some("2026-11-30"))
    );
    for (key, amount) in lines(&one) {
        let m = row(&months, &key);
        assert_eq!((m[..3].iter().sum::<Decimal>(), m[3]), (amount, amount), "{key}");
    }
    assert_eq!(row(&one, "4100"), [dec("2000.00")], "the van's gain");
    // (2) Beside the year before: its column is that year's report, with the change and its percentage.
    let cmp =
        ceo.ok("GET", &st("kind=profit_and_loss&from=2027-01-01&to=2027-03-31&compare=previous_year"), None).await;
    assert_eq!(
        (cmp["columns"][1]["from"].as_str(), cmp["columns"][1]["to"].as_str()),
        (Some("2026-01-01"), Some("2026-03-31"))
    );
    let alone = ceo.ok("GET", &st("kind=profit_and_loss&from=2026-01-01&to=2026-03-31"), None).await;
    for (key, amount) in lines(&alone) {
        let c = row(&cmp, &key);
        assert_eq!((c[1], c[2]), (amount, c[0] - amount), "{key}");
    }
    assert_eq!(row(&cmp, "4000")[..2], [dec("2958.91"), dec("0")], "90 of the 365 days of the 2027 support");
    // (3) The balance sheet at several dates balances in each column.
    for q in [
        "to=2026-12-31&compare=previous_period&from=2026-07-01&count=2",
        "from=2026-01-01&to=2026-12-31&columns=quarter",
    ] {
        let bs = ceo.ok("GET", &st(&format!("kind=balance_sheet&{q}")), None).await;
        let dates = bs["columns"].as_array().unwrap().iter().filter(|c| c["key"] == "period").count();
        assert_eq!(dates, 3 + usize::from(q.contains("quarter")), "{q}");
        assert_eq!(row(&bs, "total_assets")[..dates], row(&bs, "total_equity_and_liabilities")[..dates], "{bs}");
    }
    // (4) An amount's general ledger: the period's movements, or the balance at the date, equal it.
    let gl =
        ceo.ok("GET", &format!("{l}/reports/general-ledger?account=7200&from=2026-11-01&to=2026-11-30"), None).await;
    let moved: Decimal = gl["lines"].as_array().unwrap().iter().map(|x| num(&x["debit"]) - num(&x["credit"])).sum();
    assert_eq!(moved, row(&months, "7200")[1]);
    let bs = ceo.ok("GET", &st("kind=balance_sheet&to=2026-12-31"), None).await;
    let gl =
        ceo.ok("GET", &format!("{l}/reports/general-ledger?account=1400&from=2026-01-01&to=2026-12-31"), None).await;
    assert_eq!(num(&gl["closing"]), row(&bs, "1400")[0]);

    // B114: cash flows add up to the change in cash on both bases; the equity statement ends at the balance sheet's.
    let cash_at = |tb: &Value| -> Decimal {
        let rows = tb["rows"].as_array().unwrap().iter().filter(|r| r["code"].as_str().unwrap() < "1100");
        rows.map(|r| num(&r["debit"]) - num(&r["credit"])).sum()
    };
    for basis in ["accrual", "cash"] {
        let cf = ceo.ok("GET", &st(&format!("kind=cash_flow&from=2026-01-01&to=2026-12-31&basis={basis}")), None).await;
        let at = |d: &str| format!("{l}/reports/trial-balance?as_of={d}&basis={basis}");
        let change = cash_at(&ceo.ok("GET", &at("2026-12-31"), None).await)
            - cash_at(&ceo.ok("GET", &at("2025-12-31"), None).await);
        let sections: Decimal = ["operating_activities", "investing_activities", "financing_activities"]
            .iter()
            .map(|k| row(&cf, k)[0])
            .sum();
        assert_eq!((sections, row(&cf, "net_change")[0]), (change, change), "{basis}: {cf}");
        assert_eq!(row(&cf, "closing_cash")[0] - row(&cf, "opening_cash")[0], change);
        assert_eq!(row(&cf, "3000"), [dec("200000")], "{basis}: capital introduced is financing");
    }
    let cf = ceo.ok("GET", &st("kind=cash_flow&from=2026-01-01&to=2026-12-31"), None).await;
    assert_eq!(
        (row(&cf, "purchases")[0], row(&cf, "disposals")[0]),
        (dec("-67200"), dec("52500")),
        "the van and the laptop bought for cash; the van sold on an invoice, paid"
    );
    let soce = ceo.ok("GET", &st("kind=changes_in_equity&from=2026-01-01&to=2026-12-31"), None).await;
    let closing = row(&soce, "closing");
    assert_eq!((closing[3], closing[0]), (row(&bs, "equity")[0], dec("200000")));
    // An account's sub-type moves it between current and non-current (owners and admins); a wrong one is refused.
    let before = (row(&bs, "current_assets")[0], row(&bs, "non_current_assets")[0]);
    let (status, err) = ceo.call("PUT", &format!("{l}/accounts/1400"), Some(json!({ "subtype": "salaries" }))).await;
    assert_eq!((status, err["fields"]["subtype"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid")));
    assert_eq!(
        ceo.call("PUT", &format!("{l}/accounts/1999"), Some(json!({ "subtype": "current" }))).await.0,
        StatusCode::NOT_FOUND
    );
    let chart = ceo.ok("PUT", &format!("{l}/accounts/1400"), Some(json!({ "subtype": "non_current" }))).await;
    assert_eq!(chart.as_array().unwrap().iter().find(|a| a["code"] == "1400").unwrap()["subtype"], "non_current");
    let moved = ceo.ok("GET", &st("kind=balance_sheet&to=2026-12-31"), None).await;
    assert_eq!(
        (row(&moved, "current_assets")[0], row(&moved, "non_current_assets")[0]),
        (before.0 - dec("120000"), before.1 + dec("120000"))
    );
    ceo.ok("PUT", &format!("{l}/accounts/1400"), Some(json!({}))).await;
    let back = ceo.ok("GET", &format!("{l}/accounts"), None).await;
    assert_eq!(back.as_array().unwrap().iter().find(|a| a["code"] == "1400").unwrap()["subtype"], "current");
    // Full IFRS from 2027: IFRS 18's operating profit and profit before financing and income taxes, interest paid as
    // financing; before 2027 IAS 1 with finance costs on their own line.
    ceo.ok("PUT", &format!("{l}/settings"), Some(json!({ "framework": "ifrs" }))).await;
    ceo.ok(
        "POST",
        &format!("{l}/journals"),
        Some(json!({ "date": "2027-02-28", "memo": "Loan interest", "lines": [
            { "account": "7150", "debit": "300" }, { "account": "1010", "credit": "300" } ] })),
    )
    .await;
    let y27 = ceo.ok("GET", &st("kind=profit_and_loss&from=2027-01-01&to=2027-12-31"), None).await;
    let order: Vec<&str> = y27["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] != "account")
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    let at = |k: &str| order.iter().position(|x| *x == k).unwrap_or_else(|| panic!("{k}: {order:?}"));
    assert_eq!(y27["layout"], "ifrs18");
    assert!(
        at("operating_profit") < at("profit_before_financing_and_tax")
            && at("profit_before_financing_and_tax") < at("finance_costs")
    );
    assert_eq!(row(&y27, "finance_costs"), [dec("300")]);
    assert_eq!(row(&y27, "profit_before_tax"), [row(&y27, "profit_before_financing_and_tax")[0] - dec("300")]);
    assert_eq!(ceo.ok("GET", &st("kind=profit_and_loss&from=2026-01-01&to=2026-12-31"), None).await["layout"], "ias1");
    // 2026 beside 2027 is 2027's comparative, presented the same way (IFRS 18.C2-C3).
    let both = ceo.ok("GET", &st("kind=profit_and_loss&from=2026-01-01&to=2027-12-31&columns=year"), None).await;
    assert_eq!(both["layout"], "ifrs18");
    // The cash flows start from operating profit (IAS 7.18(b) as IFRS 18 amends it); the loan interest is financing.
    let cf = ceo.ok("GET", &st("kind=cash_flow&from=2027-01-01&to=2027-12-31"), None).await;
    assert_eq!(cf["rows"][1]["key"], "operating_profit", "{}", cf["rows"]);
    assert_eq!(row(&cf, "interest_paid"), [dec("-300")]);
    ceo.ok("PUT", &format!("{l}/settings"), Some(json!({ "framework": "sme" }))).await;
    // Files: the statements and the general ledger as CSV, XLSX and PDF.
    let (status, csv) =
        ceo.call("GET", &st("kind=balance_sheet&to=2026-12-31&compare=previous_year&format=csv"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.as_str().unwrap().contains("Total equity and liabilities"), "{csv}");
    for (format, magic) in [("xlsx", "PK"), ("pdf", "%PDF")] {
        let (status, file) =
            ceo.call("GET", &st(&format!("kind=cash_flow&from=2026-01-01&to=2026-12-31&format={format}")), None).await;
        assert!(status == StatusCode::OK && file.as_str().unwrap().starts_with(magic), "{format}");
    }
    let (_, csv) = ceo.call("GET", &format!("{l}/reports/general-ledger?account=1010&format=csv"), None).await;
    assert!(csv.as_str().unwrap().contains("Opening balance"));
    for bad in [
        "kind=ledger",
        "columns=week",
        "compare=previous_year&count=13",
        "kind=trial_balance&columns=month",
        "format=docx",
    ] {
        assert_eq!(ceo.call("GET", &st(bad), None).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }

    // Settings: custom account and basis.
    let (status, _) = ceo
        .call(
            "POST",
            &format!("{l}/accounts"),
            Some(json!({ "code": "6110", "name": "Warehouse rent", "type": "income" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "6xxx is a cost account");
    ceo.ok(
        "POST",
        &format!("{l}/accounts"),
        Some(json!({ "code": "6110", "name": "Warehouse rent", "type": "expense" })),
    )
    .await;
    let s = ceo.ok("PUT", &format!("{l}/settings"), Some(json!({ "basis": "cash" }))).await;
    assert_eq!(s["basis"], "cash");
    let pl = ceo.ok("GET", &format!("{l}/reports/profit-and-loss?from=2026-01-01&to=2026-12-31"), None).await;
    assert_eq!((pl["basis"].as_str(), num(&pl["revenue"])), (Some("cash"), dec("12000")));

    // Everything decrypts after a key rotation.
    ceo.ok("POST", &format!("{base}/rotate-key"), None).await;
    let tb = ceo.ok("GET", &format!("{l}/reports/trial-balance?as_of=2027-12-31"), None).await;
    assert_eq!(tb["total_debit"], tb["total_credit"]);
    // The opening balance, the mistake and its reversal, and the loan interest of the statements above.
    assert_eq!(ceo.ok("GET", &format!("{l}/journals"), None).await.as_array().unwrap().len(), 4);
    assert_eq!(ceo.ok("GET", &format!("{l}/settings"), None).await["basis"], "cash");

    // Two reversals of one journal at once: only one is posted.
    let twice = ceo
        .ok(
            "POST",
            &format!("{l}/journals"),
            Some(json!({ "date": "2027-02-01", "memo": "Posted twice?", "lines": [
                { "account": "6900", "debit": "70" }, { "account": "1010", "credit": "70" } ] })),
        )
        .await;
    let reverse = format!("{l}/journals/{}/reverse", twice["id"].as_str().unwrap());
    let mut tab = ceo.clone();
    let (a, b) = tokio::join!(
        ceo.call("POST", &reverse, Some(json!({ "date": "2027-02-02" }))),
        tab.call("POST", &reverse, Some(json!({ "date": "2027-02-02" })))
    );
    let mut outcomes = [a.0.as_u16(), b.0.as_u16()];
    outcomes.sort();
    assert_eq!(outcomes, [201, 409], "{} / {}", a.1, b.1);
    assert_eq!(ceo.ok("GET", &format!("{l}/journals"), None).await.as_array().unwrap().len(), 6);
}

/// A custom account and a new bank account allocate their codes one at a time: never the same code twice; a change of
/// basis meanwhile keeps the account (the ledger settings hold both).
#[tokio::test]
async fn account_codes_are_allocated_one_at_a_time() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("codes-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": false, "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let bank = format!("{base}/bank/accounts");
    ceo.ok("POST", &bank, Some(json!({ "name": "Current", "opening_balance": "0" }))).await; // 1010

    // Both wait for the allocation lock, then go one after the other.
    let mut hold = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("bank_accounts:{cid}"))
        .execute(&mut *hold)
        .await
        .unwrap();
    let (mut a, mut b) = (ceo.clone(), ceo.clone());
    let custom = format!("{base}/ledger/accounts");
    let added = tokio::spawn(async move {
        a.call("POST", &custom, Some(json!({ "code": "1011", "name": "Petty cash", "type": "asset" }))).await.0
    });
    let savings = bank.clone();
    let opened = tokio::spawn(async move {
        b.call("POST", &savings, Some(json!({ "name": "Savings", "opening_balance": "0" }))).await.0
    });
    let (mut c, settings) = (ceo.clone(), format!("{base}/ledger/settings"));
    let basis = tokio::spawn(async move { c.call("PUT", &settings, Some(json!({ "basis": "cash" }))).await.0 });
    common::wait_blocked(&db, 3, "pg_advisory_xact_lock").await;
    hold.commit().await.unwrap();
    assert_eq!((opened.await.unwrap(), basis.await.unwrap()), (StatusCode::CREATED, StatusCode::OK));
    assert_eq!(ceo.ok("GET", &format!("{base}/ledger/settings"), None).await["basis"], "cash");
    let added = added.await.unwrap();
    assert!([StatusCode::CREATED, StatusCode::UNPROCESSABLE_ENTITY].contains(&added), "{added}");
    let banks = ceo.ok("GET", &bank, None).await;
    let chart = ceo.ok("GET", &format!("{base}/ledger/accounts"), None).await;
    let mut codes: Vec<&str> =
        banks["accounts"].as_array().unwrap().iter().filter_map(|a| a["ledger_code"].as_str()).collect();
    codes.extend(chart.as_array().unwrap().iter().filter(|a| a["custom"] == true).filter_map(|a| a["code"].as_str()));
    assert_eq!(codes.len(), 2 + usize::from(added == StatusCode::CREATED), "{banks} {chart}");
    codes.sort();
    codes.dedup();
    assert_eq!(codes.len(), 2 + usize::from(added == StatusCode::CREATED), "one code each: {banks} {chart}");
}

/// B179: supplied on 28 September 2026 and issued on 5 October, an invoice books its receivable, output VAT and revenue
/// on its date of supply: the Q3 return counts its VAT and 2100 holds it in Q3, so the return's reconciliation with the
/// books shows no timing difference. Once Q3 is filed, a document supplied in it is refused (`409 period_locked`).
#[tokio::test]
async fn invoices_book_on_their_date_of_supply() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("supply-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    ceo.ok(
        "PUT",
        &format!("{base}/tax-settings"),
        Some(json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 12 })),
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
    let invoice = |supply: &str, issue: &str| {
        json!({ "kind": "invoice", "customer_id": customer["id"], "issue_date": issue,
        "supply_date": supply, "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
        "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": "1000", "tax_category": "S" }] })
    };
    let d = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("2026-09-28", "2026-10-05"))).await;
    ceo.ok("POST", &format!("{base}/invoices/{}/issue", d["id"].as_str().unwrap()), None).await;
    let tb = async |ceo: &mut Browser, as_of: &str, code: &str| -> Decimal {
        let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={as_of}"), None).await;
        tb["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["code"] == code)
            .map(|r| num(&r["debit"]) - num(&r["credit"]))
            .sum()
    };
    assert_eq!(tb(&mut ceo, "2026-09-27", "2100").await, Decimal::ZERO);
    assert_eq!(tb(&mut ceo, "2026-09-28", "2100").await, dec("-50.00"), "output VAT on the date of supply");
    assert_eq!(tb(&mut ceo, "2026-09-30", "4000").await, dec("-1000.00"));
    let q3 = ceo.ok("GET", &format!("{base}/filings/vat/2026-07-01"), None).await;
    let box1: Decimal =
        q3["vat"]["boxes"].as_array().unwrap().iter().filter(|b| b["box"] == "1b").map(|b| num(&b["vat"])).sum();
    assert_eq!(box1, dec("50.00"), "a Dubai service: the return counts it in Q3 ({q3})");
    let acc = &q3["vat_accounts"]["output"];
    assert_eq!((num(&acc["books"]), num(&acc["timing"])), (dec("50.00"), Decimal::ZERO), "{acc}");
    assert_eq!(q3["vat_accounts"]["ok"], true);
    let q4 = ceo.ok("GET", &format!("{base}/filings/vat/2026-10-01"), None).await;
    assert_eq!(num(&q4["vat_accounts"]["output"]["timing"]), Decimal::ZERO, "nothing in Q4's books either: {q4}");
    // Q3 filed: a document supplied in it is refused, naming the way it is declared late.
    let p = format!("{base}/filings/vat/2026-07-01");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        ceo.ok("POST", &format!("{p}/confirm"), Some(json!({ "item": item }))).await;
    }
    ceo.ok("POST", &format!("{p}/approve"), Some(json!({}))).await;
    ceo.ok("POST", &format!("{p}/mark-filed"), Some(json!({ "reference": "VAT-Q3", "filed_at": "2026-10-20" }))).await;
    let late = ceo.ok("POST", &format!("{base}/invoices"), Some(invoice("2026-09-29", "2026-10-21"))).await;
    let (status, err) =
        ceo.call("POST", &format!("{base}/invoices/{}/issue", late["id"].as_str().unwrap()), None).await;
    assert_eq!((status, err["error"].as_str()), (StatusCode::CONFLICT, Some("supply_filed")), "{err}");
}

/// The cash-flow forecast (B152): from today's bank balance, an invoice due in week 2 and a bill due in week 3 land
/// in their weeks; moving the expected receipt changes the balances after it and names the first week below the
/// low-balance alert; a what-if item counts only in its scenario; paying the invoice moves it into the opening balance
/// without counting it twice; nothing posts.
#[tokio::test]
async fn cash_forecast_from_open_documents_and_what_ifs() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("cf-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
        "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003", "tin": "1001234567",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" } });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let base = format!("/api/companies/{cid}");
    let today = time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date();
    let day = |n: i64| (today + time::Duration::days(n)).to_string();
    ceo.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main" }))).await;
    let opening = json!({ "date": day(0), "memo": "Capital", "lines": [{ "account": "1010", "debit": "50000" },
                                                                       { "account": "3000", "credit": "50000" }] });
    ceo.ok("POST", &format!("{base}/ledger/journals"), Some(opening)).await;
    let customer = ceo
        .ok(
            "POST",
            &format!("{base}/customers"),
            Some(json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC",
            "trn": "100765432100003", "tin": "1007654321",
            "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let inv = ceo
        .ok(
            "POST",
            &format!("{base}/invoices"),
            Some(json!({ "customer_id": customer, "issue_date": day(0), "due_date": day(9),
            "currency": "AED", "payment_means": "30", "transaction_flags": "00000000",
            "lines": [{ "description": "Consulting", "item_type": "S", "quantity": "1", "unit_code": "C62",
                        "unit_price": "10000", "tax_category": "S" }] })),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ceo.ok("POST", &format!("{base}/invoices/{inv}/issue"), None).await;
    let bill = json!({ "date": day(0), "supplier_name": "Gulf Office Supplies", "supplier_country": "AE",
                       "document_number": "GOS-1", "description": "Fit-out", "category": "office", "currency": "AED",
                       "net_amount": "28571.43", "vat_amount": "1428.57", "treatment": "standard", "recoverable_percent": "100",
                       "due_date": day(16) });
    ceo.ok("POST", &format!("{base}/expenses"), Some(bill)).await;
    let url = format!("{base}/ledger/reports/cash-forecast");
    let tb_before = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={}", day(1)), None).await;

    let f = ceo.ok("GET", &url, None).await;
    let closing = |f: &Value| -> Vec<Decimal> {
        f["periods"].as_array().unwrap().iter().take(5).map(|p| num(&p["closing"])).collect()
    };
    assert_eq!(num(&f["opening"]), dec("50000"), "today's bank balance");
    assert_eq!(f["periods"].as_array().unwrap().len(), 13);
    assert_eq!(closing(&f), [dec("50000"), dec("60500"), dec("30500"), dec("30500"), dec("30500")]);
    assert_eq!(f["shortfall"], Value::Null);

    // The low-balance alert at 40,000 names week 3; the receipt moved to week 5 makes week 2 the first below it.
    ceo.ok("PUT", &format!("{base}/ledger/forecast-settings"), Some(json!({ "low_balance": "40000" }))).await;
    assert_eq!(ceo.ok("GET", &url, None).await["low"], day(14));
    ceo.ok(
        "POST",
        &format!("{base}/ledger/forecast-items"),
        Some(json!({ "document_id": inv, "date": day(30), "description": "Promised end of month" })),
    )
    .await;
    let late = ceo.ok("GET", &url, None).await;
    assert_eq!(closing(&late), [dec("50000"), dec("50000"), dec("20000"), dec("20000"), dec("30500")]);
    assert_eq!(late["low"], day(14));
    // A what-if counts in its scenario only.
    let what_if = json!({ "date": day(3), "amount": "-25000", "description": "New van", "scenario": "expansion" });
    ceo.ok("POST", &format!("{base}/ledger/forecast-items"), Some(what_if)).await;
    assert_eq!(closing(&ceo.ok("GET", &url, None).await)[0], dec("50000"));
    let with = ceo.ok("GET", &format!("{url}?scenario=expansion"), None).await;
    assert_eq!((closing(&with)[0], with["shortfall"].as_str()), (dec("25000"), Some(day(14).as_str())));
    assert_eq!(with["scenarios"], json!(["expansion"]));

    // Paid today: in the opening balance, out of the flows, never twice.
    ceo.ok(
        "POST",
        &format!("{base}/invoices/{inv}/payments"),
        Some(json!({ "date": day(0), "amount": "10500", "method": "30" })),
    )
    .await;
    let paid = ceo.ok("GET", &url, None).await;
    assert_eq!(num(&paid["opening"]), dec("60500"));
    assert!(!paid["flows"].as_array().unwrap().iter().any(|f| f["source"] == "receivable"));
    assert_eq!(closing(&paid)[2], dec("30500"));
    // Six months, a download, and nothing posted by any of it.
    assert_eq!(ceo.ok("GET", &format!("{url}?months=6"), None).await["periods"].as_array().unwrap().len(), 6);
    let (status, _) = ceo.call("GET", &format!("{url}?weeks=27"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, csv) = ceo.call("GET", &format!("{url}?format=csv"), None).await;
    assert!(status.is_success() && csv.as_str().unwrap().contains("Closing"), "{csv}");
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={}", day(1)), None).await;
    let cash = |tb: &Value, code: &str| {
        tb["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["code"] == code)
            .map(|r| num(&r["debit"]) - num(&r["credit"]))
            .unwrap_or_default()
    };
    assert_eq!(
        (cash(&tb_before, "3000"), cash(&tb, "3000")),
        (dec("-50000"), dec("-50000")),
        "the forecast posts nothing"
    );
}

/// One MCP tool call with an API token: the JSON-RPC answer.
async fn mcp(app: &axum::Router, token: &str, tool: &str, args: Value) -> Value {
    use tower::ServiceExt;
    let rpc =
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::random_ip())
        .body(axum::body::Body::from(rpc.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap()
}

/// The text a successful tool call answered, as JSON.
fn tool_ok(v: &Value) -> Value {
    assert_eq!(v["result"]["isError"], false, "{v}");
    serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

/// The assistant's journal tools follow a member's rules: no VAT account in a manual journal (only documents move
/// VAT), balanced lines, a write-scope token; a recurring journal is scheduled as the page schedules it.
/// A VAT-registered company and its owner: the app, the owner's browser and the company's API base.
async fn falcon(tag: &str) -> Option<(axum::Router, Browser, String)> {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return None;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("{tag}-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({
        "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1", "legal_id_authority": "DET",
        "vat_registered": true, "trn": "100123456700003", "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" }
    });
    let cid = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    Some((app, ceo, format!("/api/companies/{cid}")))
}

#[tokio::test]
async fn the_assistant_posts_journals_by_the_rules() {
    let Some((app, mut ceo, base)) = falcon("tools").await else { return };
    ceo.ok("PUT", &format!("{base}/ai/enabled"), Some(json!({ "enabled": true, "consent": true }))).await;
    let token = |scope: &str| json!({ "name": format!("Assistant {scope}"), "scope": scope, "expires_days": 30 });
    let write =
        ceo.ok("POST", &format!("{base}/tokens"), Some(token("write"))).await["token"].as_str().unwrap().to_string();
    let read =
        ceo.ok("POST", &format!("{base}/tokens"), Some(token("read"))).await["token"].as_str().unwrap().to_string();
    let entry = |credit: &str, amount: &str| {
        json!({ "date": "2026-06-30", "memo": "Accrued rent", "reference": "AR-6",
                "lines": [{ "account": "6100", "debit": "500", "credit": "0" }, { "account": credit, "debit": "0", "credit": amount }] })
    };
    let tb = format!("{base}/ledger/reports/trial-balance?as_of=2026-12-31");
    let before = ceo.ok("GET", &tb, None).await;
    for (args, why) in [(entry("1300", "500"), "VAT moves with documents only"), (entry("2500", "499"), "unbalanced")] {
        let v = mcp(&app, &write, "create_journal_entry", args).await;
        assert_eq!(v["result"]["isError"], true, "{why}: {v}");
    }
    let v = mcp(&app, &read, "create_journal_entry", entry("2500", "500")).await;
    assert!(v["result"]["isError"] == true || v["error"].is_object(), "a read-only token writes nothing: {v}");
    assert_eq!(ceo.ok("GET", &tb, None).await, before, "nothing posted");
    let posted = tool_ok(&mcp(&app, &write, "create_journal_entry", entry("2500", "500")).await);
    assert_eq!((posted["posted"].as_bool(), posted["submitted_for_approval"].as_bool()), (Some(true), Some(false)));
    let after = ceo.ok("GET", &tb, None).await;
    let bal = |code: &str| -> Decimal {
        after["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["code"] == code)
            .map(|r| num(&r["debit"]) - num(&r["credit"]))
            .sum()
    };
    assert_eq!((bal("6100"), bal("2500")), (dec("500"), dec("-500")), "{after}");
    let pl = tool_ok(
        &mcp(
            &app,
            &read,
            "get_profit_and_loss",
            json!({ "from": "2026-01-01", "to": "2026-12-31", "dimension": "none" }),
        )
        .await,
    );
    assert!(pl.to_string().contains("6100"), "{pl}");

    let made = tool_ok(
        &mcp(
            &app,
            &write,
            "create_recurring_journal",
            json!({ "memo": "Monthly accrual", "start_date": "2026-07-31", "reverse": "true",
                    "lines": [{ "account": "6100", "debit": "300" }, { "account": "2500", "credit": "300" }] }),
        )
        .await,
    );
    assert_eq!(made["created"]["next_run"], "2026-07-31", "{made}");
    let listed = ceo.ok("GET", &format!("{base}/ledger/recurring-journals"), None).await;
    let j = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == made["created"]["id"])
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(
        (j["reverse"].as_bool(), j["total"].as_str(), j["frequency"].as_str()),
        (Some(true), Some("300"), Some("monthly"))
    );
    let v = mcp(
        &app,
        &write,
        "create_recurring_journal",
        json!({ "memo": "VAT", "start_date": "2026-07-31",
        "lines": [{ "account": "6100", "debit": "300" }, { "account": "1300", "credit": "300" }] }),
    )
    .await;
    assert_eq!(v["result"]["isError"], true, "{v}");
    assert_eq!(tool_ok(&mcp(&app, &read, "list_fixed_assets", json!({})).await), json!({ "assets": [] }));
}

/// A capitalised purchase and its register entry agree: once the register gives it a residual value, the purchase cannot
/// be cut below it (an asset worth more at the end than it cost would depreciate below zero); within it, it can.
#[tokio::test]
async fn forecast_cash_accounts() {
    let Some((_, mut b, base)) = falcon("deposits").await else { return };
    let date = fiscenvo::invoices::today().to_string();
    let l = format!("{base}/ledger");
    b.ok("POST", &format!("{l}/accounts"), Some(json!({"code":"1171","name":"Staff housing deposits","type":"asset"})))
        .await;
    b.ok("POST",&format!("{l}/journals"),Some(json!({"date":date,"memo":"Capital","lines":[{"account":"1010","debit":"30000"},{"account":"3000","credit":"30000"}]}))).await;
    b.ok("POST",&format!("{l}/journals"),Some(json!({"date":date,"memo":"Housing","lines":[{"account":"1171","debit":"25000"},{"account":"1010","credit":"25000"}]}))).await;
    let f = b.ok("GET", &format!("{l}/reports/cash-forecast"), None).await;
    let cf = b.ok("GET", &format!("{l}/reports/statement?kind=cash_flow&from={date}&to={date}"), None).await;
    let closing = cf["rows"].as_array().unwrap().iter().find(|r| r["key"] == "closing_cash").unwrap();
    assert_eq!(num(&closing["amounts"][0]), dec("5000"));
    assert_eq!(num(&f["opening"]), dec("5000"));
}

/// Moving on 30 June with 2,500 of VAT owed: the opening journal carries it on 2100, once. The return names it apart from
/// its own VAT, and paying the FTA clears the account.
#[tokio::test]
async fn an_opening_journal_brings_over_the_vat_owed() {
    let Some((_, mut b, base)) = falcon("vat-opening").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-04-01", "ct_year_end_month": 12 });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    let journals = format!("{base}/ledger/journals");
    let opening = |date: &str| {
        json!({ "date": date, "memo": "Opening balances", "lines": [
            { "account": "2100", "credit": "2500" }, { "account": "3000", "credit": "8550" },
            { "account": "1100", "debit": "1050" }, { "account": "1010", "debit": "10000" }] })
    };
    let refused = async |b: &mut Browser, date: &str| {
        let (status, err) = b.call("POST", &journals, Some(opening(date))).await;
        let why = err["fields"]["lines.0.account"].as_str();
        assert_eq!((status, why), (StatusCode::UNPROCESSABLE_ENTITY, Some("vat_account")), "{date}: {err}");
    };
    let first = b.ok("POST", &journals, Some(opening("2026-06-30"))).await["id"].as_str().unwrap().to_string();
    refused(&mut b, "2026-06-30").await;
    let items = json!({ "cutover": "2026-06-30", "kind": "invoices", "vat": "none",
                        "rows": [{ "number": "OLD-7", "date": "2026-06-10", "contact": "Oasis", "open": "1050" }] });
    let brought = b.ok("POST", &format!("{base}/opening-items/import"), Some(items)).await;
    assert_eq!(brought["checks"]["matches"], true, "{brought}");
    let main = b.ok("POST", &format!("{base}/bank/accounts"), Some(json!({ "name": "Main" }))).await;
    let paid = json!({ "date": "2026-07-28", "amount": "-2500", "description": "FTA", "account": "2100" });
    b.ok("POST", &format!("{base}/bank/accounts/{}/entries", main["id"].as_str().unwrap()), Some(paid)).await;
    // Reversed, it can be entered again on the cut-over; on a day after the company's own entries it cannot.
    let reverse = format!("{journals}/{first}/reverse");
    b.ok("POST", &reverse, Some(json!({ "date": "2026-06-30" }))).await;
    refused(&mut b, "2026-07-31").await;
    b.ok("POST", &journals, Some(opening("2026-06-30"))).await;
    let tb = b.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of=2026-07-31"), None).await;
    let vat = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "2100");
    assert!(vat.is_none_or(|r| num(&r["debit"]) == num(&r["credit"])), "{tb}");
    let q2 = b.ok("GET", &format!("{base}/filings/vat/2026-04-01"), None).await;
    let (a, output) = (&q2["vat_accounts"], &q2["vat_accounts"]["output"]);
    assert_eq!(
        (&output["opening"], &output["books"], &output["unexplained"], &a["ok"]),
        (&json!("2500.00"), &json!("0.00"), &json!("0.00"), &json!(true)),
        "{a}"
    );
}

#[tokio::test]
async fn a_purchased_asset_keeps_its_residual_within_its_cost() {
    let Some((_app, mut ceo, base)) = falcon("residual").await else { return };
    let laptop = json!({ "date": "2026-07-01", "supplier_name": "Supplier", "supplier_country": "AE", "description": "Laptop",
                         "category": "office", "currency": "AED", "net_amount": "7200", "vat_amount": "0", "treatment": "zero",
                         "recoverable_percent": "100", "capitalize": true, "useful_life_months": 36 });
    let laptop = ceo.ok("POST", &format!("{base}/expenses"), Some(laptop)).await;
    let id = laptop["id"].as_str().unwrap();
    ceo.ok("PUT", &format!("{base}/ledger/fixed-assets/{id}"), Some(json!({ "residual": "3000", "name": "Laptop" })))
        .await;
    let url = format!("{base}/expenses/{id}");
    let mut edit = ceo.ok("GET", &url, None).await;
    edit["net_amount"] = json!("2999.99");
    let (status, err) = ceo.call("PUT", &url, Some(edit.clone())).await;
    assert_eq!(
        (status, err["fields"]["capitalize"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("out_of_range")),
        "{err}"
    );
    edit["net_amount"] = json!("3600");
    ceo.ok("PUT", &url, Some(edit)).await;
    let register = ceo.ok("GET", &format!("{base}/ledger/fixed-assets"), None).await;
    let row =
        register.as_array().unwrap().iter().find(|a| a["source"] == "expense").unwrap_or_else(|| panic!("{register}"));
    // (3,600 - 3,000) over 36 months.
    assert_eq!((num(&row["cost"]), num(&row["monthly_depreciation"])), (dec("3600"), dec("16.67")), "{row}");
}

/// The register's cost still held is what the cost account holds: nothing of an asset disposed of, the rest of one
/// retired in part (IAS 16.67). 100,000 scrapped and 100,000 less 25,000 retired leave 75,000.
#[tokio::test]
async fn the_register_holds_the_cost_the_books_hold() {
    let Some((_app, mut ceo, base)) = falcon("cost-held").await else { return };
    let url = format!("{base}/ledger/fixed-assets");
    let van = |name: &str, more: Value| {
        let mut v = json!({ "name": name, "acquired": "2025-01-10", "cost": "100000", "residual": "0", "useful_life_months": 60 });
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        v
    };
    ceo.ok("POST", &url, Some(van("Scrapped", json!({ "disposed": "2025-11-30", "proceeds": "0" })))).await;
    let part = json!({ "partial_disposals": [{ "date": "2025-12-01", "amount": "25000" }] });
    ceo.ok("POST", &url, Some(van("Kept", part))).await;
    let register = ceo.ok("GET", &url, None).await;
    let row = |name: &str| register.as_array().unwrap().iter().find(|a| a["name"] == name).unwrap().clone();
    assert_eq!((num(&row("Scrapped")["cost"]), num(&row("Scrapped")["cost_held"])), (dec("100000"), dec("0")));
    assert_eq!((num(&row("Kept")["cost"]), num(&row("Kept")["cost_held"])), (dec("100000"), dec("75000")));
    let today = fiscenvo::invoices::today();
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={today}"), None).await;
    let cost = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "1500").unwrap_or_else(|| panic!("{tb}"));
    assert_eq!(num(&cost["debit"]), dec("75000"), "{cost}");
    // One bought tomorrow is in the register, not in today's books; on the day it is bought, it is.
    for (name, day, held) in [("Tomorrow", today + Duration::days(1), "0"), ("Today", today, "100000")] {
        let new = van(name, json!({ "acquired": day.to_string() }));
        ceo.ok("POST", &url, Some(new)).await;
        let register = ceo.ok("GET", &url, None).await;
        let row = register.as_array().unwrap().iter().find(|a| a["name"] == name).unwrap();
        assert_eq!(num(&row["cost"]), dec("100000"));
        assert_eq!(num(&row["cost_held"]), dec(held), "{name}");
        assert!(name == "Today" || num(&row["net_book_value"]).is_zero());
    }
    let tb = ceo.ok("GET", &format!("{base}/ledger/reports/trial-balance?as_of={today}"), None).await;
    let cost = tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == "1500").unwrap();
    assert_eq!(num(&cost["debit"]), dec("175000"), "{cost}");
}

/// A company outside VAT sells a van in category O (Decree-Law 8/2017 Arts. 2, 65(1)): bought for AED 120,000 on 1 January
/// 2026 for five years and sold for 50,000 on 30 June, after 12,000 of depreciation, it loses 58,000. Category S is
/// refused, and a registered company cannot leave the van out of scope.
#[tokio::test]
async fn a_company_outside_vat_sells_a_fixed_asset_out_of_scope() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db, test_config(url)));
    let run = fiscenvo::crypto::hex(&fiscenvo::crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("unregistered-{run}@falcon.ae"), "correct horse battery staple").await;
    let address = json!({ "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    for registered in [false, true] {
        let profile = json!({
            "legal_name": "Falcon Trading LLC", "legal_form": "llc", "legal_id_type": "TL", "legal_id": "1",
            "legal_id_authority": "DET", "vat_registered": registered, "trn": registered.then_some("100123456700003"),
            "address": address, "bank": { "iban": "AE070331234567890123456" }
        });
        let company = ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await;
        let base = format!("/api/companies/{}", company["company"]["id"].as_str().unwrap());
        let assets = format!("{base}/ledger/fixed-assets");
        let van = json!({ "name": "Van", "acquired": "2026-01-01", "cost": "120000", "residual": "0", "useful_life_months": 60 });
        let van = ceo.ok("POST", &assets, Some(van)).await["id"].clone();
        let buyer = json!({ "kind": "individual", "name": "Omar", "address": address });
        let buyer = ceo.ok("POST", &format!("{base}/customers"), Some(buyer)).await["id"].clone();
        for category in ["S", "O"] {
            let draft = json!({ "kind": "invoice", "customer_id": buyer, "issue_date": "2026-06-30", "currency": "AED",
                "payment_means": "10", "transaction_flags": "00000000",
                "lines": [{ "description": "Van", "item_type": "G", "hs_code": "870421", "quantity": "1", "unit_code": "H87",
                            "unit_price": "50000", "tax_category": category, "asset_id": van }] });
            let draft = ceo.ok("POST", &format!("{base}/invoices"), Some(draft)).await;
            let issue = format!("{base}/invoices/{}/issue", draft["id"].as_str().unwrap());
            if registered == (category == "S") {
                if !registered {
                    ceo.ok("POST", &issue, None).await;
                }
                continue;
            }
            let (status, err) = ceo.call("POST", &issue, None).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{category}: {err}");
            let why = if registered { "invalid" } else { "requires_vat_registration" };
            assert_eq!(err["fields"]["lines.0.tax_category"], why);
        }
        if !registered {
            let register = ceo.ok("GET", &assets, None).await;
            assert_eq!(
                (register[0]["disposed"].as_str(), num(&register[0]["proceeds"])),
                (Some("2026-06-30"), dec("50000"))
            );
            let report = format!("{base}/ledger/reports/profit-and-loss?from=2026-01-01&to=2026-12-31");
            let pl = ceo.ok("GET", &report, None).await;
            assert_eq!((amount(&pl["lines"], "7200"), num(&pl["profit_before_tax"])), (dec("12000"), dec("-70000")));
        }
    }
}

/// A first financial year of 16 months, 1 September 2024 to 31 December 2025, as entered for Corporate Tax: the 100,000
/// earned in 2024 are this year's at its end, as the profit and loss has them; the close looks at all of it and asks for
/// 5% of it as statutory reserve. The year after begins on 1 January.
#[tokio::test]
async fn a_first_year_of_sixteen_months_is_one_year() {
    let Some((_, mut b, base)) = falcon("long-year").await else { return };
    let calendar = json!({ "vat_period_months": 3, "vat_first_period_start": "2024-10-01", "ct_year_end_month": 12,
        "ct_first_period_start": "2024-09-01", "ct_first_period_end": "2025-12-31" });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar)).await;
    journal(&mut b, &base, "2024-11-10", "1010", "7900", "100000").await;
    journal(&mut b, &base, "2026-02-10", "1010", "7900", "30000").await;
    let sheet = async |b: &mut Browser, on: &str| {
        let s = b.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of={on}"), None).await;
        assert_balanced(&s);
        [&s["prior_years_earnings"], &s["current_year_earnings"]].map(num)
    };
    assert_eq!(sheet(&mut b, "2025-12-31").await, [dec("0"), dec("100000")]);
    assert_eq!(sheet(&mut b, "2026-03-31").await, [dec("100000"), dec("30000")]);
    let year = b.ok("GET", &format!("{base}/ledger/reports/profit-and-loss?to=2025-12-31"), None).await;
    assert_eq!((year["from"].as_str(), num(&year["net_profit"])), (Some("2024-09-01"), dec("100000")), "{year}");
    let close = b.ok("GET", &format!("{base}/close/2025-12-31"), None).await;
    assert_eq!(close["period_start"], "2024-09-01");
    let reserve = close["checks"].as_array().unwrap().iter().find(|c| c["key"] == "statutory_reserve").unwrap();
    assert_eq!(num(&reserve["amount"]), dec("5000"), "{reserve}");
}

/// 100,000 earned in 2024 and 100,000 in 2025 (30,000 by June), the books closed to 31 December 2025. The year end then
/// moves to June: the closed sheets keep the years they were closed with, until the books are opened again.
#[tokio::test]
async fn a_new_year_end_leaves_the_closed_years_alone() {
    let Some((_, mut b, base)) = falcon("year-end").await else { return };
    let calendar = |month: u32| json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": month });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(12))).await;
    for (date, amount) in
        [("2024-05-10", "60000"), ("2024-11-10", "40000"), ("2025-02-10", "30000"), ("2025-08-10", "70000")]
    {
        journal(&mut b, &base, date, "1010", "7900", amount).await;
    }
    let sheet = async |b: &mut Browser, on: &str| {
        let s = b.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of={on}"), None).await;
        [&s["prior_years_earnings"], &s["current_year_earnings"]].map(num)
    };
    let settings = format!("{base}/ledger/settings");
    b.ok("PUT", &settings, Some(json!({ "books_closed_until": "2025-12-31" }))).await;
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(6))).await;
    assert_eq!(sheet(&mut b, "2024-12-31").await, [dec("0"), dec("100000")]);
    assert_eq!(sheet(&mut b, "2025-12-31").await, [dec("100000"), dec("100000")]);
    b.ok("PUT", &settings, Some(json!({ "books_closed_until": "2024-12-31", "reason": "Year end corrected" }))).await;
    assert_eq!(sheet(&mut b, "2024-12-31").await, [dec("0"), dec("100000")]);
    // From July 2025 on: 70,000 of the year, 130,000 before it.
    assert_eq!(sheet(&mut b, "2025-12-31").await, [dec("130000"), dec("70000")]);
}

/// 30,000 earned in February 2026 and 70,000 in August, the books closed to June 2026. The year end then moves from
/// December to June: the half year closed is a year of its own, beside the whole of 2025, and the next one has the 70,000.
#[tokio::test]
async fn a_year_end_moved_after_a_midyear_close_cuts_the_year_there() {
    let Some((_, mut b, base)) = falcon("midyear-close").await else { return };
    let calendar = |month: u32| json!({ "vat_period_months": 3, "vat_first_period_start": "2026-10-01", "ct_year_end_month": month });
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(12))).await;
    for (date, amount) in [("2025-08-10", "50000"), ("2026-02-10", "30000"), ("2026-08-10", "70000")] {
        journal(&mut b, &base, date, "1010", "7900", amount).await;
    }
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(json!({ "books_closed_until": "2026-06-30" }))).await;
    b.ok("PUT", &format!("{base}/tax-settings"), Some(calendar(6))).await;
    let columns = async |b: &mut Browser, query: &str| -> Vec<(String, String, Decimal)> {
        let path = format!("{base}/ledger/reports/statement?kind=profit_and_loss&{query}");
        let s = b.ok("GET", &path, None).await;
        let rows = s["rows"].as_array().unwrap();
        let profit = rows.iter().rev().find(|r| r["amounts"].as_array().is_some_and(|a| !a.is_empty())).unwrap();
        let text = |v: &Value| v.as_str().unwrap().to_string();
        let one = |(k, c): (usize, &Value)| (text(&c["from"]), text(&c["to"]), num(&profit["amounts"][k]));
        s["columns"].as_array().unwrap().iter().take(2).enumerate().map(one).collect()
    };
    let column = |from: &str, to: &str, amount: &str| (from.to_string(), to.to_string(), dec(amount));
    assert_eq!(
        columns(&mut b, "from=2026-01-01&to=2026-12-31&columns=year").await,
        [column("2026-01-01", "2026-06-30", "30000"), column("2026-07-01", "2026-12-31", "70000")]
    );
    assert_eq!(
        columns(&mut b, "from=2026-01-01&to=2026-06-30&compare=previous_period").await,
        [column("2026-01-01", "2026-06-30", "30000"), column("2025-01-01", "2025-12-31", "50000")]
    );
}

/// The same closed year when the year end of June comes with an earlier version's backup, into a company without tax
/// settings: 30,000 of February and 70,000 of August 2025 stay one year; the open days take the new one.
#[tokio::test]
async fn an_imported_year_end_leaves_the_closed_years_alone() {
    let Some((_, mut b, base)) = falcon("year-end-import").await else { return };
    for (date, amount) in [("2025-02-10", "30000"), ("2025-08-10", "70000")] {
        journal(&mut b, &base, date, "1010", "7900", amount).await;
    }
    let closed = json!({ "books_closed_until": "2025-12-31" });
    b.ok("PUT", &format!("{base}/ledger/settings"), Some(closed)).await;
    let tax = json!({ "vat_period_months": 3, "vat_first_period_start": "2026-01-01", "ct_year_end_month": 6 });
    let backup = json!({ "format": "fiscenvo/backup", "version": 1, "company": { "tax_settings": tax } });
    b.ok("POST", &format!("{base}/import/backup"), Some(json!({ "backup": backup }))).await;
    assert_eq!(b.ok("GET", &format!("{base}/tax-settings"), None).await["ct_year_end_month"], 6);
    for (on, prior, current) in [("2025-12-31", "0", "100000"), ("2026-03-31", "30000", "70000")] {
        let s = b.ok("GET", &format!("{base}/ledger/reports/balance-sheet?as_of={on}"), None).await;
        let got = [&s["prior_years_earnings"], &s["current_year_earnings"]].map(num);
        assert_eq!(got, [dec(prior), dec(current)], "{on}");
    }
}

/// A journal of `amount` dated `date`: `debit` against `credit`.
async fn journal(b: &mut Browser, base: &str, date: &str, debit: &str, credit: &str, amount: &str) {
    let lines = json!([{ "account": debit, "debit": amount }, { "account": credit, "credit": amount }]);
    b.ok("POST", &format!("{base}/ledger/journals"), Some(json!({ "date": date, "memo": "Entry", "lines": lines })))
        .await;
}
