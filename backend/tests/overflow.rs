//! Amounts a decimal holds on its own but not once added or multiplied (two of `HALF`, `MAX` times a price) are
//! refused with `422` on every route that once worked out a total before checking each amount's limit: the
//! handler panicked and the request got a bare `500` (a read lost its connection). The numbers sweep in
//! `security_sweep.rs` tries the same on every create body; this lists the routes it cannot reach on its own.
//! `DATABASE_URL_TEST=postgres://… cargo test --test it overflow::` (skipped when unset).
mod common;

use axum::http::StatusCode;
use common::{Browser, test_config};
use fiscenvo::{AppState, app, crypto};
use serde_json::{Value, json};

const MAX: &str = "79228162514264337593543950335";
const HALF: &str = "50000000000000000000000000000";

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap_or_else(|| panic!("no id: {v}")).to_string()
}

#[tokio::test]
async fn amounts_beyond_their_limits_are_refused_before_any_total() {
    let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
        eprintln!("DATABASE_URL_TEST not set, skipping");
        return;
    };
    fiscenvo::db::migrate(&url).await.unwrap();
    let db = fiscenvo::db::connect(&url).await.unwrap();
    let app = app(AppState::new(db.clone(), test_config(url)));
    let run = crypto::hex(&crypto::random_bytes::<4>());
    let mut ceo = Browser::new(&app);
    ceo.register("Aisha", &format!("ovf-{run}@falcon.ae"), "correct horse battery staple").await;
    let profile = json!({ "legal_name": "Falcon Overflow LLC", "legal_form": "llc", "legal_id_type": "TL",
        "legal_id": "1", "legal_id_authority": "DET", "vat_registered": true, "trn": "100123456700003",
        "address": { "street": "SZR", "city": "Dubai", "emirate": "DXB", "country": "AE" } });
    let cid = id(&ceo.ok("POST", "/api/companies", Some(json!({ "profile": profile }))).await["company"]);
    let base = format!("/api/companies/{cid}");
    let url = |tail: &str| format!("{base}/{tail}");

    // --- What the routes act on -----------------------------------------------------------------------------
    let customer = json!({ "kind": "business", "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003",
        "address": { "street": "Khalifa St", "city": "Abu Dhabi", "emirate": "AUH", "country": "AE" } });
    let cust = id(&ceo.ok("POST", &url("customers"), Some(customer)).await);
    let item = |name: &str, extra: Value| {
        let mut x = json!({ "name": name, "item_type": "G", "unit_code": "H87", "price": "25", "currency": "AED",
                            "tax_category": "S", "hs_code": "480256", "track_stock": true });
        x.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        x
    };
    let paper = id(&ceo.ok("POST", &url("items"), Some(item("Paper", json!({})))).await);
    let opening = json!({ "kind": "opening", "date": "2026-10-01", "quantity": "100", "unit_cost": "2" });
    ceo.ok("POST", &url(&format!("items/{paper}/movements")), Some(opening)).await;
    let components = json!({ "components": [{ "item_id": paper, "quantity": "2" }] });
    let pack = id(&ceo.ok("POST", &url("items"), Some(item("Pack", components))).await);
    let main = ceo.ok("GET", &url("stock/locations"), None).await["default_location_id"].as_str().unwrap().to_string();
    let shop = id(&ceo.ok("POST", &url("stock/locations"), Some(json!({ "name": "Shop", "code": "DXB" }))).await);
    let line = json!({ "description": "Paper", "item_type": "G", "hs_code": "480256", "quantity": "10",
                       "unit_code": "H87", "unit_price": "25", "tax_category": "S", "item_id": paper });
    let order = json!({ "customer_id": cust, "issue_date": "2026-12-01", "currency": "AED", "payment_means": "30",
                        "transaction_flags": "00000000", "lines": [line] });
    let so = id(&ceo.ok("POST", &url("sales-orders"), Some(order)).await);
    ceo.ok("POST", &url(&format!("sales-orders/{so}/status")), Some(json!({ "status": "confirmed" }))).await;
    let po = json!({ "supplier": { "name": "Gulf Paper", "trn": "100222333444003" }, "issue_date": "2026-11-01",
        "currency": "AED", "lines": [{ "description": "Paper", "quantity": "10", "unit_code": "C62", "unit_price": "1",
                                       "tax_category": "S" }] });
    let po = id(&ceo.ok("POST", &url("purchase-orders"), Some(po)).await);
    ceo.ok("POST", &url(&format!("purchase-orders/{po}/mark-sent")), None).await;
    ceo.ok(
        "POST",
        &url(&format!("purchase-orders/{po}/receive")),
        Some(json!({ "lines": [{ "line": 0, "quantity": "1" }] })),
    )
    .await;
    let bill = json!({ "date": "2026-12-01", "supplier_name": "Gulf Builders", "description": "Works",
        "category": "office", "currency": "AED", "net_amount": "1000", "vat_amount": "50", "treatment": "standard",
        "due_date": "2026-12-31" });
    let bill = id(&ceo.ok("POST", &url("expenses"), Some(bill)).await);
    let account = id(&ceo.ok("POST", &url("bank/accounts"), Some(json!({ "name": "Main" }))).await);
    let entries = url(&format!("bank/accounts/{account}/entries"));
    let fee = json!({ "date": "2026-12-01", "amount": "-100", "description": "Fee" });
    let tx = id(&ceo.ok("POST", &entries, Some(fee)).await);
    ceo.ok("POST", &url("pos/sessions"), Some(json!({ "float": "0" }))).await;
    let sale =
        json!({ "lines": [{ "item_id": paper, "quantity": "1" }], "payments": [{ "method": "cash", "amount": "50" }] });
    let sale = id(&ceo.ok("POST", &url("pos/sales"), Some(sale)).await["document"]);
    let employee = json!({ "name": "Ravi Kumar", "person_id": "12345678", "nationality": "IN",
        "designation": "Engineer", "joining_date": "2023-01-01", "routing_code": "803320101",
        "iban": "AE070331234567890123456", "basic": "6000", "housing": "2000", "transport": "500",
        "other_allowances": "0" });
    let ravi = id(&ceo.ok("POST", &url("employees"), Some(employee)).await);
    let pay_run = id(&ceo.ok("POST", &url("payroll/runs"), Some(json!({ "month": "2026-11" }))).await);

    // --- The overflowing requests ---------------------------------------------------------------------------
    let lots = json!([{ "lot": "A", "quantity": HALF }, { "lot": "B", "quantity": HALF }]);
    let half_lines = |key: &str, extra: Value| {
        let mut l = json!({ key: HALF });
        l.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!([l, l])
    };
    let purchase = |currency: &str, rate: Option<&str>, net: &str| {
        let l = json!({ "description": "Stock", "category": "office", "net_amount": net, "vat_amount": "0",
                        "treatment": "standard" });
        json!({ "date": "2027-01-05", "supplier_name": "Gulf Supplies", "description": "Stock", "currency": currency,
                "exchange_rate": rate, "lines": [l, l] })
    };
    let sold = json!({ "description": "Paper", "item_type": "G", "hs_code": "480256", "quantity": "1",
                       "unit_code": "H87", "unit_price": "25", "tax_category": "S" });
    let invoice = |extra: Value| {
        let mut x = json!({ "kind": "invoice", "customer_id": cust, "issue_date": "2026-12-01", "currency": "AED",
                            "payment_means": "30", "transaction_flags": "00000000", "lines": [sold] });
        x.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        x
    };
    let mut with_lots = sold.clone();
    with_lots["lots"] = lots.clone();
    let schedule = json!([{ "date": "2027-06-01", "percent": HALF }, { "date": "2027-12-01", "percent": HALF }]);
    let loan = |schedule: Value| {
        json!({ "kind": "loan", "name": "Term", "bank": "ADCB", "amount": "1000", "start": "2026-01-01",
                "expiry": "2027-01-01", "loan": { "rate": "5", "method": "custom", "schedule": schedule } })
    };
    let split = |key: &str| half_lines(key, json!({ "account": "6100" }));
    let rule = json!({ "contains": "DEWA", "direction": "out", "splits": split("percent") });
    let payroll = |line: Value| {
        let mut l = json!({ "employee_id": ravi });
        l.as_object_mut().unwrap().extend(line.as_object().unwrap().clone());
        json!({ "lines": [l] })
    };
    let deduction = json!({ "kind": "other", "amount": MAX, "note": "Damage" });
    let holder = |name: &str| json!({ "name": name, "kind": "natural", "percent": MAX });
    let holders = json!({ "effective_on": "2026-01-01", "people": [holder("A"), holder("B")] });
    let cases: Vec<(&str, &str, String, Value)> = vec![
        ("purchase lines after the cash rule", "POST", url("expenses"), purchase("AED", None, HALF)),
        ("purchase rate after the cash rule", "POST", url("expenses"), purchase("USD", Some(MAX), "100")),
        ("bill retention percent", "POST", url(&format!("expenses/{bill}/retention")), json!({ "percent": MAX })),
        ("invoice lots", "POST", url("invoices"), invoice(json!({ "lines": [with_lots] }))),
        (
            "invoice retention schedule",
            "POST",
            url("invoices"),
            invoice(json!({ "retention": { "percent": "10", "vat": "upfront", "schedule": schedule } })),
        ),
        (
            "bank line split",
            "POST",
            url(&format!("bank/transactions/{tx}/categorise")),
            json!({ "lines": split("amount") }),
        ),
        (
            "manual bank entry split",
            "POST",
            entries.clone(),
            json!({ "date": "2026-12-01", "amount": "-100", "description": "Split", "lines": split("amount") }),
        ),
        ("bank rule", "POST", url("bank/rules"), rule.clone()),
        ("bank rule test", "POST", url("bank/rules/test"), rule),
        (
            "stock movement lots",
            "POST",
            url(&format!("items/{paper}/movements")),
            json!({ "kind": "receipt", "date": "2026-12-01", "quantity": "1", "unit_cost": "1", "lots": lots }),
        ),
        (
            "stock transfer lots",
            "POST",
            url("stock/transfers"),
            json!({ "from_location_id": main, "to_location_id": shop,
                    "lines": [{ "item_id": paper, "quantity": "1", "lots": lots }] }),
        ),
        (
            "delivery note lots",
            "POST",
            url("delivery-notes"),
            json!({ "customer_id": cust, "lines": [{ "description": "Paper", "quantity": "1", "lots": lots }] }),
        ),
        (
            "order delivery quantities",
            "POST",
            url(&format!("sales-orders/{so}/deliver")),
            json!({ "lines": [{ "line": 0, "quantity": MAX }, { "line": 0, "quantity": MAX }] }),
        ),
        (
            "assembly quantity",
            "POST",
            url("stock/assemblies"),
            json!({ "item_id": pack, "quantity": MAX, "date": "2026-12-01", "location_id": main }),
        ),
        (
            "till sale lots",
            "POST",
            url("pos/sales"),
            json!({ "lines": [{ "item_id": paper, "quantity": "1", "lots": lots }],
                    "payments": [{ "method": "cash", "amount": "50" }] }),
        ),
        (
            "till refund lots",
            "POST",
            url(&format!("pos/sales/{sale}/refund")),
            json!({ "lines": [{ "line": 0, "quantity": "1",
                                "lots": [{ "lot": "A", "quantity": HALF }, { "lot": "A", "quantity": HALF }] }],
                    "method": "cash" }),
        ),
        (
            "order bill",
            "POST",
            url(&format!("purchase-orders/{po}/bill")),
            json!({ "date": "2026-12-02",
                    "lines": [{ "line": 0, "quantity": "100000000000000000000", "unit_price": "1000000000" }] }),
        ),
        (
            "order receipt",
            "POST",
            url(&format!("purchase-orders/{po}/receive")),
            json!({ "lines": [{ "line": 0, "quantity": MAX }] }),
        ),
        (
            "loan schedule principal",
            "POST",
            url("bank/facilities"),
            loan(json!([{ "date": "2026-06-01", "principal": MAX, "interest": "0" },
                        { "date": "2026-12-01", "principal": "1", "interest": "0" }])),
        ),
        (
            "loan schedule interest",
            "POST",
            url("bank/facilities"),
            loan(json!([{ "date": "2026-01-31", "principal": "1000", "interest": MAX }])),
        ),
        ("pay run variable pay", "PUT", url(&format!("payroll/runs/{pay_run}")), payroll(json!({ "variable": MAX }))),
        (
            "pay run leave encashed",
            "PUT",
            url(&format!("payroll/runs/{pay_run}")),
            payroll(json!({ "leave_encashment_days": "10000000000000000000000000" })),
        ),
        (
            "pay run deductions",
            "PUT",
            url(&format!("payroll/runs/{pay_run}")),
            payroll(json!({ "deduction_items": [deduction, deduction] })),
        ),
        ("shareholders", "PUT", url("registers/shareholders"), holders),
    ];
    let mut failed = Vec::new();
    for (name, method, path, body) in cases {
        let (status, res) = ceo.call(method, &path, Some(body)).await;
        if status != StatusCode::UNPROCESSABLE_ENTITY {
            failed.push(format!("{name}: {status} {res}"));
        }
    }
    assert!(failed.is_empty(), "not refused with 422:\n{}", failed.join("\n"));
    // Nothing of a refused request stays: the manual entry is not kept, nor a loan every report would read.
    let lines: i64 = sqlx::query_scalar("SELECT count(*) FROM bank_transactions WHERE account_id = $1::uuid")
        .bind(&account)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(lines, 1, "only the fee line");
    assert_eq!(ceo.ok("GET", &url("bank/facilities"), None).await, json!([]));
    let tb = ceo.call("GET", &url("ledger/reports/trial-balance?as_of=2026-12-31"), None).await;
    assert_eq!(tb.0, StatusCode::OK, "{}", tb.1);
}
