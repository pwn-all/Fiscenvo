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
mod loans;
pub(crate) mod pension;
mod settlement;
mod wps;

pub(crate) use settlement::certificate_fields;
pub(crate) use wps::notices;
pub use wps::send_reminders;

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
    /// Pension insurance of a UAE or GCC national (docs/PAYROLL.md "Pensions").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pension: Option<pension::Pension>,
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
        if let Some(p) = &self.pension {
            p.check(&mut e);
        }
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
    /// What the AED 6,000 minimum for UAE nationals is compared with: `basic` (default) or `gross` (basic and fixed
    /// allowances): MOHRE's announcement does not say (docs/PAYROLL.md "Minimum wage for UAE nationals").
    pub minimum_wage_basis: Option<String>,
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
        e.opt("minimum_wage_basis", &self.minimum_wage_basis, |b| ["basic", "gross"].contains(&b), "invalid");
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
    /// Typed deductions (docs/PAYROLL.md "Deductions"). `deductions` is their total with the pension share and
    /// attendance's half-pay days; lines from before typed deductions have none, only the total.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deduction_items: Vec<Deduction>,
    /// The month's pension contributions (docs/PAYROLL.md "Pensions").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pension: Option<pension::Contribution>,
}

/// Deduction kinds (Federal Decree-Law No. 33 of 2021, Art. 25(1)): `loan` and `advance` recover an entry of the
/// loan register (`loans.rs`), `absence` is pay not earned, the others come off pay earned within Art. 25's limits.
pub const DEDUCTION_KINDS: &[&str] =
    &["loan", "advance", "absence", "penalty", "overpayment", "damage", "iloe_fine", "other"];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Deduction {
    pub kind: String,
    pub amount: Decimal,
    /// The loan or advance a `loan` or `advance` instalment recovers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loan_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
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

    fn typed(&self, kinds: &[&str]) -> Decimal {
        self.deduction_items.iter().filter(|d| kinds.contains(&d.kind.as_str())).map(|d| d.amount).sum()
    }

    /// The employee's pension share, deducted from pay into 2310.
    pub fn pension_employee(&self) -> Decimal {
        self.pension.as_ref().map_or(Decimal::ZERO, |p| p.employee)
    }

    /// Loan and advance instalments recovered (credited to 1460).
    pub fn recovered(&self) -> Decimal {
        self.typed(&["loan", "advance"])
    }

    /// Pay not earned, taken off as a deduction: absence and attendance's half-pay sick days.
    fn not_earned(&self) -> Decimal {
        self.typed(&["absence"]) + self.attendance.as_ref().map_or(Decimal::ZERO, |a| a.deductions)
    }

    /// The wage due for the period: the base of Art. 25's limits and of the WPS 85% test.
    pub fn wage_due(&self) -> Decimal {
        self.gross() - self.not_earned()
    }

    /// `deductions` from its parts, after a typed deduction, the pension or attendance changed.
    fn recompute(&mut self) {
        let typed: Decimal = self.deduction_items.iter().map(|d| d.amount).sum();
        let attendance = self.attendance.as_ref().map_or(Decimal::ZERO, |a| a.deductions);
        self.deductions = round2(typed + self.pension_employee() + attendance);
    }

    /// Federal Decree-Law No. 33 of 2021, Art. 25: every deduction together at most half the wage (25(2)),
    /// overpaid wages 20% (25(1)(b)), penalties 5% (25(1)(f)), damage five days' wage a month (25(1)(h)).
    /// Pay not earned is no deduction from the wage.
    fn within_art25(&self) -> bool {
        let wage = self.wage_due();
        let share = |pct: i64| wage * Decimal::from(pct) / Decimal::ONE_HUNDRED;
        self.deductions - self.not_earned() <= share(50)
            && self.typed(&["overpayment"]) <= share(20)
            && self.typed(&["penalty"]) <= share(5)
            && self.typed(&["damage"]) <= self.fixed * Decimal::from(5) / Decimal::from(30)
    }

    /// Ministerial Resolution No. 340 of 2026: a worker transferred less than 85% of the wage due counts as
    /// unpaid. Returns (below with the pension share and loan instalments left out of the test, below counting
    /// them): readings of how lawful deductions count differ (docs/PAYROLL.md "WPS payday and the 85% rule").
    pub fn under_85(&self) -> (bool, bool) {
        let due = self.wage_due() * Decimal::from(85) / Decimal::ONE_HUNDRED;
        let net = self.net();
        (net + self.pension_employee() + self.recovered() < due, net < due)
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
    /// A final settlement run: the leaver's end-of-service entitlements (`settlement.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement: Option<settlement::Settlement>,
    /// Approved below the minimum wage for UAE nationals, with the approver's reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_wage_override: Option<Override>,
    /// The bank line matched as the run's payment (`settle_bank`) and the payment it replaced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bank: Option<BankPayment>,
    /// Salaries the bank returned, and their payment again (`payroll_return` matches).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub returns: Vec<Returned>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Override {
    pub by: String,
    pub at: String,
    pub reason: String,
    pub employees: Vec<Uuid>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BankPayment {
    pub line: Uuid,
    /// The payment date and account before the match moved them; `None`: the match marked the run paid.
    pub before: Option<(String, String)>,
}

/// A bank line of a salary returned (`amount` > 0: back in 2200, owed again) or paid again (< 0).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Returned {
    pub line: Uuid,
    pub employee_id: Uuid,
    pub date: String,
    pub account: String,
    pub amount: Decimal,
}

struct Run {
    id: Uuid,
    month: Date,
    status: String,
    /// `regular` (one a month) or `settlement` (a leaver's final settlement, off-cycle).
    kind: String,
    data: RunData,
    /// The version this copy was read at: a save over a newer one is a conflict.
    updated_at: OffsetDateTime,
}

const RUN_COLUMNS: &str = "id, month, status, kind, data, updated_at";

impl Run {
    fn to_json(&self) -> Value {
        let (gross, deductions, net) = totals(&self.data.lines);
        let sum = |f: fn(&pension::Contribution) -> Decimal| {
            round2(self.data.lines.iter().filter_map(|l| l.pension.as_ref()).map(f).sum())
        };
        let (under, lawful) = self.under_85();
        json!({
            "id": self.id, "month": month_key(self.month), "status": self.status, "kind": self.kind,
            "lines": self.data.lines.iter().map(|l| {
                let mut o = serde_json::to_value(l).expect("serialises");
                o["days"] = json!(l.days());
                o["fixed_paid"] = json!(l.fixed_paid());
                o["gross"] = json!(l.gross());
                o["net"] = json!(l.net());
                o
            }).collect::<Vec<_>>(),
            "totals": { "employees": self.data.lines.len(), "gross": gross, "deductions": deductions, "net": net,
                        "pension_employee": sum(|p| p.employee), "pension_employer": sum(|p| p.employer),
                        "pension_government": sum(|p| p.government) },
            "approved_by": self.data.approved_by, "approved_at": self.data.approved_at,
            "paid_on": self.data.paid_on, "paid_by": self.data.paid_by, "paid_from": self.data.paid_from, "source": self.data.source,
            "employer_costs": round2(self.data.lines.iter().map(|l| l.employer_costs).sum()),
            "due_on": self.due_on().to_string(), "late_days": self.late_days(), "under_85": under, "under_85_lawful": lawful,
            "settlement": self.data.settlement, "minimum_wage_override": self.data.minimum_wage_override,
            "bank_line": self.data.bank.as_ref().map(|b| b.line), "returns": self.data.returns,
        })
    }

    fn summary(&self) -> Value {
        let (gross, deductions, net) = totals(&self.data.lines);
        json!({ "id": self.id, "month": month_key(self.month), "status": self.status, "kind": self.kind,
                "employees": self.data.lines.len(), "gross": gross, "deductions": deductions, "net": net,
                "paid_on": self.data.paid_on, "source": self.data.source, "due_on": self.due_on().to_string(), "late_days": self.late_days(),
                "name": self.data.settlement.as_ref().and_then(|_| self.data.lines.first()).map(|l| &l.name) })
    }

    /// When the pay is due: a month's wages on the 1st of the next month (Ministerial Resolution No. 340 of 2026),
    /// a final settlement within 14 days of the contract's end (Decree-Law 33/2021 Art. 53).
    fn due_on(&self) -> Date {
        match &self.data.settlement {
            Some(s) => s.due_on(),
            None => month_bounds(self.month).1.next_day().expect("valid date"),
        }
    }

    /// The day the run's pay is booked: the month end, or a settlement's last day.
    fn booked_on(&self) -> Date {
        match &self.data.settlement {
            Some(s) => s.last_day(),
            None => month_bounds(self.month).1,
        }
    }

    /// Days the payment came after the due date (0 when on time or not paid yet).
    fn late_days(&self) -> i64 {
        let paid = self.data.paid_on.as_deref().and_then(v::parse_date);
        paid.map_or(0, |p| (p - self.due_on()).whole_days().max(0))
    }

    /// Employees transferred less than 85% of the wage due: leaving lawful deductions out of the test, and
    /// counting them.
    fn under_85(&self) -> (Vec<Uuid>, Vec<Uuid>) {
        let lines = self.data.lines.iter().filter(|_| self.kind == "regular");
        let (mut under, mut lawful) = (Vec::new(), Vec::new());
        for l in lines {
            let (a, b) = l.under_85();
            if a {
                under.push(l.employee_id);
            } else if b {
                lawful.push(l.employee_id);
            }
        }
        (under, lawful)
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
        kind: r.get("kind"),
        data: open_doc(&ctx.dek, "payroll_runs", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        updated_at: r.get("updated_at"),
    })
}

async fn load_runs(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Run>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE company_id = $1 ORDER BY month DESC, kind, created_at"
    )))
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
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE id = $1 AND company_id = $2"
    )))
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
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE id = $1 AND company_id = $2 FOR SHARE"
    )))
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
    if run.status == "draft" && !imported(run) && run.kind == "regular" {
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
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE company_id = $1 ORDER BY id FOR SHARE"
    )))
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

/// Unpaid leave days of a line, which are not gratuity service (Decree-Law 33/2021 Art. 51(4)); none count while a
/// pension insures the employee, whose service for gratuity has ended (`service_end`).
fn not_service(l: &RunLine) -> u32 {
    if covered(l) { 0 } else { l.leave_days }
}

/// The last day of gratuity service up to `until`: the day before a pension insures the employee instead
/// (`pension::Pension.gratuity`), from the later of the joining day and the day first insured.
pub(crate) fn service_end(d: &EmployeeData, until: Date) -> Date {
    let covered = d.pension.as_ref().filter(|p| !p.gratuity).and_then(|p| v::parse_date(&p.registered_on));
    match (covered, v::parse_date(&d.joining_date)) {
        (Some(from), Some(joining)) => until.min(from.max(joining).previous_day().expect("valid date")),
        _ => until,
    }
}

/// Days that are not gratuity service per employee up to and including `until`, from approved and paid runs.
fn unpaid_days(runs: &[Run], employee: Uuid, until: Date) -> u32 {
    runs.iter()
        .filter(|r| r.status != "draft" && r.month <= until)
        .flat_map(|r| r.data.lines.iter())
        .filter(|l| l.employee_id == employee)
        .map(not_service)
        .sum()
}

/// Whether an approved or paid run up to `until` records the employee insured by a pension instead of gratuity:
/// from that run on the books end the gratuity service where the pension starts (`service_end`), so a pension
/// added later never moves the provision of months booked before (`run_postings`).
fn insured(runs: &[Run], employee: Uuid, until: Date) -> bool {
    runs.iter()
        .filter(|r| r.status != "draft" && r.month <= until)
        .flat_map(|r| &r.data.lines)
        .any(|l| l.employee_id == employee && covered(l))
}

/// A line of an employee a pension insures instead of gratuity.
fn covered(l: &RunLine) -> bool {
    l.pension.as_ref().is_some_and(|p| !p.gratuity)
}

/// The approved or paid final settlement of an employee: their gratuity is paid, the provision released.
fn settled(runs: &[Run], employee: Uuid) -> Option<&Run> {
    runs.iter().find(|r| r.status != "draft" && r.data.settlement.as_ref().is_some_and(|s| s.employee_id == employee))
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
    let (runs, loans) = (load_runs(st, ctx).await?, loans::load(st, ctx, None).await?);
    let mut lines: Vec<RunLine> = employees
        .iter()
        .filter_map(|e| {
            let (from, to) = e.data.active_in(start, end)?;
            Some(new_line(e, from, to))
        })
        .collect();
    if lines.is_empty() {
        return Err(AppError::conflict("no_employees", "No employees are employed in this month"));
    }
    for l in &mut lines {
        // The instalments due, suggested: an admin removes one to skip the month, which extends the schedule.
        l.deduction_items = loans::due(&loans, &runs, l.employee_id, start);
        l.recompute();
    }
    let (id, data) = (Uuid::now_v7(), RunData { lines, ..Default::default() });
    let mut tx = ctx.begin(&st.db).await?;
    let updated_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO payroll_runs (id, company_id, month, status, data) VALUES ($1, $2, $3, 'draft', $4) \
         ON CONFLICT (company_id, month) WHERE kind = 'regular' DO NOTHING RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(start)
    .bind(seal_doc(&ctx.dek, "payroll_runs", id, &data))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::conflict("run_exists", "A payroll run for this month already exists"))?;
    tx.commit().await?;
    let run = Run { id, month: start, status: "draft".into(), kind: "regular".into(), data, updated_at };
    ctx.audit(&st.db, "payroll.run_created", json!({ "run_id": run.id, "month": month_key(start) })).await;
    Ok(run)
}

/// A run line for an employee's days `from`..`to` of a month, with the month's pension contributions.
fn new_line(e: &Employee, from: Date, to: Date) -> RunLine {
    let mut l = RunLine {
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
    };
    set_pension(&mut l, e);
    l
}

/// The pension contributions of the line's days from the day the employee is insured, from their insurance as it
/// is now.
fn set_pension(l: &mut RunLine, e: &Employee) {
    let (start, end) = l.period();
    let month_days = u32::from(month_bounds(start).1.day());
    l.pension = e.data.pension.as_ref().and_then(|p| {
        let from = v::parse_date(&p.registered_on)?.max(start);
        let days = u32::try_from((end - from).whole_days() + 1).ok().filter(|d| *d > 0)?;
        p.contribution(&e.data, days, month_days)
    });
}

/// Approves a draft: the deductions within the Labour Law's limits, loan instalments consented and within the loan,
/// UAE nationals paid the minimum wage unless the approver overrides it with a reason (audited). A final
/// settlement ends the employment on its last day.
async fn approve_run(st: &AppState, ctx: &CompanyCtx, id: Uuid, wage_override: Option<String>) -> AppResult<Run> {
    ctx.require(Role::Admin)?;
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be approved"));
    }
    crate::filings::ensure_unlocked(&st.db, ctx.id, run.booked_on()).await?; // salaries post at the month end
    let runs = load_runs(st, ctx).await?;
    let mut e = Errors::default();
    loans::check(&loans::load(st, ctx, None).await?, &runs, &run, &mut e);
    let mut below = Vec::new();
    if run.kind == "regular" {
        let employees = load_employees(st, ctx).await?;
        let basis = load_settings(st, ctx).await?.minimum_wage_basis.unwrap_or_else(|| "basic".into());
        for (i, l) in run.data.lines.iter().enumerate() {
            if !l.within_art25() {
                e.add(format!("lines.{i}.deductions"), "exceeds_legal_limit");
            }
            let joining =
                employees.iter().find(|x| x.id == l.employee_id).and_then(|x| v::parse_date(&x.data.joining_date));
            if below_emirati_minimum(l, joining, run.month, &basis) {
                below.push((i, l.employee_id));
            }
        }
    }
    match (below.is_empty(), wage_override) {
        (true, _) => {}
        (false, Some(reason)) => {
            e.text("minimum_wage_override", &reason, 3, 500);
            let employees = below.iter().map(|(_, id)| *id).collect();
            let at = rfc3339(OffsetDateTime::now_utc());
            run.data.minimum_wage_override = Some(Override { by: ctx.auth.name.clone(), at, reason, employees });
        }
        (false, None) => below.iter().for_each(|(i, _)| e.add(format!("lines.{i}"), "below_emirati_minimum_wage")),
    }
    e.finish()?;
    // The role accounts the run books to need a code of their own (`ledger::role_code`).
    let custom = crate::ledger::settings(st, ctx).await?.accounts;
    let pension = run.data.lines.iter().any(|l| l.pension.is_some());
    let recovered = run.data.lines.iter().any(|l| !l.recovered().is_zero());
    for (books, code) in
        [(pension, acct::PENSION_PAYABLE), (pension, acct::PENSION_EMPLOYER), (recovered, acct::EMPLOYEE_ADVANCES)]
    {
        if books {
            crate::ledger::role_code_for(&custom, code)?;
        }
    }
    run.status = "approved".into();
    run.data.approved_by = Some(ctx.auth.name.clone());
    run.data.approved_at = Some(rfc3339(OffsetDateTime::now_utc()));
    let mut tx = ctx.begin(&st.db).await?;
    // Two approvals recovering the same loan: the second waits here, then sees the first's instalments.
    let lent: Vec<Uuid> = run.data.lines.iter().flat_map(|l| &l.deduction_items).filter_map(|d| d.loan_id).collect();
    if !lent.is_empty() {
        sqlx::query("SELECT id FROM employee_loans WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
            .bind(ctx.id)
            .bind(&lent)
            .execute(&mut *tx)
            .await?;
        let mut e = Errors::default();
        loans::check(&loans::load(st, ctx, None).await?, &load_runs(st, ctx).await?, &run, &mut e);
        e.finish()?;
    }
    save_run_in(&mut tx, ctx, &run, "draft").await?;
    if let Some(s) = &run.data.settlement {
        settlement::end_employment(&mut tx, ctx, s).await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "payroll.run_approved", json!({ "run_id": id, "month": month_key(run.month), "kind": run.kind }))
        .await;
    if let Some(o) = &run.data.minimum_wage_override {
        ctx.audit(&st.db, "payroll.minimum_wage_override", json!({ "run_id": id, "employees": o.employees })).await;
    }
    Ok(run)
}

/// MOHRE's minimum monthly wage for UAE nationals in the private sector, AED 6,000 from 1 January 2026: for work
/// permits issued from then (joiners here), and for everyone from 1 July 2026 (earlier contracts had until 30 June).
fn below_emirati_minimum(l: &RunLine, joining: Option<Date>, month: Date, basis: &str) -> bool {
    use time::macros::date;
    let applies =
        month >= date!(2026 - 07 - 01) || (month >= date!(2026 - 01 - 01) && joining >= Some(date!(2026 - 01 - 01)));
    let wage = if basis == "gross" { l.fixed } else { l.basic };
    l.nationality == "AE" && applies && wage < Decimal::from(6_000)
}

async fn find_run_by_month(st: &AppState, ctx: &CompanyCtx, month: &str) -> AppResult<Run> {
    let first = parse_month(month).ok_or_else(|| AppError::field("month", "invalid"))?;
    load_runs(st, ctx)
        .await?
        .into_iter()
        .find(|r| r.month == first && r.kind == "regular")
        .ok_or_else(AppError::not_found)
}

async fn gratuity_report(st: &AppState, ctx: &CompanyCtx, as_of: Date) -> AppResult<Value> {
    let runs = load_runs(st, ctx).await?;
    let list: Vec<Value> = load_employees(st, ctx)
        .await?
        .into_iter()
        .filter_map(|e| {
            let joining = v::parse_date(&e.data.joining_date)?;
            let until = e.data.end_date.as_deref().and_then(v::parse_date).map_or(as_of, |l| l.min(as_of));
            // The entitlement ends where a pension insures the employee; the provision as the books count it.
            let legal = service_end(&e.data, until);
            let unpaid = unpaid_days(&runs, e.id, legal);
            let booked = if insured(&runs, e.id, until) { legal } else { until };
            // UAE nationals are covered by the pension scheme instead of gratuity (Art. 51(1)); a settled leaver
            // was paid it.
            let national = e.data.nationality == "AE";
            let settled = settled(&runs, e.id).filter(|r| r.booked_on() <= as_of).map(|r| r.id);
            let (years, entitlement) = gratuity(e.data.basic, joining, legal, unpaid, true);
            let zero = round2(Decimal::ZERO);
            let none = national || settled.is_some();
            let provision = match none {
                true => zero,
                false => gratuity(e.data.basic, joining, booked, unpaid_days(&runs, e.id, until), false).1,
            };
            Some(json!({
                "employee_id": e.id, "name": e.data.name, "joining_date": e.data.joining_date, "end_date": e.data.end_date,
                "basic": e.data.basic, "years": years, "unpaid_leave_days": unpaid, "national": national,
                "pension": e.data.pension.as_ref().map(|p| &p.scheme), "settlement_id": settled,
                "entitlement": if none { zero } else { entitlement }, "provision": provision,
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
    // A month's regular run before its settlements: a settlement releases the provision the month's run measured.
    runs.sort_by_key(|r| (r.month, r.kind == "settlement"));
    let settings = load_settings(st, ctx).await?;
    let pay_account = settings.payment_account.unwrap_or_else(|| acct::BANK.into());
    let employees = load_employees(st, ctx).await?;
    let roles = Roles::of(&crate::ledger::settings(st, ctx).await?.accounts);
    let mut out = run_postings(&runs, &employees, &pay_account, &roles);
    out.extend(loans::postings(&loans::load(st, ctx, None).await?, &roles).into_iter().map(|p| (None, p)));
    Ok(out)
}

/// The company's codes of the role accounts payroll books to (`ledger::role_code`).
pub(crate) struct Roles {
    advances: String,
    pension: String,
    employer_pension: String,
}

impl Roles {
    fn of(custom: &[crate::ledger::CustomAccount]) -> Self {
        let role = |c: &str| crate::ledger::role_code(custom, c).unwrap_or_else(|| c.into());
        Roles {
            advances: role(acct::EMPLOYEE_ADVANCES),
            pension: role(acct::PENSION_PAYABLE),
            employer_pension: role(acct::PENSION_EMPLOYER),
        }
    }
}

/// Accrual: pay and the gratuity provision are costs at the month end (a settlement's on its last day), payment
/// clears 2200. Cash: pay is a cost on the payment date, pension contributions when 2310 is paid
/// (`ledger::derive`), and there is no provision. `runs` must be sorted by month, regular runs first.
fn run_postings(
    runs: &[Run],
    employees: &[Employee],
    pay_account: &str,
    roles: &Roles,
) -> Vec<(Option<Basis>, Posting)> {
    use std::collections::{HashMap, HashSet};
    let accrual = Some(Basis::Accrual);
    let employees: HashMap<Uuid, &Employee> = employees.iter().map(|e| (e.id, e)).collect();
    let mut out = Vec::new();
    let mut provided: HashMap<Uuid, Decimal> = HashMap::new();
    let mut unpaid: HashMap<Uuid, u32> = HashMap::new();
    let (mut settled, mut insured): (HashSet<Uuid>, HashSet<Uuid>) = Default::default();
    for r in runs.iter().filter(|r| r.status != "draft") {
        let (gross, deductions, net) = totals(&r.data.lines);
        let date = r.booked_on();
        let reference = match r.data.settlement {
            Some(_) => format!("Final settlement {}", month_key(r.month)),
            None => format!("Payroll {}", month_key(r.month)),
        };
        let posting = |date: Date, memo: &str, lines: Vec<PostLine>| Posting {
            date,
            source: "payroll",
            source_id: Some(r.id),
            reference: reference.clone(),
            memo: memo.into(),
            lines: lines.into_iter().filter(|l| !(l.debit.is_zero() && l.credit.is_zero())).collect(),
        };
        let sum = |f: fn(&RunLine) -> Decimal| round2(r.data.lines.iter().map(f).sum());
        let (pension, recovered) = (sum(RunLine::pension_employee), sum(RunLine::recovered));
        // Absence, penalties and other deductions reduce the salary cost; the pension share is owed to the fund,
        // loan instalments repay the loan.
        let other = deductions - pension - recovered;
        let mut lines = Vec::new();
        let (memo, costs) = match &r.data.settlement {
            None => {
                lines.push(PostLine::debit(acct::SALARIES, gross));
                ("Salaries", vec![PostLine::debit(acct::SALARIES, net + recovered)])
            }
            Some(s) => {
                // The leaver's provision is used and released: the difference with what is owed is a cost (or a
                // release) of the settlement (`settlement.rs`).
                let held = provided.insert(s.employee_id, Decimal::ZERO).unwrap_or_default();
                settled.insert(s.employee_id);
                let pay = s.leave_pay + s.notice_pay + s.salary;
                lines.extend([
                    PostLine::debit(acct::GRATUITY_PROVISION, held),
                    PostLine::debit(acct::GRATUITY, (s.gratuity - held).max(Decimal::ZERO)),
                    PostLine::credit(acct::GRATUITY, (held - s.gratuity).max(Decimal::ZERO)),
                    PostLine::debit(acct::SALARIES, pay),
                    PostLine::debit(acct::TRAVEL, s.ticket),
                ]);
                let costs = vec![
                    PostLine::debit(acct::GRATUITY, s.gratuity),
                    PostLine::debit(acct::SALARIES, pay),
                    PostLine::debit(acct::TRAVEL, s.ticket),
                    PostLine::credit(acct::SALARIES, other),
                ];
                ("Final settlement", costs)
            }
        };
        lines.extend([
            PostLine::credit(acct::SALARIES_PAYABLE, net),
            PostLine::credit(acct::SALARIES, other),
            PostLine::credit(&roles.pension, pension),
            PostLine::credit(&roles.advances, recovered),
        ]);
        out.push((accrual, posting(date, memo, lines)));
        let employer = sum(|l| l.pension.as_ref().map_or(Decimal::ZERO, |p| p.employer));
        if !employer.is_zero() {
            out.push((
                accrual,
                posting(
                    date,
                    "Employer pension contributions",
                    vec![
                        PostLine::debit(&roles.employer_pension, employer),
                        PostLine::credit(&roles.pension, employer),
                    ],
                ),
            ));
        }
        let employer = sum(|l| l.employer_costs);
        if !employer.is_zero() {
            // shortcut: employer costs are paid outside payroll, so both bases book them at the month end;
            // date them by their payment on the cash basis once payroll records that payment.
            out.push((
                None,
                posting(
                    date,
                    "Employer contributions",
                    vec![PostLine::debit(acct::SALARIES, employer), PostLine::credit(acct::ACCRUED_EXPENSES, employer)],
                ),
            ));
        }
        if let Some(paid) = r.data.paid_on.as_deref().and_then(v::parse_date) {
            let pay_account = r.data.paid_from.as_deref().unwrap_or(pay_account);
            let paid_lines = vec![PostLine::debit(acct::SALARIES_PAYABLE, net), PostLine::credit(pay_account, net)];
            out.push((accrual, posting(paid, "Salaries paid", paid_lines)));
            let mut cash = costs;
            cash.extend([PostLine::credit(pay_account, net), PostLine::credit(&roles.advances, recovered)]);
            out.push((Some(Basis::Cash), posting(paid, "Salaries paid", cash)));
        }
        // A salary the bank returned is owed again (2200), until it is paid again; on the cash basis it was not paid.
        for x in &r.data.returns {
            let Some(day) = v::parse_date(&x.date) else { continue };
            for (basis, owed) in [(Basis::Accrual, acct::SALARIES_PAYABLE), (Basis::Cash, acct::SALARIES)] {
                let (debit, credit) =
                    if x.amount > Decimal::ZERO { (x.account.as_str(), owed) } else { (owed, x.account.as_str()) };
                let a = x.amount.abs();
                let memo =
                    if x.amount > Decimal::ZERO { "Salary returned by the bank" } else { "Returned salary paid again" };
                out.push((
                    Some(basis),
                    posting(day, memo, vec![PostLine::debit(debit, a), PostLine::credit(credit, a)]),
                ));
            }
        }
        // Gratuity provision: re-measured to the accrued amount at each payroll month end.
        for l in &r.data.lines {
            *unpaid.entry(l.employee_id).or_default() += not_service(l);
            if covered(l) {
                insured.insert(l.employee_id);
            }
        }
        if r.data.settlement.is_some() {
            continue;
        }
        let month_end = month_bounds(r.month).1;
        let mut provision = Decimal::ZERO;
        for line in r.data.lines.iter().filter(|l| l.nationality != "AE" && !settled.contains(&l.employee_id)) {
            let Some(e) = employees.get(&line.employee_id) else { continue };
            let Some(joining) = v::parse_date(&e.data.joining_date) else { continue };
            let until = e.data.end_date.as_deref().and_then(v::parse_date).map_or(month_end, |l| l.min(month_end));
            // From the first run that records a pension (`insured`): earlier months keep what they booked.
            let until = if insured.contains(&e.id) { service_end(&e.data, until) } else { until };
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
                posting(
                    month_end,
                    "End-of-service gratuity provision",
                    vec![PostLine::debit(debit, provision.abs()), PostLine::credit(credit, provision.abs())],
                ),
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
        .route("/api/companies/{cid}/payroll/runs/{id}/pension", get(get_pension))
        .route("/api/companies/{cid}/payroll/import", post(import::import_register))
        .route("/api/companies/{cid}/payroll/import-presets", axum::routing::put(import::put_presets))
        .merge(loans::routes())
        .merge(settlement::routes())
        .merge(wps::routes())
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
    crate::revisions::track(&mut tx, &ctx, "employees", id, &data).await?; // pay and bank details, sealed (B046)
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
    // A loan's payout is in the books.
    if !loans::load(st, ctx, Some(id)).await?.is_empty() {
        return Err(AppError::conflict(
            "employee_has_loans",
            "Employees with loans or advances cannot be deleted; set an end date",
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
    /// Without `deduction_items`: the line's deductions as one `other` deduction (the pension share and attendance's
    /// half-pay days come on top).
    #[serde(default)]
    deductions: Decimal,
    #[serde(default)]
    leave_days: u32,
    /// Every typed deduction of the line (loan instalments included: leaving one out skips it this month).
    deduction_items: Option<Vec<Deduction>>,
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
    if run.kind != "regular" {
        return Err(AppError::conflict(
            "settlement_run",
            "Delete the draft settlement and create it again to change it",
        ));
    }
    let (employees, loans) = (load_employees(&st, &ctx).await?, loans::load(&st, &ctx, None).await?);
    let mut e = Errors::default();
    let max = Decimal::from(10_000_000);
    for (i, line) in run.data.lines.iter_mut().enumerate() {
        let Some(input) = req.lines.iter().find(|l| l.employee_id == line.employee_id) else { continue };
        let f = |k: &str| format!("lines.{i}.{k}");
        e.decimal(&f("variable"), input.variable, Decimal::ZERO, max, 2);
        e.decimal(&f("deductions"), input.deductions, Decimal::ZERO, max, 2);
        line.variable = input.variable;
        line.deduction_items = match &input.deduction_items {
            Some(items) => items.clone(),
            None if input.deductions > Decimal::ZERO => {
                vec![Deduction { kind: "other".into(), amount: input.deductions, loan_id: None, note: None }]
            }
            None => Vec::new(),
        };
        if line.deduction_items.len() > 20 {
            e.add(f("deduction_items"), "too_long");
        }
        for (k, d) in line.deduction_items.iter().enumerate() {
            let g = |x: &str| format!("lines.{i}.deduction_items.{k}.{x}");
            if !DEDUCTION_KINDS.contains(&d.kind.as_str()) {
                e.add(g("kind"), "invalid");
            }
            e.decimal(&g("amount"), d.amount, Decimal::new(1, 2), max, 2);
            e.opt_text(&g("note"), &d.note, 200);
            let lends = ["loan", "advance"].contains(&d.kind.as_str());
            match d.loan_id.map(|id| loans.iter().find(|l| l.id == id && l.employee_id == line.employee_id)) {
                None if lends => e.add(g("loan_id"), "required"),
                Some(_) if !lends => e.add(g("loan_id"), "invalid"),
                Some(None) => e.add(g("loan_id"), "not_found"),
                // Art. 25(1)(a): a loan is recovered with the worker's written consent only.
                Some(Some(l)) if l.data.consent_file.is_none() => e.add(g("loan_id"), "consent_required"),
                _ => {}
            }
        }
        if input.leave_days > line.days() {
            e.add(f("leave_days"), "out_of_range");
        } else {
            line.leave_days = input.leave_days;
        }
        // The contributions follow the employee's insurance as it is now.
        if let Some(emp) = employees.iter().find(|x| x.id == line.employee_id) {
            set_pension(line, emp);
        }
        line.recompute();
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

#[derive(Deserialize, Default)]
struct ApproveIn {
    /// Approve UAE nationals paid below the minimum wage anyway, for this reason (audited).
    minimum_wage_override: Option<String>,
}

/// Approves a draft run (the body is optional). The answer's `warnings` lists workers the WPS 85% rule may count
/// as unpaid: `under_85` even leaving lawful deductions out, `under_85_lawful` only when they count.
async fn post_approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    body: axum::body::Bytes,
) -> AppResult<Json<Value>> {
    let req: ApproveIn = match body.iter().all(u8::is_ascii_whitespace) {
        true => ApproveIn::default(),
        false => serde_json::from_slice(&body).map_err(|_| AppError::bad_request("Invalid JSON"))?,
    };
    let reason = req.minimum_wage_override.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    let run = approve_run(&st, &ctx, id, reason).await?;
    let mut out = run_json(&st, &ctx, &run).await?;
    let (under, lawful) = run.under_85();
    let warn =
        |code: &'static str, ids: Vec<Uuid>| ids.into_iter().map(move |e| json!({ "code": code, "employee_id": e }));
    out["warnings"] = json!(warn("under_85", under).chain(warn("under_85_lawful", lawful)).collect::<Vec<_>>());
    Ok(Json(out))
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
    let mut runs = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE company_id = $1 ORDER BY id FOR UPDATE"
    )))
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
    if run.kind != "regular" {
        return Err(AppError::conflict("settlement_run", "A final settlement takes no attendance"));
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

/// The run's pension contributions per employee, by scheme, for the funds' monthly schedules. `payable` (the
/// employee's and the employer's shares, what the employer pays the fund) adds up to what the run credits to 2310;
/// the government's share is the fund's to collect.
async fn get_pension(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let run = load_run(&st, &ctx, id).await?;
    let employees = load_employees(&st, &ctx).await?;
    let mut lines: Vec<(&RunLine, &pension::Contribution)> =
        run.data.lines.iter().filter_map(|l| Some((l, l.pension.as_ref()?))).collect();
    lines.sort_by(|a, b| (&a.1.scheme, &a.0.name).cmp(&(&b.1.scheme, &b.0.name)));
    let number = |l: &RunLine| {
        employees.iter().find(|e| e.id == l.employee_id).and_then(|e| e.data.pension.as_ref()?.number.clone())
    };
    let header = [
        "scheme",
        "employee",
        "pension_number",
        "emirates_id_or_labour_card",
        "period_start",
        "period_end",
        "contribution_salary",
        "employee_share",
        "employer_share",
        "government_share",
        "payable",
    ];
    let rows = lines.iter().map(|(l, c)| {
        vec![
            json!(c.scheme),
            json!(l.name),
            json!(number(l)),
            json!(l.person_id),
            json!(l.start),
            json!(l.end),
            json!(c.salary),
            json!(c.employee),
            json!(c.employer),
            json!(c.government),
            json!(round2(c.employee + c.employer)),
        ]
    });
    ctx.audit(&st.db, "payroll.pension_exported", json!({ "run_id": id })).await;
    let name = format!("pension-contributions-{}.csv", month_key(run.month));
    Ok(crate::io::download("text/csv; charset=utf-8", name, crate::io::csv(&header, rows)))
}

/// A bank line paid the run (`Some((date, account))`) or that match was undone (`None`), from the bank module's
/// `payroll_run` match: an approved run becomes paid on the line's date from its account, as "Mark as paid" does
/// (with the expense claims paid with it); a run paid on another date or account moves its payment to the line's.
/// The undo puts back what the match changed. Both dates must be open.
pub(crate) async fn settle_bank(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    line: Uuid,
    paid: Option<(Date, &str)>,
) -> AppResult<()> {
    let mut run = load_run(st, ctx, id).await?;
    let from = run.status.clone();
    let mut dates: Vec<Date> = run.data.paid_on.as_deref().and_then(v::parse_date).into_iter().collect();
    match paid {
        Some((date, account)) => {
            if !["approved", "paid"].contains(&from.as_str()) || run.data.bank.is_some() {
                return Err(AppError::field("links", "run_not_payable"));
            }
            let before = run.data.paid_on.clone().zip(run.data.paid_from.clone());
            run.data.bank = Some(BankPayment { line, before });
            run.status = "paid".into();
            run.data.paid_on = Some(date.to_string());
            run.data.paid_from = Some(account.to_string());
            run.data.paid_by.get_or_insert_with(|| ctx.auth.name.clone());
            dates.push(date);
        }
        None => {
            let Some(b) = run.data.bank.take().filter(|b| b.line == line) else { return Ok(()) };
            match b.before {
                Some((on, account)) => {
                    dates.extend(v::parse_date(&on));
                    (run.data.paid_on, run.data.paid_from) = (Some(on), Some(account));
                }
                // Returned salaries are of a paid run (`record_return`): they go first.
                None if !run.data.returns.is_empty() => {
                    return Err(AppError::conflict(
                        "salary_returned",
                        "Undo the returned salaries of this run on their bank lines first",
                    ));
                }
                None => {
                    run.status = "approved".into();
                    (run.data.paid_on, run.data.paid_from, run.data.paid_by) = (None, None, None);
                }
            }
        }
    }
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, dates).await?;
    let mut tx = ctx.begin(&st.db).await?;
    save_run_in(&mut tx, ctx, &run, &from).await?;
    // The claims paid with the run follow its payment (`post_paid`).
    let claims = crate::claims::unsettle_run(&mut tx, ctx, id).await?;
    if let (Some(on), Some(account)) = (run.data.paid_on.as_deref().and_then(v::parse_date), run.data.paid_from.clone())
    {
        crate::claims::settle_run(&mut tx, ctx, id, on, &account).await?;
    }
    tx.commit().await?;
    let undone = paid.is_none();
    ctx.audit(&st.db, "payroll.run_paid", json!({ "run_id": id, "via": "bank", "undone": undone, "claims": claims }))
        .await;
    Ok(())
}

/// A bank line returned an employee's salary of a paid run (`amount` > 0, it is owed again) or paid it again
/// (< 0), from the bank module's `payroll_return` match; `None` undoes it. What is paid again never exceeds what
/// came back, nor what came back the employee's net pay.
pub(crate) async fn record_return(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    employee: Uuid,
    line: Uuid,
    entry: Option<(Date, &str, Decimal)>,
) -> AppResult<String> {
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "paid" {
        return Err(AppError::field("links", "run_not_paid"));
    }
    let l = run
        .data
        .lines
        .iter()
        .find(|l| l.employee_id == employee)
        .ok_or_else(|| AppError::field("links", "not_in_run"))?;
    // No name: bank lines show to members without payroll.
    let label = format!("Payroll {} · returned salary", month_key(run.month));
    let net = l.net();
    match entry {
        Some((date, account, amount)) => {
            let open: Decimal = run.data.returns.iter().filter(|x| x.employee_id == employee).map(|x| x.amount).sum();
            let returned: Decimal = run
                .data
                .returns
                .iter()
                .filter(|x| x.employee_id == employee && x.amount > Decimal::ZERO)
                .map(|x| x.amount)
                .sum();
            if (amount > Decimal::ZERO && returned + amount > net)
                || (amount < Decimal::ZERO && open + amount < Decimal::ZERO)
            {
                return Err(AppError::field("links", "allocations_must_equal_amount"));
            }
            crate::filings::ensure_unlocked(&st.db, ctx.id, date).await?;
            run.data.returns.push(Returned {
                line,
                employee_id: employee,
                date: date.to_string(),
                account: account.into(),
                amount,
            });
        }
        None => {
            let Some(at) = run.data.returns.iter().position(|x| x.line == line) else { return Ok(label) };
            // Taking back a return its payment again relied on would leave that payment paying nothing.
            let x = &run.data.returns[at];
            let open: Decimal = run
                .data
                .returns
                .iter()
                .filter(|r| r.employee_id == x.employee_id && r.line != line)
                .map(|r| r.amount)
                .sum();
            if x.amount > Decimal::ZERO && open < Decimal::ZERO {
                return Err(AppError::conflict("return_paid_again", "Undo the payment of this returned salary first"));
            }
            if let Some(d) = v::parse_date(&x.date) {
                crate::filings::ensure_unlocked(&st.db, ctx.id, d).await?;
            }
            run.data.returns.remove(at);
        }
    }
    save_run(st, ctx, &run, "paid").await?;
    ctx.audit(
        &st.db,
        "payroll.salary_returned",
        json!({ "run_id": id, "employee_id": employee, "undone": entry.is_none() }),
    )
    .await;
    Ok(label)
}

/// Approved and paid runs a money-out bank line could be the payment of: the run's net in AED.
pub(crate) async fn payable_runs(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, String, Date, Decimal)>> {
    if !ctx.payroll_totals {
        return Ok(Vec::new());
    }
    Ok(load_runs(st, ctx)
        .await?
        .into_iter()
        .filter(|r| r.status != "draft" && r.data.bank.is_none())
        .map(|r| {
            let label = match r.kind.as_str() {
                "settlement" => format!("Final settlement {}", month_key(r.month)),
                _ => format!("Payroll {}", month_key(r.month)),
            };
            let date = r.data.paid_on.as_deref().and_then(v::parse_date).unwrap_or_else(|| r.due_on());
            (r.id, label, date, totals(&r.data.lines).2)
        })
        .collect())
}

/// Employees of paid runs whose whole net pay could be coming back (`aed` > 0, not returned yet), or whose
/// returned salary could be paid again (`aed` < 0, exactly what is open): (run, employee, label, the run's payment
/// date).
pub(crate) async fn returnable(
    st: &AppState,
    ctx: &CompanyCtx,
    aed: Decimal,
) -> AppResult<Vec<(Uuid, Uuid, String, String)>> {
    let mut out = Vec::new();
    for r in load_runs(st, ctx).await?.iter().filter(|r| r.status == "paid") {
        for l in &r.data.lines {
            let mine = r.data.returns.iter().filter(|x| x.employee_id == l.employee_id);
            let (open, any) = mine.fold((Decimal::ZERO, false), |(o, _), x| (o + x.amount, true));
            if (aed > Decimal::ZERO && !any && l.net() == aed) || (aed < Decimal::ZERO && open == -aed) {
                let paid = r.data.paid_on.clone().unwrap_or_default();
                out.push((r.id, l.employee_id, format!("{} · {}", month_key(r.month), l.name), paid));
            }
        }
    }
    Ok(out)
}

/// The run's label and net pay, for a `payroll_run` match.
pub(crate) async fn run_net(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<(String, Decimal)> {
    let run = load_run(st, ctx, id).await.map_err(|_| AppError::field("links", "invalid"))?;
    let what = if run.kind == "settlement" { "Final settlement" } else { "Payroll" };
    Ok((format!("{what} {}", month_key(run.month)), totals(&run.data.lines).2))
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
        name: "get_final_settlement",
        description: "An employee's end-of-service final settlement: gratuity, leave not taken, notice pay, ticket, loans deducted, net, due date (14 days after the last day, Labour Law Art. 53) and status.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || obj(json!({ "employee": { "type": "string", "description": "Name or id" } }), &["employee"]),
    },
    Tool {
        name: "create_final_settlement",
        description: "Create the draft final settlement of a leaver for their last working day: gratuity (Art. 51), leave not taken on the basic wage from the attendance balance, notice pay, repatriation ticket, outstanding loans deducted. Approve and pay it like a pay run.",
        access: Access::Critical,
        min_role: Role::Admin,
        schema: || {
            obj(
                json!({ "employee": { "type": "string", "description": "Name or id" },
                        "last_day": { "type": "string", "description": "YYYY-MM-DD" },
                        "reason": { "type": "string", "enum": settlement::REASONS },
                        "notice_days": { "type": "integer", "description": "Notice not served, paid in lieu (0-90)" },
                        "notice_by_worker": { "type": "boolean", "description": "The worker owes the notice: deducted" },
                        "leave_days": { "type": "string", "description": "Unused annual leave days; default: the attendance balance" },
                        "ticket": { "type": "string", "description": "Repatriation ticket in AED" } }),
                &["employee", "last_day", "reason"],
            )
        },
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
        column: "employee_loans.data",
        aad: "employee_loans",
        select: "SELECT id, data FROM employee_loans WHERE company_id = $1",
        update: "UPDATE employee_loans SET data = $2 WHERE id = $1",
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
            let run = approve_run(st, ctx, run.id, None).await?;
            Ok((run.to_json(), card(format!("Payroll {} approved", month_key(run.month)))))
        }
        "get_final_settlement" | "create_final_settlement" => {
            let who = s("employee").unwrap_or_default().to_lowercase();
            let employees = load_employees(st, ctx).await?;
            let mut found =
                employees.iter().filter(|e| e.id.to_string() == who || e.data.name.to_lowercase().contains(&who));
            let (Some(e), None) = (found.next(), found.next()) else {
                return Err(AppError::field(
                    "employee",
                    if who.is_empty() { "required" } else { "ambiguous_or_unknown" },
                ));
            };
            if name == "get_final_settlement" {
                let runs = load_runs(st, ctx).await?;
                let run = runs.iter().find(|r| r.data.settlement.as_ref().is_some_and(|x| x.employee_id == e.id));
                return Ok((run.map_or_else(|| json!({ "settlement": null }), Run::to_json), None));
            }
            let req = settlement::SettlementIn {
                employee_id: Some(e.id),
                last_day: s("last_day").unwrap_or_default(),
                reason: s("reason").unwrap_or_default(),
                notice_days: input["notice_days"].as_u64().map_or(0, |n| n.min(1000) as u32),
                notice_by_worker: input["notice_by_worker"] == true,
                leave_days: s("leave_days").and_then(|d| d.parse().ok()),
                ticket: s("ticket").and_then(|d| d.parse().ok()).unwrap_or_default(),
                ..Default::default()
            };
            let run = settlement::create(st, ctx, req).await?;
            let net = totals(&run.data.lines).2;
            Ok((run.to_json(), card(format!("Draft final settlement of {}: net AED {net}", e.data.name))))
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

    fn roles() -> Roles {
        Roles::of(&[])
    }

    fn item(kind: &str, amount: &str) -> Deduction {
        Deduction { kind: kind.into(), amount: d(amount), loan_id: None, note: None }
    }

    /// Debit minus credit per account over postings of one basis.
    fn balances(posts: &[(Option<Basis>, Posting)], basis: Basis) -> std::collections::BTreeMap<String, Decimal> {
        let mut out = std::collections::BTreeMap::new();
        for (_, p) in posts.iter().filter(|(b, _)| b.is_none_or(|b| b == basis)) {
            assert!(p.is_balanced(), "{p:?}");
            for l in &p.lines {
                *out.entry(l.account.clone()).or_insert(Decimal::ZERO) += l.debit - l.credit;
            }
        }
        out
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
            minimum_wage_basis: None,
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
            kind: "regular".into(),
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
        let tagged = run_postings(&runs, &[employee], "1010", &roles());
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
            kind: "regular".into(),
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
        let posts = run_postings(&runs, &[employee], "1010", &roles());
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

    #[test]
    fn a_pension_counts_from_the_run_that_records_it() {
        let id = Uuid::now_v7();
        let pension = |since: &str| pension::Pension {
            scheme: "gcc".into(),
            registered_on: since.into(),
            country: Some("SA".into()),
            employee_rate: Some(d("9")),
            employer_rate: Some(d("12")),
            ..Default::default()
        };
        let mut data = EmployeeData {
            joining_date: "2022-01-01".into(),
            nationality: "SA".into(),
            basic: d("10000"),
            pension: Some(pension("2026-11-16")),
            ..Default::default()
        };
        // Contributions start the day the employee is insured: half of November, none before.
        let nov = new_line(&Employee { id, data: data.clone() }, date!(2026 - 11 - 01), date!(2026 - 11 - 30));
        assert_eq!(nov.pension.map(|p| p.employee), Some(d("450.00")));
        assert!(
            new_line(&Employee { id, data: data.clone() }, date!(2026 - 10 - 01), date!(2026 - 10 - 31))
                .pension
                .is_none()
        );

        // October and November were booked before the employer recorded the pension (insured from 2024): their
        // provision stays; December's run, the first with the pension, ends the service there and releases it.
        data.pension = Some(pension("2024-01-01"));
        let employee = Employee { id, data };
        let mk = |month: Date, insured: bool| {
            let mut l = RunLine {
                employee_id: id,
                nationality: "SA".into(),
                ..line("10000", "0", "0", 0, &month.to_string(), &month_bounds(month).1.to_string())
            };
            if insured {
                set_pension(&mut l, &employee);
            }
            Run {
                id: Uuid::now_v7(),
                month,
                status: "approved".into(),
                kind: "regular".into(),
                data: RunData { lines: vec![l], ..Default::default() },
                updated_at: OffsetDateTime::UNIX_EPOCH,
            }
        };
        let runs =
            [mk(date!(2026 - 10 - 01), false), mk(date!(2026 - 11 - 01), false), mk(date!(2026 - 12 - 01), true)];
        let provision = |runs: &[Run], month: &str| -> Decimal {
            run_postings(runs, std::slice::from_ref(&employee), "1010", &roles())
                .iter()
                .filter(|(_, p)| p.memo.starts_with("End-of-service") && p.date.to_string().starts_with(month))
                .flat_map(|(_, p)| &p.lines)
                .filter(|l| l.account == acct::GRATUITY_PROVISION)
                .map(|l| l.credit - l.debit)
                .sum()
        };
        let accrued = |until: Date| gratuity(d("10000"), date!(2022 - 01 - 01), until, 0, false).1;
        assert_eq!(provision(&runs, "2026-10"), accrued(date!(2026 - 10 - 31)), "October as it was booked");
        assert_eq!(provision(&runs, "2026-11"), accrued(date!(2026 - 11 - 30)) - accrued(date!(2026 - 10 - 31)));
        assert_eq!(provision(&runs, "2026-12"), accrued(date!(2023 - 12 - 31)) - accrued(date!(2026 - 11 - 30)));
        assert!(insured(&runs, id, date!(2026 - 12 - 31)) && !insured(&runs, id, date!(2026 - 11 - 30)));
    }

    #[test]
    fn gratuity_service_ends_where_a_pension_starts() {
        let mut e = EmployeeData { joining_date: "2022-01-01".into(), ..Default::default() };
        let until = date!(2026 - 11 - 30);
        assert_eq!(service_end(&e, until), until, "no pension");
        // A GCC national insured from 2024: two years of gratuity service, none after.
        e.pension =
            Some(pension::Pension { scheme: "gcc".into(), registered_on: "2024-01-01".into(), ..Default::default() });
        assert_eq!(service_end(&e, until), date!(2023 - 12 - 31));
        // Insured before joining (with another employer): no gratuity service at all.
        e.pension.as_mut().unwrap().registered_on = "2015-06-01".into();
        assert_eq!(service_end(&e, until), date!(2021 - 12 - 31));
        assert_eq!(gratuity(d("6000"), date!(2022 - 01 - 01), service_end(&e, until), 0, false).1, d("0.00"));
        // The employer chose to keep the gratuity as well.
        e.pension.as_mut().unwrap().gratuity = true;
        assert_eq!(service_end(&e, until), until);
    }

    #[test]
    fn deductions_stay_within_article_25() {
        let mut l = line("10000", "0", "0", 0, "2026-11-01", "2026-11-30");
        let with = |l: &mut RunLine, items: Vec<Deduction>| {
            l.deduction_items = items;
            l.recompute();
            l.within_art25()
        };
        // Half the wage in all: 50.00% passes, 50.01% does not (Art. 25(2)).
        assert!(with(&mut l, vec![item("loan", "3000"), item("other", "2000")]));
        assert!(!with(&mut l, vec![item("loan", "3000"), item("other", "2001")]));
        // Overpaid wages 20% (25(1)(b)), penalties 5% (25(1)(f)), damage five days' wage (25(1)(h)).
        assert!(with(&mut l, vec![item("overpayment", "2000")]) && !with(&mut l, vec![item("overpayment", "2000.01")]));
        assert!(with(&mut l, vec![item("penalty", "500")]) && !with(&mut l, vec![item("penalty", "500.01")]));
        assert!(with(&mut l, vec![item("damage", "1666.66")]) && !with(&mut l, vec![item("damage", "1666.67")]));
        // Pay not earned is no deduction: absence lowers the wage the limits are of.
        assert!(with(&mut l, vec![item("absence", "4000"), item("other", "3000")]));
        assert!(!with(&mut l, vec![item("absence", "4000"), item("other", "3000.01")]));
        // The pension share counts (Art. 25(1)(c)).
        l.pension = Some(pension::Contribution { employee: d("1100"), ..Default::default() });
        assert!(!with(&mut l, vec![item("other", "3900.01")]));
        assert_eq!(l.deductions, d("5000.01"));
    }

    #[test]
    fn the_85_percent_rule_leaves_lawful_deductions_out() {
        let mut l = line("10000", "0", "0", 0, "2026-11-01", "2026-11-30");
        l.deduction_items = vec![item("other", "2000")];
        l.recompute();
        assert_eq!(l.under_85(), (true, true), "8,000 of 10,000 transferred");
        l.deduction_items = vec![item("other", "1500")];
        l.recompute();
        assert_eq!(l.under_85(), (false, false), "exactly 85%");
        // The pension share and a consented loan's instalment: below 85% only if they count.
        l.deduction_items = vec![item("loan", "1000")];
        l.pension = Some(pension::Contribution { employee: d("1100"), ..Default::default() });
        l.recompute();
        assert_eq!(l.under_85(), (false, true));
    }

    #[test]
    fn minimum_wage_for_uae_nationals() {
        let mut l = line("8000", "0", "0", 0, "2026-07-01", "2026-07-31");
        (l.nationality, l.basic) = ("AE".into(), d("5999.99"));
        let old = Some(date!(2024 - 05 - 01));
        // Earlier contracts until 30 June 2026; everyone from July; permits from 1 January 2026 at once.
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 06 - 01), "basic"));
        assert!(below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "basic"));
        assert!(below_emirati_minimum(&l, Some(date!(2026 - 01 - 01)), date!(2026 - 01 - 01), "basic"));
        assert!(!below_emirati_minimum(&l, Some(date!(2026 - 01 - 01)), date!(2025 - 12 - 01), "basic"));
        // The basis: basic, or basic with the fixed allowances.
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "gross"));
        l.basic = d("6000");
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "basic"));
        l.nationality = "IN".into();
        l.basic = d("1000");
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "basic"));
    }

    #[test]
    fn pension_and_loans_post_to_their_accounts() {
        let id = Uuid::now_v7();
        let employee = Employee {
            id,
            data: EmployeeData { joining_date: "2024-01-01".into(), nationality: "AE".into(), ..Default::default() },
        };
        let mut l = RunLine {
            employee_id: id,
            nationality: "AE".into(),
            ..line("10000", "0", "0", 0, "2026-11-01", "2026-11-30")
        };
        l.pension = Some(pension::Contribution {
            employee: d("1100"),
            employer: d("1250"),
            government: d("250"),
            ..Default::default()
        });
        l.deduction_items = vec![Deduction { loan_id: Some(Uuid::now_v7()), ..item("advance", "1000") }];
        l.recompute();
        let run = Run {
            id: Uuid::now_v7(),
            month: date!(2026 - 11 - 01),
            status: "paid".into(),
            kind: "regular".into(),
            data: RunData { lines: vec![l], paid_on: Some("2026-12-01".into()), ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let posts = run_postings(&[run], &[employee], "1010", &roles());
        let salaries = &posts.iter().find(|(_, p)| p.memo == "Salaries").unwrap().1;
        assert_eq!(
            salaries.lines,
            [
                PostLine::debit(acct::SALARIES, d("10000")),
                PostLine::credit(acct::SALARIES_PAYABLE, d("7900")),
                PostLine::credit(acct::PENSION_PAYABLE, d("1100")),
                PostLine::credit(acct::EMPLOYEE_ADVANCES, d("1000")),
            ]
        );
        let accrual = balances(&posts, Basis::Accrual);
        // 6300 is the full gross; 2310 holds both shares until paid to the fund; the advance is repaid.
        assert_eq!(
            (accrual["6300"], accrual["6305"], accrual["2310"], accrual["1460"], accrual["2200"]),
            (d("10000"), d("1250"), d("-2350"), d("-1000"), d("0"))
        );
        assert!(!accrual.contains_key(acct::GRATUITY_PROVISION), "a national has a pension, no gratuity");
        // Cash basis: the net paid and the instalment withheld are the month's cost; the pension when paid.
        let cash = balances(&posts, Basis::Cash);
        assert_eq!((cash["6300"], cash["1460"], cash.get("2310")), (d("8900"), d("-1000"), None));
    }

    #[test]
    fn a_settlement_releases_the_leavers_provision() {
        let id = Uuid::now_v7();
        let data = EmployeeData {
            joining_date: "2021-01-01".into(),
            nationality: "IN".into(),
            end_date: Some("2026-12-31".into()),
            ..Default::default()
        };
        let employee = Employee { id, data };
        let month = |m: Date| RunLine {
            employee_id: id,
            nationality: "IN".into(),
            ..line("10000", "0", "0", 0, &m.to_string(), &month_bounds(m).1.to_string())
        };
        let dec = date!(2026 - 12 - 01);
        let regular = Run {
            id: Uuid::now_v7(),
            month: dec,
            status: "paid".into(),
            kind: "regular".into(),
            data: RunData { lines: vec![month(dec)], paid_on: Some("2026-12-28".into()), ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let gratuity = gratuity(d("10000"), date!(2021 - 01 - 01), date!(2026 - 12 - 31), 0, true).1;
        let s = settlement::Settlement {
            employee_id: id,
            last_day: "2026-12-31".into(),
            gratuity,
            leave_pay: d("4000"),
            notice_pay: d("15000"),
            ..Default::default()
        };
        let mut l = RunLine { variable: gratuity + d("19000"), paid_fixed: Some(d("0")), ..month(dec) };
        l.deduction_items = vec![Deduction { loan_id: Some(Uuid::now_v7()), ..item("advance", "3000") }];
        l.recompute();
        let settled = Run {
            id: Uuid::now_v7(),
            month: dec,
            status: "approved".into(),
            kind: "settlement".into(),
            data: RunData { lines: vec![l], settlement: Some(s), ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let posts = run_postings(&[regular, settled], &[employee], "1010", &roles());
        let b = balances(&posts, Basis::Accrual);
        assert_eq!(b.get(acct::GRATUITY_PROVISION).copied().unwrap_or_default(), Decimal::ZERO, "{b:?}");
        // The whole gratuity is the year's cost: what was provided plus the true-up; net owed = all less the advance.
        assert_eq!((b["6310"], b["2200"]), (gratuity, -(gratuity + d("16000"))));
    }
}
