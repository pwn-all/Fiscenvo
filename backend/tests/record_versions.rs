//! Two people on one record (docs/API.md "Concurrent edits"): both open its form, both save. The second save, from the
//! version of before the first, is refused and what the first one changed stays. One table over every record with a form.
//! `DATABASE_URL_TEST=postgres://… cargo test --test it -- record_versions::` (skipped when unset).

mod common;
#[path = "scenarios/support.rs"]
mod support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::{Co, User, dec, id, profile, today};

const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

fn day(n: i64) -> String {
    (today() + time::Duration::days(n)).to_string()
}

/// One kind of record, as the two people see it.
struct Row {
    path: String,
    /// What makes it, and what its form then sends (`form`, when that is not the same).
    make: Value,
    form: Option<Value>,
    /// What the first person changes, and where it is read again (`kept`: pointer and value).
    first: Value,
    kept: (&'static str, Value),
    /// What the second person changes, seeing the record as it was.
    second: Value,
    code: &'static str,
}

fn row(path: impl Into<String>, make: Value, first: Value, kept: (&'static str, Value), second: Value) -> Row {
    Row { path: path.into(), make, form: None, first, kept, second, code: "record_changed" }
}

impl Row {
    fn form(self, form: Value) -> Row {
        Row { form: Some(form), ..self }
    }
    /// The kinds whose refusal has a name of its own.
    fn code(self, code: &'static str) -> Row {
        Row { code, ..self }
    }
}

/// `base` with the fields of `changes` in place of its own.
fn with(base: &Value, changes: &Value) -> Value {
    let mut out = base.clone();
    for (k, v) in changes.as_object().unwrap() {
        out[k] = v.clone();
    }
    out
}

/// Record `rid`, wherever the answer to a read has it: itself, one field of it, or a list.
fn find(v: &Value, rid: &str) -> Option<Value> {
    match v {
        Value::Object(o) if o.get("id").is_some_and(|i| i == rid) => Some(v.clone()),
        Value::Object(o) => o.values().find_map(|x| find(x, rid)),
        Value::Array(a) => a.iter().find_map(|x| find(x, rid)),
        _ => None,
    }
}

/// The record as its page shows it: read by itself, else from its list.
async fn read(u: &mut User, base: &str, path: &str, rid: &str) -> Value {
    let (status, one) = u.call("GET", &format!("{base}/{path}/{rid}"), None).await;
    if status.is_success()
        && let Some(found) = find(&one, rid)
    {
        return found;
    }
    let list = u.get(&format!("{base}/{path}")).await;
    find(&list, rid).unwrap_or_else(|| panic!("{path}: {rid} is not in {list}"))
}

/// Amounts as amounts ("1200" is "1200.00"), the rest as it is.
fn same(a: &Value, b: &Value) -> bool {
    let amount = |v: &Value| v.as_str().and_then(|s| s.parse::<rust_decimal::Decimal>().ok());
    a == b || amount(a).is_some_and(|x| amount(b) == Some(x))
}

/// Both open record `rid` (its form is `form`); the first one saves, then the second.
async fn second_is_refused(u: &mut User, base: &str, r: &Row, rid: &str, form: &Value) {
    let (path, url) = (&r.path, format!("{base}/{}/{rid}", r.path));
    let version =
        |v: &Value| v["updated_at"].as_str().unwrap_or_else(|| panic!("{path} shows no version: {v}")).to_string();
    let opened = version(&read(u, base, path, rid).await);
    let first = with(form, &r.first);
    u.put(&url, with(&first, &json!({ "updated_at": opened }))).await;
    let stale = with(&with(form, &r.second), &json!({ "updated_at": opened }));
    let err = u.fails(StatusCode::CONFLICT, "PUT", &url, Some(stale)).await;
    assert_eq!(err["error"], r.code, "{path}: {err}");
    let now = read(u, base, path, rid).await;
    let (pointer, value) = &r.kept;
    let kept = |v: &Value| v.pointer(pointer).is_some_and(|x| same(x, value));
    assert!(kept(&now), "{path}: {pointer} is no longer {value}: {now}");
    // Opened again, the second one's change goes in beside the first one's.
    let both = with(&first, &r.second);
    u.put(&url, with(&both, &json!({ "updated_at": version(&now) }))).await;
    let now = read(u, base, path, rid).await;
    assert!(kept(&now), "{path}: {pointer} is no longer {value}: {now}");
    // An API client that names no version still writes.
    u.put(&url, both).await;
}

#[tokio::test]
async fn the_second_of_two_saves_from_one_version_is_refused() {
    let Some(mut co) = Co::start("Mariam", profile("Two People LLC", "شخصان", "100123456700003")).await else {
        return;
    };
    let base = co.base.clone();
    let me = co.owner.id.clone();
    let u = &mut co.owner;
    let p = |path: &str| format!("{base}/{path}");
    let address = json!({ "street": "Al Wasl Road", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let pdf = format!(
        "data:application/pdf;base64,{}",
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF"
        )
    );

    // What the records name.
    let customer = json!({ "kind": "business", "name": "Right LLC", "legal_name": "Right LLC", "trn": "100765432100003",
                           "address": address });
    let cust = id(&u.post(&p("customers"), customer.clone()).await);
    let lamp = json!({ "name": "Lamp", "sku": "L-1", "item_type": "G", "unit_code": "C62", "hs_code": "940511",
                       "price": "100", "cost": "40", "track_stock": true, "tax_category": "S" });
    let item = id(&u.post(&p("items"), lamp).await);
    let supplier = json!({ "name": "Gulf Paper", "trn": "100222333444003", "address": address });
    let sup = id(&u.post(&p("suppliers"), supplier).await);
    let employee = json!({ "name": "Ravi Khan", "person_id": "12345678", "nationality": "IN", "designation": "Clerk",
                           "joining_date": "2023-01-01", "routing_code": "803320101", "iban": "AE070331234567890123456",
                           "basic": "6000", "housing": "2000", "transport": "500", "other_allowances": "0" });
    let emp = id(&u.post(&p("employees"), employee).await);
    let project = json!({ "name": "Web", "customer_id": cust, "billing": "project_rate", "hourly_rate": "200" });
    let web = id(&u.post(&p("projects"), project).await);
    let shop = id(&u.post(&p("stock/locations"), json!({ "name": "Shop" })).await);
    let main = u.get(&p("stock/locations")).await["default_location_id"].clone();

    let line = |quantity: &str, price: &str| {
        json!([{ "description": "Fit-out", "item_type": "S", "quantity": quantity, "unit_code": "C62",
                 "unit_price": price, "tax_category": "S" }])
    };
    let sale = json!({ "customer_id": cust, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                       "transaction_flags": "00000000", "lines": line("10", "1000") });
    let invoice = with(&sale, &json!({ "kind": "invoice" }));
    let price = ("/lines/0/unit_price", json!("1200"));
    let raised = json!({ "lines": line("10", "1200") });
    let rent = |net: &str, vat: &str| {
        json!({ "supplier_name": "Marina Towers", "description": "Office rent", "category": "rent", "currency": "AED",
                "net_amount": net, "vat_amount": vat, "treatment": "standard" })
    };
    let accrual = |amount: &str| {
        json!({ "memo": "Accrual", "lines": [{ "account": "6100", "debit": amount, "credit": "0" },
                                             { "account": "2500", "debit": "0", "credit": amount }] })
    };
    let purchase = |net: &str, vat: &str| {
        json!({ "date": day(0), "supplier_name": "Paper LLC", "supplier_trn": "100555666700003", "description": "Paper",
                "category": "office", "currency": "AED", "net_amount": net, "vat_amount": vat, "treatment": "standard",
                "payment_method": "bank_transfer" })
    };
    let goods = |quantity: &str| json!([{ "description": "Lamp", "quantity": quantity, "unit_code": "C62", "unit_price": "50", "tax_category": "S" }]);
    let handed = |quantity: &str| json!([{ "description": "Lamp", "quantity": quantity }]);
    let moved = |quantity: &str| json!([{ "item_id": item, "quantity": quantity }]);
    let months = |amount: &str| json!({ "6100": vec![amount; 12] });
    let notes = json!({ "notes": "Call first" });

    let rows = [
        row("sales-orders", sale, raised.clone(), price.clone(), json!({ "purchase_order": "PO-7" })),
        row("quotes", invoice.clone(), raised.clone(), price.clone(), json!({ "note": "Valid 30 days" }))
            .code("quote_changed"),
        row("invoices", invoice.clone(), raised, price, json!({ "note": "Thank you" })).code("invoice_changed"),
        row(
            "recurring",
            json!({ "name": "Retainer", "template": invoice, "frequency": "monthly", "start_date": day(40) }),
            json!({ "template": with(&invoice, &json!({ "lines": line("10", "1200") })) }),
            ("/template/lines/0/unit_price", json!("1200")),
            json!({ "name": "Retainer 2027" }),
        ),
        row(
            "recurring-bills",
            json!({ "name": "Rent", "frequency": "monthly", "start_date": day(40), "bill": rent("5000", "250") }),
            json!({ "bill": rent("6000", "300") }),
            ("/bill/net_amount", json!("6000")),
            json!({ "name": "Rent of the office" }),
        ),
        row(
            "ledger/recurring-journals",
            json!({ "name": "Accrual", "frequency": "monthly", "start_date": day(40), "journal": accrual("100") }),
            json!({ "journal": accrual("300") }),
            ("/journal/lines/0/debit", json!("300")),
            json!({ "name": "Accrual of rent" }),
        ),
        row(
            "purchase-orders",
            json!({ "supplier": { "name": "Lamps LLC", "trn": "100555666700003", "country": "AE" }, "issue_date": day(0),
                    "currency": "AED", "lines": goods("100") }),
            json!({ "lines": goods("10") }),
            ("/lines/0/quantity", json!("10")),
            notes.clone(),
        ),
        row(
            "delivery-notes",
            json!({ "customer_id": cust, "date": day(0), "lines": handed("5") }),
            json!({ "lines": handed("7") }),
            ("/lines/0/quantity", json!("7")),
            notes.clone(),
        ),
        row(
            "price-lists",
            json!({ "name": "Trade", "currency": "AED", "percent": "-10" }),
            json!({ "percent": "-5" }),
            ("/percent", json!("-5")),
            json!({ "valid_to": day(300) }),
        ),
        row(
            "projects",
            json!({ "name": "Shop fit-out", "customer_id": cust, "billing": "project_rate", "hourly_rate": "200" }),
            json!({ "hourly_rate": "300" }),
            ("/hourly_rate", json!("300")),
            json!({ "name": "Shop fit-out, phase 2" }),
        ),
        row(
            "bank/rules",
            json!({ "contains": "DEWA", "direction": "out", "account": "6200", "auto": false }),
            json!({ "account": "6900" }),
            ("/account", json!("6900")),
            json!({ "contains": "DEWA LLC" }),
        ),
        row(
            "bank/accounts",
            json!({ "name": "Current", "iban": "AE950210000000693123456", "opening_balance": "1000" }),
            json!({ "opening_balance": "1500" }),
            ("/opening_balance", json!("1500")),
            json!({ "bank": "First Bank" }),
        ),
        row(
            "bank/facilities",
            json!({ "kind": "guarantee", "direction": "issued", "guarantee_kind": "performance", "name": "Bond",
                    "bank": "First Bank", "counterparty": "Municipality", "amount": "50000", "start": day(0),
                    "expiry": day(365) }),
            json!({ "amount": "60000" }),
            ("/amount", json!("60000")),
            notes.clone(),
        ),
        row(
            "cheques",
            json!({ "direction": "in", "number": "990001", "bank": "First Bank", "party": "Tenant", "amount": "5000",
                    "date": day(0), "cheque_date": day(30), "security": true }),
            json!({ "cheque_date": day(60) }),
            ("/cheque_date", json!(day(60))),
            json!({ "number": "990002" }),
        )
        .form(json!({ "number": "990001", "cheque_date": day(30) })),
        row(
            "ledger/fixed-assets",
            json!({ "name": "Van", "acquired": day(-60), "cost": "50000", "residual": "0", "useful_life_months": 60 }),
            json!({ "useful_life_months": 48 }),
            ("/useful_life_months", json!(48)),
            notes.clone(),
        ),
        row(
            "ledger/forecast-items",
            json!({ "date": day(20), "amount": "-25000", "description": "New van" }),
            json!({ "amount": "-30000" }),
            ("/amount", json!("-30000")),
            json!({ "scenario": "Expansion" }),
        ),
        row(
            "budgets",
            json!({ "name": "Plan", "start": "2026-01-01", "lines": months("100") }),
            json!({ "lines": months("200") }),
            ("/lines/6100/0", json!("200")),
            json!({ "name": "Plan of the board" }),
        ),
        row(
            "contracts",
            json!({ "title": "Supply", "customer_id": cust, "value": "1000", "currency": "AED", "file": pdf,
                    "filename": "supply.pdf" }),
            json!({ "value": "2000" }),
            ("/value", json!("2000")),
            json!({ "title": "Supply of lamps" }),
        )
        .form(json!({ "title": "Supply", "customer_id": cust, "value": "1000", "currency": "AED" })),
        row(
            "crm/deals",
            json!({ "title": "Annual contract", "customer_id": cust, "value": "48000" }),
            json!({ "value": "52000" }),
            ("/value", json!("52000")),
            json!({ "title": "Two-year contract" }),
        )
        .code("deal_changed"),
        row(
            "crm/tasks",
            json!({ "title": "Send the offer", "due_date": day(3) }),
            json!({ "due_date": day(5) }),
            ("/due_date", json!(day(5))),
            json!({ "title": "Send the offer by mail" }),
        ),
        row(
            "custom-reports",
            json!({ "name": "Sales", "source": "invoices", "group_by": "customer",
                    "aggregates": [{ "func": "sum", "field": "net_aed" }] }),
            json!({ "group_by": "month" }),
            ("/group_by", json!("month")),
            json!({ "name": "Sales of the year" }),
        ),
        row(
            "report-packs",
            json!({ "name": "Monthly", "standard": ["vat_summary"], "period": "last_month",
                    "schedule": { "every": "month", "day": 5 }, "members": [me], "formats": ["xlsx"] }),
            json!({ "schedule": { "every": "month", "day": 20 } }),
            ("/schedule/day", json!(20)),
            json!({ "name": "Monthly pack" }),
        ),
        row(
            "automation-rules",
            json!({ "name": "New customers", "object": "customer", "event": "created", "active": true,
                    "actions": [{ "kind": "notify", "members": [me], "text": "New customer {name}" }] }),
            json!({ "active": false }),
            ("/active", json!(false)),
            json!({ "name": "Greet new customers" }),
        ),
        row(
            "stock/locations",
            json!({ "name": "Store" }),
            json!({ "address": "Al Quoz 3" }),
            ("/address", json!("Al Quoz 3")),
            json!({ "code": "AQ" }),
        ),
        row(
            "stock/transfers",
            json!({ "from_location_id": main, "to_location_id": shop, "lines": moved("3") }),
            json!({ "lines": moved("5") }),
            ("/lines/0/quantity", json!("5")),
            notes.clone(),
        ),
        row(
            "payroll/loans",
            json!({ "employee_id": emp, "kind": "advance", "date": day(0), "amount": "1500", "instalment": "500",
                    "start_month": &day(0)[..7] }),
            json!({ "instalment": "300" }),
            ("/instalment", json!("300")),
            json!({ "note": "School fees" }),
        ),
        row(
            "recruitment/jobs",
            json!({ "title": "Sales executive", "status": "open" }),
            json!({ "status": "closed" }),
            ("/status", json!("closed")),
            json!({ "title": "Senior sales executive" }),
        ),
        row(
            "recruitment/applicants",
            json!({ "name": "Hassan", "cv": pdf, "cv_name": "cv.pdf" }),
            json!({ "offer": { "salary": "9000" } }),
            ("/offer/salary", json!("9000")),
            json!({ "phone": "+971501234567" }),
        )
        .form(json!({ "name": "Hassan" })),
        row(
            format!("suppliers/{sup}/checks"),
            json!({ "performed_on": day(-10), "person": "legal", "identity_document": true }),
            json!({ "incorporation": true }),
            ("/incorporation", json!(true)),
            notes.clone(),
        ),
        row(
            "files",
            json!({ "filename": "plan.png", "file": PNG }),
            json!({ "date": day(-1) }),
            ("/date", json!(day(-1))),
            json!({ "description": "The plan" }),
        )
        .form(json!({ "name": "plan.png" })),
        row(
            "files/folders",
            json!({ "name": "Board" }),
            json!({ "members": [me] }),
            ("/members/0", json!(me)),
            json!({ "name": "Board papers" }),
        ),
        row(
            "outreach/campaigns",
            json!({ "name": "Overdue", "tone": "warm" }),
            json!({ "tone": "firm" }),
            ("/tone", json!("firm")),
            json!({ "name": "Overdue invoices" }),
        ),
        row(
            "customers",
            json!({ "kind": "business", "name": "Left LLC", "legal_name": "Left LLC", "address": address }),
            json!({ "email": "accounts@left.ae" }),
            ("/email", json!("accounts@left.ae")),
            notes.clone(),
        )
        .code("customer_changed"),
        row(
            "items",
            json!({ "name": "Design", "item_type": "S", "unit_code": "C62", "price": "25", "tax_category": "S" }),
            json!({ "price": "30" }),
            ("/price", json!("30")),
            json!({ "description": "By the hour" }),
        )
        .code("item_changed"),
        row(
            "suppliers",
            json!({ "name": "Lamps LLC", "address": address }),
            json!({ "email": "pay@lamps.ae" }),
            ("/email", json!("pay@lamps.ae")),
            json!({ "expected_annual_aed": "60000" }),
        )
        .code("supplier_changed"),
        row(
            "expenses",
            purchase("1000", "50"),
            json!({ "net_amount": "2000", "vat_amount": "100" }),
            ("/net_amount", json!("2000")),
            json!({ "description": "Paper and toner" }),
        )
        .code("expense_changed"),
    ];
    for r in &rows {
        let rid = id(&u.post(&p(&r.path), r.make.clone()).await);
        second_is_refused(u, &base, r, &rid, r.form.as_ref().unwrap_or(&r.make)).await;
    }

    // Time is listed with its project.
    let entry = json!({ "project_id": web, "date": day(0), "minutes": 120, "task": "Design" });
    let made = u.post(&p("time-entries"), entry.clone()).await;
    let url = p(&format!("time-entries/{}", id(&made)));
    let from = |changes: Value| with(&with(&entry, &changes), &json!({ "updated_at": made["updated_at"] }));
    u.put(&url, from(json!({ "minutes": 90 }))).await;
    let err = u.fails(StatusCode::CONFLICT, "PUT", &url, Some(from(json!({ "task": "Review" })))).await;
    assert_eq!(err["error"], "time_changed");
    let detail = u.get(&p(&format!("projects/{web}"))).await;
    assert_eq!(find(&detail["entries"], &id(&made)).unwrap()["minutes"], 90);

    // A dimension's form sends its values by the ids they were given.
    let made = u.post(&p("dimensions"), json!({ "name": "Branch", "values": [{ "name": "Dubai" }] })).await;
    let r = row(
        "dimensions",
        json!({}),
        json!({ "archived": true }),
        ("/archived", json!(true)),
        json!({ "name": "Site" }),
    );
    second_is_refused(u, &base, &r, &id(&made), &json!({ "name": "Branch", "values": made["values"] })).await;

    // The asset a purchase became: the register's entry does not exist before the first of the two saves.
    let laptop = with(
        &purchase("4000", "200"),
        &json!({ "capitalize": true, "useful_life_months": 36, "description": "Laptop" }),
    );
    let made = id(&u.post(&p("expenses"), laptop).await);
    let r = row("ledger/fixed-assets", json!({}), json!({ "residual": "500" }), ("/residual", json!("500")), notes);
    let form =
        json!({ "name": "Laptop", "acquired": day(0), "cost": "4000", "residual": "0", "useful_life_months": 36 });
    second_is_refused(u, &base, &r, &made, &form).await;

    // The till's settings are one record of the company; nobody saved them yet.
    let till = |changes: Value| with(&json!({ "prefix": "POS-", "cashier_max_discount": "0" }), &changes);
    let opened = u.get(&p("pos")).await["settings"]["updated_at"].clone();
    assert!(opened.is_string());
    let rates = json!({ "currencies": [{ "code": "USD", "rate": "3.6725", "date": day(0) }], "updated_at": opened });
    let saved = u.put(&p("pos/settings"), till(rates)).await;
    let late = till(json!({ "cashier_refunds": true, "updated_at": opened }));
    let err = u.fails(StatusCode::CONFLICT, "PUT", &p("pos/settings"), Some(late)).await;
    assert_eq!(err["error"], "record_changed");
    let now = u.get(&p("pos")).await["settings"].clone();
    assert_eq!((now["currencies"][0]["code"].as_str(), &now["cashier_refunds"]), (Some("USD"), &json!(false)));
    assert_eq!(now["updated_at"], saved["settings"]["updated_at"]);

    // New terms of a lease from one version: the second one's do not come on top of the first one's.
    u.put(&p("ledger/settings"), json!({ "framework": "ifrs" })).await;
    let terms = |start: &str, months: i32, payment: &str| json!({ "start": start, "term_months": months, "payment": payment, "annual_rate": "5" });
    let office = with(&terms("2026-01-01", 36, "1000"), &json!({ "name": "Office" }));
    let lease = id(&u.post(&p("ledger/leases"), office).await);
    let opened = read(u, &base, "ledger/leases", &lease).await["updated_at"].clone();
    let url = p(&format!("ledger/leases/{lease}/modify"));
    let from = |t: Value| with(&t, &json!({ "updated_at": opened }));
    u.post(&url, from(terms("2027-01-01", 24, "1200"))).await;
    let err = u.fails(StatusCode::CONFLICT, "POST", &url, Some(from(terms("2028-01-01", 12, "1000")))).await;
    assert_eq!(err["error"], "record_changed");
    let changes = read(u, &base, "ledger/leases", &lease).await["modifications"].clone();
    assert_eq!((changes.as_array().unwrap().len(), support::d(&changes[0]["payment"])), (1, dec("1200")));
}

/// Sent at the same moment from one version, one of the two is saved.
#[tokio::test]
async fn two_saves_at_once_from_one_version_keep_one() {
    let Some(mut co) = Co::start("Mariam", profile("At Once LLC", "معا", "100123456700003")).await else {
        return;
    };
    let list = json!({ "name": "Trade", "currency": "AED", "percent": "-10" });
    let made = co.owner.post(&co.p("price-lists"), list.clone()).await;
    let url = co.p(&format!("price-lists/{}", id(&made)));
    let from = |percent: &str| Some(with(&list, &json!({ "percent": percent, "updated_at": made["updated_at"] })));
    let (mut a, mut b) = (co.owner.b.clone(), co.owner.b.clone());
    let ((one, _), (two, _)) = tokio::join!(a.call("PUT", &url, from("-5")), b.call("PUT", &url, from("-7")));
    let mut got = [one, two];
    got.sort();
    assert_eq!(got, [StatusCode::OK, StatusCode::CONFLICT]);
    let kept = if one == StatusCode::OK { "-5" } else { "-7" };
    assert_eq!(support::d(&co.owner.get(&url).await["percent"]), dec(kept));
}

/// Record `rid` as the page showed it, before somebody else changed it with `change` (a save of its form `form`).
async fn changed_since(u: &mut User, base: &str, path: &str, rid: &str, form: &Value, change: &Value) -> Value {
    let opened = read(u, base, path, rid).await["updated_at"].clone();
    assert!(opened.is_string(), "{path} shows no version");
    u.put(&format!("{base}/{path}/{rid}"), with(&with(form, change), &json!({ "updated_at": opened }))).await;
    opened
}

/// A button acts on what its page shows: after somebody else's change it is refused, and nothing is sent, posted, moved
/// or made; with the present version, or none (an API client), it goes ahead.
#[tokio::test]
async fn a_button_of_a_version_changed_since_is_refused() {
    let Some(mut co) = Co::start("Mariam", profile("Buttons LLC", "أزرار", "100123456700003")).await else {
        return;
    };
    let base = co.base.clone();
    let u = &mut co.owner;
    let p = |path: &str| format!("{base}/{path}");
    let address = json!({ "street": "Al Wasl Road", "city": "Dubai", "emirate": "DXB", "country": "AE" });
    let customer = json!({ "kind": "business", "name": "Right LLC", "legal_name": "Right LLC", "trn": "100765432100003",
                           "address": address });
    let cust = id(&u.post(&p("customers"), customer).await);
    let lamp = json!({ "name": "Lamp", "sku": "L-1", "item_type": "G", "unit_code": "C62", "hs_code": "940511",
                       "price": "100", "cost": "40", "track_stock": true, "tax_category": "S" });
    let item = id(&u.post(&p("items"), lamp).await);
    let opening = json!({ "kind": "opening", "date": "2026-11-01", "quantity": "100", "unit_cost": "40" });
    u.post(&p(&format!("items/{item}/movements")), opening).await;
    let shop = id(&u.post(&p("stock/locations"), json!({ "name": "Shop" })).await);
    let main = u.get(&p("stock/locations")).await["default_location_id"].as_str().unwrap().to_string();

    let line = |price: &str| {
        json!([{ "description": "Fit-out", "item_type": "S", "quantity": "1", "unit_code": "C62", "unit_price": price,
                 "tax_category": "S" }])
    };
    let sale = json!({ "customer_id": cust, "issue_date": day(0), "currency": "AED", "payment_means": "30",
                       "transaction_flags": "00000000", "lines": line("1000") });
    let raised = json!({ "lines": line("1200") });
    let quote = with(&sale, &json!({ "kind": "invoice" }));
    let goods = |quantity: &str| json!([{ "description": "Lamp", "quantity": quantity, "unit_code": "C62", "unit_price": "50", "tax_category": "S" }]);
    let order = json!({ "supplier": { "name": "Lamps LLC", "trn": "100555666700003", "country": "AE" },
                        "issue_date": day(0), "currency": "AED", "lines": goods("100") });
    let handed = |quantity: &str| json!([{ "description": "Lamp", "quantity": quantity }]);
    let note = json!({ "customer_id": cust, "date": day(0), "lines": handed("5") });
    let schedule = json!({ "name": "Retainer", "template": quote, "frequency": "monthly", "start_date": day(40),
                           "subscription": { "plan": "Retainer" } });
    let dearer = json!({ "template": with(&quote, &raised) });
    let accrual = json!({ "memo": "Accrual", "lines": [{ "account": "6100", "debit": "100", "credit": "0" },
                                                       { "account": "2500", "debit": "0", "credit": "100" }] });
    let journal = json!({ "name": "Accrual", "frequency": "monthly", "start_date": day(40), "journal": accrual });
    let cheque = json!({ "direction": "in", "number": "990001", "bank": "First Bank", "party": "Tenant", "amount": "5000",
                         "date": day(0), "cheque_date": day(30), "security": true });
    let van =
        json!({ "name": "Van", "acquired": day(-60), "cost": "50000", "residual": "0", "useful_life_months": 60 });
    let campaign = json!({ "name": "Overdue", "tone": "warm" });

    let (accepted, none) = (json!({ "status": "accepted" }), json!({}));
    // The record, what somebody else changes in it, the button, what it sends, and the code of its refusal.
    let buttons = [
        ("quotes", &quote, &raised, "status", accepted, "quote_changed"),
        ("quotes", &quote, &raised, "convert", none.clone(), "quote_changed"),
        ("quotes", &quote, &raised, "convert", json!({ "another": true }), "quote_changed"),
        ("quotes", &quote, &raised, "order", none.clone(), "quote_changed"),
        ("quotes", &quote, &raised, "whatsapp", none.clone(), "record_changed"),
        ("sales-orders", &sale, &raised, "status", json!({ "status": "confirmed" }), "record_changed"),
        ("sales-orders", &sale, &raised, "deposit", json!({ "percent": "30" }), "record_changed"),
        (
            "delivery-notes",
            &note,
            &json!({ "lines": handed("7") }),
            "deliver",
            json!({ "date": day(0) }),
            "record_changed",
        ),
        ("delivery-notes", &note, &json!({ "lines": handed("7") }), "cancel", none.clone(), "record_changed"),
        ("purchase-orders", &order, &json!({ "lines": goods("10") }), "mark-sent", none.clone(), "record_changed"),
        ("purchase-orders", &order, &json!({ "lines": goods("10") }), "cancel", none.clone(), "record_changed"),
        ("recurring", &schedule, &dearer, "pause", json!({ "paused": true }), "record_changed"),
        (
            "recurring",
            &schedule,
            &dearer,
            "change",
            json!({ "lines": line("1500"), "date": day(40) }),
            "record_changed",
        ),
        (
            "ledger/recurring-journals",
            &journal,
            &json!({ "reverse": true }),
            "pause",
            json!({ "paused": true }),
            "record_changed",
        ),
        (
            "cheques",
            &cheque,
            &json!({ "cheque_date": day(60) }),
            "return",
            json!({ "reason": "Left" }),
            "record_changed",
        ),
        ("ledger/fixed-assets", &van, &json!({ "useful_life_months": 48 }), "reverse", none.clone(), "record_changed"),
        (
            "outreach/campaigns",
            &campaign,
            &json!({ "tone": "firm" }),
            "status",
            json!({ "status": "ended" }),
            "record_changed",
        ),
    ];
    for (path, make, change, button, body, code) in buttons {
        let rid = id(&u.post(&p(path), make.clone()).await);
        // A cheque's form is only its number and date.
        let form = if path == "cheques" { json!({ "number": "990001", "cheque_date": day(30) }) } else { make.clone() };
        let opened = changed_since(u, &base, path, &rid, &form, change).await;
        let url = p(&format!("{path}/{rid}/{button}"));
        let before = read(u, &base, path, &rid).await;
        let stale = with(&body, &json!({ "updated_at": opened }));
        let err = u.fails(StatusCode::CONFLICT, "POST", &url, Some(stale)).await;
        assert_eq!(err["error"], code, "{path}/{button}: {err}");
        let now = read(u, &base, path, &rid).await;
        assert_eq!((&now["updated_at"], &now["status"]), (&before["updated_at"], &before["status"]), "{path}/{button}");
        u.post(&url, with(&body, &json!({ "updated_at": now["updated_at"] }))).await;
    }

    // A record somebody changed since is not deleted from the old page either.
    let budget = json!({ "name": "Plan", "start": "2027-01-01", "lines": {} });
    for (path, make, change) in
        [("recurring", &schedule, &dearer), ("budgets", &budget, &json!({ "name": "Revised plan" }))]
    {
        let rid = id(&u.post(&p(path), make.clone()).await);
        let opened = changed_since(u, &base, path, &rid, make, change).await;
        let url = |at: &Value| p(&format!("{path}/{rid}?updated_at={}", at.as_str().unwrap().replace('+', "%2B")));
        let err = u.fails(StatusCode::CONFLICT, "DELETE", &url(&opened), None).await;
        assert_eq!(err["error"], "record_changed", "{path}: {err}");
        let now = read(u, &base, path, &rid).await;
        u.ok("DELETE", &url(&now["updated_at"]), None).await;
    }

    // What needs more of a record before it works is refused first all the same.
    let sent = id(&u.post(&p("purchase-orders"), order.clone()).await);
    let opened = changed_since(u, &base, "purchase-orders", &sent, &order, &json!({ "lines": goods("10") })).await;
    for (button, body) in [
        ("receive", json!({ "receive_all": true })),
        ("bill", json!({})),
        ("close", json!({})),
        ("email", json!({ "to": ["sales@lamps.ae"] })),
    ] {
        let url = p(&format!("purchase-orders/{sent}/{button}"));
        let err =
            u.fails(StatusCode::CONFLICT, "POST", &url, Some(with(&body, &json!({ "updated_at": opened })))).await;
        assert_eq!(err["error"], "record_changed", "{button}");
    }
    let confirmed = id(&u.post(&p("sales-orders"), sale.clone()).await);
    let status = p(&format!("sales-orders/{confirmed}/status"));
    u.post(&status, json!({ "status": "confirmed" })).await;
    let opened = changed_since(u, &base, "sales-orders", &confirmed, &sale, &raised).await;
    for (button, body) in [
        ("invoice", json!({})),
        ("invoice", json!({ "percent": "50" })),
        ("deliver", json!({})),
        ("variation", json!({ "lines": line("100") })),
        ("status", json!({ "status": "cancelled" })),
        ("whatsapp", json!({})),
    ] {
        let url = p(&format!("sales-orders/{confirmed}/{button}"));
        let err =
            u.fails(StatusCode::CONFLICT, "POST", &url, Some(with(&body, &json!({ "updated_at": opened })))).await;
        assert_eq!(err["error"], "record_changed", "{button}");
    }
    let link = format!("sales-orders/{confirmed}/share?updated_at={}", opened.as_str().unwrap().replace('+', "%2B"));
    assert_eq!(u.fails(StatusCode::CONFLICT, "POST", &p(&link), None).await["error"], "record_changed");
    assert_eq!(u.get(&p("invoices")).await.as_array().unwrap().iter().filter(|i| i["status"] == "issued").count(), 0);

    // A pack of reports: whom it goes to was changed.
    let pack = json!({ "name": "Monthly", "standard": ["vat_summary"], "period": "last_month",
                       "schedule": { "every": "month", "day": 5 }, "members": [u.id], "formats": ["xlsx"] });
    let rid = id(&u.post(&p("report-packs"), pack.clone()).await);
    let opened = changed_since(u, &base, "report-packs", &rid, &pack, &json!({ "emails": ["bank@first.ae"] })).await;
    let stale = json!({ "updated_at": opened });
    let err = u.fails(StatusCode::CONFLICT, "POST", &p(&format!("report-packs/{rid}/email")), Some(stale)).await;
    assert_eq!(err["error"], "record_changed");

    // A transfer of 10 lamps out of 100, corrected to 80: nothing leaves on the first figure, 20 stay on the second.
    let moved = |quantity: &str| json!({ "lines": [{ "item_id": item, "quantity": quantity }] });
    let transfer = with(&json!({ "from_location_id": main, "to_location_id": shop }), &moved("10"));
    let rid = id(&u.post(&p("stock/transfers"), transfer.clone()).await);
    let opened = changed_since(u, &base, "stock/transfers", &rid, &transfer, &moved("80")).await;
    let url = p(&format!("stock/transfers/{rid}"));
    for button in ["send", "receive", "cancel"] {
        let stale = json!({ "date": day(0), "updated_at": opened });
        let err = u.fails(StatusCode::CONFLICT, "POST", &format!("{url}/{button}"), Some(stale)).await;
        assert_eq!(err["error"], "record_changed", "{button}");
    }
    let here = async |u: &mut User| {
        dec(u.get(&p(&format!("items/{item}"))).await["stock"]["locations"][&main].as_str().unwrap())
    };
    assert_eq!(here(u).await, dec("100"));
    let now = u.get(&url).await;
    u.post(&format!("{url}/send"), json!({ "date": day(0), "updated_at": now["updated_at"] })).await;
    assert_eq!(here(u).await, dec("20"));
}
