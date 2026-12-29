//! Financial statements (B113, B114; docs/LEDGER.md "Financial statements"), from one derived postings vector: profit
//! or loss as IFRS for SMEs (Section 5) and IAS 1 present it, or by the IFRS 18 categories for full-IFRS reporters
//! from 2027; the classified statement of financial position; the statement of cash flows by the indirect method
//! (IAS 7; IFRS for SMEs Section 7); the statement of changes in equity; the trial balance. Each in columns by month,
//! quarter or year, or beside earlier periods with the change, as JSON or a CSV, XLSX or PDF file. The account
//! sub-types they read are kept per code in the ledger settings; the Corporate Tax return's schedule reads them too
//! (`ct_schedule`).
use std::collections::{BTreeSet, HashMap, HashSet};

use super::*;
use crate::budgets::add_months;
use crate::io::Sheet;

// ---------------------------------------------------------------------------
// Account sub-types
// ---------------------------------------------------------------------------

/// The sub-types an account of `kind` may have (B114). Assets: cash and cash equivalents, other current, property,
/// plant and equipment, intangible, financial and other non-current; liabilities: current, non-current (provisions),
/// borrowings and lease liabilities (current or not: their cash flows are financing); equity: the columns of the
/// statement of changes in equity; income and costs: what the IFRS 18 categories, finance costs and the Corporate Tax
/// return's lines read.
pub fn subtypes(kind: AccountType) -> &'static [&'static str] {
    match kind {
        AccountType::Asset => &["current", "cash", "ppe", "intangible", "financial", "non_current"],
        AccountType::Liability => &["current", "non_current", "borrowings", "borrowings_non_current"],
        AccountType::Equity => &["share_capital", "retained_earnings", "other_equity"],
        AccountType::Income => &["operating", "interest", "dividends", "fx"],
        AccountType::Expense => &["operating", "salaries", "depreciation", "finance_cost", "fx"],
    }
}

/// An account's sub-type unless the company chose another: by the role it is kept for (its reserved code), else by
/// its code. Bank-module codes below 1100 and undeposited funds are cash (IAS 7.6); an account of the company's own
/// from 1500 is non-current, a liability of its own current, until the company says otherwise. An account of the
/// company's own on a code reserved for a role (the role's account then has another code, `role_code`) is no account
/// of that role: only its type and range count.
pub fn default_subtype(code: &str, role: Option<&str>, kind: AccountType) -> &'static str {
    let c = role.unwrap_or(code);
    let own_on_role = role.is_none() && ROLE_ACCOUNTS.iter().any(|r| r.0 == code);
    let any = |list: &[&str]| !own_on_role && list.contains(&c);
    match kind {
        AccountType::Asset if c < "1100" || any(&[acct::UNDEPOSITED_FUNDS]) => "cash",
        AccountType::Asset if any(&[acct::FIXED_ASSETS, acct::ACCUMULATED_DEPRECIATION, "1520", "1592"]) => "ppe",
        AccountType::Asset if c >= "1500" => "non_current",
        AccountType::Asset => "current",
        AccountType::Liability if any(&[acct::GRATUITY_PROVISION]) => "non_current",
        AccountType::Liability if any(&[acct::BORROWINGS, "2630"]) => "borrowings",
        AccountType::Liability if any(&["2640"]) => "borrowings_non_current",
        AccountType::Liability => "current",
        AccountType::Equity if any(&[acct::SHARE_CAPITAL]) => "share_capital",
        AccountType::Equity if any(&[acct::RETAINED_EARNINGS, acct::OWNER_DRAWINGS]) => "retained_earnings",
        AccountType::Equity => "other_equity",
        AccountType::Income if any(&[acct::INTEREST_INCOME]) => "interest",
        AccountType::Expense
            if any(&[
                acct::SALARIES,
                acct::PENSION_EMPLOYER,
                acct::GRATUITY,
                acct::STAFF_BENEFITS,
                acct::LEAVE_SALARY,
                acct::AIR_TICKETS,
            ]) =>
        {
            "salaries"
        }
        AccountType::Expense if any(&[acct::DEPRECIATION, "7210"]) => "depreciation",
        AccountType::Expense if any(&[acct::INTEREST_EXPENSE, "7160"]) => "finance_cost",
        AccountType::Income | AccountType::Expense if any(&[acct::FX_DIFFERENCES, acct::FX_UNREALISED]) => "fx",
        AccountType::Income | AccountType::Expense => "operating",
    }
}

/// The chart with the sub-types the company chose (`LedgerSettings::subtypes`) over the defaults.
pub(super) fn chosen(mut all: Vec<Account>, s: &LedgerSettings) -> Vec<Account> {
    for a in &mut all {
        if let Some(x) = s.subtypes.get(&a.code).and_then(|x| subtypes(a.kind).iter().find(|y| **y == x.as_str())) {
            a.subtype = x;
        }
    }
    all
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct ClassifyIn {
    /// One of `subtypes` for the account's type; absent or null: its default.
    subtype: Option<String>,
}

/// `PUT /ledger/accounts/{code}`: an account's sub-type (owners and admins), kept in the ledger settings' history.
pub(super) async fn classify(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, code)): Path<(Uuid, String)>,
    Input(body): Input<ClassifyIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_chart(&mut tx, &ctx).await?;
    let mut s = settings(&st, &ctx).await?;
    let all = full_chart(&st, &ctx, &s).await?;
    let a = all.iter().find(|a| a.code == code).ok_or_else(AppError::not_found)?;
    match body.subtype.as_deref() {
        Some(x) if !subtypes(a.kind).contains(&x) => return Err(AppError::field("subtype", "invalid")),
        Some(x) if x != default_subtype(&a.code, a.role, a.kind) => {
            s.subtypes.insert(a.code.clone(), x.to_string());
        }
        _ => {
            s.subtypes.remove(&a.code);
        }
    }
    save_settings(&mut tx, &ctx, &s).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "ledger.account_classified", json!({ "code": code })).await;
    Ok(Json(json!(full_chart(&st, &ctx, &s).await?)))
}

// ---------------------------------------------------------------------------
// Periods
// ---------------------------------------------------------------------------

/// The most columns a statement shows (two years by month).
pub const MAX_COLUMNS: usize = 24;

/// `d` moved by `months`: the same day, or the month's last when shorter; a month's last day stays its last.
fn shift(d: Date, months: i32) -> Date {
    let last = month_end(add_months(d, months));
    if d == month_end(d) { last } else { last.replace_day(d.day().min(last.day())).expect("a day of the month") }
}

/// `[from, to]` cut into months, quarters or financial years (quarters counted from the year's start), the first and last
/// clipped to the range (B113).
pub fn split(from: Date, to: Date, by: &str, years: &Years) -> Vec<(Date, Date)> {
    let after = |start: Date| {
        let year = years.next(start);
        match by {
            "month" => add_months(start, 1).min(year),
            "quarter" => add_months(start, 3).min(year),
            _ => year,
        }
    };
    let mut start = years.start(from);
    while after(start) <= from {
        start = after(start);
    }
    let mut out = Vec::new();
    while start <= to && out.len() <= MAX_COLUMNS {
        let next = after(start);
        out.push((start.max(from), next.previous_day().expect("after the start").min(to)));
        start = next;
    }
    out
}

/// `[from, to]` and the `count` periods before it, newest first (B113): a year earlier each (`previous_year`), or as
/// long as it (`previous_period`: in months when it is whole months, else in days). A whole financial year stands beside
/// the financial years before it, however long each is (IAS 1.36, 38).
pub fn earlier(from: Date, to: Date, by: &str, count: u8, years: &Years) -> Vec<(Date, Date)> {
    if years.before(to + Duration::days(1)) == (from, to) {
        let before = |year: &(Date, Date)| Some(years.before(year.0));
        return std::iter::successors(Some((from, to)), before).take(usize::from(count) + 1).collect();
    }
    let whole = from.day() == 1 && to == month_end(to);
    let months = match by {
        "previous_year" => 12,
        _ if whole => {
            (to.year() - from.year()) * 12 + i32::from(u8::from(to.month())) - i32::from(u8::from(from.month())) + 1
        }
        _ => 0,
    };
    let days = Duration::days((to - from).whole_days() + 1);
    (0..=i32::from(count))
        .map(|k| match months {
            0 => (from - days * k, to - days * k),
            m => (shift(from, -m * k), shift(to, -m * k)),
        })
        .collect()
}

/// Whether statements whose latest period ends on `to` are for a financial year IFRS 18 applies to: one beginning on or after 1 January 2027 (IFRS 18.C1); their comparatives, 2026 included, are presented
/// the same way (IFRS 18.C2-C3, applied retrospectively).
pub fn ifrs18_applies(to: Date, years: &Years) -> bool {
    years.start(to) >= Date::from_calendar_date(2027, Month::January, 1).expect("valid date")
}

// ---------------------------------------------------------------------------
// Statements (pure)
// ---------------------------------------------------------------------------

/// A column: a period (`from`–`to`; a balance at `to` without `from`), or what is worked out from them (`total`,
/// `change`, `percent`), or a part of each row (`debit`, `credit`, an equity component, `total`).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Column {
    pub key: &'static str,
    #[serde(serialize_with = "ymd_opt")]
    pub from: Option<Date>,
    #[serde(serialize_with = "ymd_opt")]
    pub to: Option<Date>,
}

/// A row: a `heading`, an `account` (its code in `key`), a `line` worked out, a `subtotal` or a `total`; `amounts`
/// follow the columns (none for a heading; `null` for a percentage of nothing).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Row {
    pub kind: &'static str,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// An account kept for a role: its reserved code (the app names it in the user's language).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<&'static str>,
    /// Of a financing account with money both ways in the statement of cash flows: its "receipts" or its "payments".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow: Option<&'static str>,
    pub amounts: Vec<Option<Decimal>>,
}

/// A statement as the reports and their files show it.
#[derive(Serialize, Clone, Debug)]
pub struct Statement {
    /// `KINDS`.
    pub kind: &'static str,
    /// Profit or loss: `ifrs_smes`, `ias1` or `ifrs18`; else the kind's own (`classified`, `indirect`, …).
    pub layout: &'static str,
    pub basis: Basis,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// All income of a one-period profit or loss on the accrual and on the cash basis (the AED 3m cash-basis and
    /// Small Business Relief tests).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub income: Option<Value>,
}

pub const KINDS: [&str; 5] = ["profit_and_loss", "balance_sheet", "trial_balance", "cash_flow", "changes_in_equity"];

type Amounts = Vec<Decimal>;

fn plus(a: &[Decimal], b: &[Decimal]) -> Amounts {
    a.iter().zip(b).map(|(x, y)| x + y).collect()
}

fn minus(a: &[Decimal], b: &[Decimal]) -> Amounts {
    a.iter().zip(b).map(|(x, y)| x - y).collect()
}

fn row(kind: &'static str, key: &str, amounts: &[Decimal]) -> Row {
    let amounts = amounts.iter().map(|x| Some(nz(*x))).collect();
    Row { kind, key: key.into(), name: None, role: None, flow: None, amounts }
}

fn account_row(a: Account, amounts: &[Decimal]) -> Row {
    Row { name: Some(a.name), role: a.role, ..row("account", &a.code, amounts) }
}

fn heading(key: &str) -> Row {
    Row { kind: "heading", key: key.into(), name: None, role: None, flow: None, amounts: Vec::new() }
}

/// The account rows `keep` selects (each column's amount from `per`; an account without any left out), and their total.
fn account_rows(
    chart: &Chart,
    per: &[BTreeMap<String, Decimal>],
    keep: impl Fn(&Account) -> bool,
) -> (Vec<Row>, Amounts) {
    let codes: BTreeSet<&String> = per.iter().flat_map(|m| m.iter().filter(|x| !x.1.is_zero()).map(|x| x.0)).collect();
    let mut total = vec![Decimal::ZERO; per.len()];
    let mut rows = Vec::new();
    for code in codes {
        let a = chart.get(code);
        if keep(&a) {
            let amounts: Amounts = per.iter().map(|m| m.get(code).copied().unwrap_or_default()).collect();
            total = plus(&total, &amounts);
            rows.push(account_row(a, &amounts));
        }
    }
    (rows, total)
}

/// A heading, the account rows `keep` selects and their subtotal under `key` (nothing without any); the subtotal.
fn section(
    rows: &mut Vec<Row>,
    chart: &Chart,
    per: &[BTreeMap<String, Decimal>],
    key: &str,
    keep: impl Fn(&Account) -> bool,
) -> Amounts {
    let (lines, total) = account_rows(chart, per, keep);
    if !lines.is_empty() {
        rows.push(heading(key));
        rows.extend(lines);
        rows.push(row("subtotal", key, &total));
    }
    total
}

/// Income and costs per account of each period, both positive (Corporate Tax booked on 8xxx included).
fn pl_amounts(chart: &Chart, postings: &[Posting], periods: &[(Date, Date)]) -> Vec<BTreeMap<String, Decimal>> {
    periods
        .iter()
        .map(|(from, to)| {
            net_by_account(postings, Some(*from), *to)
                .into_iter()
                .filter_map(|(code, b)| {
                    let a = chart.get(&code);
                    pl_group(&a)?;
                    Some((code, if a.kind == AccountType::Income { -b } else { b }))
                })
                .collect()
        })
        .collect()
}

/// Profit or loss by function (B114): IAS 1 and IFRS for SMEs 5.5 with finance costs on their own line, or IFRS 18
/// (`ifrs18`) with its operating, investing and financing categories and the subtotals operating profit and profit
/// before financing and income taxes (IFRS 18.69); interest and dividends received are investing, finance costs
/// financing (IFRS 18.53, .59).
fn profit_or_loss(chart: &Chart, postings: &[Posting], periods: &[(Date, Date)], ifrs18: bool) -> Vec<Row> {
    let per = pl_amounts(chart, postings, periods);
    let place = |a: &Account| match (pl_group(a), a.kind, a.subtype) {
        (Some("tax"), ..) => "tax",
        (_, AccountType::Expense, "finance_cost") => "finance_costs",
        (_, AccountType::Income, "interest" | "dividends") if ifrs18 => "investing",
        (g, ..) => g.unwrap_or_default(),
    };
    let mut rows = Vec::new();
    let sec = |rows: &mut Vec<Row>, key: &'static str| section(rows, chart, &per, key, |a| place(a) == key);
    let revenue = sec(&mut rows, "revenue");
    let cost = sec(&mut rows, "cost_of_sales");
    let gross = minus(&revenue, &cost);
    rows.push(row("total", "gross_profit", &gross));
    let other = sec(&mut rows, "other_income");
    let operating = minus(&plus(&gross, &other), &sec(&mut rows, "operating_expenses"));
    let before_tax = if ifrs18 {
        rows.push(row("total", "operating_profit", &operating));
        let before_financing = plus(&operating, &sec(&mut rows, "investing"));
        rows.push(row("total", "profit_before_financing_and_tax", &before_financing));
        minus(&before_financing, &sec(&mut rows, "finance_costs"))
    } else {
        minus(&operating, &sec(&mut rows, "finance_costs"))
    };
    rows.push(row("total", "profit_before_tax", &before_tax));
    let tax = sec(&mut rows, "tax");
    rows.push(row("total", "net_profit", &minus(&before_tax, &tax)));
    rows
}

/// Earnings not closed to an equity account at `to`: all of them, or those since `from`.
fn earnings(chart: &Chart, postings: &[Posting], from: Option<Date>, to: Date) -> Decimal {
    -net_by_account(postings, from, to)
        .into_iter()
        .filter(|(c, _)| matches!(chart.get(c).kind, AccountType::Income | AccountType::Expense))
        .map(|x| x.1)
        .sum::<Decimal>()
}

/// Balances at each date in each account's natural direction (assets debit; liabilities and equity credit).
fn balances(chart: &Chart, postings: &[Posting], dates: &[Date]) -> Vec<BTreeMap<String, Decimal>> {
    dates
        .iter()
        .map(|d| {
            net_by_account(postings, None, *d)
                .into_iter()
                .filter_map(|(c, b)| match chart.get(&c).kind {
                    AccountType::Asset => Some((c, b)),
                    AccountType::Liability | AccountType::Equity => Some((c, -b)),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

/// Of 2610's `balance`, what is non-current: `principal` is the facilities' due within twelve months and later (IAS 1.69;
/// `facilities::Loans`). What no facility explains follows the account's sub-type.
fn non_current_loans(balance: Decimal, subtype: &str, (current, later): (Decimal, Decimal)) -> Decimal {
    let most = balance.max(Decimal::ZERO);
    if subtype.ends_with("non_current") { balance - current.min(most) } else { later.min(most) }
}

/// The statement of financial position classified current and non-current (IAS 1.60; IFRS for SMEs 4.4) at each date,
/// with the earnings of earlier years and of the year not yet closed to retained earnings. `loans`: the facilities'
/// principal at each date, splitting 2610 (`non_current_loans`).
fn financial_position(
    chart: &Chart,
    postings: &[Posting],
    dates: &[Date],
    years: &Years,
    loans: &[(Decimal, Decimal)],
) -> Vec<Row> {
    let per = balances(chart, postings, dates);
    let is = |a: &Account, kind: AccountType, of: &[&str]| a.kind == kind && of.contains(&a.subtype);
    let mut rows = Vec::new();
    let non_current = ["ppe", "intangible", "financial", "non_current"];
    let fixed = section(&mut rows, chart, &per, "non_current_assets", |a| is(a, AccountType::Asset, &non_current));
    let current =
        section(&mut rows, chart, &per, "current_assets", |a| is(a, AccountType::Asset, &["current", "cash"]));
    rows.push(row("total", "total_assets", &plus(&fixed, &current)));
    let (lines, own) = account_rows(chart, &per, |a| a.kind == AccountType::Equity);
    let all: Amounts = dates.iter().map(|d| earnings(chart, postings, None, *d)).collect();
    let this_year: Amounts = dates.iter().map(|d| earnings(chart, postings, Some(years.start(*d)), *d)).collect();
    rows.push(heading("equity"));
    rows.extend(lines);
    rows.push(row("line", "prior_years_earnings", &minus(&all, &this_year)));
    rows.push(row("line", "current_year_earnings", &this_year));
    let equity = plus(&own, &all);
    rows.push(row("subtotal", "equity", &equity));
    let borrowed = |a: &Account| a.role == Some(acct::BORROWINGS);
    let (mut later, mut soon) = (per.clone(), per);
    for a in chart.0.values().filter(|a| borrowed(a)) {
        for (i, (later, soon)) in later.iter_mut().zip(&mut soon).enumerate() {
            let Some(balance) = soon.get_mut(&a.code) else { continue };
            let part = non_current_loans(*balance, a.subtype, loans.get(i).copied().unwrap_or_default());
            *balance -= part;
            later.insert(a.code.clone(), part);
        }
    }
    let long = ["non_current", "borrowings_non_current"];
    let long = section(&mut rows, chart, &later, "non_current_liabilities", |a| {
        is(a, AccountType::Liability, &long) || borrowed(a)
    });
    let short = ["current", "borrowings"];
    let short = section(&mut rows, chart, &soon, "current_liabilities", |a| {
        is(a, AccountType::Liability, &short) || borrowed(a)
    });
    let liabilities = plus(&long, &short);
    rows.push(row("total", "total_liabilities", &liabilities));
    rows.push(row("total", "total_equity_and_liabilities", &plus(&equity, &liabilities)));
    rows
}

fn trial_balance_rows(chart: &Chart, postings: &[Posting], at: Date) -> Vec<Row> {
    let per: Vec<BTreeMap<String, Decimal>> = vec![
        net_by_account(postings, None, at).into_iter().map(|(c, b)| (c, b.max(Decimal::ZERO))).collect(),
        net_by_account(postings, None, at).into_iter().map(|(c, b)| (c, (-b).max(Decimal::ZERO))).collect(),
    ];
    // Each account on its side: one row per account with a balance, both columns.
    let codes: BTreeSet<&String> = per.iter().flat_map(|m| m.iter().filter(|x| !x.1.is_zero()).map(|x| x.0)).collect();
    let mut rows = Vec::new();
    let mut total = vec![Decimal::ZERO; 2];
    for code in codes {
        let amounts: Amounts = per.iter().map(|m| m.get(code).copied().unwrap_or_default()).collect();
        total = plus(&total, &amounts);
        rows.push(account_row(chart.get(code), &amounts));
    }
    rows.push(row("total", "total", &total));
    rows
}

/// Preserve the nature of the underlying transaction when cash clears a trade account.
#[derive(Default)]
pub(crate) struct CashDocuments {
    /// Purchases of fixed assets (accrual basis; on the cash basis they are costs).
    pub purchases: HashSet<Uuid>,
    /// From which day an advance applied to one of them is investing (`Rules::credited`; `None`: always).
    advances_from: Option<Date>,
    // A correcting journal has a new id. Reversed purchases keep theirs.
    reverses: HashMap<Uuid, Uuid>,
    /// Invoices that sell a fixed asset.
    sales: HashMap<Uuid, AssetSale>,
    /// On the accrual basis credit applied posts nothing: an entry without lines on the day of each application to one of
    /// `sales`, which moves what was received before.
    applied: Vec<Posting>,
    // Expense id to lease, liability account, net and gross.
    leases: HashMap<Uuid, (Uuid, String, Decimal, Decimal)>,
}

/// What the money received on a sale is for.
struct AssetSale {
    /// The fixed assets' price including its VAT, the invoice's total and the assets' share of its VAT.
    part: Decimal,
    total: Decimal,
    vat_share: Decimal,
    /// What credit notes applied leave from a day on: the same two and, on the cash basis, the VAT in the first (an accrual
    /// receipt has none: it clears the receivable).
    left: Vec<(Date, Decimal, Decimal, Option<Decimal>)>,
}

impl AssetSale {
    fn of(s: &Stored) -> Option<Self> {
        let t = s.doc.totals();
        let gross = t.tax_inclusive_aed;
        if gross <= Decimal::ZERO {
            return None;
        }
        // Only standard-rated asset lines participate in the invoice VAT.
        let (mut asset, mut standard) = (Decimal::ZERO, Decimal::ZERO);
        for (l, value) in s.doc.input.lines.iter().zip(s.doc.line_values_aed(&t)) {
            if l.tax_category == "S" {
                standard += value;
                if l.asset_id.is_some() {
                    asset += value
                }
            }
        }
        let vat_share = if standard > Decimal::ZERO {
            (asset / standard).clamp(Decimal::ZERO, Decimal::ONE)
        } else {
            Decimal::ZERO
        };
        let part = (s.doc.asset_net_aed(&t) + round2(t.tax_total_aed * vat_share)).clamp(Decimal::ZERO, gross);
        Some(Self { part, total: gross, vat_share, left: Vec::new() })
    }

    /// The VAT in `part`.
    fn vat(&self, s: &Stored) -> Decimal {
        round2(s.doc.totals().tax_total_aed * self.vat_share).min(self.part)
    }

    /// Takes the notes applied off, as the cash basis does (`Mix::less`): those before `from`, the day the rule starts,
    /// count from it on.
    fn credited(mut self, s: &Stored, notes: &[(Date, Decimal, &Stored)], from: Option<Date>, basis: Basis) -> Self {
        let (mut part, mut total, mut vat) = (self.part, self.total, self.vat(s));
        for (day, aed, note) in notes {
            let Some(n) = Self::of(note) else { continue };
            let used = |x: Decimal| round2(x * *aed / n.total);
            total = (total - *aed).max(Decimal::ZERO);
            part = (part - used(n.part)).clamp(Decimal::ZERO, total);
            vat = (vat - used(n.vat(note))).clamp(Decimal::ZERO, part);
            let on = from.map_or(*day, |from| from.max(*day));
            self.left.push((on, part, total, (basis == Basis::Cash).then_some(vat)));
        }
        self
    }
}

// The last instalment absorbs the rounding of earlier ones. Include settlements
// before the column starts, so splitting the report into months gives the same total.
fn cash_share(paid: &mut Decimal, money: Decimal, part: Decimal, total: Decimal) -> Decimal {
    if total.is_zero() {
        return Decimal::ZERO;
    }
    let before = round2(*paid * part / total);
    *paid += money;
    round2(*paid * part / total) - before
}

/// One period's cash flows (IAS 7; IFRS for SMEs 7.7-7.20), every non-cash line of every posting with money or with
/// income and costs in exactly one place, so the sections add up to the change in cash to the fils:
/// - a posting with neither money nor income or costs that touches a non-current asset, equity, borrowings or income tax
///   (an asset or a lease taken on credit) is no cash flow (IAS 7.43); one between working-capital accounts (an invoice
///   for a later period) moves each of their lines, which add up to nothing;
/// - operating: profit before tax, then what a posting without money moved on non-current assets against income or
///   costs (depreciation, amortisation, impairment, an asset sold on credit at its carrying amount) or on equity and
///   borrowings (interest added to a loan, a cost the owner paid), the gains and
///   losses of disposals for money (moved to investing), the unrealised exchange differences on cash (shown apart,
///   IAS 7.28), the changes of each working-capital account (current assets, liabilities but borrowings and lease
///   liabilities, provisions included) and income tax paid (Corporate Tax 8xxx and 2600);
/// - investing: money for non-current assets, all the money paid for a capitalised purchase (its VAT and realised exchange
///   difference included, IAS 7.16(a)), and receipts attributable to fixed assets. An advance is operating when paid and
///   moves here on the day it is applied to such a purchase, so the period it was paid in stays as reported;
/// - financing: equity, borrowings and lease liabilities, per account, its receipts and its payments apart (IAS 7.21; IFRS
///   for SMEs 7.10). A dividend declared first (equity to a liability,
///   without money) is financing on the equity account when it is paid, as one paid at once (IAS 7.17, 7.31); of one paid in
///   part at once, the part paid is, and the rest when it is paid.
///
/// Full IFRS from 2027 (`ifrs18`; IAS 7.18(b) and 7.34A-34D as IFRS 18 amends them): operating activities start from
/// operating profit; interest received and dividends received are investing, interest paid (finance costs with the
/// accrued interest they settle, 2620) financing; elsewhere they stay in operating (IAS 7.33; IFRS for SMEs 7.14).
#[derive(Default, Debug, PartialEq)]
struct Flows {
    before_tax: Decimal,
    non_cash: Decimal,
    disposal_gains: Decimal,
    fx_on_cash: Decimal,
    /// Interest and dividends moved out of operating (`ifrs18`).
    moved: Decimal,
    working: BTreeMap<String, Decimal>,
    tax_paid: Decimal,
    purchases: Decimal,
    disposals: Decimal,
    received: Decimal,
    paid_interest: Decimal,
    financing: Financing,
    fx_effect: Decimal,
    opening: Decimal,
    closing: Decimal,
}

/// The money of each financing account: what came in and what went out (negative).
#[derive(Default, Debug, PartialEq)]
struct Financing(BTreeMap<String, [Decimal; 2]>);

impl Financing {
    /// `back`: `v` takes back money that went the other way (a reversal, the interest in a lease payment).
    fn add(&mut self, code: &str, v: Decimal, back: bool) {
        self.0.entry(code.to_owned()).or_default()[usize::from((v < Decimal::ZERO) != back)] += v;
    }

    /// Of what was paid out: a distribution declared before, or the part of one declared now that is still owed.
    fn distribute(&mut self, code: &str, v: Decimal) {
        self.0.entry(code.to_owned()).or_default()[1] += v;
    }
}

impl Flows {
    fn operating(&self) -> Decimal {
        self.before_tax
            + self.non_cash
            + self.disposal_gains
            + self.fx_on_cash
            + self.moved
            + self.working.values().sum::<Decimal>()
            + self.tax_paid
    }
    fn investing(&self) -> Decimal {
        self.purchases + self.disposals + self.received
    }
    fn financing_total(&self) -> Decimal {
        self.financing.0.values().flatten().sum::<Decimal>() + self.paid_interest
    }
}

fn flows(chart: &Chart, postings: &[Posting], (from, to): (Date, Date), docs: &CashDocuments, ifrs18: bool) -> Flows {
    let mut f = Flows::default();
    let cash = Account::is_cash;
    let pnl = |a: &Account| matches!(a.kind, AccountType::Income | AccountType::Expense);
    let tax = |a: &Account| pl_group(a) == Some("tax") || a.code == acct::CORPORATE_TAX_PAYABLE;
    let invested = |a: &Account| a.kind == AccountType::Asset && !["cash", "current"].contains(&a.subtype);
    let financed = |a: &Account| {
        a.kind == AccountType::Equity
            || (a.kind == AccountType::Liability && ["borrowings", "borrowings_non_current"].contains(&a.subtype))
    };
    let interest_paid = |a: &Account| ifrs18 && a.kind == AccountType::Expense && a.subtype == "finance_cost";
    let interest_received =
        |a: &Account| ifrs18 && a.kind == AccountType::Income && ["interest", "dividends"].contains(&a.subtype);
    let accrued_interest = |a: &Account| ifrs18 && a.role == Some(acct::ACCRUED_INTEREST);
    // Interest or dividends accrued and not yet received, and those received, by the current asset that holds them.
    let mut accrued_on: HashMap<String, (Decimal, Decimal)> = HashMap::new();
    // Distributions declared and not yet paid, and those paid, by the liability that holds them, with the equity account.
    let mut declared: HashMap<String, (Decimal, Decimal, String)> = HashMap::new();
    let owed = |a: &Account| a.kind == AccountType::Liability && !financed(a) && !tax(a) && !accrued_interest(a);
    let mut settled = HashMap::<Uuid, Decimal>::new();
    // Of each asset sale: the money received, the assets' part of it, and the VAT in that (`AssetSale`).
    let mut sold = HashMap::<Uuid, (Decimal, Decimal, Decimal)>::new();
    let mut ordered: Vec<&Posting> = docs.applied.iter().chain(postings).filter(|p| p.date <= to).collect();
    // Month-end interest is accrued before any settlement on the same day.
    ordered.sort_by_key(|p| (p.date, p.source != "lease"));
    let mut unpaid = Vec::<(Option<Uuid>, Decimal)>::new();
    // Keep the charge indices so a reversal restores the original lease and payment order.
    let mut paid = HashMap::<_, Vec<(usize, Decimal)>>::new();
    for p in ordered {
        let accounts: Vec<Account> = p.lines.iter().map(|l| chart.get(&l.account)).collect();
        let money: Decimal =
            p.lines.iter().zip(&accounts).filter(|(_, a)| cash(a)).map(|(l, _)| l.debit - l.credit).sum();
        let has_cash = accounts.iter().any(cash);
        // Interest or a dividend accrued (a receivable, shares): nothing received, a non-cash investing item (IAS 7.43).
        // Only the interest is: taken from the assets the entry debits, in order, the rest (a sale on the same
        // receivable) stays a working-capital change. An accrual reversed (interest debited) is the same item with
        // the other sign, taken from the assets the entry credits: no cash moved either way.
        let accrued = !has_cash && accounts.iter().any(interest_received);
        let mut interest: Decimal = p
            .lines
            .iter()
            .zip(&accounts)
            .filter(|(_, a)| accrued && interest_received(a))
            .map(|(l, _)| l.credit - l.debit)
            .sum();
        let mut accrual = vec![Decimal::ZERO; p.lines.len()];
        for (i, (l, a)) in p.lines.iter().zip(&accounts).enumerate() {
            if a.kind == AccountType::Asset && !cash(a) && !interest.is_zero() {
                let moved = l.debit - l.credit;
                accrual[i] = match interest > Decimal::ZERO {
                    true => moved.min(interest).max(Decimal::ZERO),
                    false => moved.max(interest).min(Decimal::ZERO),
                };
                interest -= accrual[i];
            }
        }
        // Cash that later clears such a receivable by journal or bank line is the interest received (investing), up to
        // what was accrued on it; a customer's payment of a document is not. Like an accrual, a collection is signed:
        // cash put back on the receivable (the collection reversed) gives back what was received first, to collect again.
        let mut collected = vec![Decimal::ZERO; p.lines.len()];
        for (i, (l, a)) in p.lines.iter().zip(&accounts).enumerate() {
            if cash(a) || pnl(a) || invested(a) || a.kind != AccountType::Asset {
                continue;
            }
            if accrued {
                // A reversal leaves less to collect as interest (never below nothing).
                let (open, _) = accrued_on.entry(a.code.clone()).or_default();
                *open = (*open + accrual[i]).max(Decimal::ZERO);
            } else if has_cash
                && ["journal", "bank"].contains(&p.source)
                && let Some((open, got)) = accrued_on.get_mut(&a.code)
            {
                collected[i] = (l.credit - l.debit).min(*open).max(-*got);
                (*open, *got) = (*open - collected[i], *got + collected[i]);
            }
        }
        // Money that later clears such a liability by journal or bank line pays the distribution first, signed as above.
        let mut distributed = vec![Decimal::ZERO; p.lines.len()];
        // Retained earnings against an account of the default chart can correct an earlier year's cost: no dividend.
        let drawn = accounts.iter().any(|a| a.code == acct::OWNER_DRAWINGS);
        let payable = |a: &Account| owed(a) && (a.custom || drawn);
        let equity = accounts
            .iter()
            .all(|a| cash(a) || a.kind == AccountType::Equity || owed(a))
            .then(|| accounts.iter().find(|a| a.kind == AccountType::Equity))
            .flatten();
        if !has_cash {
            if let Some(equity) = equity {
                for (l, a) in p.lines.iter().zip(&accounts).filter(|(_, a)| payable(a)) {
                    let (open, _, from) = declared.entry(a.code.clone()).or_default();
                    *open = (*open + l.credit - l.debit).max(Decimal::ZERO);
                    from.clone_from(&equity.code);
                }
            }
        } else if ["journal", "bank"].contains(&p.source) {
            let drew: Decimal = (p.lines.iter().zip(&accounts))
                .filter(|(_, a)| a.kind == AccountType::Equity)
                .map(|(l, _)| l.debit - l.credit)
                .sum();
            for (i, (l, a)) in p.lines.iter().zip(&accounts).enumerate() {
                let owing = l.credit - l.debit;
                // Declared and paid in part by one entry, or that entry taken back: what is owed of it is not paid.
                if let Some(equity) = equity.filter(|_| payable(a) && owing * drew > Decimal::ZERO)
                    && owing * money < Decimal::ZERO
                {
                    let (open, paid, from) = declared.entry(a.code.clone()).or_default();
                    distributed[i] = (-owing).min(*open);
                    *open -= distributed[i];
                    // Taken back after it was paid: what was paid is no distribution any more.
                    *paid = (*paid + owing + distributed[i]).max(Decimal::ZERO);
                    from.clone_from(&equity.code);
                } else if let Some((open, paid, _)) = declared.get_mut(&a.code) {
                    distributed[i] = (l.debit - l.credit).min(*open).max(-*paid);
                    (*open, *paid) = (*open - distributed[i], *paid + distributed[i]);
                }
            }
        }
        let lease = p.source_id.and_then(|id| docs.leases.get(&id));
        let rent = if has_cash
            && p.source == "expense_payment"
            && let (Some(id), Some((_, _, net, total))) = (p.source_id, lease)
        {
            cash_share(settled.entry(id).or_default(), money, *net, *total)
        } else {
            Decimal::ZERO
        };
        let sale = p.source_id.and_then(|id| docs.sales.get(&id));
        // What is received is split by what credit leaves of the invoice that day; the split of what came before follows
        // on the same day, as in the cash books.
        let left = sale.and_then(|s| s.left.iter().rfind(|l| l.0 <= p.date));
        let (mut proceeds, mut proceeds_vat) = (Decimal::ZERO, Decimal::ZERO);
        if let (Some(id), Some(sale)) = (p.source_id, sale) {
            let (received, assets, taxed) = sold.entry(id).or_default();
            *received += money;
            let of = |x: Decimal, total: Decimal| round2(*received * x / total);
            match left {
                None => {
                    proceeds = of(sale.part, sale.total) - *assets;
                    let vat = p.lines.iter().filter(|l| l.account == acct::VAT_OUTPUT && !proceeds.is_zero());
                    proceeds_vat = vat.map(|l| round2((l.credit - l.debit) * sale.vat_share)).sum();
                }
                // Settled by credit alone, nothing is received for it.
                Some((_, _, total, _)) if total.is_zero() => {}
                Some((_, part, total, vat)) => {
                    proceeds = of(*part, *total) - *assets;
                    proceeds_vat = vat.map_or(Decimal::ZERO, |vat| of(vat, *total) - *taxed);
                }
            }
            (*assets, *taxed) = (*assets + proceeds, *taxed + proceeds_vat);
        }
        let lease_debt = |a: &Account| matches!(a.role, Some("2630" | "2640"));
        if p.source == "lease" {
            let charge: Decimal = p
                .lines
                .iter()
                .zip(&accounts)
                .filter(|(_, a)| a.role == Some("7160"))
                .map(|(l, _)| l.debit - l.credit)
                .sum();
            if charge > Decimal::ZERO {
                unpaid.push((p.source_id, charge));
            }
        }
        // Linked bills settle their own lease. A direct bank entry identifies
        // only a liability account, so settle the oldest outstanding charge first.
        if has_cash {
            let mut payments: Vec<_> = p
                .lines
                .iter()
                .zip(&accounts)
                .filter(|(_, a)| lease_debt(a))
                .map(|(l, a)| (&a.code, l.debit - l.credit))
                .collect();
            if let Some((_, code, _, _)) = lease
                && !rent.is_zero()
            {
                payments.push((code, -rent));
            }
            for (code, mut amount) in payments {
                let mut interest = Decimal::ZERO;
                if amount < Decimal::ZERO {
                    let original = p.source_id.map(|id| docs.reverses.get(&id).copied().unwrap_or(id));
                    if let Some(parts) = paid.get_mut(&(original, code.clone())) {
                        for (i, settled) in parts.iter_mut().rev() {
                            let back = (-amount).min(*settled);
                            unpaid[*i].1 += back;
                            *settled -= back;
                            interest -= back;
                            amount += back;
                            if amount.is_zero() {
                                break;
                            }
                        }
                    }
                } else if amount > Decimal::ZERO {
                    for (i, (id, open)) in unpaid.iter_mut().enumerate() {
                        if open.is_zero() || lease.is_some_and(|(key, _, _, _)| Some(*key) != *id) {
                            continue;
                        }
                        let part = amount.min(*open);
                        paid.entry((p.source_id, code.clone())).or_default().push((i, part));
                        interest += part;
                        *open -= part;
                        amount -= part;
                        if amount.is_zero() {
                            break;
                        }
                    }
                }
                if p.date >= from && !interest.is_zero() {
                    f.financing.add(code, interest, true);
                    if ifrs18 {
                        f.paid_interest -= interest;
                    } else {
                        *f.working.entry(code.clone()).or_default() -= interest;
                    }
                }
            }
        }
        if p.date < from {
            f.opening += money;
            continue;
        }
        f.closing += money;
        // Entries of a fixed asset's purchase, but those of its register (`CashDocuments::purchases`).
        let capital = matches!(p.source, "expense" | "expense_payment" | INPUT_VAT)
            && p.source_id.is_some_and(|id| docs.purchases.contains(&id));
        if capital && !has_cash && docs.advances_from.is_none_or(|from| p.date >= from) {
            let advances = p.lines.iter().zip(&accounts).filter(|(_, a)| a.role == Some(acct::SUPPLIER_ADVANCES));
            for (l, a) in advances {
                f.purchases -= l.credit - l.debit;
                *f.working.entry(a.code.clone()).or_default() += l.credit - l.debit;
            }
        }
        let outside = |a: &Account| invested(a) || financed(a) || tax(a) || accrued_interest(a);
        if !has_cash && !accounts.iter().any(pnl) && (capital || accounts.iter().any(outside)) {
            continue;
        }
        // Unrealised differences on cash (IAS 7.28): out of operating, shown beside the sections.
        if p.source == "fx_revaluation" {
            (f.fx_effect, f.fx_on_cash) = (f.fx_effect + money, f.fx_on_cash - money);
        }
        // IFRS 16.50: a rent bill moves principal to payables. Only its cash
        // settlement is financing, leaving invoice VAT in working capital.
        if !rent.is_zero()
            && let Some((_, account, _, _)) = lease
        {
            f.financing.add(account, rent, false);
            let contra =
                accounts.iter().find(|a| a.kind == AccountType::Liability).map_or(acct::PAYABLES, |a| a.code.as_str());
            *f.working.entry(contra.to_string()).or_default() -= rent;
        }
        let disposal = has_cash && p.source == "disposal";
        if capital {
            f.purchases += money;
        }
        // Interest or a dividend set against anything but an asset: no money either.
        f.non_cash += interest;
        // IAS 7.16(b),25: the asset share of actual cash, including its realised FX.
        // Remove the balance-sheet component from working capital and the rest from profit.
        if !proceeds.is_zero()
            && let Some(sale) = sale
        {
            let (part, total) = left.map_or((sale.part, sale.total), |l| (l.1, l.2));
            let mut result = proceeds;
            let mut moved = |code: &str, amount: Decimal| {
                *f.working.entry(code.into()).or_default() -= amount;
                result -= amount;
            };
            moved(acct::VAT_OUTPUT, proceeds_vat);
            for (l, a) in p.lines.iter().zip(&accounts).filter(|(_, a)| a.kind == AccountType::Asset && !cash(a)) {
                moved(&a.code, round2((l.credit - l.debit) * (part / total)));
            }
            if let Some((.., None)) = left {
                // What earlier receipts, which cleared the receivable, turn out to be for.
                moved(acct::RECEIVABLES, proceeds - round2(money * part / total));
            }
            f.disposals += proceeds;
            f.disposal_gains -= result;
        }
        let undone = p.source_id.is_some_and(|id| docs.reverses.contains_key(&id));
        for (i, (l, a)) in p.lines.iter().zip(&accounts).enumerate() {
            let v = l.credit - l.debit + accrual[i];
            if cash(a) || (v.is_zero() && !accrual[i].is_zero()) {
                continue;
            } else if capital {
                // The money paid is investing: its VAT is no working capital and its exchange difference no operating flow.
                if pnl(a) {
                    (f.before_tax, f.non_cash) = (f.before_tax + v, f.non_cash - v);
                }
            } else if p.source == "lease" && lease_debt(a) {
                continue;
            } else if p.source == "lease" && a.role == Some("7160") {
                f.before_tax += v;
                if ifrs18 {
                    f.moved -= v;
                } else {
                    f.non_cash -= v;
                }
            } else if !collected[i].is_zero() {
                f.received += collected[i];
                *f.working.entry(a.code.clone()).or_default() += v - collected[i];
            } else if let Some((_, _, equity)) = declared.get(&a.code).filter(|_| !distributed[i].is_zero()) {
                f.financing.distribute(equity, -distributed[i]);
                *f.working.entry(a.code.clone()).or_default() += v + distributed[i];
            } else if tax(a) {
                f.tax_paid += v;
            } else if pnl(a) {
                f.before_tax += v;
                if disposal {
                    (f.disposal_gains, f.disposals) = (f.disposal_gains - v, f.disposals + v);
                } else if interest_paid(a) {
                    f.moved -= v;
                    *(if has_cash { &mut f.paid_interest } else { &mut f.non_cash }) += v;
                } else if interest_received(a) {
                    f.moved -= v;
                    if has_cash {
                        f.received += v;
                    }
                }
            } else if accrued_interest(a) {
                *(if has_cash { &mut f.paid_interest } else { &mut f.non_cash }) += v;
            } else if invested(a) {
                match (has_cash, disposal) {
                    (false, _) => f.non_cash += v,
                    (true, true) => f.disposals += v,
                    (true, false) => f.purchases += v,
                }
            } else if !has_cash && lease.is_some_and(|(_, code, _, _)| code == &a.code) {
                *f.working.entry(acct::PAYABLES.into()).or_default() += v;
            } else if financed(a) && !has_cash {
                f.non_cash += v;
            } else if financed(a) {
                f.financing.add(&a.code, v, undone);
            } else {
                *f.working.entry(a.code.clone()).or_default() += v;
            }
        }
    }
    f.closing += f.opening;
    f
}

fn cash_flow(
    chart: &Chart,
    postings: &[Posting],
    periods: &[(Date, Date)],
    docs: &CashDocuments,
    ifrs18: bool,
) -> Vec<Row> {
    let all: Vec<Flows> = periods.iter().map(|p| flows(chart, postings, *p, docs, ifrs18)).collect();
    let col = |g: &dyn Fn(&Flows) -> Decimal| -> Amounts { all.iter().map(g).collect() };
    let mut rows = Vec::new();
    let optional = |rows: &mut Vec<Row>, key: &str, amounts: Amounts| {
        if amounts.iter().any(|x| !x.is_zero()) {
            rows.push(row("line", key, &amounts));
        }
    };
    rows.push(heading("operating_activities"));
    // IFRS 18 starts from operating profit, interest and dividends already outside it (IAS 7.18(b) as amended).
    match ifrs18 {
        true => rows.push(row("line", "operating_profit", &col(&|f| f.before_tax + f.moved))),
        false => rows.push(row("line", "profit_before_tax", &col(&|f| f.before_tax))),
    }
    optional(&mut rows, "non_cash", col(&|f| f.non_cash));
    optional(&mut rows, "disposal_gains", col(&|f| f.disposal_gains));
    optional(&mut rows, "fx_on_cash", col(&|f| f.fx_on_cash));
    let working: Vec<BTreeMap<String, Decimal>> = all.iter().map(|f| f.working.clone()).collect();
    let (lines, _) = account_rows(chart, &working, |_| true);
    if !lines.is_empty() {
        rows.push(heading("working_capital"));
        rows.extend(lines);
    }
    optional(&mut rows, "income_tax_paid", col(&|f| f.tax_paid));
    let operating = col(&|f| f.operating());
    rows.push(row("subtotal", "operating_activities", &operating));
    rows.push(heading("investing_activities"));
    optional(&mut rows, "purchases", col(&|f| f.purchases));
    optional(&mut rows, "disposals", col(&|f| f.disposals));
    optional(&mut rows, "interest_received", col(&|f| f.received));
    rows.push(row("subtotal", "investing_activities", &col(&|f| f.investing())));
    rows.push(heading("financing_activities"));
    let accounts: BTreeSet<&String> = all.iter().flat_map(|f| f.financing.0.keys()).collect();
    for code in accounts {
        let way = |i: usize| col(&|f| f.financing.0.get(code).map_or(Decimal::ZERO, |x| x[i]));
        let of = |amounts: &[Decimal], flow| Row { flow, ..account_row(chart.get(code), amounts) };
        let used = |amounts: &Amounts| amounts.iter().any(|x| !x.is_zero());
        match (way(0), way(1)) {
            (received, paid) if used(&received) && used(&paid) => {
                rows.extend([of(&received, Some("receipts")), of(&paid, Some("payments"))]);
            }
            (received, paid) if used(&received) || used(&paid) => rows.push(of(&plus(&received, &paid), None)),
            _ => {}
        }
    }
    optional(&mut rows, "interest_paid", col(&|f| f.paid_interest));
    rows.push(row("subtotal", "financing_activities", &col(&|f| f.financing_total())));
    let net = col(&|f| f.operating() + f.investing() + f.financing_total());
    rows.push(row("total", "net_change", &net));
    optional(&mut rows, "fx_effect", col(&|f| f.fx_effect));
    rows.push(row("line", "opening_cash", &col(&|f| f.opening)));
    rows.push(row("total", "closing_cash", &col(&|f| f.closing)));
    rows
}

/// The equity components (columns of the statement of changes in equity), then the total.
const COMPONENTS: [&str; 3] = ["share_capital", "retained_earnings", "other_equity"];

/// The statement of changes in equity for `[from, to]` (IAS 1.106; IFRS for SMEs 6.3): each component at the start,
/// the profit for the period (retained earnings; no other comprehensive income is booked), each equity account's
/// movement (contributions, drawings and distributions) in its component, and at the end: the total equals the
/// statement of financial position's equity.
fn changes_in_equity(chart: &Chart, postings: &[Posting], from: Date, to: Date) -> Vec<Row> {
    let column = |a: &Account| COMPONENTS.iter().position(|c| *c == a.subtype).unwrap_or(2);
    let with_total = |mut x: Amounts| {
        x.push(x.iter().sum());
        x
    };
    let before = from.previous_day().unwrap_or(from);
    let mut opening = vec![Decimal::ZERO; 3];
    for (code, b) in balances(chart, postings, &[before]).remove(0) {
        let a = chart.get(&code);
        if a.kind == AccountType::Equity {
            opening[column(&a)] += b;
        }
    }
    opening[1] += earnings(chart, postings, None, before);
    let profit: Decimal = pl_amounts(chart, postings, &[(from, to)])[0]
        .iter()
        .map(|(c, x)| if chart.get(c).kind == AccountType::Income { *x } else { -*x })
        .sum();
    let mut rows = vec![
        row("line", "opening", &with_total(opening.clone())),
        row("line", "profit", &with_total(vec![Decimal::ZERO, profit, Decimal::ZERO])),
    ];
    let mut closing = opening;
    closing[1] += profit;
    for (code, b) in net_by_account(postings, Some(from), to) {
        let a = chart.get(&code);
        if a.kind == AccountType::Equity && !b.is_zero() {
            let mut x = vec![Decimal::ZERO; 3];
            x[column(&a)] = -b;
            closing[column(&a)] -= b;
            rows.push(account_row(a, &with_total(x)));
        }
    }
    rows.push(row("total", "closing", &with_total(closing)));
    rows
}

/// The columns' figures worked out from the periods: a `total` of the columns, or the `change` of the first against
/// the second and its `percent` of the second (to one decimal; none of nothing).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Extra {
    None,
    Total,
    Change,
}

fn add_extra(columns: &mut Vec<Column>, rows: &mut [Row], extra: Extra) {
    let key = |k| Column { key: k, from: None, to: None };
    match extra {
        Extra::None => return,
        Extra::Total => columns.push(key("total")),
        Extra::Change => columns.extend([key("change"), key("percent")]),
    }
    for r in rows.iter_mut().filter(|r| !r.amounts.is_empty()) {
        let x: Amounts = r.amounts.iter().map(|a| a.unwrap_or_default()).collect();
        if extra == Extra::Total {
            // Cash at the start and at the end are balances: the range's are the first period's and the last's.
            let total = match r.key.as_str() {
                "opening_cash" => x[0],
                "closing_cash" => x[x.len() - 1],
                _ => x.iter().sum(),
            };
            r.amounts.push(Some(nz(total)));
        } else {
            let change = x[0] - x[1];
            r.amounts.push(Some(nz(change)));
            r.amounts.push((!x[1].is_zero()).then(|| nz((change * Decimal::ONE_HUNDRED / x[1].abs()).round_dp(1))));
        }
    }
}

/// What a statement shows.
pub(crate) struct Spec {
    pub kind: &'static str,
    pub basis: Basis,
    /// Periods oldest first (columns), or newest first (comparisons); one for the trial balance and the statement of
    /// changes in equity. A balance sheet's columns are balances at each period's end.
    pub periods: Vec<(Date, Date)>,
    pub extra: Extra,
    pub ifrs18: bool,
    pub framework: Option<String>,
    pub years: Years,
}

fn build_from(
    chart: &Chart,
    postings: &[Posting],
    docs: &CashDocuments,
    loans: &[(Decimal, Decimal)],
    spec: &Spec,
) -> Statement {
    let period = |(from, to): &(Date, Date)| Column { key: "period", from: Some(*from), to: Some(*to) };
    let at = |(_, to): &(Date, Date)| Column { key: "period", from: None, to: Some(*to) };
    let dates: Vec<Date> = spec.periods.iter().map(|p| p.1).collect();
    let (first, last) = (spec.periods[0], spec.periods[spec.periods.len() - 1]);
    let (mut columns, rows, layout): (Vec<Column>, Vec<Row>, &'static str) = match spec.kind {
        "balance_sheet" => (
            spec.periods.iter().map(at).collect(),
            financial_position(chart, postings, &dates, &spec.years, loans),
            "classified",
        ),
        "trial_balance" => (
            ["debit", "credit"].map(|k| Column { key: k, from: None, to: Some(last.1) }).to_vec(),
            trial_balance_rows(chart, postings, last.1),
            "trial_balance",
        ),
        "cash_flow" => {
            let rows = cash_flow(chart, postings, &spec.periods, docs, spec.ifrs18);
            (spec.periods.iter().map(period).collect(), rows, "indirect")
        }
        "changes_in_equity" => (
            COMPONENTS
                .iter()
                .chain(&["total"])
                .map(|k| Column { key: k, from: Some(first.0), to: Some(first.1) })
                .collect(),
            changes_in_equity(chart, postings, first.0, first.1),
            "components",
        ),
        _ => {
            let layout = match (spec.ifrs18, spec.framework.as_deref()) {
                (true, _) => "ifrs18",
                (_, Some("ifrs")) => "ias1",
                _ => "ifrs_smes",
            };
            (
                spec.periods.iter().map(period).collect(),
                profit_or_loss(chart, postings, &spec.periods, spec.ifrs18),
                layout,
            )
        }
    };
    let mut rows = rows;
    // A balance has no total over dates; the two-column kinds none of either.
    let extra = match (spec.kind, spec.extra) {
        ("trial_balance" | "changes_in_equity", _) | ("balance_sheet", Extra::Total) => Extra::None,
        (_, e) => e,
    };
    add_extra(&mut columns, &mut rows, extra);
    Statement { kind: spec.kind, layout, basis: spec.basis, columns, rows, income: None }
}

impl Books {
    /// A statement from postings already derived on `spec.basis` (B113, B114).
    pub(crate) fn statement(&self, postings: &[Posting], spec: &Spec) -> Statement {
        let docs = if spec.kind == "cash_flow" { self.cash_documents(spec.basis) } else { CashDocuments::default() };
        let loans: Vec<_> = match spec.kind {
            "balance_sheet" => spec.periods.iter().map(|p| self.src.loans.principal(&self.src.expenses, p.1)).collect(),
            _ => Vec::new(),
        };
        build_from(&self.chart, postings, &docs, &loans, spec)
    }

    fn cash_documents(&self, basis: Basis) -> CashDocuments {
        let rules = self.src.rules;
        let invoices: HashMap<Uuid, &Stored> = self.src.invoices.iter().map(|s| (s.id, s)).collect();
        let (mut sales, mut applied) = (HashMap::new(), Vec::new());
        for s in self.src.invoices.iter().filter(|s| s.doc.input.lines.iter().any(|l| l.asset_id.is_some())) {
            let Some(sale) = AssetSale::of(s) else { continue };
            let notes = notes_applied(s, &invoice_values(s, rules.settled), &invoices);
            if basis == Basis::Accrual {
                let days = notes.iter().map(|n| n.0).filter(|day| rules.credited.is_none_or(|from| *day >= from));
                applied.extend(days.map(|day| entry(day, "payment", s.id, "", "", Vec::new())));
            }
            sales.insert(s.id, sale.credited(s, &notes, rules.credited, basis));
        }
        CashDocuments {
            reverses: self.src.journals.iter().filter_map(|j| Some((j.id, j.data.reverses?))).collect(),
            advances_from: rules.credited,
            leases: self
                .src
                .expenses
                .iter()
                .chain(&self.src.reversed)
                .filter(|_| basis == Basis::Accrual)
                .filter_map(|e| {
                    let lease = e.data.lease_id?;
                    let t = e.data.totals();
                    Some((e.id, (lease, e.data.account.clone()?, t.net_aed, t.total_aed)))
                })
                .collect(),
            purchases: self
                .src
                .expenses
                .iter()
                .filter(|e| basis == Basis::Accrual && e.data.capitalize)
                .map(|e| e.id)
                .collect(),
            sales,
            applied,
        }
    }
}

// ---------------------------------------------------------------------------
// Corporate Tax return schedule (B117): the books' side
// ---------------------------------------------------------------------------

impl Books {
    /// The income and costs of `[from, to]` (Corporate Tax booked on 8xxx aside) by line of the Corporate Tax return's
    /// statement of profit or loss (B117; `ct_schedule`), each posting line once: income positive, costs positive,
    /// `disposals` and `fx_<code>` as gains less losses. Asset sales are their disposal's and their invoice's other
    /// income, and a partial retirement's loss is a disposal's too; then interest (`is_interest`), exchange differences
    /// (sub-type `fx`), the revenue lines, cost of sales, and the operating costs by the purchase's Corporate Tax tag
    /// (fines, donations, client entertainment; without a purchase `account_tag`; 7370 Tax penalties always), by sub-type
    /// (salaries, depreciation; also the asset classes' depreciation accounts) or as other expenses. `skip` leaves
    /// lines out (a Tax Group's eliminations).
    pub fn emaratax_pnl(
        &self,
        postings: &[Posting],
        (from, to): (Date, Date),
        is_interest: impl Fn(&Account) -> bool,
        skip: impl Fn(&Posting, &PostLine) -> bool,
    ) -> BTreeMap<String, Decimal> {
        let tags = tags(&self.src);
        let depreciation = self.depreciation_codes();
        let sales: HashSet<Uuid> = (self.src.invoices.iter())
            .filter(|s| s.doc.input.lines.iter().any(|l| l.asset_id.is_some()))
            .map(|s| s.id)
            .collect();
        let mut out: BTreeMap<String, Decimal> = BTreeMap::new();
        for p in postings.iter().filter(|p| from <= p.date && p.date <= to) {
            let tag = p.source_id.and_then(|id| tags.get(&id));
            for l in p.lines.iter().filter(|l| !skip(p, l)) {
                let a = self.chart.get(&l.account);
                let Some(group) = pl_group(&a).filter(|g| *g != "tax") else { continue };
                let income = l.credit - l.debit;
                let sold = p.source_id.is_some_and(|id| sales.contains(&id)) && l.account == acct::OTHER_INCOME;
                // The line's own tag first, as `tax_summary` reads it: lines of one account may differ.
                let tagged = l.deductibility.as_deref().or_else(|| {
                    tag.map(|t| {
                        t.by_account
                            .iter()
                            .find(|x| x.0 == l.account)
                            .map_or(t.deductibility.as_str(), |x| x.1.as_str())
                    })
                });
                let tagged = tagged.or_else(|| super::account_tag(&a));
                let (key, gain) = if matches!(p.source, "disposal" | "partial_disposal") || sold {
                    ("disposals".to_string(), true)
                } else if is_interest(&a) {
                    let income_side = a.kind == AccountType::Income;
                    (if income_side { "interest_income" } else { "interest_expense" }.into(), income_side)
                } else if a.subtype == "fx" {
                    (format!("fx_{}", a.code), true)
                } else {
                    let key = match (group, a.subtype, tagged) {
                        ("revenue" | "other_income", "dividends", _) => "dividends",
                        ("revenue", ..) => "operating_revenue",
                        ("other_income", ..) => "other_revenue",
                        ("cost_of_sales", ..) => "cost_of_revenue",
                        _ if a.role == Some(acct::TAX_PENALTIES) || tagged == Some("fine_penalty") => "fines",
                        (.., Some("donation_non_qualifying" | "donation_qualifying")) => "donations",
                        (.., Some("client_entertainment")) => "client_entertainment",
                        (_, "salaries", _) => "salaries",
                        (_, "depreciation", _) => "depreciation",
                        _ if depreciation.contains(&a.code) => "depreciation",
                        _ => "other_expenses",
                    };
                    (key.into(), a.kind == AccountType::Income)
                };
                *out.entry(key).or_default() += if gain { income } else { -income };
            }
        }
        out
    }

    /// Balances at `at` by sub-type (assets debit; liabilities and equity credit), the earnings not closed to an equity
    /// account in `retained_earnings`; lines `skip` leaves out aside, what they leave unbalanced in `difference`. Loans
    /// split as on the balance sheet (`non_current_loans`).
    pub fn by_subtype(
        &self,
        postings: &[Posting],
        at: Date,
        skip: impl Fn(&Posting, &PostLine) -> bool,
    ) -> BTreeMap<&'static str, Decimal> {
        let mut out: BTreeMap<&'static str, Decimal> = BTreeMap::new();
        let mut loans: Option<(Decimal, &'static str)> = None;
        for p in postings.iter().filter(|p| p.date <= at) {
            for l in p.lines.iter().filter(|l| !skip(p, l)) {
                let a = self.chart.get(&l.account);
                let b = l.debit - l.credit;
                let (key, amount) = match a.kind {
                    AccountType::Asset => (a.subtype, b),
                    AccountType::Liability | AccountType::Equity => (a.subtype, -b),
                    _ => ("retained_earnings", -b),
                };
                // Liabilities and assets share `current` and `non_current`: liabilities are kept apart.
                let key = match (a.kind, key) {
                    (AccountType::Liability, "current" | "borrowings") => "current_liabilities",
                    (AccountType::Liability, _) => "non_current_liabilities",
                    _ => key,
                };
                *out.entry("difference").or_default() += b;
                if a.role == Some(acct::BORROWINGS) {
                    let (balance, _) = loans.get_or_insert((Decimal::ZERO, a.subtype));
                    *balance += amount;
                    continue;
                }
                *out.entry(key).or_default() += amount;
            }
        }
        if let Some((balance, subtype)) = loans {
            let part = non_current_loans(balance, subtype, self.src.loans.principal(&self.src.expenses, at));
            *out.entry("current_liabilities").or_default() += balance - part;
            *out.entry("non_current_liabilities").or_default() += part;
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// English labels of the rows' keys in files (the app translates them on screen).
const LABELS: &[(&str, &str)] = &[
    ("revenue", "Revenue"),
    ("cost_of_sales", "Cost of sales"),
    ("gross_profit", "Gross profit"),
    ("other_income", "Other income"),
    ("operating_expenses", "Operating expenses"),
    ("operating_profit", "Operating profit"),
    ("investing", "Income from investments"),
    ("profit_before_financing_and_tax", "Profit before financing and income taxes"),
    ("finance_costs", "Finance costs"),
    ("profit_before_tax", "Profit before tax"),
    ("tax", "Income tax"),
    ("net_profit", "Profit for the period"),
    ("non_current_assets", "Non-current assets"),
    ("current_assets", "Current assets"),
    ("total_assets", "Total assets"),
    ("equity", "Equity"),
    ("prior_years_earnings", "Earnings of earlier years"),
    ("current_year_earnings", "Earnings of this year"),
    ("non_current_liabilities", "Non-current liabilities"),
    ("current_liabilities", "Current liabilities"),
    ("total_liabilities", "Total liabilities"),
    ("total_equity_and_liabilities", "Total equity and liabilities"),
    ("total", "Total"),
    ("operating_activities", "Operating activities"),
    ("non_cash", "Depreciation, amortisation, impairment and other non-cash items"),
    ("disposal_gains", "Gains and losses on disposals"),
    ("fx_on_cash", "Unrealised exchange differences on cash"),
    ("working_capital", "Changes in working capital"),
    ("income_tax_paid", "Income tax paid"),
    ("investing_activities", "Investing activities"),
    ("purchases", "Payments for non-current assets"),
    ("disposals", "Proceeds from disposals of non-current assets"),
    ("interest_moved", "Interest and dividends shown in investing and financing"),
    ("interest_received", "Interest and dividends received"),
    ("interest_paid", "Interest paid"),
    ("financing_activities", "Financing activities"),
    ("net_change", "Net change in cash and cash equivalents"),
    ("fx_effect", "Effect of exchange rate changes on cash"),
    ("opening_cash", "Cash and cash equivalents at the beginning"),
    ("closing_cash", "Cash and cash equivalents at the end"),
    ("opening", "Balance at the beginning"),
    ("profit", "Profit for the period"),
    ("closing", "Balance at the end"),
    ("debit", "Debit"),
    ("credit", "Credit"),
    ("change", "Change"),
    ("percent", "Change %"),
    ("share_capital", "Share capital"),
    ("retained_earnings", "Retained earnings"),
    ("other_equity", "Other equity"),
];

fn label(key: &str) -> &str {
    LABELS.iter().find(|(k, _)| *k == key).map_or(key, |(_, l)| *l)
}

pub const TITLES: [(&str, &str); 5] = [
    ("profit_and_loss", "Profit and loss"),
    ("balance_sheet", "Balance sheet"),
    ("trial_balance", "Trial balance"),
    ("cash_flow", "Cash flow statement"),
    ("changes_in_equity", "Statement of changes in equity"),
];

/// The statement as a table: a column of labels, then its columns; subtotals and totals bold.
pub(crate) fn sheet(s: &Statement, note: String) -> Sheet {
    let title = TITLES.iter().find(|(k, _)| *k == s.kind).map_or("Statement", |(_, t)| *t);
    let mut header = vec![String::new()];
    header.extend(s.columns.iter().map(|c| match (c.key, c.from, c.to) {
        ("period", Some(from), Some(to)) => format!("{from} – {to}"),
        ("period", None, Some(to)) => format!("At {to}"),
        (k, ..) => label(k).to_string(),
    }));
    let mut out = Sheet {
        title: title.into(),
        note,
        numeric: (0..header.len()).map(|i| i > 0).collect(),
        header,
        rows: Vec::new(),
        strong: Vec::new(),
    };
    for r in &s.rows {
        if matches!(r.kind, "subtotal" | "total") {
            out.strong.push(out.rows.len());
        }
        let name = match (&r.name, r.flow) {
            (Some(n), Some(flow)) => format!("{} {n}: {flow}", r.key),
            (Some(n), None) => format!("{} {n}", r.key),
            (None, _) => label(&r.key).to_string(),
        };
        let label = match (r.kind, r.key.as_str()) {
            ("subtotal", "operating_activities" | "investing_activities" | "financing_activities") => {
                format!("Net cash flows from {}", name.to_lowercase())
            }
            ("subtotal", _) => format!("Total {}", name.to_lowercase()),
            _ => name,
        };
        let mut cells = vec![label];
        cells.extend(r.amounts.iter().map(|a| a.map(|x| x.to_string()).unwrap_or_default()));
        out.rows.push(cells);
    }
    out
}

/// A table as a CSV, XLSX or PDF download named `name`.
pub(crate) async fn download(
    st: &AppState,
    ctx: &CompanyCtx,
    format: &str,
    name: &str,
    sheet: Sheet,
) -> AppResult<Response> {
    let file = format!("{name}.{format}");
    Ok(match format {
        "csv" => {
            let rows = sheet.rows.iter().map(|r| r.iter().map(|c| json!(c)).collect());
            crate::io::download("text/csv; charset=utf-8", file, crate::io::csv(&sheet.header, rows))
        }
        "xlsx" => crate::io::download(crate::io::XLSX_TYPE, file, crate::io::xlsx(&[sheet])),
        "pdf" => {
            let company = ctx.profile(&st.db).await?.display_name().to_string();
            let title = sheet.title.clone();
            crate::io::download("application/pdf", file, crate::reports::render_pdf(company, title, vec![sheet]).await?)
        }
        _ => return Err(AppError::field("format", "invalid")),
    })
}

/// The general ledger of one account as a table (`GET …/general-ledger?format=`).
pub(super) fn gl_sheet(gl: &GeneralLedger) -> Sheet {
    let header =
        ["Date", "Source", "Reference", "Memo", "Debit", "Credit", "Balance", "Currency", "Amount in currency"];
    let mut rows = vec![vec![
        String::new(),
        String::new(),
        String::new(),
        "Opening balance".into(),
        String::new(),
        String::new(),
        gl.opening.to_string(),
    ]];
    for l in &gl.lines {
        let (currency, amount) = l.fcy.as_ref().map(|f| (f.currency.clone(), f.amount.to_string())).unwrap_or_default();
        rows.push(vec![
            l.date.to_string(),
            l.source.to_string(),
            l.reference.clone(),
            l.memo.clone(),
            l.debit.to_string(),
            l.credit.to_string(),
            l.balance.to_string(),
            currency,
            amount,
        ]);
    }
    rows.push(vec![
        String::new(),
        String::new(),
        String::new(),
        "Closing balance".into(),
        String::new(),
        String::new(),
        gl.closing.to_string(),
    ]);
    let strong = vec![0, rows.len() - 1];
    Sheet {
        title: format!("General ledger {} {}", gl.account.code, gl.account.name),
        note: format!("{} – {}", gl.from, gl.to),
        header: header.map(String::from).to_vec(),
        numeric: vec![false, false, false, false, true, true, true, false, true],
        rows,
        strong,
    }
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct StatementQuery {
    kind: Option<String>,
    from: Option<String>,
    to: Option<String>,
    as_of: Option<String>,
    basis: Option<Basis>,
    /// "month", "quarter" or "year".
    columns: Option<String>,
    /// "previous_period" or "previous_year", with `count` earlier periods (1-12, default 1).
    compare: Option<String>,
    count: Option<String>,
    /// "json" (default), "csv", "xlsx" or "pdf".
    format: Option<String>,
}

/// The periods and extra columns a query asks for, checked.
pub(crate) fn periods(
    kind: &str,
    from: Date,
    to: Date,
    columns: Option<&str>,
    compare: Option<&str>,
    count: Option<&str>,
    years: &Years,
) -> AppResult<(Vec<(Date, Date)>, Extra)> {
    let single = matches!(kind, "trial_balance" | "changes_in_equity");
    match (columns, compare) {
        (Some(_), _) | (_, Some(_)) if single => {
            Err(AppError::field(if columns.is_some() { "columns" } else { "compare" }, "invalid"))
        }
        (Some(_), Some(_)) => Err(AppError::field("compare", "invalid")),
        (Some(by @ ("month" | "quarter" | "year")), None) => {
            let out = split(from, to, by, years);
            if out.len() > MAX_COLUMNS {
                return Err(AppError::field("columns", "too_many"));
            }
            Ok((out, Extra::Total))
        }
        (Some(_), None) => Err(AppError::field("columns", "invalid")),
        (None, Some(by @ ("previous_period" | "previous_year"))) => {
            let n = match count {
                None => 1,
                Some(c) => c
                    .parse::<u8>()
                    .ok()
                    .filter(|n| (1..=12).contains(n))
                    .ok_or_else(|| AppError::field("count", "out_of_range"))?,
            };
            Ok((earlier(from, to, by, n, years), Extra::Change))
        }
        (None, Some(_)) => Err(AppError::field("compare", "invalid")),
        (None, None) => Ok((vec![(from, to)], Extra::None)),
    }
}

/// `GET /ledger/reports/statement?kind&from&to|as_of&basis&columns|compare&count&format` (docs/LEDGER.md "Financial
/// statements"): a statement as JSON (`Statement`) or a file.
pub(super) async fn report(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<StatementQuery>,
) -> AppResult<Response> {
    let wanted = q.kind.as_deref().unwrap_or("profit_and_loss");
    let kind = KINDS.into_iter().find(|k| *k == wanted).ok_or_else(|| AppError::field("kind", "invalid"))?;
    let format = q.format.as_deref().unwrap_or("json");
    if !["json", "csv", "xlsx", "pdf"].contains(&format) {
        return Err(AppError::field("format", "invalid"));
    }
    let s = settings(&st, &ctx).await?;
    let basis = q.basis.unwrap_or(s.basis);
    let years = years(&st, &ctx).await?;
    let to = opt_date("to", &q.to)?.or(opt_date("as_of", &q.as_of)?).unwrap_or_else(invoices::today);
    let from = opt_date("from", &q.from)?.unwrap_or(years.start(to));
    if from > to {
        return Err(AppError::field("from", "out_of_range"));
    }
    let (periods, extra) =
        periods(kind, from, to, q.columns.as_deref(), q.compare.as_deref(), q.count.as_deref(), &years)?;
    let books = Books::load(&st, &ctx).await?;
    let postings = books.postings(basis);
    let spec = Spec {
        kind,
        basis,
        periods,
        extra,
        ifrs18: s.framework.as_deref() == Some("ifrs") && ifrs18_applies(to, &years),
        framework: s.framework.clone(),
        years,
    };
    let mut out = books.statement(&postings, &spec);
    if kind == "profit_and_loss" && spec.periods.len() == 1 {
        let other = books.postings(if basis == Basis::Cash { Basis::Accrual } else { Basis::Cash });
        let (accrual, cash) = if basis == Basis::Cash { (&other, &postings) } else { (&postings, &other) };
        out.income = Some(json!({ "accrual": income_total(accrual, &books.chart, from, to),
                                  "cash": income_total(cash, &books.chart, from, to) }));
    }
    if format == "json" {
        return Ok(Json(out).into_response());
    }
    let payroll = crate::payroll::left_out(&st, &ctx).await?;
    // As the page names them (`st.layout.*`).
    let layout = match out.layout {
        "ifrs18" => " · IFRS 18",
        "ias1" => " · IFRS (IAS 1)",
        "ifrs_smes" => " · IFRS for SMEs",
        _ => "",
    };
    let note = format!("{} basis{layout}{payroll}", if basis == Basis::Cash { "Cash" } else { "Accrual" });
    download(&st, &ctx, format, &format!("{}-{to}", kind.replace('_', "-")), sheet(&out, note)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn day(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }
    fn post(date: &str, source: &'static str, lines: &[(&str, &str)]) -> Posting {
        let lines = lines
            .iter()
            .map(|(a, x)| match x.strip_prefix('-') {
                Some(c) => PostLine::credit(a, d(c)),
                None => PostLine::debit(a, d(x)),
            })
            .collect();
        Posting { date: day(date), source, source_id: None, reference: String::new(), memo: String::new(), lines }
    }
    fn fixture() -> Chart {
        Chart::of(chart_of(&[]))
    }
    /// What the rows of `key` come to: a financing account's receipts and payments are two (`Row::flow`).
    fn amount(rows: &[Row], key: &str, col: usize) -> Decimal {
        rows.iter().filter(|r| r.key == key && r.kind != "heading").map(|r| r.amounts[col].unwrap()).sum()
    }

    #[test]
    fn default_subtypes_follow_codes_and_roles() {
        use AccountType::*;
        assert_eq!(default_subtype("1010", None, Asset), "cash");
        assert_eq!(default_subtype("1001", None, Asset), "cash", "a cash float");
        assert_eq!(default_subtype("1171", Some("1170"), Asset), "cash", "undeposited funds on a moved code");
        assert_eq!(default_subtype("1120", Some("1120"), Asset), "current", "post-dated cheques are not cash yet");
        assert_eq!(default_subtype("1251", Some("1250"), Asset), "current");
        assert_eq!(default_subtype("1590", None, Asset), "ppe");
        assert_eq!(default_subtype("1600", None, Asset), "non_current");
        assert_eq!(default_subtype("2640", Some("2640"), Liability), "borrowings_non_current");
        assert_eq!(default_subtype("2300", None, Liability), "non_current");
        assert_eq!(default_subtype("2700", None, Liability), "current");
        assert_eq!(default_subtype("3200", None, Equity), "retained_earnings");
        assert_eq!(default_subtype("3300", None, Equity), "other_equity");
        assert_eq!(default_subtype("4151", Some("4150"), Income), "interest");
        assert_eq!(default_subtype("6305", Some("6305"), Expense), "salaries");
        assert_eq!(default_subtype("7310", Some("7310"), Expense), "fx");
        // The company's own accounts on reserved codes (the roles moved on): by type and range only.
        assert_eq!(default_subtype("4150", None, Income), "operating");
        assert_eq!(default_subtype("7150", None, Expense), "operating");
        assert_eq!(default_subtype("2610", None, Liability), "current");
        assert_eq!(default_subtype("1170", None, Asset), "current");
        assert_eq!(default_subtype("1520", None, Asset), "non_current");
        for kind in [Asset, Liability, Equity, Income, Expense] {
            for code in ["1000", "2000", "3000", "4000", "5000", "8000", "9999"] {
                assert!(subtypes(kind).contains(&default_subtype(code, None, kind)), "{code} {kind:?}");
            }
        }
        let mut s = LedgerSettings::default();
        s.subtypes.insert("2610".into(), "borrowings_non_current".into());
        s.subtypes.insert("1010".into(), "salaries".into()); // never another type's
        let all = chart(&s);
        let of = |c: &str| all.iter().find(|a| a.code == c).unwrap().subtype;
        assert_eq!((of("2610"), of("1010")), ("borrowings_non_current", "cash"));
    }

    #[test]
    fn goods_in_transit_are_working_capital() {
        let postings = [
            post("2026-09-28", "expense", &[("5000", "1000"), ("2000", "-1000")]),
            post("2026-09-28", "stock", &[("1250", "1000"), ("5000", "-1000")]),
        ];
        let period = [(day("2026-09-01"), day("2026-09-30"))];
        let rows = cash_flow(&fixture(), &postings, &period, &CashDocuments::default(), false);
        assert_eq!((amount(&rows, "1250", 0), amount(&rows, "2000", 0)), (d("-1000"), d("1000")));
        assert_eq!(amount(&rows, "operating_activities", 0), Decimal::ZERO);
    }

    #[test]
    fn columns_and_earlier_periods() {
        let months = split(day("2026-01-15"), day("2026-03-31"), "month", &Years::ending(12));
        assert_eq!(
            months,
            [
                (day("2026-01-15"), day("2026-01-31")),
                (day("2026-02-01"), day("2026-02-28")),
                (day("2026-03-01"), day("2026-03-31"))
            ]
        );
        // A financial year ending in February: quarters from March.
        assert_eq!(
            split(day("2026-01-01"), day("2026-06-30"), "quarter", &Years::ending(2)),
            [
                (day("2026-01-01"), day("2026-02-28")),
                (day("2026-03-01"), day("2026-05-31")),
                (day("2026-06-01"), day("2026-06-30"))
            ]
        );
        assert_eq!(split(day("2025-07-01"), day("2027-03-31"), "year", &Years::ending(6)).len(), 2);
        // A first year of 16 months is one column, its quarters counted from its start; the next one begins on 1 January.
        let first = Years::with(12, Some((day("2026-09-01"), day("2027-12-31"))), &[]);
        assert_eq!(
            split(day("2026-09-01"), day("2028-12-31"), "year", &first),
            [(day("2026-09-01"), day("2027-12-31")), (day("2028-01-01"), day("2028-12-31"))]
        );
        // From before the company was formed: that year ends where its first one begins, which stays whole.
        assert_eq!(
            split(day("2026-01-01"), day("2027-12-31"), "year", &first),
            [(day("2026-01-01"), day("2026-08-31")), (day("2026-09-01"), day("2027-12-31"))]
        );
        assert_eq!(
            split(day("2027-09-01"), day("2028-03-31"), "quarter", &first),
            [("2027-09-01", "2027-11-30"), ("2027-12-01", "2027-12-31"), ("2028-01-01", "2028-03-31")]
                .map(|(a, b)| (day(a), day(b)))
        );
        assert_eq!(
            split(day("2026-01-01"), day("2028-12-31"), "month", &Years::ending(12)).len(),
            MAX_COLUMNS + 1,
            "stops past the limit"
        );
        let q1 = (day("2026-01-01"), day("2026-03-31"));
        assert_eq!(
            earlier(q1.0, q1.1, "previous_period", 2, &Years::ending(12)),
            [q1, (day("2025-10-01"), day("2025-12-31")), (day("2025-07-01"), day("2025-09-30"))]
        );
        assert_eq!(
            earlier(day("2024-02-01"), day("2024-02-29"), "previous_year", 1, &Years::ending(12))[1],
            (day("2023-02-01"), day("2023-02-28"))
        );
        assert_eq!(
            earlier(day("2025-02-01"), day("2025-02-28"), "previous_year", 1, &Years::ending(12))[1],
            (day("2024-02-01"), day("2024-02-29")),
            "a month's last day stays its last"
        );
        assert_eq!(
            earlier(day("2026-03-10"), day("2026-03-19"), "previous_period", 1, &Years::ending(12))[1],
            (day("2026-02-28"), day("2026-03-09")),
            "ten days before"
        );
        assert_eq!(
            earlier(day("2026-01-01"), day("2026-12-14"), "previous_year", 1, &Years::ending(12))[1],
            (day("2025-01-01"), day("2025-12-14"))
        );
        // A financial year stands beside the whole years before it, however long.
        let moved = Years::with(6, None, &[(day("2026-01-01"), day("2026-06-30"))]);
        for by in ["previous_period", "previous_year"] {
            assert_eq!(
                earlier(day("2026-01-01"), day("2026-06-30"), by, 2, &moved),
                [("2026-01-01", "2026-06-30"), ("2025-01-01", "2025-12-31"), ("2024-01-01", "2024-12-31")]
                    .map(|(a, b)| (day(a), day(b)))
            );
        }
        assert!(!ifrs18_applies(day("2026-12-31"), &Years::ending(12)));
        assert!(ifrs18_applies(day("2027-01-01"), &Years::ending(12)));
        assert!(
            !ifrs18_applies(day("2027-02-01"), &Years::ending(3)),
            "a year from April 2026 is not one beginning in 2027"
        );
        assert!(ifrs18_applies(day("2027-04-01"), &Years::ending(3)));
        assert!(periods("trial_balance", q1.0, q1.1, None, Some("previous_year"), None, &Years::ending(12)).is_err());
        assert!(
            periods("profit_and_loss", q1.0, q1.1, None, Some("previous_year"), Some("13"), &Years::ending(12))
                .is_err()
        );
        assert!(periods("profit_and_loss", q1.0, q1.1, Some("week"), None, None, &Years::ending(12)).is_err());
        assert!(
            periods("profit_and_loss", q1.0, q1.1, Some("month"), Some("previous_year"), None, &Years::ending(12))
                .is_err()
        );
    }

    /// Sales, a cost, interest on a loan, an asset bought for cash and depreciated, sold for cash at a gain, a bill
    /// unpaid, an owner's drawing and Corporate Tax: each layout's profit before tax is the same; the cash flows add up
    /// to the change in cash.
    #[test]
    fn statements_from_postings() {
        let c = fixture();
        let postings = vec![
            post("2026-12-31", "journal", &[("1010", "10000"), ("3000", "-10000")]),
            post("2027-01-05", "invoice", &[("1100", "5250"), ("4000", "-5000"), ("2100", "-250")]),
            post("2027-01-20", "payment", &[("1010", "5250"), ("1100", "-5250")]),
            post("2027-01-10", "expense", &[("6100", "1000"), ("2000", "-1000")]),
            post("2027-01-12", "bank", &[("1010", "20000"), ("2610", "-20000")]),
            post("2027-01-31", "bank", &[("2610", "1000"), ("7150", "100"), ("1010", "-1100")]),
            post("2027-01-15", "fixed_asset", &[("1500", "12000"), ("1010", "-12000")]),
            post("2027-01-31", "depreciation", &[("7200", "200"), ("1590", "-200")]),
            post("2027-02-28", "disposal", &[("1010", "12500"), ("1590", "200"), ("1500", "-12000"), ("4100", "-700")]),
            post("2027-02-10", "bank", &[("4150", "-30"), ("1010", "30")]),
            post("2027-02-20", "journal", &[("3200", "400"), ("1010", "-400")]),
            post("2027-02-28", "journal", &[("8000", "90"), ("2600", "-90")]),
            post("2027-03-01", "bank", &[("2600", "50"), ("1010", "-50")]),
            // A lease taken on: no money, no income or costs.
            post("2027-01-01", "lease", &[("1520", "3000"), ("2640", "-3000")]),
        ];
        let q1 = vec![(day("2027-01-01"), day("2027-03-31"))];
        let smes = profit_or_loss(&c, &postings, &q1, false);
        let ifrs18 = profit_or_loss(&c, &postings, &q1, true);
        // 5,000 − 1,000 − 200 + 700 + 30 − 100 = 4,430 before tax; 90 of tax.
        for rows in [&smes, &ifrs18] {
            assert_eq!((amount(rows, "profit_before_tax", 0), amount(rows, "net_profit", 0)), (d("4430"), d("4340")));
        }
        assert_eq!(amount(&smes, "finance_costs", 0), d("100"));
        assert_eq!(amount(&smes, "other_income", 0), d("730"), "interest income stays other income for SMEs");
        assert_eq!(amount(&ifrs18, "operating_profit", 0), d("4500"));
        assert_eq!(amount(&ifrs18, "profit_before_financing_and_tax", 0), d("4530"), "interest income is investing");
        assert!(ifrs18.iter().any(|r| r.key == "investing" && r.kind == "heading"));

        // Month columns add up to the quarter.
        let months = split(q1[0].0, q1[0].1, "month", &Years::ending(12));
        let by_month = profit_or_loss(&c, &postings, &months, false);
        let sum: Decimal = (0..3).map(|i| amount(&by_month, "net_profit", i)).sum();
        assert_eq!(sum, amount(&smes, "net_profit", 0));

        let cf = cash_flow(&c, &postings, &q1, &CashDocuments::default(), false);
        let cash = |at: &str| net_by_account(&postings, None, day(at)).get("1010").copied().unwrap_or_default();
        assert_eq!(amount(&cf, "opening_cash", 0), d("10000"));
        assert_eq!(amount(&cf, "net_change", 0), cash("2027-03-31") - cash("2026-12-31"));
        assert_eq!(amount(&cf, "closing_cash", 0), cash("2027-03-31"));
        assert_eq!(amount(&cf, "non_cash", 0), d("200"), "depreciation added back");
        assert_eq!(amount(&cf, "disposal_gains", 0), d("-700"));
        assert_eq!((amount(&cf, "purchases", 0), amount(&cf, "disposals", 0)), (d("-12000"), d("12500")));
        assert_eq!(amount(&cf, "investing_activities", 0), d("500"));
        // Loan 20,000 less 1,000 repaid, drawings 400; the lease liability moved no money.
        assert_eq!(amount(&cf, "financing_activities", 0), d("18600"));
        // What was drawn and what was repaid stand apart (IAS 7.21); the drawings went one way only.
        let loan = cf.iter().filter(|r| r.key == "2610").map(|r| (r.flow, r.amounts[0]));
        let both = [(Some("receipts"), Some(d("20000"))), (Some("payments"), Some(d("-1000")))];
        assert_eq!(loan.collect::<Vec<_>>(), both);
        let drawn = cf.iter().filter(|r| r.key == "3200").map(|r| (r.flow, r.amounts[0]));
        assert_eq!(drawn.collect::<Vec<_>>(), [(None, Some(d("-400")))]);
        assert_eq!(amount(&cf, "income_tax_paid", 0), d("-50"));
        assert_eq!(amount(&cf, "1100", 0), Decimal::ZERO, "the receivable was settled");
        assert_eq!(amount(&cf, "2000", 0), d("1000"), "the bill is not paid yet");
        // Full IFRS from 2027 (IAS 7.34A-34D as IFRS 18 amends them): interest paid is financing, interest received
        // investing; the change in cash stays.
        let full = cash_flow(&c, &postings, &q1, &CashDocuments::default(), true);
        assert_eq!((amount(&full, "interest_paid", 0), amount(&full, "interest_received", 0)), (d("-100"), d("30")));
        assert_eq!(amount(&full, "operating_activities", 0), amount(&cf, "operating_activities", 0) + d("70"));
        assert_eq!(amount(&full, "net_change", 0), amount(&cf, "net_change", 0));
        // By month with a total: the flows add up, the cash at the start is January's and at the end March's.
        let mut columns: Vec<Column> =
            months.iter().map(|(f, t)| Column { key: "period", from: Some(*f), to: Some(*t) }).collect();
        let mut by_month = cash_flow(&c, &postings, &months, &CashDocuments::default(), false);
        add_extra(&mut columns, &mut by_month, Extra::Total);
        for key in ["opening_cash", "net_change", "closing_cash"] {
            assert_eq!(amount(&by_month, key, 3), amount(&cf, key, 0), "{key}");
        }

        let bs = financial_position(&c, &postings, &[day("2027-03-31")], &Years::ending(12), &[]);
        assert_eq!(amount(&bs, "total_assets", 0), amount(&bs, "total_equity_and_liabilities", 0));
        assert_eq!(amount(&bs, "non_current_liabilities", 0), d("3000"), "the lease liability");
        assert_eq!(amount(&bs, "current_liabilities", 0), d("19000") + d("1000") + d("250") + d("40"));
        let soce = changes_in_equity(&c, &postings, q1[0].0, q1[0].1);
        assert_eq!(soce.last().unwrap().amounts[3], Some(amount(&bs, "equity", 0)), "{soce:?}");
        assert_eq!(soce[0].amounts, [Some(d("10000")), Some(Decimal::ZERO), Some(Decimal::ZERO), Some(d("10000"))]);

        let tb = trial_balance_rows(&c, &postings, day("2027-03-31"));
        let total = tb.last().unwrap();
        assert_eq!(total.amounts[0], total.amounts[1]);

        let mut columns = vec![Column { key: "period", from: None, to: None }; 2];
        let mut rows =
            vec![row("line", "x", &[d("150"), d("-100")]), row("line", "y", &[d("1"), d("0")]), heading("z")];
        add_extra(&mut columns, &mut rows, Extra::Change);
        assert_eq!(rows[0].amounts[2..], [Some(d("250")), Some(d("250.0"))]);
        assert_eq!(rows[1].amounts[3], None, "no percentage of nothing");
        assert!(rows[2].amounts.is_empty());
    }

    /// IAS 7.18(b) and 7.34A as IFRS 18 amends them: operating activities start from operating profit, and interest and
    /// dividends are investing as cash comes in. Accrued against a receivable, or a dividend taken in shares, nothing is
    /// received: no investing inflow, and operating nets to nil.
    #[test]
    fn accrued_interest_is_not_received_cash() {
        let c = fixture();
        let postings = vec![
            post("2027-01-31", "journal", &[("1100", "100"), ("4150", "-100")]),
            post("2027-01-31", "journal", &[("1600", "40"), ("4150", "-40")]),
            post("2027-02-10", "bank", &[("1010", "30"), ("4150", "-30")]),
        ];
        let q1 = [(day("2027-01-01"), day("2027-03-31"))];
        let full = cash_flow(&c, &postings, &q1, &CashDocuments::default(), true);
        let got = (amount(&full, "interest_received", 0), amount(&full, "operating_activities", 0));
        assert_eq!(got, (d("30"), Decimal::ZERO), "{full:?}");
        assert_eq!(amount(&full, "net_change", 0), d("30"));
        assert_eq!(full[1].key, "operating_profit", "interest is outside it: {full:?}");
        assert_eq!(full[1].amounts, [Some(Decimal::ZERO)]);
        // Collected in the next quarter by a bank line: 100 of interest received (investing), of 120 credited only the
        // accrued 100; a customer's payment of a document on the same account stays operating.
        let mut later = postings.clone();
        later.push(post("2027-04-10", "bank", &[("1010", "120"), ("1100", "-120")]));
        later.push(post("2027-04-12", "payment", &[("1010", "50"), ("1100", "-50")]));
        let q2 = [(day("2027-04-01"), day("2027-06-30"))];
        let full = cash_flow(&c, &later, &q2, &CashDocuments::default(), true);
        let got = (amount(&full, "interest_received", 0), amount(&full, "operating_activities", 0));
        assert_eq!(got, (d("100"), d("70")), "{full:?}");
        assert_eq!(amount(&full, "net_change", 0), d("170"));
        // The accrual reversed the next month: no cash moved, so operating stays nil and the change in cash is the 30
        // received.
        let mut reversed = postings.clone();
        reversed.push(post("2027-02-15", "journal", &[("4150", "100"), ("1100", "-100")]));
        let full = cash_flow(&c, &reversed, &q1, &CashDocuments::default(), true);
        let got = (amount(&full, "operating_activities", 0), amount(&full, "1100", 0), amount(&full, "net_change", 0));
        assert_eq!(got, (Decimal::ZERO, Decimal::ZERO, d("30")), "{full:?}");
        // 40 of it reversed: a later bank line on the receivable collects only the 60 left as interest.
        let mut partly = postings.clone();
        partly.push(post("2027-02-15", "journal", &[("4150", "40"), ("1100", "-40")]));
        let full = cash_flow(&c, &partly, &q1, &CashDocuments::default(), true);
        assert_eq!(
            (amount(&full, "operating_activities", 0), amount(&full, "net_change", 0)),
            (Decimal::ZERO, d("30"))
        );
        partly.push(post("2027-04-10", "bank", &[("1010", "120"), ("1100", "-120")]));
        let full = cash_flow(&c, &partly, &q2, &CashDocuments::default(), true);
        let got = (amount(&full, "interest_received", 0), amount(&full, "operating_activities", 0));
        assert_eq!(got, (d("60"), d("60")), "{full:?}");

        // Collected by journal, then that journal reversed: the receipt goes back (investing nets to nil), operating
        // stays nil, and the accrual is open again, so the next collection is interest received; reversed in the next
        // quarter, that quarter gives the receipt back.
        let mut back = postings.clone();
        back.push(post("2027-02-20", "journal", &[("1010", "100"), ("1100", "-100")]));
        back.push(post("2027-02-25", "journal", &[("1100", "100"), ("1010", "-100")]));
        let full = cash_flow(&c, &back, &q1, &CashDocuments::default(), true);
        let got = (amount(&full, "interest_received", 0), amount(&full, "operating_activities", 0));
        assert_eq!(got, (d("30"), Decimal::ZERO), "{full:?}");
        back.push(post("2027-04-10", "bank", &[("1010", "100"), ("1100", "-100")]));
        let full = cash_flow(&c, &back, &q2, &CashDocuments::default(), true);
        let got = (amount(&full, "interest_received", 0), amount(&full, "operating_activities", 0));
        assert_eq!(got, (d("100"), Decimal::ZERO), "{full:?}");
        let mut late = postings.clone();
        late.push(post("2027-03-20", "journal", &[("1010", "100"), ("1100", "-100")]));
        late.push(post("2027-04-05", "journal", &[("1100", "40"), ("1010", "-40")]));
        let full = cash_flow(&c, &late, &q2, &CashDocuments::default(), true);
        let got = (amount(&full, "interest_received", 0), amount(&full, "operating_activities", 0));
        assert_eq!((got, amount(&full, "net_change", 0)), ((d("-40"), Decimal::ZERO), d("-40")), "{full:?}");

        // One journal books a sale and the interest on the same receivable: only the interest's 100 is the non-cash
        // investing item; the sale's 1,000 stays a working-capital change, so operating nets to nil with no cash.
        let mixed = vec![post("2027-01-31", "journal", &[("1100", "1100"), ("4000", "-1000"), ("4150", "-100")])];
        let full = cash_flow(&c, &mixed, &q1, &CashDocuments::default(), true);
        let got = (amount(&full, "operating_activities", 0), amount(&full, "1100", 0), amount(&full, "net_change", 0));
        assert_eq!(got, (Decimal::ZERO, d("-1000"), Decimal::ZERO), "{full:?}");
        // Collected whole: the accrued 100 is interest received, the 1,000 the customer's payment.
        let mut later = mixed.clone();
        later.push(post("2027-04-10", "bank", &[("1010", "1100"), ("1100", "-1100")]));
        let full = cash_flow(&c, &later, &q2, &CashDocuments::default(), true);
        let got = (amount(&full, "interest_received", 0), amount(&full, "operating_activities", 0));
        assert_eq!(got, (d("100"), d("1000")), "{full:?}");
    }

    /// 9,000 declared on 10 December (3200 to dividends payable) and paid on the 20th, 4,000 paid at once on the 21st:
    /// financing is -13,000 and operating nil, also when the payment falls in the next year. A correction of retained
    /// earnings against accrued expenses is no dividend. 9,000 declared by the entry that pays 4,000 of them is financing of
    /// -4,000 then and -5,000 when the rest is paid; that entry reversed gives 4,000 back.
    #[test]
    fn a_dividend_declared_first_is_financing_when_paid() {
        let own = |code: &str, name: &str, kind| CustomAccount { code: code.into(), name: name.into(), kind };
        let c = Chart::of(crate::ledger::chart_of(&[own("2700", "Dividends payable", AccountType::Liability)]));
        let postings = vec![
            post("2026-01-05", "journal", &[("1010", "100000"), ("3000", "-100000")]),
            post("2026-12-10", "journal", &[("3200", "9000"), ("2700", "-9000")]),
            post("2026-12-20", "bank", &[("2700", "9000"), ("1010", "-9000")]),
            post("2026-12-21", "journal", &[("3200", "4000"), ("1010", "-4000")]),
        ];
        let of = |postings: &[Posting], from: &str, to: &str| {
            let rows = cash_flow(&c, postings, &[(day(from), day(to))], &CashDocuments::default(), false);
            ["operating_activities", "2700", "3200", "financing_activities"].map(|k| amount(&rows, k, 0))
        };
        assert_eq!(of(&postings, "2026-12-01", "2026-12-31"), ["0", "0", "-13000", "-13000"].map(d));
        // Paid over the year end, by 9,500 on an account that also owes something else; 1,000 of it comes back.
        let mut later = postings.clone();
        later[2] = post("2027-01-20", "bank", &[("2700", "9500"), ("1010", "-9500")]);
        assert_eq!(of(&later, "2026-12-01", "2026-12-31"), ["0", "0", "-4000", "-4000"].map(d));
        assert_eq!(of(&later, "2027-01-01", "2027-01-31"), ["-500", "-500", "-9000", "-9000"].map(d));
        later.push(post("2027-02-02", "bank", &[("1010", "1000"), ("2700", "-1000")]));
        assert_eq!(of(&later, "2027-02-01", "2027-02-28"), ["0", "0", "1000", "1000"].map(d));
        // The declaration reversed: what is paid on the account is no dividend.
        later.insert(2, post("2026-12-15", "journal", &[("2700", "9000"), ("3200", "-9000")]));
        assert_eq!(of(&later, "2027-01-01", "2027-01-31"), ["-9500", "-9500", "0", "0"].map(d));
        let part = ("2026-12-10", [("3200", "9000"), ("1010", "-4000"), ("2700", "-5000")]);
        let mut parts = vec![
            postings[0].clone(),
            post(part.0, "journal", &part.1),
            post("2027-01-20", "bank", &[("2700", "5000"), ("1010", "-5000")]),
        ];
        assert_eq!(of(&parts, "2026-12-01", "2026-12-31"), ["0", "0", "-4000", "-4000"].map(d));
        let december = [(day("2026-12-01"), day("2026-12-31"))];
        let rows = cash_flow(&c, &parts, &december, &CashDocuments::default(), false);
        let drawn = rows.iter().filter(|r| r.key == "3200").map(|r| (r.flow, r.amounts[0]));
        assert_eq!(drawn.collect::<Vec<_>>(), [(None, Some(d("-4000")))], "what is still owed is no receipt");
        assert_eq!(of(&parts, "2027-01-01", "2027-01-31"), ["0", "0", "-5000", "-5000"].map(d));
        assert_eq!(of(&parts, "2026-12-01", "2027-01-31"), ["0", "0", "-9000", "-9000"].map(d));
        // Both taken back, in either order: 9,000 comes back into financing, and nothing of it is left anywhere.
        let undone = post("2027-02-01", "journal", &[("1010", "4000"), ("2700", "5000"), ("3200", "-9000")]);
        let repaid = post("2027-02-01", "journal", &[("1010", "5000"), ("2700", "-5000")]);
        for back in [[undone.clone(), repaid.clone()], [repaid, undone]] {
            let all = [&parts[..], &back].concat();
            assert_eq!(of(&all, "2027-02-01", "2027-02-28"), ["0", "0", "9000", "9000"].map(d));
            assert_eq!(of(&all, "2026-12-01", "2027-02-28"), ["0", "0", "0", "0"].map(d));
        }
        parts[2] = post("2027-01-20", "journal", &[("1010", "4000"), ("2700", "5000"), ("3200", "-9000")]);
        assert_eq!(of(&parts, "2027-01-01", "2027-01-31"), ["0", "0", "4000", "4000"].map(d));
        let error = vec![
            post("2026-12-10", "journal", &[("3100", "700"), ("2500", "-700")]),
            post("2026-12-20", "bank", &[("2500", "700"), ("1010", "-700")]),
        ];
        let rows = cash_flow(&c, &error, &[(day("2026-12-01"), day("2026-12-31"))], &CashDocuments::default(), false);
        assert_eq!(amount(&rows, "operating_activities", 0), d("-700"));
    }

    /// A lease under IFRS 18 (IAS 7.17(e), 34A-34D as amended): the interest accrued on its liability each month and the
    /// quarter's payment are financing, as interest paid and the liability's principal; operating profit and operating
    /// cash leave them out, and the right of use taken on moves nothing.
    #[test]
    fn lease_interest_and_payments_are_financing() {
        let c = fixture();
        let postings = vec![
            post("2027-01-01", "lease", &[("1520", "3000"), ("2640", "-3000")]),
            post("2027-01-31", "lease", &[("7160", "25"), ("2640", "-25")]),
            post("2027-02-28", "lease", &[("7160", "24"), ("2640", "-24")]),
            post("2027-03-31", "lease", &[("7160", "23"), ("2640", "-23")]),
            post("2027-03-31", "bank", &[("2640", "800"), ("1010", "-800")]),
        ];
        let q1 = [(day("2027-01-01"), day("2027-03-31"))];
        let jan = [(day("2027-01-01"), day("2027-01-31"))];
        for ifrs18 in [true, false] {
            let rows = cash_flow(&c, &postings, &jan, &CashDocuments::default(), ifrs18);
            for k in ["interest_paid", "2640", "operating_activities", "financing_activities", "net_change"] {
                assert_eq!(amount(&rows, k, 0), Decimal::ZERO, "{k}");
            }
        }
        let march =
            cash_flow(&c, &postings, &[(day("2027-03-01"), day("2027-03-31"))], &CashDocuments::default(), true);
        assert_eq!(amount(&march, "interest_paid", 0), d("-72"));
        let full = cash_flow(&c, &postings, &q1, &CashDocuments::default(), true);
        assert_eq!(full[1].amounts, [Some(Decimal::ZERO)], "operating profit: {full:?}");
        assert_eq!(amount(&full, "operating_activities", 0), Decimal::ZERO);
        assert_eq!((amount(&full, "interest_paid", 0), amount(&full, "2640", 0)), (d("-72"), d("-728")));
        assert_eq!(amount(&full, "financing_activities", 0), d("-800"));
        assert_eq!(amount(&full, "net_change", 0), d("-800"));
    }

    #[test]
    fn lease_interest_reversal() {
        let c = fixture();
        let lease = Uuid::now_v7();
        let rent = Uuid::now_v7();
        let mut docs = CashDocuments::default();
        docs.leases.insert(rent, (lease, "2630".into(), d("13200"), d("13200")));
        let mut charge = post("2026-12-31", "lease", &[("7160", "1200"), ("2630", "-1200")]);
        charge.source_id = Some(lease);
        let mut payment = post("2026-12-31", "expense", &[("2630", "13200"), ("1010", "-13200")]);
        payment.source_id = Some(rent);
        let mut postings = vec![charge];
        postings.extend(with_reversal(vec![payment]));
        postings.push(post("2027-01-05", "bank", &[("2630", "13200"), ("1010", "-13200")]));
        let dec = cash_flow(&c, &postings, &[(day("2026-12-01"), day("2026-12-31"))], &docs, false);
        for key in ["operating_activities", "financing_activities", "net_change"] {
            assert_eq!(amount(&dec, key, 0), d("0"), "{key}");
        }
        let jan = cash_flow(&c, &postings, &[(day("2027-01-01"), day("2027-01-31"))], &docs, true);
        assert_eq!(amount(&jan, "operating_activities", 0), d("0"));
        assert_eq!(amount(&jan, "interest_paid", 0), d("-1200"));
        assert_eq!(amount(&jan, "2630", 0), d("-12000"));
        assert_eq!(amount(&jan, "financing_activities", 0), d("-13200"));
    }

    /// IAS 7.43: interest the bank added to the loan and a cost the owner paid move no money: no operating and no financing
    /// flow, also with interest in financing (IFRS 18). So is interest billed by a supplier and not paid.
    #[test]
    fn financing_without_money_is_no_cash_flow() {
        let c = fixture();
        let postings = vec![
            post("2027-03-01", "journal", &[("7150", "5000"), ("2610", "-5000")]),
            post("2027-03-02", "journal", &[("7000", "1234"), ("3000", "-1234")]),
            post("2027-03-03", "expense", &[("7150", "60"), ("2000", "-60")]),
            // Interest income set against what is owed to the bank.
            post("2027-03-04", "journal", &[("2610", "10"), ("4150", "-10")]),
        ];
        for ifrs18 in [false, true] {
            let q1 = [(day("2027-01-01"), day("2027-03-31"))];
            let rows = cash_flow(&c, &postings, &q1, &CashDocuments::default(), ifrs18);
            for key in ["operating_activities", "investing_activities", "financing_activities", "net_change", "2610"] {
                assert_eq!(amount(&rows, key, 0), Decimal::ZERO, "{key} {ifrs18}: {rows:?}");
            }
            assert_eq!(amount(&rows, "2000", 0), d("60"), "{ifrs18}");
        }
    }

    /// A 600,000 loan on 2610, 120,000 of it due within twelve months (IAS 1.69), and 1,000 the facilities do not know: the
    /// rest follows the account's sub-type; an overdraft of the account splits nothing.
    #[test]
    fn loans_are_split_by_when_they_fall_due() {
        let c = fixture();
        let postings = vec![post("2026-12-01", "bank", &[("1010", "601000"), ("2610", "-601000")])];
        let dates = [day("2026-11-30"), day("2026-12-31")];
        let loans = [Default::default(), (d("120000"), d("480000"))];
        let rows = financial_position(&c, &postings, &dates, &Years::ending(12), &loans);
        let of = |key: &str| (amount(&rows, key, 0), amount(&rows, key, 1));
        assert_eq!(of("non_current_liabilities"), (d("0"), d("480000")));
        assert_eq!(of("current_liabilities"), (d("0"), d("121000")));
        assert_eq!(of("total_liabilities"), (d("0"), d("601000")));
        let both: Vec<_> = rows.iter().filter(|r| r.key == "2610").map(|r| r.amounts[1]).collect();
        assert_eq!(both, [Some(d("480000")), Some(d("121000"))]);
        let loan = (d("120000"), d("480000"));
        assert_eq!(non_current_loans(d("601000"), "borrowings_non_current", loan), d("481000"));
        assert_eq!(non_current_loans(d("300000"), "borrowings", loan), d("300000"));
        assert_eq!(non_current_loans(d("-50"), "borrowings", loan), d("0"));
        // Without facilities the account's sub-type decides alone.
        let rows = financial_position(&c, &postings, &dates[1..], &Years::ending(12), &[]);
        assert_eq!((amount(&rows, "non_current_liabilities", 0), amount(&rows, "2610", 0)), (d("0"), d("601000")));
    }

    /// The Corporate Tax return's profit or loss reads each posting line once, so its lines add up to the statement's
    /// profit before tax: a disposal's gain and a partial retirement's loss are disposals, Corporate Tax stays aside;
    /// its statement of financial position balances.
    #[test]
    fn emaratax_lines_add_up_to_profit_before_tax() {
        let src = Sources {
            rules: Rules::default(),
            filing_day: crate::filings::today(),
            residual: Default::default(),
            group: false,
            closed_capital_vat: BTreeMap::new(),
            invoices: vec![],
            expenses: vec![],
            reversed: vec![],
            assets: vec![],
            journals: vec![],
            module: vec![],
            custom: vec![],
            recovery: None,
            runs: vec![],
            fx_accounts: vec![],
            loans: Default::default(),
        };
        let books = Books { chart: fixture(), src };
        let postings = vec![
            post("2026-01-01", "journal", &[("1010", "50000"), ("3000", "-50000")]),
            post("2026-01-02", "fixed_asset", &[("1500", "3000"), ("1010", "-3000")]),
            post("2026-02-01", "invoice", &[("1100", "10500"), ("4000", "-10000"), ("2100", "-500")]),
            post("2026-02-02", "expense", &[("5000", "4000"), ("6300", "2000"), ("7150", "100"), ("2000", "-6100")]),
            post("2026-02-03", "bank", &[("1010", "30"), ("4150", "-30")]),
            post("2026-02-04", "journal", &[("7300", "80"), ("1010", "-80")]),
            post("2026-03-31", "depreciation", &[("7200", "500"), ("1590", "-500")]),
            post("2026-04-30", "disposal", &[("1010", "1300"), ("1590", "200"), ("1500", "-1200"), ("4100", "-300")]),
            post("2026-05-31", "partial_disposal", &[("1590", "100"), ("7900", "50"), ("1500", "-150")]),
            post("2026-06-30", "journal", &[("8000", "90"), ("2600", "-90")]),
        ];
        let year = (day("2026-01-01"), day("2026-12-31"));
        let m = books.emaratax_pnl(&postings, year, |a| crate::corporate_tax::is_interest(a, &[]), |_, _| false);
        let pl = crate::ct_schedule::profit_or_loss(&m);
        let line = |k: &str| pl.iter().find(|l| l.key == k).unwrap().amount;
        assert_eq!((line("disposal_gains"), line("other_expenses")), (d("250"), d("0")), "{pl:?}");
        assert_eq!((line("salaries"), line("depreciation"), line("net_interest")), (d("2000"), d("500"), d("-70")));
        let statement = profit_or_loss(&books.chart, &postings, &[year], false);
        assert_eq!(line("net_profit"), amount(&statement, "profit_before_tax", 0));
        assert_eq!(line("net_profit"), d("3600"));
        let fp = crate::ct_schedule::financial_position(&books.by_subtype(&postings, year.1, |_, _| false));
        let at = |k: &str| fp.iter().find(|l| l.key == k).unwrap().amount;
        assert_eq!(at("total_assets"), at("total_equity_and_liabilities"), "{fp:?}");
        assert_eq!((at("ppe"), at("retained_earnings")), (d("1450"), d("3510")));
    }
}
