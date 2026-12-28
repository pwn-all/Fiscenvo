//! What every business scenario shares: members that never see a 5xx, and the accounting invariants checked
//! after each phase (trial balance, stock against 1200, receivables against 1100, open bills against 2000,
//! advances against 2400, the VAT return against the ledger and the FAF, the bank against its statement,
//! payroll against 2200).
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::str::FromStr;

use axum::Router;
use axum::http::StatusCode;
use fiscenvo::{AppState, app, config::Config, crypto};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use super::common::{Browser, test_config};

pub const PW: &str = "correct horse battery staple";

pub fn dec(s: &str) -> Decimal {
    Decimal::from_str(s.trim()).unwrap_or_else(|_| panic!("not a decimal: {s:?}"))
}

/// A JSON amount (`"12.50"`, a number or null) as a decimal.
pub fn d(v: &Value) -> Decimal {
    match v {
        Value::String(s) => dec(s),
        Value::Number(n) => dec(&n.to_string()),
        Value::Null => Decimal::ZERO,
        _ => panic!("not an amount: {v}"),
    }
}

/// The `id` of a created record (`invoice_id` for the drafts orders and deposits answer with).
pub fn id(v: &Value) -> String {
    v["id"].as_str().or(v["invoice_id"].as_str()).unwrap_or_else(|| panic!("no id: {v}")).to_string()
}

/// UAE date today.
pub fn today() -> time::Date {
    time::OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
}

/// A signed-in member. Every request fails the test on a 5xx: each one is a bug.
pub struct User {
    pub b: Browser,
    pub name: String,
    pub email: String,
    pub id: String,
}

impl User {
    pub async fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, res) = self.b.call(method, path, body).await;
        assert!(!status.is_server_error(), "{} {method} {path} → {status}: {res}", self.name);
        (status, res)
    }

    pub async fn ok(&mut self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, res) = self.call(method, path, body).await;
        assert!(status.is_success(), "{} {method} {path} → {status}: {res}", self.name);
        res
    }

    /// The request must be refused with `status`; returns the error body.
    pub async fn fails(&mut self, status: StatusCode, method: &str, path: &str, body: Option<Value>) -> Value {
        let (got, res) = self.call(method, path, body).await;
        assert_eq!(got, status, "{} {method} {path}: {res}", self.name);
        res
    }

    pub async fn get(&mut self, path: &str) -> Value {
        self.ok("GET", path, None).await
    }

    pub async fn post(&mut self, path: &str, body: Value) -> Value {
        self.ok("POST", path, Some(body)).await
    }

    pub async fn put(&mut self, path: &str, body: Value) -> Value {
        self.ok("PUT", path, Some(body)).await
    }
}

/// A company with its owner, on a fresh app against `DATABASE_URL_TEST`.
pub struct Co {
    pub app: Router,
    pub db: sqlx::PgPool,
    pub cid: String,
    pub base: String,
    pub owner: User,
    /// Random per run: emails and references never collide between runs.
    pub run: String,
    /// Shown once when the company was created: it opens the company key.
    pub recovery_key: String,
}

/// A UAE company profile (Dubai, VAT registered).
pub fn profile(legal_name: &str, legal_name_ar: &str, trn: &str) -> Value {
    json!({
        "legal_name": legal_name, "legal_name_ar": legal_name_ar, "legal_form": "llc", "legal_id_type": "TL",
        "legal_id": "1234567", "legal_id_authority": "Dubai DET", "vat_registered": true, "trn": trn,
        "email": "accounts@example.ae",
        "address": { "street": "Sheikh Zayed Road", "city": "Dubai", "emirate": "DXB", "country": "AE" },
        "bank": { "iban": "AE070331234567890123456" }
    })
}

impl Co {
    /// `None` when `DATABASE_URL_TEST` is not set (the test is skipped).
    pub async fn start(owner: &str, profile: Value) -> Option<Co> {
        Self::start_with(owner, profile, |_| {}).await
    }

    pub async fn start_with(owner: &str, profile: Value, tweak: impl FnOnce(&mut Config)) -> Option<Co> {
        let Ok(url) = std::env::var("DATABASE_URL_TEST") else {
            eprintln!("DATABASE_URL_TEST not set, skipping");
            return None;
        };
        fiscenvo::db::migrate(&url).await.unwrap();
        let db = fiscenvo::db::connect(&url).await.unwrap();
        let mut cfg = test_config(url);
        tweak(&mut cfg);
        let app = app(AppState::new(db.clone(), cfg));
        let run = crypto::hex(&crypto::random_bytes::<4>());
        let mut owner = new_user(&app, owner, &format!("owner-{run}@scenario.ae")).await;
        let created = owner.post("/api/companies", json!({ "profile": profile })).await;
        let cid = created["company"]["id"].as_str().unwrap().to_string();
        let recovery_key = created["recovery_key"].as_str().unwrap().to_string();
        Some(Co { app, db, base: format!("/api/companies/{cid}"), cid, owner, run, recovery_key })
    }

    /// `base/path`.
    pub fn p(&self, path: &str) -> String {
        format!("{}/{}", self.base, path.trim_start_matches('/'))
    }

    /// Invites a member with `role`, who signs up (with TOTP) and accepts; `access` restricts areas
    /// (`{"bank": "view", …}`).
    pub async fn member(&mut self, name: &str, role: &str, access: Option<Value>) -> User {
        let email = format!("{}-{}@scenario.ae", name.split_whitespace().next().unwrap().to_lowercase(), self.run);
        let invite = self.owner.post(&self.p("invitations"), json!({ "email": email, "role": role })).await;
        let mut u = new_user(&self.app, name, &email).await;
        u.post("/api/invitations/accept", json!({ "token": invite["token"] })).await;
        if let Some(access) = access {
            let path = self.p(&format!("members/{}/access", u.id));
            self.owner.put(&path, json!({ "access": access })).await;
        }
        u
    }
}

async fn new_user(app: &Router, name: &str, email: &str) -> User {
    let mut b = Browser::new(app);
    b.register(name, email, PW).await;
    let mut u = User { b, name: name.into(), email: email.into(), id: String::new() };
    u.id = u.get("/api/me").await["user"]["id"].as_str().unwrap().to_string();
    u
}

// ---------------------------------------------------------------------------------------------------------
// Invariants
// ---------------------------------------------------------------------------------------------------------

/// A trial balance: debit minus credit per account code.
pub struct Tb {
    pub as_of: String,
    pub bal: BTreeMap<String, Decimal>,
}

impl Tb {
    pub fn get(&self, code: &str) -> Decimal {
        self.bal.get(code).copied().unwrap_or_default()
    }
}

/// The trial balance at `as_of` on `basis` (accrual or cash); it must balance.
pub async fn tb_basis(u: &mut User, base: &str, as_of: &str, basis: &str) -> Tb {
    let tb = u.get(&format!("{base}/ledger/reports/trial-balance?as_of={as_of}&basis={basis}")).await;
    assert_eq!(d(&tb["total_debit"]), d(&tb["total_credit"]), "the {basis} trial balance balances at {as_of}: {tb}");
    let bal = tb["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["code"].as_str().unwrap().to_string(), d(&r["debit"]) - d(&r["credit"])))
        .collect();
    Tb { as_of: as_of.into(), bal }
}

pub async fn tb(u: &mut User, base: &str, as_of: &str) -> Tb {
    tb_basis(u, base, as_of, "accrual").await
}

/// Stock on hand at cost (the stock valuation report), AED.
pub async fn stock_value(u: &mut User, base: &str, as_of: &str) -> Decimal {
    d(&u.get(&format!("{base}/stock/valuation?date={as_of}")).await["total_value"])
}

/// A custom report preview summed over `field` (every record of the source, all periods).
pub async fn report_sum(u: &mut User, base: &str, source: &str, field: &str) -> Decimal {
    let out = u
        .post(
            &format!("{base}/custom-reports/preview"),
            json!({ "name": "check", "source": source, "columns": [field], "filters": { "period": "all" } }),
        )
        .await;
    assert_ne!(out["truncated"], true, "{out}");
    out["rows"].as_array().unwrap().iter().map(|r| row_value(r, field)).sum()
}

fn row_value(r: &Value, field: &str) -> Decimal {
    match r {
        Value::Array(a) => d(&a[0]),
        Value::Object(o) => d(o.get(field).unwrap_or(&Value::Null)),
        _ => panic!("row {r}"),
    }
}

/// Receivables by document at `as_of`: what issued invoices still owe less open credit notes, in AED at their rates.
pub async fn receivables(u: &mut User, base: &str, as_of: &str) -> Decimal {
    let aged = u.get(&format!("{base}/ledger/reports/aged-receivables?as_of={as_of}")).await;
    d(&aged["reconciliation"]["documents"])
}

/// Payables by document at `as_of`, at what the supplier is owed (`totals.total_aed`: self-assessed VAT is not), as the
/// bills list counts them: a bill (`open_balance` given) from its tax point until payments made by then cover it, before
/// it what was paid ahead (a supplier credit note the other way round). Apply both halves at their own document rates, since an application
/// across rates realises an exchange difference even though no cash moves. A purchase paid when bought counts
/// between its date and `paid_at`.
pub async fn payables(u: &mut User, base: &str, as_of: &str) -> Decimal {
    let mut total = Decimal::ZERO;
    for e in u.get(&format!("{base}/expenses")).await.as_array().unwrap() {
        let not_bill = ["cash", "employee", "marketplace", "card", "credit_card"];
        if !e["approval"].is_null()
            || e["payment_method"].as_str().is_some_and(|m| not_bill.contains(&m))
            || e["category"] == "supplier_advance"
        {
            continue; // an advance is held in 1450, never owed
        }
        if e.get("due_date").is_some_and(|d| !d.is_null()) || e["imported_cutover"].is_string() {
            let booked = e["tax_point"].as_str().unwrap() <= as_of;
            let rate = e["exchange_rate"].as_str().map_or(Decimal::ONE, |r| r.parse().unwrap());
            let sign = if e["credit_note"] == true { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
            let paid: Decimal = e["payments"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["date"].as_str().unwrap() <= as_of)
                .map(|p| (d(&p["amount"]) * rate).round_dp(2))
                .sum();
            total += if booked { d(&e["totals"]["total_aed"]) } else { Decimal::ZERO } - sign * paid;
            continue;
        }
        let (date, paid) = (e["date"].as_str().unwrap(), e["paid_at"].as_str().unwrap_or(""));
        if date <= as_of && paid > as_of {
            total += d(&e["totals"]["total_aed"]);
        }
    }
    total
}

/// What issued deposit invoices still hold in advances (AED; deposits in AED only).
pub async fn advances(u: &mut User, base: &str) -> Decimal {
    let mut total = Decimal::ZERO;
    let orders = u.get(&format!("{base}/sales-orders")).await;
    for o in orders.as_array().cloned().unwrap_or_default() {
        let order = u.get(&format!("{base}/sales-orders/{}", o["id"].as_str().unwrap())).await;
        for i in order["invoices"].as_array().unwrap() {
            if i["deposit"] == true && i["status"] == "issued" && i["kind"] == "invoice" {
                assert_eq!(i["currency"], "AED", "advances() sums AED deposits only");
                total += d(&i["remaining"]);
            }
        }
    }
    total
}

/// Which ledger checks a phase expects. `Default`: all of them, no goods received unbilled.
#[derive(Clone, Copy)]
pub struct Expect {
    pub stock: bool,
    pub ar: bool,
    pub ap: bool,
    /// Goods (and landed costs) received but not billed yet: in 2000 on top of the open bills.
    pub unbilled: Decimal,
    /// 2400 holds only advances of sales orders (no invoices issued ahead of their service period).
    pub deposits: bool,
    /// The accrual and cash trial balances both balance (always checked); payroll 2200 must be clear.
    pub payroll_clear: bool,
}

impl Default for Expect {
    fn default() -> Self {
        Expect { stock: true, ar: true, ap: true, unbilled: Decimal::ZERO, deposits: true, payroll_clear: false }
    }
}

/// Checks the books at `as_of` after `phase`: both trial balances balance; stock, receivables, payables and
/// advances agree with their control accounts. Returns the accrual trial balance.
pub async fn check_books(u: &mut User, base: &str, as_of: &str, phase: &str, x: Expect) -> Tb {
    let t = tb(u, base, as_of).await;
    tb_basis(u, base, as_of, "cash").await;
    if x.stock {
        let stock = stock_value(u, base, as_of).await;
        assert_eq!(stock, t.get("1200"), "{phase}: the stock register equals 1200 Inventory");
    }
    if x.ar {
        let ar = receivables(u, base, as_of).await;
        assert_eq!(ar, t.get("1100"), "{phase}: open invoices less open credit notes equal 1100 Receivables");
    }
    if x.ap {
        let ap = payables(u, base, as_of).await;
        assert_eq!(ap + x.unbilled, -t.get("2000"), "{phase}: open bills (+ unbilled receipts) equal 2000 Payables");
    }
    if x.deposits {
        let adv = advances(u, base).await;
        assert_eq!(adv, -t.get("2400"), "{phase}: advances still held equal 2400");
    }
    if x.payroll_clear {
        assert_eq!(t.get("2200"), Decimal::ZERO, "{phase}: salaries payable clear once the run is paid");
    }
    check_statements(u, base, as_of, phase).await;
    t
}

/// The financial statements of the financial year to `as_of` on both bases (B114; docs/LEDGER.md "Financial
/// statements"): the cash flows' sections add up to the change in cash, which the trial balance's cash and bank
/// accounts show at both ends, and each working-capital line is the change of its account; the balance sheet balances; the
/// statement of changes in equity ends at its equity.
pub async fn check_statements(u: &mut User, base: &str, as_of: &str, phase: &str) {
    let row = |s: &Value, key: &str| -> Decimal {
        let r = s["rows"].as_array().unwrap().iter().find(|r| r["key"] == key && r["kind"] != "heading");
        r.map_or(Decimal::ZERO, |r| d(&r["amounts"][0]))
    };
    let cash = |t: &Tb| {
        t.bal.iter().filter(|(c, _)| c.as_str() < "1100" || c.as_str() == "1170").map(|x| *x.1).sum::<Decimal>()
    };
    for basis in ["accrual", "cash"] {
        let st = |kind: &str| format!("{base}/ledger/reports/statement?kind={kind}&to={as_of}&basis={basis}");
        let cf = u.get(&st("cash_flow")).await;
        let from = cf["columns"][0]["from"].as_str().unwrap().to_string();
        let sections: Decimal =
            ["operating_activities", "investing_activities", "financing_activities"].iter().map(|k| row(&cf, k)).sum();
        assert_eq!(sections, row(&cf, "net_change"), "{phase} ({basis}): the sections add up: {cf}");
        let (open, close) = (tb_basis(u, base, &day_before(&from), basis).await, tb_basis(u, base, as_of, basis).await);
        assert_eq!(
            (row(&cf, "opening_cash"), row(&cf, "closing_cash")),
            (cash(&open), cash(&close)),
            "{phase} ({basis}): cash at both ends: {cf}"
        );
        assert_eq!(row(&cf, "net_change") + row(&cf, "fx_effect"), cash(&close) - cash(&open), "{phase} ({basis})");
        check_working_capital(u, base, basis, &cf, (&open, &close), phase).await;
        let bs = u.get(&st("balance_sheet")).await;
        assert_eq!(row(&bs, "total_assets"), row(&bs, "total_equity_and_liabilities"), "{phase} ({basis}): {bs}");
        let soce = u.get(&format!("{}&from={from}", st("changes_in_equity"))).await;
        let closing = soce["rows"].as_array().unwrap().iter().find(|r| r["key"] == "closing").unwrap();
        assert_eq!(d(&closing["amounts"][3]), row(&bs, "equity"), "{phase} ({basis}): {soce}");
    }
}

/// IAS 7.20(a): each working-capital line of cash flow statement `cf` equals the change of its account between the two trial
/// balances, but for what entries of investing and financing moved on it: those without money, income or costs that touch
/// a non-current asset, equity, borrowings or income tax (IAS 7.43), and a fixed asset's purchase with its VAT (7.16(a)).
/// Companies with leases, assets sold on invoices or IFRS 18 show parts of those accounts elsewhere: not checked.
async fn check_working_capital(
    u: &mut User,
    base: &str,
    basis: &str,
    cf: &Value,
    (open, close): (&Tb, &Tb),
    phase: &str,
) {
    let rows = cf["rows"].as_array().unwrap();
    let from = cf["columns"][0]["from"].as_str().unwrap();
    let posted = u.get(&format!("{base}/ledger/postings?from={from}&to={}&basis={basis}", close.as_of)).await;
    let posted = posted.as_array().unwrap();
    let assets = u.get(&format!("{base}/ledger/fixed-assets")).await;
    if rows[1]["key"] == "operating_profit"
        || posted.iter().any(|p| p["source"] == "lease")
        || assets.as_array().unwrap().iter().any(|a| !a["sale"].is_null())
    {
        return;
    }
    let chart = u.get(&format!("{base}/ledger/accounts")).await;
    let account = |code: &str| {
        let a =
            chart.as_array().unwrap().iter().find(|a| a["code"] == code).unwrap_or_else(|| panic!("{code}: {chart}"));
        (a["type"].as_str().unwrap().to_string(), a["subtype"].as_str().unwrap().to_string())
    };
    let working = |code: &str| match (account(code).0.as_str(), account(code).1.as_str()) {
        ("asset", subtype) => subtype == "current",
        ("liability", subtype) => !subtype.starts_with("borrowings") && code != "2600",
        _ => false,
    };
    let bought = u.get(&format!("{base}/expenses")).await;
    let capital: Vec<&Value> =
        bought.as_array().unwrap().iter().filter(|e| e["capitalize"] == true).map(|e| &e["id"]).collect();
    let mut elsewhere = BTreeMap::<String, Decimal>::new();
    for p in posted {
        let lines = p["lines"].as_array().unwrap();
        let any = |f: &dyn Fn(&str, &str, &str) -> bool| {
            lines.iter().map(|l| l["account"].as_str().unwrap()).any(|c| f(c, &account(c).0, &account(c).1))
        };
        let moves = any(&|_, kind, subtype| subtype == "cash" || matches!(kind, "income" | "expense"));
        let outside =
            any(&|code, kind, _| kind == "equity" || (!working(code) && matches!(kind, "asset" | "liability")));
        let asset = basis == "accrual"
            && ["expense", "expense_payment", "input_vat"].iter().any(|s| p["source"] == *s)
            && capital.contains(&&p["source_id"]);
        if asset || (!moves && outside) {
            // An advance applied to a fixed asset's bill leaves 1450 for investing.
            for l in lines.iter().filter(|l| !asset || l["account"] != "1450") {
                *elsewhere.entry(l["account"].as_str().unwrap().into()).or_default() +=
                    d(&l["debit"]) - d(&l["credit"]);
            }
        }
    }
    let first = rows.iter().position(|r| r["key"] == "working_capital").map_or(rows.len(), |i| i + 1);
    let shown: BTreeMap<&str, Decimal> = rows[first..]
        .iter()
        .take_while(|r| r["kind"] == "account")
        .map(|r| (r["key"].as_str().unwrap(), d(&r["amounts"][0])))
        .collect();
    let codes = open.bal.keys().chain(close.bal.keys()).map(String::as_str).chain(shown.keys().copied());
    for code in codes.filter(|c| working(c)) {
        let change = close.get(code) - open.get(code) - elsewhere.get(code).copied().unwrap_or_default();
        let line = shown.get(code).copied().unwrap_or_default();
        assert_eq!(line, -change, "{phase} ({basis}): {code} moved as its account did: {cf}");
    }
}

/// A VAT 201 box `(amount, vat, adjustment)`.
pub fn vat_box(filing: &Value, id: &str) -> (Decimal, Decimal, Decimal) {
    let b = filing["vat"]["boxes"].as_array().unwrap().iter().find(|b| b["box"] == id).unwrap();
    (d(&b["amount"]), d(&b["vat"]), d(&b["adjustment"]))
}

/// The day before `date` (`YYYY-MM-DD`).
pub fn day_before(date: &str) -> String {
    let f = time::macros::format_description!("[year]-[month]-[day]");
    (time::Date::parse(date, f).unwrap() - time::Duration::days(1)).format(f).unwrap()
}

/// The VAT return of the period starting `start` (to `end`) reconciles: box 12 is what 2100 VAT payable gained
/// in the period, box 13 what 1300 VAT recoverable gained (no VAT paid or refunded inside the period), and
/// the FAF's own check passes (supplies, purchases and ledger agree with the return). Returns the filing.
pub async fn check_vat(u: &mut User, base: &str, start: &str, end: &str, phase: &str) -> Value {
    let f = u.get(&format!("{base}/filings/vat/{start}")).await;
    let before = tb(u, base, &day_before(start)).await;
    let after = tb(u, base, end).await;
    let output = before.get("2100") - after.get("2100");
    let input = after.get("1300") - before.get("1300");
    assert_eq!(vat_box(&f, "12").1, output, "{phase}: box 12 equals the VAT payable booked in {start}..{end}");
    assert_eq!(vat_box(&f, "13").1, input, "{phase}: box 13 equals the VAT recoverable booked in {start}..{end}");
    // The return's own reconciliation with the books says so too (TAX-FILING.md "Reconciliation with the books").
    let acc = &f["vat_accounts"];
    assert_eq!(acc["ok"], true, "{phase}: the return reconciles with its VAT accounts: {acc}");
    assert_eq!((d(&acc["output"]["books"]), d(&acc["input"]["books"])), (output, input), "{phase}: {acc}");
    let faf = u.get(&format!("{base}/faf/check?from={start}&to={end}")).await;
    assert_eq!(faf["ok"], true, "{phase}: the FAF self-check passes: {faf}");
    assert_eq!(faf["vat_accounts"]["ok"], true, "{phase}: the FAF reconciles the VAT accounts: {faf}");
    f
}

/// Prepares, approves and marks filed the VAT return starting `start`.
pub async fn file_vat(u: &mut User, base: &str, start: &str, reference: &str, filed_at: &str) -> Value {
    let p = format!("{base}/filings/vat/{start}");
    for item in fiscenvo::filings::VAT_CHECKLIST {
        u.post(&format!("{p}/confirm"), json!({ "item": item })).await;
    }
    u.post(&format!("{p}/approve"), json!({})).await;
    u.post(&format!("{p}/mark-filed"), json!({ "reference": reference, "filed_at": filed_at })).await
}

/// Records the payment of a filed VAT return's tax in the FTA account, on `on` (bad-debt relief needs the return
/// settled, Decree-Law Art. 64(1)(a)).
pub async fn settle_vat(u: &mut User, base: &str, start: &str, on: &str) {
    let account = u.get(&format!("{base}/tax-account")).await;
    let due = account["obligations"]
        .as_array()
        .and_then(|list| {
            list.iter().find(|o| o["kind"] == "vat" && o["period_start"] == start && o["disclosure_id"].is_null())
        })
        .map(|o| d(&o["outstanding"]))
        .unwrap_or_else(|| panic!("no VAT obligation for {start}: {account}"));
    if due > Decimal::ZERO {
        let paid = json!({ "entry": "payment", "kind": "vat", "amount": due.to_string(), "on_date": on, "period_start": start });
        u.post(&format!("{base}/tax-account/entries"), paid).await;
    }
}

/// The ledger balance of the bank account `id` (its own code) equals `statement` (the statement's closing
/// balance) once every line is reconciled.
pub async fn check_bank(u: &mut User, base: &str, account_id: &str, as_of: &str, statement: Decimal, phase: &str) {
    let accounts = u.get(&format!("{base}/bank/accounts")).await;
    let acc = accounts["accounts"].as_array().unwrap().iter().find(|a| a["id"] == account_id).unwrap().clone();
    let code = acc["ledger_code"].as_str().unwrap_or_else(|| panic!("{acc}")).to_string();
    assert_eq!(acc["counts"]["unmatched"], 0, "{phase}: every statement line is reconciled: {acc}");
    assert_eq!(d(&acc["statement_balance"]), statement, "{phase}: the statement's closing balance: {acc}");
    let t = tb(u, base, as_of).await;
    assert_eq!(t.get(&code), statement, "{phase}: bank {code} equals the statement's closing balance");
    assert_eq!(d(&acc["balance"]), statement, "{phase}: the account's balance equals its statement: {acc}");
}
