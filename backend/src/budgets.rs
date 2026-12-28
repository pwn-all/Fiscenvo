//! Budgets: planned P&L amounts by account and month for one financial year, compared with the
//! actual P&L from the ledger on the company's accounting basis (docs/BUDGETS.md).
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, Month, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::dimensions::Filter;
use crate::error::{AppError, AppResult};
use crate::ledger::{self, Account, AccountType, Basis, Books};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, invoices, rfc3339};

/// The encrypted part of a budget (`budgets.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BudgetData {
    pub name: String,
    /// P&L account code → 12 monthly amounts from the first month of the year, positive for income
    /// and for costs (like the P&L).
    pub lines: BTreeMap<String, Vec<Decimal>>,
    /// A budget of one tracking dimension value (B115: a branch's, a cost centre's): its actuals are that value's
    /// share of the books (`dimensions::Filter`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_id: Option<Uuid>,
}

struct Stored {
    id: Uuid,
    start: Date,
    is_default: bool,
    data: BudgetData,
    updated_at: OffsetDateTime,
}

impl Stored {
    fn to_json(&self, chart: &HashMap<String, Account>) -> Value {
        let (mut income, mut costs) = (Decimal::ZERO, Decimal::ZERO);
        for (code, months) in &self.data.lines {
            let sum: Decimal = months.iter().sum();
            match chart.get(code).map(|a| a.kind) {
                Some(AccountType::Income) => income += sum,
                Some(AccountType::Expense) => costs += sum,
                _ => {}
            }
        }
        json!({
            "id": self.id, "name": self.data.name, "start": self.start.to_string(), "is_default": self.is_default,
            "lines": self.data.lines, "income": income, "costs": costs, "profit": income - costs,
            "value_id": self.data.value_id, "updated_at": rfc3339(self.updated_at),
        })
    }
}

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    let rows = sqlx::query(
        "SELECT id, start_date, is_default, data, updated_at FROM budgets WHERE company_id = $1 \
         ORDER BY start_date DESC, created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Stored {
                id,
                start: r.get("start_date"),
                is_default: r.get("is_default"),
                data: open_doc(&ctx.dek, "budgets", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                updated_at: r.get("updated_at"),
            })
        })
        .collect()
}

async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    load_all(st, ctx).await?.into_iter().find(|b| b.id == id).ok_or_else(AppError::not_found)
}

async fn chart(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<String, Account>> {
    Ok(ledger::chart(&ledger::settings(st, ctx).await?).into_iter().map(|a| (a.code.clone(), a)).collect())
}

// ---------------------------------------------------------------------------
// Months and actuals
// ---------------------------------------------------------------------------

/// The first day of the month `n` months after (or before) the month of `d`.
pub fn add_months(d: Date, n: i32) -> Date {
    let m = d.year() * 12 + i32::from(u8::from(d.month())) - 1 + n;
    let month = Month::try_from(u8::try_from(m.rem_euclid(12) + 1).expect("1..=12")).expect("valid month");
    Date::from_calendar_date(m.div_euclid(12), month, 1).expect("day 1 exists")
}

/// First and last day of month `i` (0-based) of the year starting on `start`: a first Tax Period can start within a month.
fn month_range(start: Date, i: usize) -> (Date, Date) {
    let i = i32::try_from(i).expect("small index");
    (add_months(start, i).max(start), add_months(start, i + 1) - Duration::days(1))
}

fn months_of(start: Date) -> Vec<(Date, Date)> {
    (0..12).map(|i| month_range(start, i)).collect()
}

/// For each month of a budget starting on `start`, the same month of the financial year before the one `start` is in: of one
/// longer than twelve months its last twelve; the months a shorter one does not have are empty (`from` after `to`).
fn months_before(start: Date, years: &ledger::Years) -> Vec<(Date, Date)> {
    let (since, last) = years.before(start);
    (0..12)
        .map(|i| {
            // Its latest of that name; the days before a start within a month are of that same month.
            let month =
                (0..).map(|year| add_months(start, i - 12 * year)).find(|m| *m <= last).expect("a month before");
            (month.max(since), (add_months(month, 1) - Duration::days(1)).min(last))
        })
        .collect()
}

/// Actual P&L amounts by account in each of `months`, of one dimension value when `filter` names it.
fn actuals(
    books: &Books,
    months: &[(Date, Date)],
    basis: Basis,
    filter: Option<&Filter>,
) -> Vec<BTreeMap<String, Decimal>> {
    let postings = match filter {
        Some(f) => f.apply(books.postings(basis)),
        None => books.postings(basis),
    };
    let pl = |&(from, to): &(Date, Date)| match from <= to {
        true => books.pl(&postings, from, to, basis).lines.into_iter().map(|l| (l.code, l.amount)).collect(),
        false => BTreeMap::new(),
    };
    months.iter().map(pl).collect()
}

/// A budget from last year's monthly actuals, every amount changed by `percent`.
fn from_actuals(prior: &[BTreeMap<String, Decimal>], percent: Decimal) -> BTreeMap<String, Vec<Decimal>> {
    let factor = Decimal::ONE + percent / Decimal::ONE_HUNDRED;
    let mut out: BTreeMap<String, Vec<Decimal>> = BTreeMap::new();
    for (i, month) in prior.iter().enumerate() {
        for (code, amount) in month {
            out.entry(code.clone()).or_insert_with(|| vec![Decimal::ZERO; 12])[i] = round2(amount * factor);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Budget against actual
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Variance {
    pub budget: Decimal,
    pub actual: Decimal,
    /// Actual minus budget.
    pub variance: Decimal,
    /// Variance as a share of the budget, `None` when nothing was budgeted.
    pub variance_pct: Option<Decimal>,
    /// Worse than planned: income or profit below budget, a cost above it.
    pub adverse: bool,
}

impl Variance {
    fn new(budget: Decimal, actual: Decimal, income: bool) -> Self {
        let variance = actual - budget;
        let variance_pct = (!budget.is_zero()).then(|| (variance * Decimal::ONE_HUNDRED / budget.abs()).round_dp(1));
        let adverse = if income { variance < Decimal::ZERO } else { variance > Decimal::ZERO };
        Self { budget, actual, variance, variance_pct, adverse }
    }
}

#[derive(Serialize, Debug)]
pub struct Line {
    pub code: String,
    pub name: String,
    /// The role account it is, which has a name of its own in every language (`accountName` in the web app).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<&'static str>,
    pub group: &'static str,
    #[serde(flatten)]
    pub v: Variance,
}

/// Budget against actual for the months `range` of the year, for every account with either.
/// `account` gives an account's name, role, P&L group and whether it is income (`None`: not a P&L account).
fn compare(
    budget: &BTreeMap<String, Vec<Decimal>>,
    actual: &[BTreeMap<String, Decimal>],
    range: Range<usize>,
    account: impl Fn(&str) -> Option<(String, Option<&'static str>, &'static str, bool)>,
) -> Vec<Line> {
    let mut sums: BTreeMap<&str, (Decimal, Decimal)> = BTreeMap::new();
    for (code, months) in budget {
        sums.entry(code).or_default().0 += months[range.clone()].iter().sum::<Decimal>();
    }
    for month in &actual[range] {
        for (code, amount) in month {
            sums.entry(code).or_default().1 += amount;
        }
    }
    sums.into_iter()
        .filter(|(_, (b, a))| !b.is_zero() || !a.is_zero())
        .filter_map(|(code, (b, a))| {
            let (name, role, group, income) = account(code)?;
            Some(Line { code: code.to_string(), name, role, group, v: Variance::new(b, a, income) })
        })
        .collect()
}

/// Group subtotals and the profit lines, like the P&L.
fn totals(lines: &[Line]) -> BTreeMap<&'static str, Variance> {
    let sum = |g: &str| {
        lines
            .iter()
            .filter(|l| l.group == g)
            .fold((Decimal::ZERO, Decimal::ZERO), |(b, a), l| (b + l.v.budget, a + l.v.actual))
    };
    let [rev, cos, opex, other, tax] =
        ["revenue", "cost_of_sales", "operating_expenses", "other_income", "tax"].map(sum);
    let gross = (rev.0 - cos.0, rev.1 - cos.1);
    let pbt = (gross.0 - opex.0 + other.0, gross.1 - opex.1 + other.1);
    let net = (pbt.0 - tax.0, pbt.1 - tax.1);
    BTreeMap::from([
        ("revenue", Variance::new(rev.0, rev.1, true)),
        ("cost_of_sales", Variance::new(cos.0, cos.1, false)),
        ("gross_profit", Variance::new(gross.0, gross.1, true)),
        ("operating_expenses", Variance::new(opex.0, opex.1, false)),
        ("other_income", Variance::new(other.0, other.1, true)),
        ("profit_before_tax", Variance::new(pbt.0, pbt.1, true)),
        ("tax", Variance::new(tax.0, tax.1, false)),
        ("net_profit", Variance::new(net.0, net.1, true)),
    ])
}

/// Months of the year a view covers, for month index `m` (0-based).
fn view_range(view: &str, m: usize) -> Range<usize> {
    match view {
        "month" => m..m + 1,
        "quarter" => m / 3 * 3..m / 3 * 3 + 3,
        "year" => 0..12,
        _ => 0..m + 1, // ytd
    }
}

/// The current month's index in the year starting on `start`, clamped to the year.
fn current_month(start: Date, today: Date) -> usize {
    (0..12).rev().find(|i| month_range(start, *i).0 <= today).unwrap_or(0)
}

fn report(books: &Books, b: &Stored, basis: Basis, view: &str, month: Option<usize>, filter: Option<&Filter>) -> Value {
    let actual = actuals(books, &months_of(b.start), basis, filter);
    let m = month.unwrap_or_else(|| current_month(b.start, invoices::today()));
    let range = view_range(view, m);
    let account = |code: &str| {
        let a = books.account(code);
        let group = ledger::pl_group(&a)?;
        Some((a.name, a.role, group, a.kind == AccountType::Income))
    };
    let lines = compare(&b.data.lines, &actual, range.clone(), account);
    let monthly: Vec<Value> = (0..12)
        .map(|i| {
            let t = totals(&compare(&b.data.lines, &actual, i..i + 1, account));
            json!({ "month": month_range(b.start, i).0.to_string()[..7].to_string(), "revenue": t["revenue"], "net_profit": t["net_profit"] })
        })
        .collect();
    json!({
        "budget": { "id": b.id, "name": b.data.name, "start": b.start.to_string(), "is_default": b.is_default },
        "basis": basis, "view": view, "month": m + 1,
        "from": month_range(b.start, range.start).0.to_string(), "to": month_range(b.start, range.end - 1).1.to_string(),
        "totals": totals(&lines), "lines": lines, "monthly": monthly,
    })
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct BudgetIn {
    pub name: String,
    /// First day of the financial year (default: the current one).
    pub start: Option<String>,
    pub is_default: bool,
    pub lines: BTreeMap<String, Vec<Decimal>>,
    /// Fill the budget from last year's actuals changed by this percentage (ignores `lines`).
    pub from_actuals_percent: Option<Decimal>,
    /// A tracking dimension value the budget is for (B115).
    pub value_id: Option<Uuid>,
}

/// Checks the input and returns the year start and the lines to store (all-zero lines dropped). `kept`: the start the
/// budget has, which stays valid when the financial years change after it.
async fn validate(st: &AppState, ctx: &CompanyCtx, req: &mut BudgetIn, kept: Option<Date>) -> AppResult<Date> {
    let chart = chart(st, ctx).await?;
    let years = ledger::years(st, ctx).await?;
    let mut e = Errors::default();
    req.name = req.name.trim().to_string();
    e.text("name", &req.name, 1, 100);
    let start = match req.start.as_deref() {
        None => years.start(invoices::today()),
        Some(s) => match v::parse_date(s) {
            Some(d) if kept == Some(d) || years.starts_on(d) => d,
            Some(_) => {
                e.add("start", "not_year_start");
                invoices::today()
            }
            None => {
                e.add("start", "invalid_date");
                invoices::today()
            }
        },
    };
    if let Some(p) = req.from_actuals_percent {
        e.decimal("from_actuals_percent", p, Decimal::from(-100), Decimal::from(1000), 2);
    }
    if req.lines.len() > 300 {
        e.add("lines", "too_many");
    }
    let limit = Decimal::from(1_000_000_000_000i64);
    for (code, months) in &req.lines {
        if !chart.get(code).is_some_and(|a| ledger::pl_group(a).is_some()) {
            e.add(format!("lines.{code}"), "invalid_account");
        } else if months.len() != 12 {
            e.add(format!("lines.{code}"), "twelve_months");
        } else {
            for (i, amount) in months.iter().enumerate() {
                e.decimal(&format!("lines.{code}.{i}"), *amount, -limit, limit, 2);
            }
        }
    }
    let all = crate::dimensions::load(st, ctx).await?;
    if req.value_id.is_some_and(|v| crate::dimensions::filter_of(&all, v).is_none()) {
        e.add("value_id", "invalid");
    }
    e.finish()?;
    req.lines.retain(|_, months| months.iter().any(|a| !a.is_zero()));
    Ok(start)
}

async fn save(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    start: Date,
    is_default: bool,
    data: &BudgetData,
    seen: Option<time::OffsetDateTime>,
) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    if seen.is_some() {
        v::hold_seen(&mut tx, "budgets", ctx.id, id, seen).await?;
    }
    // The first budget of a year is its default; a new default replaces the old one.
    let others: i64 =
        sqlx::query_scalar("SELECT count(*) FROM budgets WHERE company_id = $1 AND start_date = $2 AND id <> $3")
            .bind(ctx.id)
            .bind(start)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let is_default = is_default || others == 0;
    if is_default {
        sqlx::query(
            "UPDATE budgets SET is_default = false, updated_at = now() \
             WHERE company_id = $1 AND start_date = $2 AND id <> $3 AND is_default",
        )
        .bind(ctx.id)
        .bind(start)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO budgets (id, company_id, start_date, is_default, data) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (id) DO UPDATE SET start_date = EXCLUDED.start_date, is_default = EXCLUDED.is_default, \
         data = EXCLUDED.data, updated_at = now()",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(start)
    .bind(is_default)
    .bind(seal_doc(&ctx.dek, "budgets", id, data))
    .execute(&mut *tx)
    .await?;
    keep_defaults(&mut tx, ctx, id).await?;
    tx.commit().await?;
    Ok(())
}

/// Gives each year left without a default one of its budgets, the oldest but `changed`: the budget just saved as another
/// one than the default or for another year, or deleted.
async fn keep_defaults(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, changed: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE budgets SET is_default = true, updated_at = now() WHERE id IN ( \
             SELECT DISTINCT ON (start_date) id FROM budgets b WHERE company_id = $1 AND NOT EXISTS ( \
                 SELECT 1 FROM budgets d WHERE d.company_id = $1 AND d.start_date = b.start_date AND d.is_default) \
             ORDER BY start_date, id = $2, created_at)",
    )
    .bind(ctx.id)
    .bind(changed)
    .execute(tx)
    .await?;
    Ok(())
}

/// Creates a budget, optionally drafted from last year's actuals.
pub async fn create_budget(st: &AppState, ctx: &CompanyCtx, mut req: BudgetIn) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    let start = validate(st, ctx, &mut req, None).await?;
    if let Some(percent) = req.from_actuals_percent {
        let books = Books::load(st, ctx).await?;
        let s = ledger::settings(st, ctx).await?;
        let filter = req.value_id.and_then(|v| crate::dimensions::filter_of(&s.dimensions, v));
        let months = months_before(start, &ledger::years(st, ctx).await?);
        req.lines = from_actuals(&actuals(&books, &months, s.basis, filter.as_ref()), percent);
    }
    let id = Uuid::now_v7();
    let data = BudgetData { name: req.name, lines: req.lines, value_id: req.value_id };
    save(st, ctx, id, start, req.is_default, &data, None).await?;
    ctx.audit(&st.db, "budget.created", json!({ "budget_id": id })).await;
    Ok(id)
}

/// The budget to show when none is chosen: the one of the financial year of `today` while its twelve months last, else the
/// latest that covers `today`, the default of its year first; without one, another default, else any.
fn current<'a>(all: &'a [Stored], years: &ledger::Years, today: Date) -> Option<&'a Stored> {
    let covers = |b: &&Stored| b.start <= today && today < add_months(b.start, 12);
    let year = years.start(today);
    all.iter()
        .filter(covers)
        .max_by_key(|b| (b.start == year, b.start, b.is_default))
        .or_else(|| all.iter().find(|b| b.is_default))
        .or(all.first())
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let chart = chart(&st, &ctx).await?;
    let all = load_all(&st, &ctx).await?;
    let shown = current(&all, &ledger::years(&st, &ctx).await?, invoices::today()).map(|b| b.id);
    let json = |b: &Stored| {
        let mut out = b.to_json(&chart);
        out["current"] = json!(shown == Some(b.id));
        out
    };
    Ok(Json(all.iter().map(json).collect()))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<BudgetIn>) -> AppResult<Response> {
    let id = create_budget(&st, &ctx, req).await?;
    let b = load(&st, &ctx, id).await?;
    Ok((StatusCode::CREATED, Json(b.to_json(&chart(&st, &ctx).await?))).into_response())
}

async fn get_one(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let b = load(&st, &ctx, id).await?;
    Ok(Json(b.to_json(&chart(&st, &ctx).await?)))
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut req, seen): Edit<BudgetIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let kept = load(&st, &ctx, id).await?.start;
    req.from_actuals_percent = None;
    let start = validate(&st, &ctx, &mut req, Some(kept)).await?;
    let data = BudgetData { name: req.name, lines: req.lines, value_id: req.value_id };
    save(&st, &ctx, id, start, req.is_default, &data, seen).await?;
    ctx.audit(&st.db, "budget.updated", json!({ "budget_id": id })).await;
    let b = load(&st, &ctx, id).await?;
    Ok(Json(b.to_json(&chart(&st, &ctx).await?)))
}

async fn delete(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "budgets", ctx.id, id, v::version(&shown.updated_at)?).await?;
    let done = sqlx::query("DELETE FROM budgets WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if done == 0 {
        return Err(AppError::not_found());
    }
    keep_defaults(&mut tx, &ctx, id).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "budget.deleted", json!({ "budget_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    /// "month", "quarter", "ytd" (default) or "year".
    view: Option<String>,
    /// Month of the financial year, 1–12 (default: the current one).
    month: Option<usize>,
    basis: Option<Basis>,
}

async fn report_inner(st: &AppState, ctx: &CompanyCtx, b: &Stored, q: ReportQuery) -> AppResult<Value> {
    let view = q.view.unwrap_or_else(|| "ytd".into());
    if !["month", "quarter", "ytd", "year"].contains(&view.as_str()) {
        return Err(AppError::field("view", "invalid"));
    }
    if q.month.is_some_and(|m| !(1..=12).contains(&m)) {
        return Err(AppError::field("month", "out_of_range"));
    }
    let basis = match q.basis {
        Some(b) => b,
        None => ledger::settings(st, ctx).await?.basis,
    };
    let books = Books::load(st, ctx).await?;
    let filter = match b.data.value_id {
        Some(v) => Some(
            crate::dimensions::filter_of(&crate::dimensions::load(st, ctx).await?, v)
                .ok_or_else(AppError::not_found)?,
        ),
        None => None,
    };
    Ok(report(&books, b, basis, &view, q.month.map(|m| m - 1), filter.as_ref()))
}

async fn report_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ReportQuery>,
) -> AppResult<Json<Value>> {
    let b = load(&st, &ctx, id).await?;
    Ok(Json(report_inner(&st, &ctx, &b, q).await?))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/budgets", get(list).post(create))
        .route("/api/companies/{cid}/budgets/{id}", get(get_one).put(update).delete(delete))
        .route("/api/companies/{cid}/budgets/{id}/report", get(report_route))
}

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "budgets.data",
    aad: "budgets",
    select: "SELECT id, data FROM budgets WHERE company_id = $1",
    update: "UPDATE budgets SET data = $2 WHERE id = $1",
}];

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_budgets",
        description: "Budgets of the company: name, financial year start, whether it is the year's default, planned income, costs and profit.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || json!({ "type": "object", "properties": {} }),
    },
    Tool {
        name: "get_budget_vs_actual",
        description: "Budget against actual P&L by account with variances (adverse = income below or costs above plan). Defaults to the default budget of the current financial year, year to date.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            json!({ "type": "object", "properties": {
                "budget_id": { "type": "string" },
                "view": { "type": "string", "enum": ["month", "quarter", "ytd", "year"] },
                "month": { "type": "integer", "description": "month of the financial year, 1-12 (default: current)" }
            } })
        },
    },
    Tool {
        name: "create_budget_from_actuals",
        description: "Create a budget for a financial year from the previous year's monthly actuals, every amount changed by a percentage (e.g. 10 for +10%, -5 for -5%). The user can edit it afterwards.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            json!({ "type": "object", "properties": {
                "name": { "type": "string" },
                "percent": { "type": "string", "description": "change against last year, e.g. \"10\"" },
                "year_start": { "type": "string", "description": "first day of the financial year, YYYY-MM-DD (default: current year)" }
            }, "required": ["name", "percent"] })
        },
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_budgets" => {
                let chart = chart(st, ctx).await?;
                let list: Vec<Value> = load_all(st, ctx)
                    .await?
                    .iter()
                    .map(|b| {
                        let mut j = b.to_json(&chart);
                        j.as_object_mut().expect("object").remove("lines");
                        j
                    })
                    .collect();
                Ok((json!(list), None))
            }
            "get_budget_vs_actual" => {
                let all = load_all(st, ctx).await?;
                let id = input["budget_id"].as_str().and_then(|s| s.parse::<Uuid>().ok());
                let b = match id {
                    Some(id) => all.iter().find(|b| b.id == id),
                    None => current(&all, &ledger::years(st, ctx).await?, invoices::today()),
                };
                let Some(b) = b else { return Ok((json!({ "error": "no budget yet" }), None)) };
                let q = ReportQuery {
                    view: input["view"].as_str().map(str::to_string),
                    month: input["month"].as_u64().and_then(|m| usize::try_from(m).ok()),
                    basis: None,
                };
                Ok((report_inner(st, ctx, b, q).await?, None))
            }
            _ => {
                let percent = match &input["percent"] {
                    Value::String(s) => s.trim().trim_end_matches('%').parse().ok(),
                    Value::Number(n) => n.to_string().parse().ok(),
                    _ => None,
                };
                let req = BudgetIn {
                    name: input["name"].as_str().unwrap_or("Budget").to_string(),
                    start: input["year_start"].as_str().map(str::to_string),
                    is_default: false,
                    lines: BTreeMap::new(),
                    from_actuals_percent: Some(percent.ok_or_else(|| AppError::field("percent", "invalid"))?),
                    value_id: None,
                };
                let id = create_budget(st, ctx, req).await?;
                let summary =
                    format!("Budget “{}” created from last year's actuals", input["name"].as_str().unwrap_or("Budget"));
                let link = Some(format!("/c/{}/accounting?tab=budgets&budget={id}", ctx.id));
                Ok((json!({ "budget_id": id }), Some(ChatAction { tool: name.into(), ok: true, summary, link })))
            }
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn months_wrap_years() {
        assert_eq!(add_months(date!(2026 - 11 - 15), 3), date!(2027 - 02 - 01));
        assert_eq!(add_months(date!(2026 - 01 - 01), -12), date!(2025 - 01 - 01));
        assert_eq!(month_range(date!(2026 - 04 - 01), 11), (date!(2027 - 03 - 01), date!(2027 - 03 - 31)));
        assert_eq!(current_month(date!(2026 - 04 - 01), date!(2026 - 12 - 10)), 8);
        assert_eq!(current_month(date!(2027 - 04 - 01), date!(2026 - 12 - 10)), 0);
        assert_eq!(view_range("quarter", 4), 3..6);
        assert_eq!(view_range("ytd", 4), 0..5);
        // A first Tax Period from 15 March.
        assert_eq!(month_range(date!(2026 - 03 - 15), 0), (date!(2026 - 03 - 15), date!(2026 - 03 - 31)));
        assert_eq!(month_range(date!(2026 - 03 - 15), 1), (date!(2026 - 04 - 01), date!(2026 - 04 - 30)));
    }

    /// The months with days, each by its place in the budget: all of a year of twelve months, the six of January to June
    /// 2026 in the second half of a budget from July, the last twelve of a first year of sixteen, and the days of 2026
    /// before a first Tax Period from 15 March.
    #[test]
    fn a_budget_takes_the_months_of_the_year_before() {
        let taken = |start: Date, years: &ledger::Years| -> Vec<(usize, Date, Date)> {
            let all = months_before(start, years).into_iter().enumerate();
            all.filter(|(_, (from, to))| from <= to).map(|(i, (from, to))| (i, from, to)).collect()
        };
        let ends = |t: &[(usize, Date, Date)]| (t.len(), t[0].1, t[t.len() - 1].2);
        let whole = taken(date!(2026 - 01 - 01), &ledger::Years::ending(12));
        assert_eq!(ends(&whole), (12, date!(2025 - 01 - 01), date!(2025 - 12 - 31)));
        let moved = ledger::Years::with(6, None, &[(date!(2026 - 01 - 01), date!(2026 - 06 - 30))]);
        let half = taken(date!(2026 - 07 - 01), &moved);
        assert_eq!(half[0], (6, date!(2026 - 01 - 01), date!(2026 - 01 - 31)));
        assert_eq!(ends(&half), (6, date!(2026 - 01 - 01), date!(2026 - 06 - 30)));
        let long = ledger::Years::with(12, Some((date!(2025 - 09 - 01), date!(2026 - 12 - 31))), &[]);
        let last = taken(date!(2027 - 01 - 01), &long);
        assert_eq!(ends(&last), (12, date!(2026 - 01 - 01), date!(2026 - 12 - 31)));
        // July 2026 to June 2027, the last twelve of a year of eighteen: calendar 2025, not that year's own first half.
        let eighteen = ledger::Years::with(6, None, &[(date!(2026 - 01 - 01), date!(2027 - 06 - 30))]);
        let second = taken(date!(2026 - 07 - 01), &eighteen);
        assert_eq!(second[0], (0, date!(2025 - 07 - 01), date!(2025 - 07 - 31)));
        assert_eq!((second.len(), second[11]), (12, (11, date!(2025 - 06 - 01), date!(2025 - 06 - 30))));
        let first = ledger::Years::with(12, Some((date!(2026 - 03 - 15), date!(2026 - 12 - 31))), &[]);
        assert_eq!(
            taken(date!(2026 - 03 - 15), &first),
            [
                (0, date!(2026 - 03 - 01), date!(2026 - 03 - 14)),
                (10, date!(2026 - 01 - 01), date!(2026 - 01 - 31)),
                (11, date!(2026 - 02 - 01), date!(2026 - 02 - 28))
            ]
        );
    }

    /// A first year from September 2025 to December 2026 with a default budget from its start and one for 2026: the
    /// first is shown while its twelve months last, then the second. A new year end shows the new year's budget at once.
    #[test]
    fn the_budget_shown_covers_today() {
        let budget = |id: u128, start: Date| Stored {
            id: Uuid::from_u128(id),
            start,
            is_default: true,
            data: BudgetData::default(),
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let shown = |all: &[Stored], years: &ledger::Years, today: Date| {
            current(all, years, today).map(|b| b.id.as_u128()).unwrap_or_default()
        };
        let long = ledger::Years::with(12, Some((date!(2025 - 09 - 01), date!(2026 - 12 - 31))), &[]);
        let two = [budget(2, date!(2026 - 01 - 01)), budget(1, date!(2025 - 09 - 01))];
        assert_eq!(shown(&two, &long, date!(2026 - 08 - 31)), 1);
        assert_eq!(shown(&two, &long, date!(2026 - 09 - 01)), 2);
        assert_eq!(shown(&two, &long, date!(2026 - 12 - 15)), 2);
        assert_eq!(shown(&two, &long, date!(2027 - 02 - 01)), 2, "none covers it: the latest default");
        let june = ledger::Years::with(6, None, &[(date!(2026 - 01 - 01), date!(2026 - 06 - 30))]);
        let moved = [budget(2, date!(2026 - 07 - 01)), budget(1, date!(2026 - 01 - 01))];
        assert_eq!(shown(&moved, &june, date!(2026 - 12 - 15)), 2);
        // A year left without a default still comes before the default of another year.
        let mut left = [budget(2, date!(2026 - 01 - 01)), budget(1, date!(2025 - 01 - 01))];
        left[0].is_default = false;
        assert_eq!(shown(&left, &ledger::Years::ending(12), date!(2026 - 12 - 15)), 2);
        let mut other = [budget(1, date!(2026 - 01 - 01))];
        other[0].is_default = false;
        assert_eq!((shown(&other, &june, date!(2026 - 12 - 15)), shown(&[], &june, date!(2026 - 12 - 15))), (1, 0));
    }

    #[test]
    fn variance_direction_depends_on_income_or_cost() {
        let sales = Variance::new(d("1000"), d("900"), true);
        assert_eq!((sales.variance, sales.variance_pct, sales.adverse), (d("-100"), Some(d("-10.0")), true));
        let rent = Variance::new(d("500"), d("550"), false);
        assert_eq!((rent.variance, rent.variance_pct, rent.adverse), (d("50"), Some(d("10.0")), true));
        let unplanned = Variance::new(Decimal::ZERO, d("20"), false);
        assert_eq!((unplanned.variance_pct, unplanned.adverse), (None, true));
    }

    #[test]
    fn budget_against_actual_by_period() {
        let mut budget = BTreeMap::new();
        budget.insert("4000".to_string(), vec![d("100"); 12]);
        budget.insert("6100".to_string(), vec![d("30"); 12]);
        let mut actual = vec![BTreeMap::new(); 12];
        for (i, month) in actual.iter_mut().enumerate().take(3) {
            month.insert("4000".to_string(), d("120"));
            month.insert("6100".to_string(), d("30"));
            if i == 2 {
                month.insert("6900".to_string(), d("15")); // marketing, not budgeted
            }
        }
        let account = |code: &str| match code {
            "4000" => Some(("Sales".to_string(), None, "revenue", true)),
            "6100" => Some(("Rent".to_string(), None, "operating_expenses", false)),
            "6900" => Some(("Marketing".to_string(), None, "operating_expenses", false)),
            _ => None,
        };
        let ytd = compare(&budget, &actual, 0..3, account);
        assert_eq!(ytd.iter().map(|l| l.code.as_str()).collect::<Vec<_>>(), ["4000", "6100", "6900"]);
        assert_eq!((ytd[0].v.budget, ytd[0].v.actual, ytd[0].v.adverse), (d("300"), d("360"), false));
        assert!(ytd[2].v.adverse);
        let t = totals(&ytd);
        // Profit: budget 300 − 90 = 210, actual 360 − 105 = 255.
        assert_eq!(
            (t["net_profit"].budget, t["net_profit"].actual, t["net_profit"].adverse),
            (d("210"), d("255"), false)
        );
        assert_eq!(t["operating_expenses"].variance, d("15"));

        let drafted = from_actuals(&actual, d("10"));
        assert_eq!(drafted["4000"][0], d("132.00"));
        assert_eq!(drafted["6900"], [vec![Decimal::ZERO; 2], vec![d("16.50")], vec![Decimal::ZERO; 9]].concat());
    }
}
