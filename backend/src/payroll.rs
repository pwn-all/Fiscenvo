//! Payroll: employees, monthly runs, WPS salary information files (SIF) and end-of-service gratuity.
//! Salaries are sensitive, so every route and tool requires Admin or Owner. Records are encrypted
//! with the company key like all business data.
//!
//! Formats and rules (see docs/PAYROLL.md for sources and what could not be verified):
//! - SIF: comma-separated EDR lines (one per employee) and one SCR control line last; file name
//!   `<employer id><YYMMDDHHMMSS>.SIF` matching the SCR date and time.
//! - Gratuity (Federal Decree-Law No. 33 of 2021, Art. 51): last basic wage; 21 days per year for the
//!   first five years and 30 days per further year; part-years pro rata; nothing before one year;
//!   unpaid absence excluded; capped at two years' wage; a day's wage is the monthly basic / 30.
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Month, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::ledger::{Basis, PostLine, Posting, acct};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

mod import;

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct EmployeeData {
    pub name: String,
    pub emirates_id: Option<String>,
    /// MOHRE person (labour card) number used as the employee ID in WPS files.
    pub person_id: String,
    pub nationality: String,
    pub designation: Option<String>,
    /// For attendance reports by department.
    pub department: Option<String>,
    pub joining_date: String,
    pub end_date: Option<String>,
    /// CBUAE routing code (9 digits) of the bank or exchange house that pays the employee.
    pub routing_code: String,
    /// IBAN, or the salary card number for employees paid through an exchange house.
    pub iban: String,
    pub basic: Decimal,
    pub housing: Decimal,
    pub transport: Decimal,
    pub other_allowances: Decimal,
    pub notes: Option<String>,
    /// Custom fields (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
}

fn digits(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

impl EmployeeData {
    pub(crate) fn normalize(&mut self) {
        self.emirates_id = self.emirates_id.take().map(|x| v::compact_upper(&x)).filter(|x| !x.is_empty());
        self.person_id = v::compact_upper(&self.person_id);
        self.routing_code = v::compact_upper(&self.routing_code);
        self.iban = v::compact_upper(&self.iban);
        self.nationality = self.nationality.to_ascii_uppercase();
    }

    /// Contractual fixed monthly pay: basic plus fixed allowances.
    pub fn fixed(&self) -> Decimal {
        self.basic + self.housing + self.transport + self.other_allowances
    }

    /// The person as People (HR) keeps them, without the pay (docs/PEOPLE.md): the labour card number may
    /// come later, once the work permit is issued.
    pub(crate) fn check_person(&self, e: &mut Errors) {
        e.text("name", &self.name, 1, 200);
        e.opt("emirates_id", &self.emirates_id, |x| digits(x, 15, 15) && x.starts_with("784"), "invalid");
        if !self.person_id.is_empty() && !digits(&self.person_id, 1, 14) {
            e.add("person_id", "invalid");
        }
        if !v::is_country(&self.nationality) {
            e.add("nationality", "invalid");
        }
        e.opt_text("designation", &self.designation, 120);
        e.opt_text("department", &self.department, 120);
        let joining = v::parse_date(&self.joining_date);
        if joining.is_none() {
            e.add("joining_date", if self.joining_date.is_empty() { "required" } else { "invalid_date" });
        }
        if let Some(end) = &self.end_date {
            match (v::parse_date(end), joining) {
                (None, _) => e.add("end_date", "invalid_date"),
                (Some(end), Some(join)) if end < join => e.add("end_date", "before_joining"),
                _ => {}
            }
        }
    }

    /// Everything a pay run and the WPS file need. An employee People added without pay fails it.
    pub(crate) fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        self.check_person(&mut e);
        if self.person_id.is_empty() {
            e.add("person_id", "required");
        }
        if !digits(&self.routing_code, 9, 9) {
            e.add("routing_code", if self.routing_code.is_empty() { "required" } else { "invalid" });
        }
        // Salary cards of exchange houses are not IBANs: accept 14-16 digit card numbers too.
        if !(v::is_iban(&self.iban) || digits(&self.iban, 14, 16)) {
            e.add("iban", if self.iban.is_empty() { "required" } else { "invalid_iban" });
        }
        let max = Decimal::from(10_000_000);
        e.decimal("basic", self.basic, Decimal::new(1, 2), max, 2);
        e.decimal("housing", self.housing, Decimal::ZERO, max, 2);
        e.decimal("transport", self.transport, Decimal::ZERO, max, 2);
        e.decimal("other_allowances", self.other_allowances, Decimal::ZERO, max, 2);
        e.opt_text("notes", &self.notes, 2000);
        e.finish()
    }

    pub(crate) fn active_in(&self, start: Date, end: Date) -> Option<(Date, Date)> {
        let join = v::parse_date(&self.joining_date)?;
        let leave = self.end_date.as_deref().and_then(v::parse_date);
        let (from, to) = (join.max(start), leave.map_or(end, |l| l.min(end)));
        (from <= to).then_some((from, to))
    }
}

/// Employer WPS details.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PayrollSettings {
    /// MOHRE establishment ID (the "Employer Unique ID" of the SCR record), up to 13 digits.
    pub employer_id: String,
    /// CBUAE routing code of the bank the salaries are paid from.
    pub routing_code: String,
    /// Optional reference printed in the SCR record (some banks require one).
    pub reference: Option<String>,
    /// Ledger account the salaries are paid from (default 1010 Bank).
    pub payment_account: Option<String>,
    /// Saved column mappings for importing registers from other payroll systems.
    pub import_presets: Vec<import::Preset>,
}

impl PayrollSettings {
    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if !digits(&self.employer_id, 1, 13) {
            e.add("employer_id", if self.employer_id.is_empty() { "required" } else { "invalid" });
        }
        if !digits(&self.routing_code, 9, 9) {
            e.add("routing_code", if self.routing_code.is_empty() { "required" } else { "invalid" });
        }
        e.opt_text("reference", &self.reference, 35);
        if let Some(r) = &self.reference {
            if r.chars().any(|c| c == ',' || c.is_control()) {
                e.add("reference", "invalid");
            }
        }
        e.opt("payment_account", &self.payment_account, |a| digits(a, 4, 6), "invalid");
        e.finish()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RunLine {
    pub employee_id: Uuid,
    pub name: String,
    pub nationality: String,
    pub person_id: String,
    pub routing_code: String,
    pub iban: String,
    pub basic: Decimal,
    /// Contractual fixed monthly pay (basic and fixed allowances).
    pub fixed: Decimal,
    /// Overtime, bonus, commission.
    pub variable: Decimal,
    pub deductions: Decimal,
    /// Unpaid leave days in the period.
    pub leave_days: u32,
    /// Pay period inside the salary month (shorter for joiners and leavers).
    pub start: String,
    pub end: String,
    /// Imported runs: the fixed pay as the payroll system paid it (already pro rata and net of unpaid
    /// leave), used instead of the computed share.
    pub paid_fixed: Option<Decimal>,
    /// Employer costs on top of pay (e.g. pension contributions), booked as salary cost and accrued.
    pub employer_costs: Decimal,
    /// What approved attendance timesheets added to this line (docs/ATTENDANCE.md "Payroll").
    pub attendance: Option<Applied>,
}

/// Amounts approved timesheets added to a run line, kept so they can be taken back out exactly.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Applied {
    pub timesheets: Vec<Uuid>,
    pub months: Vec<String>,
    /// Overtime, night, rest-day and public-holiday work (added to `variable`).
    pub overtime: Decimal,
    /// Half-pay sick and maternity days (added to `deductions`).
    pub deductions: Decimal,
    /// Unpaid leave and unpaid absence days (added to `leave_days`).
    pub unpaid_days: u32,
    /// The hours behind the amounts, in minutes.
    pub overtime_minutes: u32,
    pub half_pay_days: u32,
}

/// What a line's approved timesheets suggest (Decree-Law 33/2021: overtime Art. 19, holidays Art. 28, sick
/// pay Art. 31, maternity Art. 30). Half-pay days take half a day's wage off, a day being the fixed monthly
/// wage / 30 (the "wage" of those articles includes allowances, unlike the basic wage of overtime).
fn suggest(line: &RunLine, sheets: &[&crate::attendance::Sheet], rates: &crate::attendance::calc::Rates) -> Applied {
    let mut a = Applied::default();
    for s in sheets {
        let t = &s.data.totals;
        a.timesheets.push(s.id);
        a.months.push(month_key(s.month));
        a.overtime += crate::attendance::calc::overtime_pay(t, rates, line.basic, line.fixed, s.data.overtime_exempt);
        a.deductions += round2(line.fixed * Decimal::from(t.half_pay_days) / Decimal::from(60));
        a.unpaid_days += t.unpaid_leave_days + t.absent_days;
        a.overtime_minutes += t.overtime + t.night + t.rest_day + t.holiday;
        a.half_pay_days += t.half_pay_days;
    }
    a
}

impl RunLine {
    fn period(&self) -> (Date, Date) {
        let start = v::parse_date(&self.start).expect("validated run line");
        let end = v::parse_date(&self.end).expect("validated run line");
        (start, end)
    }

    pub fn days(&self) -> u32 {
        let (s, e) = self.period();
        ((e - s).whole_days() + 1) as u32
    }

    /// Fixed pay for the days worked: pro rata to the calendar days of the month, minus unpaid leave.
    pub fn fixed_paid(&self) -> Decimal {
        if let Some(paid) = self.paid_fixed {
            return paid;
        }
        let (s, _) = self.period();
        let month_days = Decimal::from(month_bounds(s).1.day());
        let paid_days = Decimal::from(self.days().saturating_sub(self.leave_days));
        round2(self.fixed * paid_days / month_days)
    }

    pub fn gross(&self) -> Decimal {
        self.fixed_paid() + self.variable
    }

    pub fn net(&self) -> Decimal {
        self.gross() - self.deductions
    }

    /// The SIF has no deduction field: deductions come off the variable part first, then the fixed.
    pub fn sif_amounts(&self) -> (Decimal, Decimal) {
        let variable = (self.variable - self.deductions).max(Decimal::ZERO);
        let fixed = self.fixed_paid() - (self.deductions - self.variable).max(Decimal::ZERO);
        (fixed, variable)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct RunData {
    pub lines: Vec<RunLine>,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    pub paid_on: Option<String>,
    pub paid_by: Option<String>,
    /// Ledger account the run was paid from, kept so a later change of the payroll account moves no old payment.
    pub paid_from: Option<String>,
    /// "imported" when the run came from an external payroll system's register.
    pub source: Option<String>,
}

struct Run {
    id: Uuid,
    month: Date,
    status: String,
    data: RunData,
    /// The version this copy was read at: a save over a newer one is a conflict.
    updated_at: OffsetDateTime,
}

impl Run {
    fn to_json(&self) -> Value {
        let (gross, deductions, net) = totals(&self.data.lines);
        json!({
            "id": self.id, "month": month_key(self.month), "status": self.status,
            "lines": self.data.lines.iter().map(|l| {
                let mut o = serde_json::to_value(l).expect("serialises");
                o["days"] = json!(l.days());
                o["fixed_paid"] = json!(l.fixed_paid());
                o["gross"] = json!(l.gross());
                o["net"] = json!(l.net());
                o
            }).collect::<Vec<_>>(),
            "totals": { "employees": self.data.lines.len(), "gross": gross, "deductions": deductions, "net": net },
            "approved_by": self.data.approved_by, "approved_at": self.data.approved_at,
            "paid_on": self.data.paid_on, "paid_by": self.data.paid_by, "source": self.data.source,
            "employer_costs": round2(self.data.lines.iter().map(|l| l.employer_costs).sum()),
        })
    }

    fn summary(&self) -> Value {
        let (gross, deductions, net) = totals(&self.data.lines);
        json!({ "id": self.id, "month": month_key(self.month), "status": self.status, "employees": self.data.lines.len(),
                "gross": gross, "deductions": deductions, "net": net, "paid_on": self.data.paid_on, "source": self.data.source })
    }
}

fn totals(lines: &[RunLine]) -> (Decimal, Decimal, Decimal) {
    let gross: Decimal = lines.iter().map(RunLine::gross).sum();
    let deductions: Decimal = lines.iter().map(|l| l.deductions).sum();
    (round2(gross), round2(deductions), round2(gross - deductions))
}

// ---------------------------------------------------------------------------
// Dates and gratuity
// ---------------------------------------------------------------------------

/// First and last day of the month containing `d`.
pub fn month_bounds(d: Date) -> (Date, Date) {
    let first = d.replace_day(1).expect("day 1 exists");
    let next = if first.month() == Month::December {
        Date::from_calendar_date(first.year() + 1, Month::January, 1)
    } else {
        Date::from_calendar_date(first.year(), first.month().next(), 1)
    }
    .expect("valid date");
    (first, next.previous_day().expect("valid date"))
}

fn month_key(d: Date) -> String {
    format!("{:04}-{:02}", d.year(), u8::from(d.month()))
}

fn parse_month(s: &str) -> Option<Date> {
    v::parse_date(&format!("{s}-01"))
}

fn uae_now() -> OffsetDateTime {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4))
}

/// End-of-service gratuity for `basic` monthly wage and the service between `joining` and `as_of`
/// (inclusive), minus unpaid leave days. `statutory`: apply the one-year minimum (the legal
/// entitlement); otherwise the pro-rata accrual used for the accounting provision.
/// Returns (years of service, amount).
pub fn gratuity(basic: Decimal, joining: Date, as_of: Date, unpaid_days: u32, statutory: bool) -> (Decimal, Decimal) {
    let zero = round2(Decimal::ZERO);
    if as_of < joining {
        return (zero, zero);
    }
    let days = ((as_of - joining).whole_days() + 1 - i64::from(unpaid_days)).max(0);
    let years = Decimal::from(days) / Decimal::from(365);
    if statutory && years < Decimal::ONE {
        return (round2(years), zero);
    }
    let five = Decimal::from(5);
    let day_wage = basic / Decimal::from(30);
    let amount =
        day_wage * (Decimal::from(21) * years.min(five) + Decimal::from(30) * (years - five).max(Decimal::ZERO));
    (round2(years), round2(amount.min(basic * Decimal::from(24))))
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

pub(crate) struct Employee {
    pub(crate) id: Uuid,
    pub(crate) data: EmployeeData,
}

impl Employee {
    fn to_json(&self) -> Value {
        let mut o = serde_json::to_value(&self.data).expect("serialises");
        o["id"] = json!(self.id);
        o["fixed_monthly"] = json!(self.data.fixed());
        o["payroll_ready"] = json!(self.data.validate().is_ok());
        o
    }
}

pub(crate) async fn load_employees(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Employee>> {
    let rows = sqlx::query("SELECT id, data FROM employees WHERE company_id = $1 ORDER BY created_at")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let mut all = rows
        .iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Employee { id, data: open_doc(&ctx.dek, "employees", id, r.get::<Vec<u8>, _>("data").as_slice())? })
        })
        .collect::<AppResult<Vec<_>>>()?;
    all.sort_by_key(|e| e.data.name.to_lowercase());
    Ok(all)
}

pub(crate) async fn load_employee(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Employee> {
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM employees WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(Employee { id, data: open_doc(&ctx.dek, "employees", id, &data)? })
}

fn decode_run(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Run> {
    let id: Uuid = r.get("id");
    Ok(Run {
        id,
        month: r.get("month"),
        status: r.get("status"),
        data: open_doc(&ctx.dek, "payroll_runs", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        updated_at: r.get("updated_at"),
    })
}

async fn load_runs(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Run>> {
    let rows = sqlx::query(
        "SELECT id, month, status, data, updated_at FROM payroll_runs WHERE company_id = $1 ORDER BY month DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode_run(ctx, r)).collect()
}

/// Every run line with its month (first day) and the run's status, for custom reports. Admins only.
pub(crate) async fn report_lines(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Date, String, RunLine)>> {
    ctx.require(Role::Admin)?;
    Ok(load_runs(st, ctx)
        .await?
        .into_iter()
        .flat_map(|r| r.data.lines.into_iter().map(move |l| (r.month, r.status.clone(), l)))
        .collect())
}

async fn load_run(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Run> {
    let r =
        sqlx::query("SELECT id, month, status, data, updated_at FROM payroll_runs WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    decode_run(ctx, &r)
}

/// Saves a run that was `from` when loaded. A run replaced or changed meanwhile (an import replacing a
/// draft, a second approval, an edit saved while it was being approved) is a conflict, never a silent success.
async fn save_run(st: &AppState, ctx: &CompanyCtx, run: &Run, from: &str) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_run_in(&mut tx, ctx, run, from).await?;
    tx.commit().await?;
    Ok(())
}

async fn save_run_in(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, run: &Run, from: &str) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE payroll_runs SET status = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND status = $5 AND updated_at = $6",
    )
    .bind(run.id)
    .bind(ctx.id)
    .bind(&run.status)
    .bind(seal_doc(&ctx.dek, "payroll_runs", run.id, &run.data))
    .bind(from)
    .bind(run.updated_at)
    .execute(conn)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("run_changed", "This payroll run was changed or replaced meanwhile; reload it"));
    }
    Ok(())
}

/// A draft run an expense claim can be paid with, and (when given) an employee on it. The run stays locked
/// until the caller's transaction ends: an approval waits for it, or is seen here once committed.
pub(crate) async fn ensure_draft_run(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    employee: Option<Uuid>,
) -> AppResult<()> {
    let r = sqlx::query(
        "SELECT id, month, status, data, updated_at FROM payroll_runs WHERE id = $1 AND company_id = $2 FOR SHARE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::field("run_id", "not_found"))?;
    let run = decode_run(ctx, &r)?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft payroll run can take or give back a claim"));
    }
    if employee.is_some_and(|e| !run.data.lines.iter().any(|l| l.employee_id == e)) {
        return Err(AppError::field("employee_id", "not_in_run"));
    }
    Ok(())
}

/// The run with the expense claims it reimburses (paid with it, outside the WPS file).
async fn run_json(st: &AppState, ctx: &CompanyCtx, run: &Run) -> AppResult<Value> {
    let mut j = run.to_json();
    let claims = crate::claims::for_run(st, ctx, run.id).await?;
    let total: Decimal = claims.iter().filter_map(|c| c["amount"].as_str()?.parse::<Decimal>().ok()).sum();
    j["reimbursements"] = json!(claims);
    j["totals"]["reimbursements"] = json!(round2(total));
    if run.status == "draft" && !imported(run) {
        let suggested = attendance_suggestions(st, ctx, run, &load_runs(st, ctx).await?).await?;
        j["attendance"] =
            json!(suggested.into_iter().map(|(e, a)| json!({ "employee_id": e, "suggested": a })).collect::<Vec<_>>());
    }
    Ok(j)
}

/// An imported run pays what the external payroll system paid (`paid_fixed`, net of its unpaid leave): attendance
/// is not added to it, or unpaid days would reach the WPS file and the gratuity without reducing the pay.
fn imported(run: &Run) -> bool {
    run.data.source.as_deref() == Some("imported")
}

/// Per employee of a draft run, what their approved timesheets up to the run's month suggest, leaving out the
/// timesheets another of `runs` took. Nothing is added until an admin applies it.
async fn attendance_suggestions(
    st: &AppState,
    ctx: &CompanyCtx,
    run: &Run,
    runs: &[Run],
) -> AppResult<Vec<(Uuid, Applied)>> {
    let (sheets, rates) = crate::attendance::approved_until(st, ctx, run.month).await?;
    if sheets.is_empty() {
        return Ok(Vec::new());
    }
    let taken: Vec<Uuid> = runs
        .iter()
        .filter(|r| r.id != run.id)
        .flat_map(|r| r.data.lines.iter().filter_map(|l| l.attendance.as_ref()).flat_map(|a| a.timesheets.clone()))
        .collect();
    Ok(run
        .data
        .lines
        .iter()
        .filter_map(|l| {
            let mine: Vec<&crate::attendance::Sheet> =
                sheets.iter().filter(|s| s.employee_id == l.employee_id && !taken.contains(&s.id)).collect();
            (!mine.is_empty()).then(|| (l.employee_id, suggest(l, &mine, &rates)))
        })
        .collect())
}

/// Whether a payroll run took this approved timesheet's figures (it is then not reopened).
/// Locks every run until the caller's transaction ends, so `post_attendance` waits for a reopening (and the
/// reverse): ordered as it locks them.
pub(crate) async fn uses_timesheet(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, sheet: Uuid) -> AppResult<bool> {
    let rows = sqlx::query(
        "SELECT id, month, status, data, updated_at FROM payroll_runs WHERE company_id = $1 ORDER BY id FOR SHARE",
    )
    .bind(ctx.id)
    .fetch_all(conn)
    .await?;
    for r in &rows {
        let run = decode_run(ctx, r)?;
        if run.data.lines.iter().filter_map(|l| l.attendance.as_ref()).any(|a| a.timesheets.contains(&sheet)) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PayrollSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT payroll_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|e| open_doc(&ctx.dek, "companies-payroll", ctx.id, &e)).transpose().map(Option::unwrap_or_default)
}

/// Changes the settings under the company row's lock: the WPS details and the import presets are saved on
/// separate routes, and neither may overwrite a change the other made meanwhile.
async fn update_settings(
    st: &AppState,
    ctx: &CompanyCtx,
    change: impl FnOnce(&mut PayrollSettings),
) -> AppResult<PayrollSettings> {
    let mut tx = ctx.begin(&st.db).await?;
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT payroll_enc FROM companies WHERE id = $1 FOR NO KEY UPDATE")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    let mut s: PayrollSettings =
        enc.map(|e| open_doc(&ctx.dek, "companies-payroll", ctx.id, &e)).transpose()?.unwrap_or_default();
    change(&mut s);
    sqlx::query("UPDATE companies SET payroll_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-payroll", ctx.id, &s))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(s)
}

/// Unpaid leave days per employee up to and including `until`, from approved and paid runs.
fn unpaid_days(runs: &[Run], employee: Uuid, until: Date) -> u32 {
    runs.iter()
        .filter(|r| r.status != "draft" && r.month <= until)
        .flat_map(|r| r.data.lines.iter())
        .filter(|l| l.employee_id == employee)
        .map(|l| l.leave_days)
        .sum()
}

// ---------------------------------------------------------------------------
// Operations shared by routes and tools
// ---------------------------------------------------------------------------

async fn create_run(st: &AppState, ctx: &CompanyCtx, month: &str) -> AppResult<Run> {
    ctx.require(Role::Admin)?;
    let first = parse_month(month).ok_or_else(|| AppError::field("month", "invalid"))?;
    let (start, end) = month_bounds(first);
    // Approval books the month at its end: a run for a filed or closed month could never be approved.
    crate::filings::ensure_unlocked(&st.db, ctx.id, end).await?;
    let employees = load_employees(st, ctx).await?;
    // People (HR) adds employees before their pay is set (docs/PEOPLE.md): nobody employed in the month is left
    // out unseen, nor paid without a labour card number and bank details.
    if let Some(e) = employees.iter().find(|e| e.data.active_in(start, end).is_some() && e.data.validate().is_err()) {
        return Err(AppError::conflict(
            "payroll_details_missing",
            format!("Add the pay and bank details of {} in Payroll → Employees first", e.data.name),
        ));
    }
    let lines: Vec<RunLine> = employees
        .into_iter()
        .filter_map(|e| {
            let (from, to) = e.data.active_in(start, end)?;
            Some(RunLine {
                employee_id: e.id,
                name: e.data.name.clone(),
                nationality: e.data.nationality.clone(),
                person_id: e.data.person_id.clone(),
                routing_code: e.data.routing_code.clone(),
                iban: e.data.iban.clone(),
                basic: e.data.basic,
                fixed: e.data.fixed(),
                start: from.to_string(),
                end: to.to_string(),
                ..Default::default()
            })
        })
        .collect();
    if lines.is_empty() {
        return Err(AppError::conflict("no_employees", "No employees are employed in this month"));
    }
    let (id, data) = (Uuid::now_v7(), RunData { lines, ..Default::default() });
    let mut tx = ctx.begin(&st.db).await?;
    let updated_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO payroll_runs (id, company_id, month, status, data) VALUES ($1, $2, $3, 'draft', $4) \
         ON CONFLICT (company_id, month) DO NOTHING RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(start)
    .bind(seal_doc(&ctx.dek, "payroll_runs", id, &data))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::conflict("run_exists", "A payroll run for this month already exists"))?;
    tx.commit().await?;
    let run = Run { id, month: start, status: "draft".into(), data, updated_at };
    ctx.audit(&st.db, "payroll.run_created", json!({ "run_id": run.id, "month": month_key(start) })).await;
    Ok(run)
}

async fn approve_run(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Run> {
    ctx.require(Role::Admin)?;
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be approved"));
    }
    crate::filings::ensure_unlocked(&st.db, ctx.id, month_bounds(run.month).1).await?; // salaries post at the month end
    run.status = "approved".into();
    run.data.approved_by = Some(ctx.auth.name.clone());
    run.data.approved_at = Some(rfc3339(OffsetDateTime::now_utc()));
    save_run(st, ctx, &run, "draft").await?;
    ctx.audit(&st.db, "payroll.run_approved", json!({ "run_id": id, "month": month_key(run.month) })).await;
    Ok(run)
}

async fn find_run_by_month(st: &AppState, ctx: &CompanyCtx, month: &str) -> AppResult<Run> {
    let first = parse_month(month).ok_or_else(|| AppError::field("month", "invalid"))?;
    load_runs(st, ctx).await?.into_iter().find(|r| r.month == first).ok_or_else(AppError::not_found)
}

async fn gratuity_report(st: &AppState, ctx: &CompanyCtx, as_of: Date) -> AppResult<Value> {
    let runs = load_runs(st, ctx).await?;
    let list: Vec<Value> = load_employees(st, ctx)
        .await?
        .into_iter()
        .filter_map(|e| {
            let joining = v::parse_date(&e.data.joining_date)?;
            let until = e.data.end_date.as_deref().and_then(v::parse_date).map_or(as_of, |l| l.min(as_of));
            let unpaid = unpaid_days(&runs, e.id, until);
            // UAE nationals are covered by the pension scheme instead of gratuity (Art. 51(1)).
            let national = e.data.nationality == "AE";
            let (years, entitlement) = gratuity(e.data.basic, joining, until, unpaid, true);
            let zero = round2(Decimal::ZERO);
            let provision = if national { zero } else { gratuity(e.data.basic, joining, until, unpaid, false).1 };
            Some(json!({
                "employee_id": e.id, "name": e.data.name, "joining_date": e.data.joining_date, "end_date": e.data.end_date,
                "basic": e.data.basic, "years": years, "unpaid_leave_days": unpaid, "national": national,
                "entitlement": if national { zero } else { entitlement }, "provision": provision,
            }))
        })
        .collect();
    let sum = |k: &str| list.iter().filter_map(|x| x[k].as_str()?.parse::<Decimal>().ok()).sum::<Decimal>();
    let (entitlement, provision) = (sum("entitlement"), sum("provision"));
    Ok(
        json!({ "as_of": as_of, "employees": list, "total_entitlement": round2(entitlement), "total_provision": round2(provision) }),
    )
}

// ---------------------------------------------------------------------------
// WPS salary information file
// ---------------------------------------------------------------------------

fn money(d: Decimal) -> String {
    format!("{:.2}", round2(d))
}

/// Builds the SIF text and its file name. `created` is the file creation time (UAE time).
pub fn sif(settings: &PayrollSettings, month: Date, lines: &[RunLine], created: OffsetDateTime) -> (String, String) {
    let employer = format!("{:0>13}", settings.employer_id);
    let mut out = String::new();
    let mut total = Decimal::ZERO;
    for l in lines {
        let (fixed, variable) = l.sif_amounts();
        total += round2(fixed) + round2(variable);
        out += &format!(
            "EDR,{:0>14},{},{},{},{},{},{},{},{}\r\n",
            l.person_id,
            l.routing_code,
            l.iban,
            l.start,
            l.end,
            l.days(),
            money(fixed),
            money(variable),
            l.leave_days
        );
    }
    let date = created.date();
    out += &format!(
        "SCR,{employer},{},{date},{:02}{:02},{:02}{:04},{},{},AED,{}\r\n",
        settings.routing_code,
        created.hour(),
        created.minute(),
        u8::from(month.month()),
        month.year(),
        lines.len(),
        money(total),
        settings.reference.as_deref().unwrap_or("NONE")
    );
    let name = format!(
        "{employer}{:02}{:02}{:02}{:02}{:02}{:02}.SIF",
        date.year() % 100,
        u8::from(date.month()),
        date.day(),
        created.hour(),
        created.minute(),
        created.second()
    );
    (out, name)
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Payroll postings, each with the only basis it belongs to (`None`: both).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Option<Basis>, Posting)>> {
    if !ctx.payroll_totals {
        // Owners, admins and members granted payroll totals only (`access::split`).
        return Ok(Vec::new());
    }
    let mut runs = load_runs(st, ctx).await?;
    runs.sort_by_key(|r| r.month);
    let settings = load_settings(st, ctx).await?;
    let pay_account = settings.payment_account.unwrap_or_else(|| acct::BANK.into());
    let employees = load_employees(st, ctx).await?;
    Ok(run_postings(&runs, &employees, &pay_account))
}

/// Accrual: pay and the gratuity provision are costs at the month end, payment clears 2200. Cash: net
/// pay is a cost on the payment date and there is no provision. `runs` must be sorted by month.
fn run_postings(runs: &[Run], employees: &[Employee], pay_account: &str) -> Vec<(Option<Basis>, Posting)> {
    use std::collections::HashMap;
    let accrual = Some(Basis::Accrual);
    let employees: HashMap<Uuid, &Employee> = employees.iter().map(|e| (e.id, e)).collect();
    let mut out = Vec::new();
    let mut provided: HashMap<Uuid, Decimal> = HashMap::new();
    let mut unpaid: HashMap<Uuid, u32> = HashMap::new();
    for r in runs.iter().filter(|r| r.status != "draft") {
        let (gross, deductions, net) = totals(&r.data.lines);
        let month_end = month_bounds(r.month).1;
        let reference = format!("Payroll {}", month_key(r.month));
        let mut lines = vec![PostLine::debit(acct::SALARIES, gross), PostLine::credit(acct::SALARIES_PAYABLE, net)];
        if !deductions.is_zero() {
            // Deductions (absence, advance recovery) reduce the salary cost.
            lines.push(PostLine::credit(acct::SALARIES, deductions));
        }
        out.push((
            accrual,
            Posting {
                date: month_end,
                source: "payroll",
                source_id: Some(r.id),
                reference: reference.clone(),
                memo: "Salaries".into(),
                lines,
            },
        ));
        let employer = round2(r.data.lines.iter().map(|l| l.employer_costs).sum());
        if !employer.is_zero() {
            // shortcut: employer costs are paid outside payroll, so both bases book them at the month end;
            // date them by their payment on the cash basis once payroll records that payment.
            out.push((
                None,
                Posting {
                    date: month_end,
                    source: "payroll",
                    source_id: Some(r.id),
                    reference: reference.clone(),
                    memo: "Employer contributions".into(),
                    lines: vec![
                        PostLine::debit(acct::SALARIES, employer),
                        PostLine::credit(acct::ACCRUED_EXPENSES, employer),
                    ],
                },
            ));
        }
        if let Some(paid) = r.data.paid_on.as_deref().and_then(v::parse_date) {
            let pay_account = r.data.paid_from.as_deref().unwrap_or(pay_account);
            let posting = |debit: &str| Posting {
                date: paid,
                source: "payroll",
                source_id: Some(r.id),
                reference: reference.clone(),
                memo: "Salaries paid".into(),
                lines: vec![PostLine::debit(debit, net), PostLine::credit(pay_account, net)],
            };
            out.push((accrual, posting(acct::SALARIES_PAYABLE)));
            out.push((Some(Basis::Cash), posting(acct::SALARIES)));
        }
        // Gratuity provision: re-measured to the accrued amount at each payroll month end.
        for l in &r.data.lines {
            *unpaid.entry(l.employee_id).or_default() += l.leave_days;
        }
        let mut provision = Decimal::ZERO;
        for line in r.data.lines.iter().filter(|l| l.nationality != "AE") {
            let Some(e) = employees.get(&line.employee_id) else { continue };
            let Some(joining) = v::parse_date(&e.data.joining_date) else { continue };
            let until = e.data.end_date.as_deref().and_then(v::parse_date).map_or(month_end, |l| l.min(month_end));
            let accrued = gratuity(line.basic, joining, until, unpaid[&e.id], false).1;
            let before = provided.insert(e.id, accrued).unwrap_or_default();
            provision += accrued - before;
        }
        // Gratuity counts on the last basic wage (Decree-Law 33/2021 Art. 51): after a pay cut the lower accrual
        // releases the excess, so 2300 always equals the accrued gratuity.
        let provision = round2(provision);
        let (debit, credit) = if provision > Decimal::ZERO {
            (acct::GRATUITY, acct::GRATUITY_PROVISION)
        } else {
            (acct::GRATUITY_PROVISION, acct::GRATUITY)
        };
        if !provision.is_zero() {
            out.push((
                accrual,
                Posting {
                    date: month_end,
                    source: "payroll",
                    source_id: Some(r.id),
                    reference,
                    memo: "End-of-service gratuity provision".into(),
                    lines: vec![PostLine::debit(debit, provision.abs()), PostLine::credit(credit, provision.abs())],
                },
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/payroll/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/employees", get(list_employees).post(create_employee))
        .route("/api/companies/{cid}/employees/{id}", get(read_employee).put(update_employee).delete(delete_employee))
        .route("/api/companies/{cid}/payroll/runs", get(list_runs).post(post_run))
        .route("/api/companies/{cid}/payroll/runs/{id}", get(read_run).put(update_run).delete(delete_run))
        .route("/api/companies/{cid}/payroll/runs/{id}/approve", post(post_approve))
        .route("/api/companies/{cid}/payroll/runs/{id}/paid", post(post_paid))
        .route("/api/companies/{cid}/payroll/runs/{id}/sif", get(get_sif))
        .route("/api/companies/{cid}/payroll/runs/{id}/attendance", post(post_attendance))
        .route("/api/companies/{cid}/payroll/gratuity", get(get_gratuity))
        .route("/api/companies/{cid}/payroll/import", post(import::import_register))
        .route("/api/companies/{cid}/payroll/import-presets", axum::routing::put(import::put_presets))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<PayrollSettings>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_settings(&st, &ctx).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut s): Input<PayrollSettings>,
) -> AppResult<Json<PayrollSettings>> {
    ctx.require(Role::Admin)?;
    s.employer_id = v::compact_upper(&s.employer_id);
    s.routing_code = v::compact_upper(&s.routing_code);
    s.validate()?;
    // The presets are saved on their own route.
    let s = update_settings(&st, &ctx, |old| {
        *old = PayrollSettings { import_presets: std::mem::take(&mut old.import_presets), ..s }
    })
    .await?;
    ctx.audit(&st.db, "payroll.settings_updated", json!({})).await;
    Ok(Json(s))
}

async fn list_employees(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_employees(&st, &ctx).await?.iter().map(Employee::to_json).collect()))
}

async fn read_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_employee(&st, &ctx, id).await?.to_json()))
}

async fn create_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut data): Input<EmployeeData>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    data.normalize();
    data.validate()?;
    crate::custom_fields::check(&st, &ctx, "employee", None, &mut data.custom_fields).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO employees (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "employees", id, &data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "payroll.employee_created", json!({ "employee_id": id })).await;
    crate::people::emit(&st, &ctx, id, "created", &[]).await;
    Ok((StatusCode::CREATED, Json(Employee { id, data }.to_json())).into_response())
}

async fn update_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut data): Input<EmployeeData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    data.normalize();
    data.validate()?;
    load_employee(&st, &ctx, id).await?;
    let changed = crate::custom_fields::check(&st, &ctx, "employee", Some(id), &mut data.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE employees SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "employees", id, &data))
        .execute(&mut *tx)
        .await?;
    crate::people::sync_leaver(&mut tx, id, data.end_date.is_some()).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "payroll.employee_updated", json!({ "employee_id": id })).await;
    crate::people::emit(&st, &ctx, id, "updated", &changed).await;
    Ok(Json(Employee { id, data }.to_json()))
}

async fn delete_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    remove_employee(&st, &ctx, id).await?;
    ctx.audit(&st.db, "payroll.employee_deleted", json!({ "employee_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes an employee (with their HR documents), unless they have payroll history: those are kept for the
/// records, with an end date. Payroll and People (HR) both delete through here.
pub(crate) async fn remove_employee(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    load_employee(st, ctx, id).await?;
    if load_runs(st, ctx).await?.iter().any(|r| r.data.lines.iter().any(|l| l.employee_id == id)) {
        return Err(AppError::conflict(
            "employee_has_payroll",
            "Employees with payroll history cannot be deleted; set an end date",
        ));
    }
    // Attendance records are employment records too (docs/ATTENDANCE.md); an approved month may hold only absences.
    let timed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM attendance_shifts WHERE employee_id = $1) \
             OR EXISTS (SELECT 1 FROM leave_requests WHERE employee_id = $1) \
             OR EXISTS (SELECT 1 FROM attendance_timesheets WHERE employee_id = $1)",
    )
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    if timed {
        return Err(AppError::conflict(
            "employee_has_attendance",
            "Employees with attendance or leave records cannot be deleted; set an end date",
        ));
    }
    sqlx::query("DELETE FROM employees WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    Ok(())
}

async fn list_runs(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_runs(&st, &ctx).await?.iter().map(Run::summary).collect()))
}

#[derive(Deserialize)]
struct MonthIn {
    month: String,
}

async fn post_run(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<MonthIn>) -> AppResult<Response> {
    let run = create_run(&st, &ctx, &req.month).await?;
    Ok((StatusCode::CREATED, Json(run_json(&st, &ctx, &run).await?)).into_response())
}

async fn read_run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(run_json(&st, &ctx, &load_run(&st, &ctx, id).await?).await?))
}

#[derive(Deserialize)]
struct LineIn {
    employee_id: Uuid,
    #[serde(default)]
    variable: Decimal,
    #[serde(default)]
    deductions: Decimal,
    #[serde(default)]
    leave_days: u32,
}

#[derive(Deserialize)]
struct RunIn {
    lines: Vec<LineIn>,
}

async fn update_run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RunIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut run = load_run(&st, &ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be changed"));
    }
    let mut e = Errors::default();
    let max = Decimal::from(10_000_000);
    for (i, line) in run.data.lines.iter_mut().enumerate() {
        let Some(input) = req.lines.iter().find(|l| l.employee_id == line.employee_id) else { continue };
        let f = |k: &str| format!("lines.{i}.{k}");
        e.decimal(&f("variable"), input.variable, Decimal::ZERO, max, 2);
        e.decimal(&f("deductions"), input.deductions, Decimal::ZERO, max, 2);
        line.variable = input.variable;
        line.deductions = input.deductions;
        if input.leave_days > line.days() {
            e.add(f("leave_days"), "out_of_range");
        } else {
            line.leave_days = input.leave_days;
        }
        if line.net() < Decimal::ZERO {
            e.add(f("deductions"), "exceeds_pay");
        }
    }
    e.finish()?;
    save_run(&st, &ctx, &run, "draft").await?;
    ctx.audit(&st.db, "payroll.run_updated", json!({ "run_id": id })).await;
    Ok(Json(run_json(&st, &ctx, &run).await?))
}

async fn delete_run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let run = load_run(&st, &ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be deleted"));
    }
    // Approved or paid since it was read: its salaries are booked, so it stays.
    let deleted = sqlx::query("DELETE FROM payroll_runs WHERE id = $1 AND company_id = $2 AND status = 'draft'")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::conflict("run_changed", "This payroll run was changed or replaced meanwhile; reload it"));
    }
    ctx.audit(&st.db, "payroll.run_deleted", json!({ "run_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn post_approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let run = approve_run(&st, &ctx, id).await?;
    Ok(Json(run_json(&st, &ctx, &run).await?))
}

#[derive(Deserialize)]
struct ApplyIn {
    employee_ids: Vec<Uuid>,
    #[serde(default)]
    remove: bool,
}

/// Adds approved timesheets' suggestions to draft run lines (or takes them back out): the amounts added
/// before are reversed first, so applying twice never counts twice.
async fn post_attendance(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ApplyIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    // Every run locked while the timesheets are claimed: two runs never take one, and none is reopened
    // meanwhile (`uses_timesheet` locks them too, in the same order).
    let mut runs = sqlx::query(
        "SELECT id, month, status, data, updated_at FROM payroll_runs WHERE company_id = $1 ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|r| decode_run(&ctx, r))
    .collect::<AppResult<Vec<Run>>>()?;
    let at = runs.iter().position(|r| r.id == id).ok_or_else(AppError::not_found)?;
    let mut run = runs.swap_remove(at);
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be changed"));
    }
    if imported(&run) {
        return Err(AppError::conflict(
            "imported_run",
            "An imported run keeps the pay of the payroll system it came from; add attendance there",
        ));
    }
    let suggested = attendance_suggestions(&st, &ctx, &run, &runs).await?;
    let mut e = Errors::default();
    let mut changed = 0;
    for (i, line) in run.data.lines.iter_mut().enumerate().filter(|(_, l)| req.employee_ids.contains(&l.employee_id)) {
        if let Some(old) = line.attendance.take() {
            line.variable = (line.variable - old.overtime).max(Decimal::ZERO);
            line.deductions = (line.deductions - old.deductions).max(Decimal::ZERO);
            line.leave_days = line.leave_days.saturating_sub(old.unpaid_days);
        }
        if !req.remove {
            if let Some((_, a)) = suggested.iter().find(|(emp, _)| *emp == line.employee_id) {
                line.variable += a.overtime;
                line.deductions += a.deductions;
                line.leave_days += a.unpaid_days;
                line.attendance = Some(a.clone());
            }
        }
        if line.leave_days > line.days() {
            e.add(format!("lines.{i}.leave_days"), "out_of_range");
        }
        if line.net() < Decimal::ZERO {
            e.add(format!("lines.{i}.deductions"), "exceeds_pay");
        }
        changed += 1;
    }
    e.finish()?;
    save_run_in(&mut tx, &ctx, &run, "draft").await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "payroll.attendance_applied",
        json!({ "run_id": id, "employees": changed, "remove": req.remove }),
    )
    .await;
    Ok(Json(run_json(&st, &ctx, &run).await?))
}

#[derive(Deserialize)]
struct PaidIn {
    date: String,
}

async fn post_paid(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<PaidIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let date = v::parse_date(&req.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    let mut run = load_run(&st, &ctx, id).await?;
    if run.status != "approved" {
        return Err(AppError::conflict("not_approved", "Approve the run before marking it paid"));
    }
    crate::filings::ensure_unlocked(&st.db, ctx.id, date).await?; // the payment posts on its date
    run.status = "paid".into();
    run.data.paid_on = Some(date.to_string());
    run.data.paid_by = Some(ctx.auth.name.clone());
    let account = load_settings(&st, &ctx).await?.payment_account.unwrap_or_else(|| acct::BANK.into());
    run.data.paid_from = Some(account.clone());
    // The expense claims paid with the run are reimbursed in the same transaction.
    let mut tx = ctx.begin(&st.db).await?;
    save_run_in(&mut tx, &ctx, &run, "approved").await?;
    let claims = crate::claims::settle_run(&mut tx, &ctx, id, date, &account).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "payroll.run_paid", json!({ "run_id": id, "date": date, "claims": claims })).await;
    Ok(Json(run_json(&st, &ctx, &run).await?))
}

async fn get_sif(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let run = load_run(&st, &ctx, id).await?;
    if run.status == "draft" {
        return Err(AppError::conflict("not_approved", "Approve the run before creating the salary file"));
    }
    let settings = load_settings(&st, &ctx).await?;
    if settings.validate().is_err() {
        return Err(AppError::conflict("payroll_settings_missing", "Add the employer WPS details in payroll settings"));
    }
    let (content, name) = sif(&settings, run.month, &run.data.lines, uae_now());
    ctx.audit(&st.db, "payroll.sif_created", json!({ "run_id": id })).await; // the name holds the employer id
    // JSON, because the file name carries the creation time and must match the SCR record.
    Ok(Json(json!({ "name": name, "content": content })).into_response())
}

#[derive(Deserialize)]
struct AsOf {
    as_of: Option<String>,
}

async fn get_gratuity(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<AsOf>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let as_of = match q.as_of.as_deref() {
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("as_of", "invalid_date"))?,
        None => uae_now().date(),
    };
    Ok(Json(gratuity_report(&st, &ctx, as_of).await?))
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

const MONTH: &str = "Salary month as YYYY-MM";

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_employees",
        description: "List employees with designation, nationality, joining and end dates and fixed monthly pay. Admins only.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || obj(json!({ "include_leavers": { "type": "boolean" } }), &[]),
    },
    Tool {
        name: "get_payroll_summary",
        description: "Payroll runs with gross, deductions, net and status; with a month, that run's per-employee lines.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || obj(json!({ "month": { "type": "string", "description": MONTH } }), &[]),
    },
    Tool {
        name: "create_payroll_run",
        description: "Create a draft payroll run for a month with every employee employed in it (fixed pay pro rata).",
        access: Access::Write,
        min_role: Role::Admin,
        schema: || obj(json!({ "month": { "type": "string", "description": MONTH } }), &["month"]),
    },
    Tool {
        name: "approve_payroll_run",
        description: "Approve the draft payroll run of a month, which books salaries and allows the WPS salary file.",
        access: Access::Critical,
        min_role: Role::Admin,
        schema: || obj(json!({ "month": { "type": "string", "description": MONTH } }), &["month"]),
    },
    Tool {
        name: "get_gratuity_estimate",
        description: "End-of-service gratuity per employee under UAE Labour Law Art. 51 (entitlement and accounting provision).",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || {
            obj(
                json!({ "employee": { "type": "string", "description": "Name or id; omit for everyone" },
                        "as_of": { "type": "string", "description": "YYYY-MM-DD, default today" } }),
                &[],
            )
        },
    },
];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "employees.data",
        aad: "employees",
        select: "SELECT id, data FROM employees WHERE company_id = $1",
        update: "UPDATE employees SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "payroll_runs.data",
        aad: "payroll_runs",
        select: "SELECT id, data FROM payroll_runs WHERE company_id = $1",
        update: "UPDATE payroll_runs SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "companies.payroll_enc",
        aad: "companies-payroll",
        select: "SELECT id, payroll_enc AS data FROM companies WHERE id = $1 AND payroll_enc IS NOT NULL",
        update: "UPDATE companies SET payroll_enc = $2 WHERE id = $1",
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    let tool = TOOLS.iter().find(|t| t.name == name)?;
    if let Err(e) = ctx.require(tool.min_role) {
        return Some(Err(e));
    }
    Some(run_tool(st, ctx, name, input).await)
}

async fn run_tool(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> AppResult<ToolOutput> {
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let link = Some(format!("/c/{}/payroll", ctx.id));
    let card = |summary: String| Some(ChatAction { tool: name.into(), ok: true, summary, link: link.clone() });
    match name {
        "list_employees" => {
            let today = uae_now().date();
            let all = input["include_leavers"] == true;
            let list: Vec<Value> = load_employees(st, ctx)
                .await?
                .iter()
                .filter(|e| all || e.data.end_date.as_deref().and_then(v::parse_date).is_none_or(|d| d >= today))
                .map(|e| json!({ "id": e.id, "name": e.data.name, "designation": e.data.designation, "nationality": e.data.nationality,
                                 "joining_date": e.data.joining_date, "end_date": e.data.end_date, "fixed_monthly": e.data.fixed() }))
                .collect();
            Ok((json!({ "employees": list }), None))
        }
        "get_payroll_summary" => match s("month") {
            Some(m) => Ok((find_run_by_month(st, ctx, &m).await?.to_json(), None)),
            None => {
                Ok((json!({ "runs": load_runs(st, ctx).await?.iter().map(Run::summary).collect::<Vec<_>>() }), None))
            }
        },
        "create_payroll_run" => {
            let run = create_run(st, ctx, &s("month").unwrap_or_default()).await?;
            let (_, _, net) = totals(&run.data.lines);
            let summary =
                format!("Draft payroll {} for {} employees: net AED {net}", month_key(run.month), run.data.lines.len());
            Ok((run.to_json(), card(summary)))
        }
        "approve_payroll_run" => {
            let run = find_run_by_month(st, ctx, &s("month").unwrap_or_default()).await?;
            let run = approve_run(st, ctx, run.id).await?;
            Ok((run.to_json(), card(format!("Payroll {} approved", month_key(run.month)))))
        }
        "get_gratuity_estimate" => {
            let as_of = s("as_of").and_then(|d| v::parse_date(&d)).unwrap_or_else(|| uae_now().date());
            let mut report = gratuity_report(st, ctx, as_of).await?;
            if let Some(who) = s("employee").map(|w| w.to_lowercase()) {
                let list: Vec<Value> = report["employees"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|e| {
                        e["employee_id"].as_str() == Some(who.as_str())
                            || e["name"].as_str().is_some_and(|n| n.to_lowercase().contains(&who))
                    })
                    .cloned()
                    .collect();
                report["employees"] = json!(list);
            }
            Ok((report, None))
        }
        _ => Ok((json!({ "error": "unknown tool" }), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    use time::macros::{date, datetime};

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn line(fixed: &str, variable: &str, deductions: &str, leave: u32, start: &str, end: &str) -> RunLine {
        RunLine {
            employee_id: Uuid::nil(),
            name: "x".into(),
            person_id: "12345678".into(),
            routing_code: "803320101".into(),
            iban: "AE070331234567890123456".into(),
            fixed: d(fixed),
            basic: d(fixed),
            variable: d(variable),
            deductions: d(deductions),
            leave_days: leave,
            start: start.into(),
            end: end.into(),
            ..Default::default()
        }
    }

    #[test]
    fn gratuity_follows_article_51() {
        let basic = d("10000");
        // Under one year: no entitlement, but the provision accrues.
        assert_eq!(gratuity(basic, date!(2026 - 01 - 01), date!(2026 - 06 - 30), 0, true).1, d("0"));
        assert!(gratuity(basic, date!(2026 - 01 - 01), date!(2026 - 06 - 30), 0, false).1 > Decimal::ZERO);
        // 3 years: 3 × 21 days × 10,000 / 30 = 21,000.
        let three = gratuity(basic, date!(2023 - 01 - 01), date!(2025 - 12 - 30), 0, true); // 1,095 days
        assert_eq!((three.0, three.1), (d("3.00"), d("21000.00")));
        // 7 years: 5 × 21 + 2 × 30 = 165 days → 55,000.
        assert_eq!(gratuity(basic, date!(2019 - 01 - 01), date!(2025 - 12 - 29), 0, true).1, d("55000.00")); // 2,555 days
        // Capped at two years' basic wage.
        assert_eq!(gratuity(basic, date!(1990 - 01 - 01), date!(2025 - 12 - 31), 0, true).1, d("240000.00"));
        // Unpaid leave is not service.
        assert!(gratuity(basic, date!(2023 - 01 - 01), date!(2025 - 12 - 30), 30, true).1 < d("21000.00"));
    }

    #[test]
    fn pay_is_pro_rata_and_deductions_come_off_variable_first() {
        let full = line("6000", "500", "0", 0, "2026-11-01", "2026-11-30");
        assert_eq!((full.days(), full.fixed_paid(), full.net()), (30, d("6000.00"), d("6500.00")));
        let joiner = line("6000", "0", "0", 0, "2026-11-16", "2026-11-30");
        assert_eq!(joiner.fixed_paid(), d("3000.00"));
        let leave = line("6200", "0", "0", 2, "2026-10-01", "2026-10-31");
        assert_eq!(leave.fixed_paid(), d("5800.00"));
        let ded = line("6000", "100", "300", 0, "2026-11-01", "2026-11-30");
        assert_eq!(ded.sif_amounts(), (d("5800.00"), d("0")));
        assert_eq!(ded.net(), d("5800.00"));
    }

    #[test]
    fn sif_matches_the_wps_layout() {
        let settings = PayrollSettings {
            employer_id: "330894".into(),
            routing_code: "203526101".into(),
            reference: Some("NOV".into()),
            payment_account: None,
            import_presets: Vec::new(),
        };
        let lines = [
            line("6250", "0", "0", 0, "2026-11-01", "2026-11-30"),
            RunLine { person_id: "10000000000001".into(), ..line("8000", "500", "0", 1, "2026-11-01", "2026-11-30") },
        ];
        let (text, name) = sif(&settings, date!(2026 - 11 - 01), &lines, datetime!(2026-11-26 09:30:05 +4));
        assert_eq!(
            text,
            "EDR,00000012345678,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,6250.00,0.00,0\r\n\
             EDR,10000000000001,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,7733.33,500.00,1\r\n\
             SCR,0000000330894,203526101,2026-11-26,0930,112026,2,14483.33,AED,NOV\r\n"
        );
        assert_eq!(name, "0000000330894261126093005.SIF");
    }

    #[test]
    fn postings_balance_and_provision_gratuity() {
        let id = Uuid::now_v7();
        let employee = Employee {
            id,
            data: EmployeeData {
                joining_date: "2024-01-01".into(),
                basic: d("6000"),
                nationality: "IN".into(),
                ..Default::default()
            },
        };
        let mk = |month: Date, status: &str, paid: Option<&str>| Run {
            id: Uuid::now_v7(),
            month,
            status: status.into(),
            data: RunData {
                lines: vec![RunLine {
                    employee_id: id,
                    nationality: "IN".into(),
                    ..line("6000", "200", "50", 0, &month.to_string(), &month_bounds(month).1.to_string())
                }],
                paid_on: paid.map(str::to_string),
                ..Default::default()
            },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let runs = [
            mk(date!(2026 - 10 - 01), "paid", Some("2026-10-28")),
            mk(date!(2026 - 11 - 01), "approved", None),
            mk(date!(2026 - 12 - 01), "draft", None),
        ];
        let tagged = run_postings(&runs, &[employee], "1010");
        let on = |basis: Basis| -> Vec<&Posting> {
            tagged.iter().filter(|(b, _)| b.is_none_or(|b| b == basis)).map(|(_, p)| p).collect()
        };
        let posts = on(Basis::Accrual);
        assert!(posts.iter().all(|p| p.is_balanced()));
        assert_eq!(posts.iter().filter(|p| p.memo == "Salaries").count(), 2, "drafts are not booked");
        assert_eq!(posts.iter().filter(|p| p.memo == "Salaries paid").count(), 1);
        // Cash basis: only the October payment, as salary cost on the day it was paid.
        let cash = on(Basis::Cash);
        assert_eq!(cash.len(), 1);
        assert_eq!(
            (cash[0].date, &cash[0].lines[0]),
            (date!(2026 - 10 - 28), &PostLine::debit(acct::SALARIES, d("6150")))
        );
        let provisions: Vec<Decimal> =
            posts.iter().filter(|p| p.memo.starts_with("End-of-service")).map(|p| p.lines[0].debit).collect();
        // October catches up from the joining date; November adds about one month (21 days / 12).
        assert_eq!(provisions.len(), 2);
        assert!(provisions[0] > d("10000") && (provisions[1] - d("350")).abs() < d("10"), "{provisions:?}");
    }

    #[test]
    fn a_pay_cut_releases_the_gratuity_provision() {
        let id = Uuid::now_v7();
        let data = EmployeeData { joining_date: "2024-01-01".into(), nationality: "IN".into(), ..Default::default() };
        let employee = Employee { id, data };
        let mk = |month: Date, basic: &str| Run {
            id: Uuid::now_v7(),
            month,
            status: "approved".into(),
            data: RunData {
                lines: vec![RunLine {
                    employee_id: id,
                    nationality: "IN".into(),
                    ..line(basic, "0", "0", 0, &month.to_string(), &month_bounds(month).1.to_string())
                }],
                ..Default::default()
            },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let runs =
            [mk(date!(2026 - 10 - 01), "10000"), mk(date!(2026 - 11 - 01), "4000"), mk(date!(2026 - 12 - 01), "4000")];
        let posts = run_postings(&runs, &[employee], "1010");
        // Debit minus credit of 2300 Gratuity provision after each month.
        let mut provision = Decimal::ZERO;
        let mut balances = Vec::new();
        for (_, p) in posts.iter().filter(|(_, p)| p.memo.starts_with("End-of-service")) {
            assert!(p.is_balanced());
            provision += p
                .lines
                .iter()
                .filter(|l| l.account == acct::GRATUITY_PROVISION)
                .map(|l| l.credit - l.debit)
                .sum::<Decimal>();
            balances.push(provision);
        }
        // The provision always equals the accrual on the last basic wage, also after the cut.
        let accrued = |basic: &str, until: Date| gratuity(d(basic), date!(2024 - 01 - 01), until, 0, false).1;
        assert_eq!(
            balances,
            [
                accrued("10000", date!(2026 - 10 - 31)),
                accrued("4000", date!(2026 - 11 - 30)),
                accrued("4000", date!(2026 - 12 - 31))
            ]
        );
        assert!(balances[1] < balances[0], "the cut is released: {balances:?}");
    }
}
