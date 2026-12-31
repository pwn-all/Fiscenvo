//! End-of-service final settlement (docs/PAYROLL.md "Final settlement"): an off-cycle run with one line for the
//! leaver, approved, paid and sent through WPS like any run. Federal Decree-Law No. 33 of 2021:
//! - gratuity on the last basic wage (Art. 51), nothing for UAE nationals or the days a pension insured the worker;
//! - leave not taken, paid on the basic wage (Art. 29(9); Executive Regulation, Cabinet Resolution No. 1 of 2022,
//!   Art. 19);
//! - notice pay in lieu of notice not served, by either side, on the full wage (Art. 43);
//! - the repatriation ticket, unless the worker caused the termination (Art. 13(12)): never on a dismissal under
//!   Art. 44;
//! - loans and other amounts the worker owes, deducted from the end-of-service benefits as far as they go (Art. 51(7);
//!   Executive Regulation Art. 29), and from the last wages it pays only within Art. 25's limits;
//! - approved timesheets no pay run took: their overtime is paid, their unpaid days are neither pay nor service;
//! - everything due within 14 days of the contract's end (Art. 53), for a death within 10 days of the employer learning
//!   of it (Art. 15(1)).
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use super::pay::{Pay, weigh};
use super::provisions::Terms;
use super::{Deduction, Employee, Run, RunData, RunLine, gratuity_due, loans, month_bounds, new_line};
use crate::AppState;
use crate::attendance::{Sheet, calc};
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, seal_doc};
use crate::error::{AppError, AppResult};
use crate::pdf::bi;
use crate::validate::{self as v, Errors, Input};

/// Why the contract ended. `dismissal`: by the employer without notice under Art. 44.
pub const REASONS: &[&str] = &["resignation", "termination", "contract_expiry", "dismissal", "death"];
/// What half-pay days take off the pay of the month's run or the settlement, whichever pays them.
pub(super) const HALF_PAY_NOTE: &str = "Half-pay sick and maternity days of the last month";
/// Kinds a settlement takes besides the loans, which it takes by itself.
const OWED: &[&str] = &["penalty", "overpayment", "damage", "iloe_fine", "other"];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Settlement {
    pub employee_id: Uuid,
    pub last_day: String,
    pub reason: String,
    /// A death: the day the employer learned of it, when later than the last day (Art. 15(1)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_on: Option<String>,
    /// Years of service the gratuity counts (unpaid leave and the time a pension insured the worker left out).
    pub years: Decimal,
    pub gratuity: Decimal,
    pub leave_days: Decimal,
    pub leave_pay: Decimal,
    /// Attendance at drafting, including when a contractual balance was entered instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leave_balance: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already_encashed: Option<Decimal>,
    pub notice_days: u32,
    /// The worker left without serving the notice: its pay is deducted (`notice_pay` is then 0).
    pub notice_by_worker: bool,
    pub notice_pay: Decimal,
    pub ticket: Decimal,
    /// Days of the last month worked and not paid by a regular run, and their pay.
    pub salary_days: u32,
    pub salary: Decimal,
    /// Days the month's approved run paid beyond those earned to the last day: their pay is recovered as an
    /// `overpayment` deduction.
    pub overpaid_days: u32,
    /// The run's unpaid days typed without dates: the pay also overpaid if they fell before the last day. Not
    /// deducted; the user adds it as an `overpayment` deduction when they did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undated_overpayment: Option<Decimal>,
    /// Overtime of the approved timesheets the settlement takes (its line's `attendance`), and that the user left them
    /// out.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub overtime: Decimal,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub without_timesheets: bool,
    /// Of loans, notice pay, overpaid salary and pension shares, what the settlement could not cover: still owed.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub unrecovered: Decimal,
    /// Loans and advances still owed and not deducted: the worker's signed consent is missing (Art. 25(1)(a)).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without_consent: Vec<Deduction>,
    /// Pension shares the company had paid for the worker (`RunLine.pension_carried`) at drafting.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub pension_owed: Decimal,
    /// Unpaid days of the last month its timesheet dated and no run left unpaid, and those of an earlier month no run was
    /// approved for: neither the settlement nor a later run of the month pays them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unpaid_on: Vec<String>,
    /// The half-pay days of those months that its salary does not cover: a later run of the month takes half of each off
    /// (`settled_half_pay`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub half_pay_on: Vec<String>,
    /// How many of the line's deductions were entered, the first ones; the others are worked out. Drafts without it
    /// cannot be worked out again at approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entered: Option<usize>,
    /// Who and what service the statement names, kept at approval; settlements approved without it print the company and the
    /// joining date of today.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub particulars: Option<Particulars>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Particulars {
    pub employer: String,
    pub name: String,
    pub person_id: String,
    pub joining_date: String,
}

impl Particulars {
    pub(super) async fn of(st: &AppState, ctx: &CompanyCtx, l: &RunLine, e: &Employee) -> AppResult<Self> {
        Ok(Self {
            employer: ctx.profile(&st.db).await?.legal_name,
            name: l.name.clone(),
            person_id: l.person_id.clone(),
            joining_date: e.data.joining_date.clone(),
        })
    }
}

/// How many of the `dates` fall in `from`..=`to`.
pub(super) fn between(dates: &[String], from: Date, to: Date) -> u32 {
    dates.iter().filter_map(|d| v::parse_date(d)).filter(|d| from <= *d && *d <= to).count() as u32
}

impl Settlement {
    pub fn last_day(&self) -> Date {
        v::parse_date(&self.last_day).expect("validated settlement")
    }

    /// The end-of-service benefits, which what the worker owes comes off in full (Art. 51(7)); the salary days and the
    /// overtime are wages, within Art. 25's limits.
    fn benefits(&self) -> Decimal {
        self.gratuity + self.leave_pay + self.notice_pay + self.ticket
    }

    pub(super) fn unpaid_between(&self, from: Date, to: Date) -> u32 {
        between(&self.unpaid_on, from, to)
    }

    /// The dates of `unpaid_between`.
    pub(super) fn unpaid_dates(&self, from: Date, to: Date) -> Vec<String> {
        let within = |d: &&String| v::parse_date(d).is_some_and(|d| from <= d && d <= to);
        self.unpaid_on.iter().filter(within).cloned().collect()
    }

    /// The days its salary covers: the last `salary_days` of the service that are paid, with the unpaid ones among them
    /// and right before them. The month's regular run has the days before.
    pub(super) fn salary_period(&self) -> Option<(Date, Date)> {
        let last = self.last_day();
        let (mut from, mut left) = (last.next_day()?, self.salary_days);
        while from.day() > 1 || from > last {
            let day = from.previous_day()?;
            if self.unpaid_between(day, day) == 0 {
                if left == 0 {
                    break;
                }
                left -= 1;
            }
            from = day;
        }
        (self.salary_days > 0).then_some((from, last))
    }

    /// The days its contributions are for: those its salary covers, or a last month all unpaid that no run has.
    fn insured_period(&self, employee: &Employee, run: Option<&RunLine>) -> Option<(Date, Date)> {
        self.salary_period().or_else(|| {
            let last = self.last_day();
            let from = v::parse_date(&employee.data.joining_date)?.max(month_bounds(last).0);
            let days = u32::try_from((last - from).whole_days() + 1).ok()?;
            (run.is_none() && self.unpaid_between(from, last) == days).then_some((from, last))
        })
    }

    /// The pension contributions the settlement books. Where the month's approved run (`run`: its line) counted days after
    /// the last one, what the service that ended within the month does not owe of its contributions, below 0. Otherwise those
    /// of its own days: salary days, or `sick` ones past the paid ones, which are contribution time (Decree-Law 57/2023
    /// Art. 6(1)). Of a month the person was hired again in, no more than the approved `runs` left (`pension::Left`).
    pub(super) fn pension(
        &self,
        employee: &Employee,
        terms: &Terms,
        runs: &[Run],
        sick: u32,
    ) -> Option<super::pension::Contribution> {
        let month = month_bounds(self.last_day()).0;
        let own = self.own_pension(employee, terms, super::paid_line(runs, employee.id, month), sick);
        match terms.records(employee, month) {
            Some(records) => super::pension::Left::new(&records, runs, month).take(employee, own),
            None => own,
        }
    }

    fn own_pension(
        &self,
        employee: &Employee,
        terms: &Terms,
        run: Option<&RunLine>,
        sick: u32,
    ) -> Option<super::pension::Contribution> {
        let last = self.last_day();
        if let Some(l) = run.filter(|l| l.period().1 > last) {
            let from = l.period().0;
            let insurance = terms.pension(employee)?;
            return l.pension.as_ref()?.not_owed(insurance, &employee.data.paid_as(l), from, last);
        }
        let (start, last) = self.insured_period(employee, run).filter(|_| self.salary_days > 0 || sick > 0)?;
        terms.pension(employee)?.for_salary(&employee.data, start, last, last)
    }

    /// The savings scheme's contribution likewise: it is pro rata in the last month, not waived, also when all of it was
    /// unpaid (DIFC Employment Law Art. 66(7), (8)(a); Cabinet Resolution 96/2023 Art. 6).
    fn scheme(&self, employee: &Employee, run: Option<&RunLine>) -> Option<super::provisions::Contribution> {
        use super::provisions::{Contribution, contribution};
        let last = self.last_day();
        if let Some(l) = run.filter(|l| l.period().1 > last) {
            let (from, booked) = (l.period().0, l.scheme.as_ref()?);
            employee.data.eos.as_ref()?;
            let due = contribution(&employee.data, from, last).unwrap_or_default();
            let (salary, amount) = (due.salary - booked.salary, due.amount - booked.amount);
            return (!amount.is_zero()).then(|| Contribution { salary, amount, ..booked.clone() });
        }
        let (start, last) = self.insured_period(employee, run)?;
        contribution(&employee.data, start, last)
    }

    /// Art. 53: within 14 days of the contract's end; for a death ten days from the day the employer knew (Art. 15(1)).
    pub fn due_on(&self) -> Date {
        if self.reason == "death" {
            let known = self.known_on.as_deref().and_then(v::parse_date);
            return known.unwrap_or(self.last_day()) + Duration::days(10);
        }
        self.last_day() + Duration::days(14)
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct SettlementIn {
    pub employee_id: Option<Uuid>,
    pub last_day: String,
    pub reason: String,
    /// For a death: when the employer learned of it (empty: on the last day).
    pub known_on: Option<String>,
    pub notice_days: u32,
    pub notice_by_worker: bool,
    /// Unused annual leave; by default the attendance balance at the last day.
    pub leave_days: Option<Decimal>,
    pub ticket: Decimal,
    pub salary_days: u32,
    /// Leaves out the approved timesheets no pay run took (overtime given back as time off, say).
    pub without_timesheets: bool,
    pub deductions: Vec<Deduction>,
}

/// A day's wage: the monthly wage / 30 (Art. 67 counts a month as 30 days).
pub(super) fn days_of(monthly: Decimal, days: Decimal) -> Decimal {
    round2(monthly * days / Decimal::from(30))
}

/// The leaver's approved timesheets up to the month of the last day: those no pay run took, and those one did.
async fn timesheets(
    st: &AppState,
    ctx: &CompanyCtx,
    employee: Uuid,
    runs: &[Run],
    last: Date,
) -> AppResult<(Vec<Sheet>, Vec<Sheet>, calc::Rates)> {
    let (sheets, rates) = crate::attendance::approved_until(st, ctx, month_bounds(last).0).await?;
    // A draft settlement is of this employee: its sheets are the ones asked about.
    let (free, mut theirs) = super::unclaimed(sheets, others(runs, employee));
    // What the days after the last one were paid comes back by itself (`half_withheld`).
    for s in &mut theirs {
        s.data.recounted.retain(|(day, _)| v::parse_date(day).is_some_and(|d| d <= last));
    }
    Ok((free.into_iter().filter(|s| s.employee_id == employee).collect(), theirs, rates))
}

/// The runs but the employee's own settlement.
fn others(runs: &[Run], employee: Uuid) -> impl Iterator<Item = &Run> + Clone {
    runs.iter().filter(move |r| r.data.settlement.as_ref().is_none_or(|s| s.employee_id != employee))
}

pub(super) fn unpaid(d: &calc::DayLine) -> bool {
    d.absent || d.leave_pay == Some(calc::Pay::Unpaid)
}

/// Creates the draft settlement run of a leaver.
pub(super) async fn create(st: &AppState, ctx: &CompanyCtx, mut req: SettlementIn) -> AppResult<Run> {
    ctx.require(Role::Admin)?;
    let id = req.employee_id.ok_or_else(|| AppError::field("employee_id", "required"))?;
    let e = match super::load_employee(st, ctx, id).await {
        Err(AppError::Api { code: "not_found", .. }) => return Err(AppError::field("employee_id", "not_found")),
        r => r?,
    };
    e.data.validate()?;
    let joining = v::parse_date(&e.data.joining_date).expect("validated employee");
    let mut err = Errors::default();
    let last = v::parse_date(&req.last_day);
    match last {
        None => err.add("last_day", if req.last_day.is_empty() { "required" } else { "invalid_date" }),
        Some(l) if l < joining => err.add("last_day", "before_joining"),
        Some(l) if e.data.end_date.as_deref().and_then(v::parse_date).is_some_and(|end| end != l) => {
            err.add("last_day", "end_date_differs")
        }
        _ => {}
    }
    if !REASONS.contains(&req.reason.as_str()) {
        err.add("reason", "invalid");
    }
    req.known_on = req.known_on.take().filter(|d| !d.is_empty() && req.reason == "death");
    if let Some(known) = &req.known_on {
        match v::parse_date(known) {
            None => err.add("known_on", "invalid_date"),
            Some(d) if last.is_some_and(|l| d < l) || d > crate::invoices::today() => {
                err.add("known_on", "out_of_range")
            }
            _ => {}
        }
    }
    let dismissed = req.reason == "dismissal";
    // Notice is 30 to 90 days (Art. 43(1)); a worker dismissed under Art. 44 gets none, nor a ticket home.
    if req.notice_days > 90 {
        err.add("notice_days", "out_of_range");
    } else if dismissed && req.notice_days > 0 && !req.notice_by_worker {
        err.add("notice_days", "not_due");
    }
    err.decimal("ticket", req.ticket, Decimal::ZERO, Decimal::from(1_000_000), 2);
    if dismissed && req.ticket > Decimal::ZERO {
        err.add("ticket", "not_due");
    }
    if let Some(d) = req.leave_days {
        err.decimal("leave_days", d, Decimal::ZERO, Decimal::from(365), 2);
    }
    if req.deductions.len() > 20 {
        err.add("deductions", "too_long");
    }
    for (i, d) in req.deductions.iter().enumerate() {
        if !OWED.contains(&d.kind.as_str()) || d.loan_id.is_some() {
            err.add(format!("deductions.{i}.kind"), "invalid");
        }
        err.decimal(&format!("deductions.{i}.amount"), d.amount, Decimal::new(1, 2), Decimal::from(10_000_000), 2);
        err.opt_text(&format!("deductions.{i}.note"), &d.note, 200);
        if d.unreferenced() {
            err.add(format!("deductions.{i}.note"), "required");
        }
    }
    if let Some(l) = last {
        if req.salary_days > u32::from(l.day()) || i64::from(req.salary_days) > (l - joining).whole_days() + 1 {
            err.add("salary_days", "out_of_range");
        }
    }
    err.finish()?;
    let last = last.expect("checked");
    crate::filings::ensure_books_open(&st.db, ctx.id, [last]).await?;
    // No pay run claims a timesheet meanwhile (`post_attendance`), and none is reopened.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    // One settlement per employee: a second request waits here, then sees the first one's.
    super::lock_employee(&mut tx, ctx, id).await?;
    let runs = super::load_runs(st, ctx).await?;
    if runs.iter().any(|r| r.data.settlement.as_ref().is_some_and(|s| s.employee_id == id)) {
        return Err(AppError::conflict("settlement_exists", "This employee already has a final settlement"));
    }
    let (line, s) = draft(st, ctx, &e, &runs, &req, last).await?;
    let first = month_bounds(last).0;
    let data = RunData { lines: vec![line], settlement: Some(s), ..Default::default() };
    for r in runs.iter().filter(|r| r.status != "draft") {
        if let Some(days) = super::overlaps_salary(r, &data) {
            return Err(super::paid_by_run(r, days));
        }
    }
    let run_id = Uuid::now_v7();
    let due = data.settlement.as_ref().map(Settlement::due_on);
    let updated_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO payroll_runs (id, company_id, month, status, kind, due_on, data) \
         VALUES ($1, $2, $3, 'draft', 'settlement', $4, $5) RETURNING updated_at",
    )
    .bind(run_id)
    .bind(ctx.id)
    .bind(first)
    .bind(due)
    .bind(seal_doc(&ctx.dek, "payroll_runs", run_id, &data))
    .fetch_one(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "payroll.settlement_created", json!({ "run_id": run_id, "employee_id": id })).await?;
    tx.commit().await?;
    Ok(Run { id: run_id, month: first, status: "draft".into(), kind: "settlement".into(), data, updated_at })
}

/// Works out the settlement `req` asks for from the employee, the runs approved before and the timesheets: when it is
/// created, and again at its approval (`check_unchanged`).
async fn draft(
    st: &AppState,
    ctx: &CompanyCtx,
    e: &Employee,
    runs: &[Run],
    req: &SettlementIn,
    last: Date,
) -> AppResult<(RunLine, Settlement)> {
    let id = e.id;
    let joining = v::parse_date(&e.data.joining_date).expect("validated employee");
    let first = month_bounds(last).0;
    // Unpaid days waiting in a draft run are no service either (Art. 51(4)), and once it is settled nobody looks at the
    // service again.
    let waiting = |r: &Run, l: &RunLine| {
        let earlier = l.attendance.as_ref().is_some_and(|a| a.overpaid_days > 0);
        l.employee_id == id && (earlier || l.leave_days > 0 && r.month <= first)
    };
    let mut drafts = runs.iter().filter(|r| r.status == "draft" && r.kind == "regular");
    if let Some(r) = drafts.find(|r| r.data.lines.iter().any(|l| waiting(r, l))) {
        return Err(AppError::conflict(
            "unpaid_days_in_draft",
            format!(
                "The draft pay run of {} has unpaid days of this employee, which are not service: approve it first, or \
                 take them out of it",
                super::month_key(r.month)
            ),
        ));
    }
    // Nor would its half-pay days and overtime be anybody's: the draft loses the days settled here, and its timesheets.
    let holds = |r: &Run| {
        (r.month > first || r.month == first && req.salary_days > 0)
            && r.data.lines.iter().any(|l| l.employee_id == id && l.attendance.is_some())
    };
    let mut drafts = runs.iter().filter(|r| r.status == "draft" && r.kind == "regular" && !req.without_timesheets);
    if let Some(r) = drafts.find(|r| holds(r)) {
        return Err(AppError::conflict(
            "timesheet_in_draft",
            format!(
                "The draft pay run of {} holds timesheets of this employee: take them out of it first, so that the \
                 settlement counts them",
                super::month_key(r.month)
            ),
        ));
    }
    let mut terms = Terms::load(st, ctx).await?;
    let balance = crate::attendance::annual_balance(st, ctx, e, last).await?;
    let leave_days = req
        .leave_days
        .or_else(|| balance.map(|d| round2(terms.leave_days(e, d.max(Decimal::ZERO)))))
        .ok_or_else(|| AppError::field("leave_days", "required"))?;
    terms.bases = super::pension::bases(st, ctx, std::slice::from_ref(e), runs, first).await?;
    let mut line = new_line(e, joining.max(first), last, &terms);
    // The wages of months whose run was approved before the leaver was registered are owed with everything else (Art. 53).
    line.arrears = super::arrears(first, runs, std::slice::from_ref(e), &terms).into_iter().map(|x| x.1).collect();
    // The month's approved run counted its unpaid days out of the service, also when it paid nothing.
    let run = super::paid_line(runs, id, first);
    let paid = run.filter(|l| !l.fixed_paid().is_zero());
    let (mut sheets, theirs, rates) = match req.without_timesheets {
        true => Default::default(),
        false => timesheets(st, ctx, id, runs, last).await?,
    };
    let half = |d: &calc::DayLine| d.leave_pay == Some(calc::Pay::Half);
    // The unpaid and half-pay days of an earlier month no run was approved for are that run's: the settlement pays the
    // month's overtime only, but where it pays the month itself.
    let here: Vec<&str> = line.arrears.iter().map(|a| a.month.as_str()).collect();
    let (mut left_unpaid, mut left_half) = (Vec::new(), Vec::new());
    let of_a_run =
        |month: Date| super::paid_line(runs, id, month).is_none() && !here.contains(&super::month_key(month).as_str());
    for s in sheets.iter_mut().filter(|s| s.month < first && of_a_run(s.month)) {
        for d in &mut s.data.days {
            if unpaid(d) {
                left_unpaid.push(d.date.clone());
            } else if half(d) {
                left_half.push(d.date.clone());
            } else {
                continue;
            }
            (d.absent, d.leave_pay) = (false, None);
        }
        s.data.totals = calc::totals(&s.data.days, s.data.totals.daily_normal);
    }
    // The last month's own timesheet dates its unpaid days: (to the last day, in all). Days after it are not counted.
    let mut own = None;
    for s in sheets.iter_mut().filter(|s| s.month == first) {
        let days = |d: &[calc::DayLine]| u32::try_from(d.iter().filter(|d| unpaid(d)).count()).unwrap_or(u32::MAX);
        let all = days(&s.data.days);
        s.data.days.retain(|d| v::parse_date(&d.date).is_some_and(|d| d <= last));
        s.data.totals = calc::totals(&s.data.days, s.data.totals.daily_normal);
        own = Some((days(&s.data.days), all));
    }
    if let Some((dated, _)) = own.filter(|_| req.salary_days > 0) {
        let by_run = paid.map_or(0, |l| l.days().saturating_sub(l.leave_days));
        if req.salary_days > line.days().saturating_sub(dated + by_run) {
            return Err(AppError::field("salary_days", "exceeds_days_worked"));
        }
    }
    let mut applied = super::suggest(&line, &sheets.iter().collect::<Vec<_>>(), &rates, runs);
    // Those of a month the settlement pays itself take its wages down: that much was not earned, none of it paid too much.
    let mut unearned_then = Vec::new();
    for month in &here {
        let of_it: Vec<_> = sheets.iter().filter(|s| super::month_key(s.month) == *month).collect();
        let then = super::suggest(&line, &of_it, &rates, runs);
        (applied.overpaid, applied.overpaid_days) =
            (applied.overpaid - then.overpaid, applied.overpaid_days - then.overpaid_days);
        unearned_then.push(then.overpaid);
    }
    for (a, unearned) in line.arrears.iter_mut().zip(unearned_then) {
        a.amount = (a.amount - unearned).max(Decimal::ZERO);
    }
    // Days of the month its run left unpaid are not left unpaid again; those of them the service leaves out through the run
    // (`own_unpaid`) are not left out twice.
    let mut by_run = run.map_or(0, |l| l.leave_days);
    let mut out_already = run.map_or(0, |l| super::own_unpaid(l, last));
    let own_month = |d: &String| v::parse_date(d).is_some_and(|d| d >= first);
    let mut not_service: Vec<Date> = left_unpaid.iter().filter_map(|d| v::parse_date(d)).collect();
    applied.unpaid_on.retain(|d| {
        let own = own_month(d);
        let (counted, out) = (own && by_run > 0, own && out_already > 0);
        (by_run, out_already) = (by_run - u32::from(counted), out_already - u32::from(out));
        not_service.extend(v::parse_date(d).filter(|_| !out));
        !counted
    });
    let unpaid_on: Vec<String> = applied.unpaid_on.iter().filter(|d| own_month(d)).cloned().collect();
    line.leave_days = unpaid_on.len() as u32;
    applied.unpaid_days = line.leave_days;
    // Days other runs took whose pay is another now: what they paid too much or too little for them comes with the amounts of
    // earlier months, and those unpaid after all are no service.
    let dated = applied.unpaid_on.len();
    super::recount(&mut applied, &line, &theirs, others(runs, id), runs);
    not_service.extend(applied.unpaid_on[dated..].iter().filter_map(|d| v::parse_date(d)));
    // Everything owed at the end counts on the pay of the last day; the salary days on the pay of each.
    let at_end = Employee { id, data: e.data.on(last) };
    let mut s = compute(&at_end, runs, req, last, leave_days, &not_service, &terms);
    s.leave_balance = balance;
    s.overtime = applied.overtime + applied.owed;
    s.unpaid_on = [left_unpaid, unpaid_on].concat();
    if let Some((from, to)) = s.salary_period() {
        let (sum, days) = weigh(&e.data.pays_in(from, to), to, Pay::fixed);
        let month_days = Decimal::from(month_bounds(last).1.day());
        s.salary = round2(sum * Decimal::from(req.salary_days) / (days * month_days));
    }
    s.entered = Some(req.deductions.len());
    line.pension = s.pension(e, &terms, runs, applied.insured_days);
    line.scheme = s.scheme(e, run);
    line.paid_fixed = Some(s.salary);
    line.variable = s.benefits() + s.overtime + line.arrears_paid();
    // The amounts entered come off in full; the rest is worked out here and comes off as far as the benefits and, within
    // Art. 25's limits, the wages go: more owed than that never stops the settlement (Arts. 51(7), 53), it stays a debt
    // (`unrecovered`).
    line.deduction_items = req.deductions.iter().map(|d| Deduction { amount: round2(d.amount), ..d.clone() }).collect();
    let item = |kind: &str, amount: Decimal, note: &str| Deduction {
        kind: kind.into(),
        amount,
        loan_id: None,
        note: Some(note.into()),
    };
    // Half-pay days are pay not earned of the salary paid here, overpaid wages where the month's run paid them, and left
    // to that run while it is not approved.
    let half_pay = std::mem::take(&mut applied.deductions);
    let days = sheets.iter().filter(|s| s.month == first).flat_map(|s| &s.data.days).filter(|d| half(d));
    let paid_here = s.salary_period();
    let (here, elsewhere): (Vec<String>, Vec<String>) = days
        .map(|d| d.date.clone())
        .partition(|d| paid_here.is_some_and(|(from, to)| between(std::slice::from_ref(d), from, to) > 0));
    let wage = run.unwrap_or(&line).pay().fixed();
    let unearned = round2(wage * Decimal::from(here.len()) / Decimal::from(60)).min(half_pay).min(s.salary);
    let mut overpaid = half_pay - unearned;
    s.half_pay_on = left_half;
    if run.is_none() {
        overpaid = Decimal::ZERO;
        applied.half_pay_days = applied.half_pay_days.saturating_sub(elsewhere.len() as u32);
        s.half_pay_on.extend(elsewhere);
    }
    if !unearned.is_zero() {
        line.deduction_items.push(item("absence", unearned, HALF_PAY_NOTE));
    }
    line.recompute();
    // The last month's run is booked at its end, after the last day; no later one can take these shares back.
    s.pension_owed = super::pension_owed(runs, id, month_bounds(last).1);
    line.allocate(s.pension_owed, s.benefits());
    s.unrecovered = s.pension_owed + line.pension_carried;
    if line.net() < Decimal::ZERO {
        return Err(AppError::field("deductions", "exceeds_pay"));
    }
    if !line.within_art25(s.benefits()) {
        return Err(AppError::field("deductions", "exceeds_legal_limit"));
    }
    take(&mut line, &mut s, item("overpayment", overpaid, HALF_PAY_NOTE));
    let lent = loans::load(st, ctx, Some(id)).await?;
    for d in loans::outstanding(&lent, runs, id, last, true) {
        take(&mut line, &mut s, d);
    }
    s.without_consent = loans::outstanding(&lent, runs, id, last, false);
    if s.notice_by_worker {
        let note = format!("Notice not served: {} days (Art. 43)", s.notice_days);
        take(&mut line, &mut s, item("other", days_of(at_end.data.fixed(), req.notice_days.into()), &note));
    }
    let earlier = std::mem::take(&mut applied.overpaid);
    take(&mut line, &mut s, item("overpayment", earlier, "Unpaid and half-pay days of earlier months"));
    if !applied.timesheets.is_empty() || !applied.recounted.is_empty() {
        line.attendance = Some(applied);
    }
    // Wages the month's approved run paid beyond the days earned to the last day are overpaid (Art. 25(1)(b)) and come
    // off the final settlement (Art. 51(7)), as far as it pays: what is left is a debt to claim otherwise. The days
    // earned are those to the last day less the run's unpaid days before it. Approved timesheets date theirs; unpaid
    // days typed on the run have no date, so only what is overpaid wherever they fell is deducted (a deduction from a
    // leaver's pay needs its basis), and `undated_overpayment` says what more was overpaid if they fell before it.
    if let Some(l) = paid.filter(|_| req.salary_days == 0) {
        let taken = match l.attendance {
            Some(_) => crate::attendance::approved_until(st, ctx, first).await?.0,
            None => Vec::new(),
        };
        let (before, undated) = match (&l.attendance, own) {
            // The timesheet the settlement takes dates the month: only days typed beyond its own have no date.
            (_, Some((dated, all))) => (dated, l.leave_days.saturating_sub(all)),
            (Some(a), None) if l.leave_days > 0 => {
                let dated = taken
                    .iter()
                    // Earlier months' unpaid days are in the line's own only where it was made so (`by_month`).
                    .filter(|x| a.timesheets.contains(&x.id) && (x.month == first || !a.by_month))
                    .flat_map(|x| &x.data.days)
                    .filter(|d| d.absent || counted_pay(a, d) == Some(calc::Pay::Unpaid))
                    .filter(|d| v::parse_date(&d.date).is_some_and(|d| d <= last))
                    .count();
                let dated = u32::try_from(dated).unwrap_or(u32::MAX);
                // Lowered below the timesheets', which of their days stay unpaid is unknown: only those that cannot all
                // have fallen after the last day are before it, the others might be. Days typed beyond the timesheets'
                // have no date either.
                let kept = l.leave_days.min(a.unpaid_days);
                let before = kept.saturating_sub(a.unpaid_days.saturating_sub(dated)).min(dated);
                (before, dated.min(kept) - before + l.leave_days.saturating_sub(a.unpaid_days))
            }
            _ => (0, l.leave_days),
        };
        let days = l.days().saturating_sub(l.leave_days);
        let earned = line.days().saturating_sub(before);
        let more = days.saturating_sub(earned.saturating_sub(undated)) - days.saturating_sub(earned);
        if more > 0 {
            s.undated_overpayment = Some(round2(l.fixed_paid() * Decimal::from(more) / Decimal::from(days)));
        }
        if days > earned {
            s.overpaid_days = days - earned;
            let mut owed = round2(l.fixed_paid() * Decimal::from(s.overpaid_days) / Decimal::from(days));
            // Where the pay changed within the month, at the pay of the days after the last one.
            let (after, end) = (last.next_day().expect("a day"), l.period().1);
            if !l.pay_parts.is_empty() && after <= end {
                let rest = Decimal::from((end - last).whole_days());
                let month_days = Decimal::from(month_bounds(last).1.day());
                owed = round2(l.fixed_over(after, end) * Decimal::from(s.overpaid_days) / (rest * month_days));
            }
            owed = (owed - half_withheld(l, &taken, last)).max(Decimal::ZERO);
            let mut note = format!("Salary paid for {} days beyond those worked to the last day", s.overpaid_days);
            if before > 0 {
                note.push_str(&format!(" ({before} unpaid days of the month counted before it)"));
            }
            take(&mut line, &mut s, item("overpayment", owed, &note));
        }
    }
    Ok((line, s))
}

/// The pay of a leave day as the run that took its timesheet counted it (`Applied::recounted`).
fn counted_pay(a: &super::Applied, d: &calc::DayLine) -> Option<calc::Pay> {
    let recounted = a.recounted.iter().find(|(day, _)| *day == d.date);
    recounted.map(|(_, pay)| *pay).or(d.leave_pay)
}

/// What the month's run `l` took off for the half-pay days after `last`, as it counted them in the timesheets it took.
fn half_withheld(l: &RunLine, sheets: &[Sheet], last: Date) -> Decimal {
    let Some(a) = &l.attendance else { return Decimal::ZERO };
    let month = month_bounds(last).0;
    let days = sheets.iter().filter(|s| s.month == month && a.timesheets.contains(&s.id)).flat_map(|s| &s.data.days);
    let after = days
        .filter(|d| v::parse_date(&d.date).is_some_and(|d| d > last))
        .filter(|d| counted_pay(a, d) == Some(calc::Pay::Half));
    round2(l.pay().fixed() * Decimal::from(after.count()) / Decimal::from(60)).min(a.deductions)
}

/// Deducts what the benefits and the wages within their limits still cover of `d` (`RunLine::room`); the rest stays owed.
fn take(line: &mut RunLine, s: &mut Settlement, mut d: Deduction) {
    let owed = d.amount;
    d.amount = owed.min(line.room(&d.kind, s.benefits())).max(Decimal::ZERO);
    s.unrecovered += owed - d.amount;
    if !d.amount.is_zero() {
        line.deduction_items.push(d);
        line.recompute();
    }
}

/// The entitlements, from the employee, the runs before and the request (pure, for the tests). `unpaid`: the unpaid
/// days no run counted yet, out of the service.
fn compute(
    e: &Employee,
    runs: &[Run],
    req: &SettlementIn,
    last: Date,
    leave_days: Decimal,
    unpaid: &[Date],
    terms: &Terms,
) -> Settlement {
    let joining = v::parse_date(&e.data.joining_date).expect("validated employee");
    // A temporary contract under a year (Executive Regulation Art. 30(2)) is service under a year to the last day, which
    // the one-year minimum pays nothing; one the worker was kept on past is judged by the service actually given.
    let (years, gratuity, _) = gratuity_due(e, joining, last, runs, unpaid);
    let notice = days_of(e.data.fixed(), req.notice_days.into());
    let month_days = Decimal::from(month_bounds(last).1.day());
    Settlement {
        employee_id: e.id,
        last_day: last.to_string(),
        reason: req.reason.clone(),
        known_on: req.known_on.clone(),
        years,
        gratuity,
        leave_days: round2(leave_days),
        leave_pay: terms.leave_value(e, e.data.basic, e.data.fixed(), leave_days),
        leave_balance: None,
        already_encashed: Some(encashed(runs, e.id)),
        notice_days: req.notice_days,
        notice_by_worker: req.notice_by_worker,
        notice_pay: if req.notice_by_worker { round2(Decimal::ZERO) } else { notice },
        ticket: round2(req.ticket),
        salary_days: req.salary_days,
        salary: round2(e.data.fixed() * Decimal::from(req.salary_days) / month_days),
        without_timesheets: req.without_timesheets,
        ..Default::default()
    }
}

fn encashed(runs: &[Run], id: Uuid) -> Decimal {
    runs.iter()
        .filter(|r| r.status != "draft")
        .flat_map(|r| &r.data.lines)
        .filter(|l| l.employee_id == id)
        .filter_map(|l| l.leave_encashment.as_ref().map(|x| x.days))
        .sum()
}

/// Recheck under the employee lock. Never silently change reviewed pay (Art. 29(9)).
pub(super) async fn check_leave(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settlement,
    employee: &Employee,
    runs: &[Run],
) -> AppResult<()> {
    let current = crate::attendance::annual_balance(st, ctx, employee, s.last_day()).await?;
    let changed = match s.already_encashed {
        Some(paid) => paid != encashed(runs, employee.id) || s.leave_balance != current,
        // A draft made before the balance was recorded cannot prove a manual override.
        None => current.is_some_and(|days| s.leave_days > days.max(Decimal::ZERO)),
    };
    if changed {
        return Err(AppError::conflict("leave_balance_changed", "Check unused leave and recreate the settlement"));
    }
    Ok(())
}

/// Works the draft out again at approval: the pay, loans, unpaid days, timesheets, pension shares or runs approved since
/// can have changed what was reviewed.
pub(super) async fn check_unchanged(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settlement,
    line: &RunLine,
    employee: &Employee,
    runs: &[Run],
) -> AppResult<()> {
    let same = match s.entered {
        None => false,
        Some(entered) => {
            let req = SettlementIn {
                employee_id: Some(s.employee_id),
                last_day: s.last_day.clone(),
                reason: s.reason.clone(),
                known_on: s.known_on.clone(),
                notice_days: s.notice_days,
                notice_by_worker: s.notice_by_worker,
                leave_days: Some(s.leave_days),
                ticket: s.ticket,
                salary_days: s.salary_days,
                without_timesheets: s.without_timesheets,
                deductions: line.deduction_items.iter().take(entered).cloned().collect(),
            };
            match draft(st, ctx, employee, runs, &req, s.last_day()).await {
                Ok((now, settlement)) => (&now, &settlement) == (line, s),
                Err(AppError::Validation(_)) => false,
                Err(e) => return Err(e),
            }
        }
    };
    if !same {
        return Err(AppError::conflict(
            "settlement_changed",
            "The pay, loans, unpaid days or timesheets behind this settlement changed: create it again",
        ));
    }
    Ok(())
}

/// Approval ends the employment on the settlement's last day (People and Payroll show the leaver).
pub(super) async fn end_employment(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &Settlement) -> AppResult<()> {
    let mut data = super::lock_employee(conn, ctx, s.employee_id).await?;
    data.preserve_service();
    match data.end_date.as_deref() {
        Some(end) if end == s.last_day => return Ok(()),
        Some(_) => {
            return Err(AppError::conflict(
                "end_date_differs",
                "The employee's end date was changed: create the settlement again",
            ));
        }
        None => data.end_date = Some(s.last_day.clone()),
    }
    crate::revisions::track(conn, ctx, "employees", s.employee_id, &data).await?;
    sqlx::query("UPDATE employees SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(s.employee_id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "employees", s.employee_id, &data))
        .execute(&mut *conn)
        .await?;
    crate::people::sync_leaver(conn, s.employee_id, true).await
}

pub(super) fn routes() -> Router<AppState> {
    use axum::routing::{get, post};
    Router::new()
        .route("/api/companies/{cid}/payroll/settlements", post(post_settlement))
        .route("/api/companies/{cid}/payroll/runs/{id}/statement", get(statement))
}

async fn post_settlement(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettlementIn>,
) -> AppResult<Response> {
    let run = create(&st, &ctx, req).await?;
    Ok((StatusCode::CREATED, Json(super::run_json(&st, &ctx, &run).await?)).into_response())
}

fn reason_label(reason: &str) -> String {
    // Neutral words only: the experience certificate must say nothing that harms the worker (Art. 13(11)).
    match reason {
        "resignation" => bi("Resignation", "الاستقالة"),
        "contract_expiry" => bi("End of the contract term", "انتهاء مدة العقد"),
        "death" => bi("Death of the employee", "وفاة الموظف"),
        _ => bi("Termination by the employer", "إنهاء الخدمة من قبل صاحب العمل"),
    }
}

/// Total service from the first day to the last, both counted: years, months and days.
fn service(joining: Date, last: Date) -> (u32, u32, u32) {
    let end = last.next_day().expect("a day");
    let mut months = 0;
    while crate::sales::add_months(joining, months + 1).is_some_and(|d| d <= end) {
        months += 1;
    }
    let days = (end - crate::sales::add_months(joining, months).expect("a date")).whole_days() as u32;
    (months / 12, months % 12, days)
}

fn service_label((y, m, d): (u32, u32, u32)) -> String {
    let en: Vec<String> = [(y, "year"), (m, "month"), (d, "day")]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, w)| format!("{n} {w}{}", if *n == 1 { "" } else { "s" }))
        .collect();
    let ar: Vec<String> = [
        (y, ["سنة واحدة", "سنتان", "سنوات", "سنة"]),
        (m, ["شهر واحد", "شهران", "أشهر", "شهرًا"]),
        (d, ["يوم واحد", "يومان", "أيام", "يومًا"]),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, w)| crate::sales::counted_ar(n.into(), w))
    .collect();
    bi(&en.join(", "), &ar.join(" و"))
}

pub(super) fn aed(d: Decimal) -> String {
    format!("AED {}", crate::sales::grouped(round2(d)))
}

/// What a settlement pays, row by row (the statement and the payslip).
pub(super) fn entitlements(s: &Settlement) -> Vec<(String, String)> {
    let mut rows = vec![
        (
            bi(
                &format!("End-of-service gratuity, {} years (Art. 51)", s.years),
                &format!("مكافأة نهاية الخدمة، {} سنة (المادة 51)", s.years),
            ),
            aed(s.gratuity),
        ),
        (
            bi(
                &format!("Unused annual leave, {} days", s.leave_days),
                &format!("الإجازة السنوية غير المستخدمة، {} يومًا", s.leave_days),
            ),
            aed(s.leave_pay),
        ),
    ];
    if s.notice_pay > Decimal::ZERO {
        rows.push((
            bi(
                &format!("Pay in lieu of notice, {} days (Art. 43)", s.notice_days),
                &format!("بدل الإنذار، {} يومًا (المادة 43)", s.notice_days),
            ),
            aed(s.notice_pay),
        ));
    }
    if s.ticket > Decimal::ZERO {
        rows.push((bi("Ticket for the journey home (Art. 13)", "تذكرة العودة إلى الوطن (المادة 13)"), aed(s.ticket)));
    }
    if s.salary > Decimal::ZERO {
        rows.push((
            bi(&format!("Salary, {} days", s.salary_days), &format!("الراتب، {} يومًا", s.salary_days)),
            aed(s.salary),
        ));
    }
    if s.overtime > Decimal::ZERO {
        rows.push((
            bi("Overtime from approved timesheets", "ساعات العمل الإضافية من كشوف الدوام المعتمدة"),
            aed(s.overtime),
        ));
    }
    rows
}

/// The settlement statement the leaver acknowledges, in English and Arabic.
async fn statement(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let run = super::load_run(&st, &ctx, id).await?;
    let (Some(s), Some(l)) = (&run.data.settlement, run.data.lines.first()) else {
        return Err(AppError::conflict("not_settlement", "Only a final settlement has a statement"));
    };
    let who = match &s.particulars {
        Some(kept) => kept.clone(),
        None => Particulars::of(&st, &ctx, l, &super::load_employee(&st, &ctx, s.employee_id).await?).await?,
    };
    let mut rows = vec![
        (bi("Employer", "صاحب العمل"), who.employer),
        (bi("Employee", "الموظف"), who.name),
        (bi("Labour card number", "رقم بطاقة العمل"), who.person_id),
        (bi("Joining date", "تاريخ الالتحاق بالعمل"), who.joining_date),
        (bi("Last working day", "آخر يوم عمل"), s.last_day.clone()),
        (bi("Reason", "السبب"), reason_label(&s.reason)),
        match s.reason.as_str() {
            "death" => (bi("Due by (Art. 15)", "الموعد النهائي (المادة 15)"), s.due_on().to_string()),
            _ => (bi("Due by (Art. 53)", "الموعد النهائي (المادة 53)"), s.due_on().to_string()),
        },
        (String::new(), String::new()),
    ];
    rows.extend(entitlements(s));
    rows.extend(super::payslip::earlier_wages(l));
    if l.contributions().next().is_some() {
        let taken = l.pension_share() - l.pension_carried.max(Decimal::ZERO);
        // Below 0: given back (`Settlement::pension`).
        let sign = if taken < Decimal::ZERO { "+" } else { "-" };
        rows.push((bi("Pension contribution", "مساهمات التقاعد"), format!("{sign} {}", aed(taken.abs()))));
    }
    if l.pension_carried < Decimal::ZERO {
        rows.push((
            bi("Earlier pension contributions paid by the employer", "مساهمات تقاعد سابقة دفعها صاحب العمل"),
            format!("- {}", aed(-l.pension_carried)),
        ));
    }
    for d in &l.deduction_items {
        let what = match d.kind.as_str() {
            "loan" => bi("Loan recovered", "استرداد القرض"),
            "advance" => bi("Salary advance recovered", "استرداد سلفة الراتب"),
            _ => d.note.clone().unwrap_or_else(|| bi("Deduction", "الخصم")),
        };
        rows.push((what, format!("- {}", aed(d.amount))));
    }
    rows.push((bi("Net payable", "الصافي المستحق الدفع"), aed(l.net())));
    if !s.unrecovered.is_zero() {
        rows.push((
            bi("Still owed by the employee, not covered by this settlement", "المتبقي على الموظف ولم تغطه هذه التسوية"),
            aed(s.unrecovered),
        ));
    }
    for d in &s.without_consent {
        let what = match d.kind.as_str() {
            "advance" => bi(
                "Salary advance still owed, not deducted without a signed consent",
                "سلفة راتب ما زالت مستحقة ولم تُخصم لعدم وجود موافقة موقعة",
            ),
            _ => bi(
                "Loan still owed, not deducted without a signed consent",
                "قرض ما زال مستحقًا ولم يُخصم لعدم وجود موافقة موقعة",
            ),
        };
        rows.push((what, aed(d.amount)));
    }
    let outro = [
        "I received the amount above in full and final settlement of my end-of-service entitlements.".to_string(),
        "لقد استلمت المبلغ المذكور أعلاه كسداد كامل ونهائي لمستحقاتي عند انتهاء الخدمة.".to_string(),
        String::new(),
        format!(
            "{}: ____________________    {}: ____________",
            bi("Employee's signature", "توقيع الموظف"),
            bi("Date", "التاريخ")
        ),
    ];
    let title = bi("Final settlement statement", "بيان التسوية النهائية");
    let pdf = crate::pdf::letter(&title, &[], &rows, &outro).map_err(AppError::internal)?;
    ctx.audit(&st.db, "payroll.settlement_statement", json!({ "run_id": id })).await;
    Ok(crate::io::download("application/pdf", format!("final-settlement-{}.pdf", s.last_day), pdf))
}

/// What an experience certificate prints (Art. 13(11)): the employee record and their approved settlement.
pub(crate) async fn certificate_fields(
    st: &AppState,
    ctx: &CompanyCtx,
    employee: Uuid,
) -> AppResult<Vec<(String, String)>> {
    let e = super::load_employee(st, ctx, employee).await?;
    let runs = super::load_runs(st, ctx).await?;
    let s = super::settled(&runs, employee).and_then(|r| r.data.settlement.clone()).ok_or_else(|| {
        AppError::conflict(
            "no_settlement",
            "Approve the employee's final settlement first: it records how the contract ended",
        )
    })?;
    let joining = v::parse_date(&e.data.joining_date).expect("validated employee");
    Ok(vec![
        (bi("Name", "الاسم"), e.data.name.clone()),
        (bi("Joining date", "تاريخ الالتحاق بالعمل"), e.data.joining_date.clone()),
        (bi("End date", "تاريخ الانتهاء"), s.last_day.clone()),
        (bi("Total length of service", "إجمالي مدة الخدمة"), service_label(service(joining, s.last_day()))),
        (bi("Job title", "المسمى الوظيفي"), e.data.designation.clone().unwrap_or_default()),
        (bi("Last wage", "الراتب الأخير"), format!("{} / {}", aed(e.data.on(s.last_day()).fixed()), bi("month", "شهر"))),
        (bi("Reason the contract ended", "سبب إنهاء العقد"), reason_label(&s.reason)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payroll::EmployeeData;
    use std::str::FromStr;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn leaver(nationality: &str) -> Employee {
        let data = EmployeeData {
            name: "Leaver".into(),
            nationality: nationality.into(),
            joining_date: "2021-01-01".into(),
            basic: d("10000"),
            housing: d("4000"),
            transport: d("1000"),
            ..Default::default()
        };
        Employee { id: Uuid::now_v7(), data }
    }

    /// Raised from 10,000 to 16,000 and enrolled in a savings scheme on 16 November, gone on the 30th: 16,000 × 15 / 30 ×
    /// 5.83% = 466.40, by the settlement of the last 15 days before the month's run, whose 15 days then owe nothing, or by
    /// the run of the whole month before a settlement without salary days.
    #[test]
    fn savings_contributions_are_the_same_in_either_order() {
        let mut e = leaver("IN");
        (e.data.housing, e.data.transport, e.data.joining_date) = (d("0"), d("0"), "2024-01-01".into());
        e.data.pay_before = vec![crate::payroll::pay::Pay { basic: d("10000"), ..Default::default() }];
        (e.data.basic, e.data.pay_from) = (d("16000"), Some("2026-11-16".into()));
        e.data.end_date = Some("2026-11-30".into());
        e.data.eos =
            Some(super::super::provisions::Eos { scheme: "savings".into(), from: "2026-11-16".into(), basic: None });
        let line = |from, to| new_line(&e, from, to, &Terms::default());
        let settled = |salary_days, run: Option<&RunLine>| {
            let s = Settlement { last_day: "2026-11-30".into(), salary_days, ..Default::default() };
            s.scheme(&e, run).map(|c| c.amount)
        };
        let (first, middle, last) = (date!(2026 - 11 - 01), date!(2026 - 11 - 15), date!(2026 - 11 - 30));
        assert_eq!((settled(15, None), line(first, middle).scheme), (Some(d("466.40")), None));
        let whole = line(first, last);
        assert_eq!((settled(0, Some(&whole)), whole.scheme.map(|c| c.amount)), (None, Some(d("466.40"))));
    }

    #[test]
    fn entitlements_follow_the_labour_law() {
        let e = leaver("IN");
        let req = SettlementIn { reason: "termination".into(), notice_days: 30, ..Default::default() };
        let last = date!(2026 - 12 - 31);
        let s = compute(&e, &[], &req, last, d("12"), &[], &Terms::default());
        // Art. 51 on the basic wage; 12 days' leave on the basic wage; 30 days' notice on the full wage.
        // 2,191 days: 10,000 / 30 × (21 × 5 + 30 × 366 / 365).
        assert_eq!(s.gratuity, d("45027.40"));
        assert_eq!((s.leave_pay, s.notice_pay, s.due_on()), (d("4000.00"), d("15000.00"), date!(2027 - 01 - 14)));
        // A UAE national has a pension instead of gratuity, and keeps the leave pay.
        let s = compute(&leaver("AE"), &[], &req, last, d("10"), &[], &Terms::default());
        assert_eq!((s.gratuity, s.leave_pay), (d("0.00"), d("3333.33")));
        // Unless the contract promises the gratuity beside the pension.
        let mut both = leaver("AE");
        let pension = crate::payroll::pension::Pension { gratuity: true, ..Default::default() };
        both.data.pension = Some(pension);
        let whole = compute(&both, &[], &req, last, d("10"), &[], &Terms::default()).gratuity;
        assert_eq!(whole, compute(&e, &[], &req, last, d("10"), &[], &Terms::default()).gratuity);
        // 10 days on a basic wage of AED 3,000: AED 1,000.
        let mut low = leaver("IN");
        low.data.basic = d("3000");
        assert_eq!(compute(&low, &[], &req, last, d("10"), &[], &Terms::default()).leave_pay, d("1000.00"));
        // 24 of 48 hours on 5,000: 15 days on the worker's own basic salary (Executive Regulation Art. 19(2)); the
        // gratuity is half of a full-timer's on 10,000 (Art. 30(1)).
        let mut half = leaver("IN");
        (half.data.basic, half.data.hours_per_week) = (d("5000"), Some(d("24")));
        let s = compute(&half, &[], &req, last, d("15"), &[], &Terms::default());
        assert_eq!((s.leave_pay, s.gratuity), (d("2500.00"), d("22513.70")));
        // In the DIFC a day is the annual wage / 260: (10,000 + 10,000) × 12 / 260 × 10 (Employment Law Arts. 19(1)(c),
        // 28(3)); on the mainland the same employee's is 10,000 / 30.
        let mut difc = leaver("IN");
        (difc.data.housing, difc.data.transport) = (d("10000"), d("0"));
        let leave = |e: &Employee| compute(e, &[], &req, last, d("10"), &[], &Terms::default()).leave_pay;
        assert_eq!(leave(&difc), d("3333.33"));
        let eos = |scheme: &str| {
            Some(super::super::provisions::Eos { scheme: scheme.into(), from: "2021-01-01".into(), basic: None })
        };
        difc.data.eos = eos("savings");
        assert_eq!(leave(&difc), d("3333.33"), "the savings scheme is a mainland one");
        difc.data.eos = eos("dews");
        assert_eq!(leave(&difc), d("9230.77"));
        // Of Time's calendar days, five of seven are work days: 14 are 10.
        assert_eq!(round2(Terms::default().leave_days(&difc, d("14"))), d("10.00"));
        // A resignation after less than a year: no gratuity (Art. 51 minimum).
        let s = compute(&e, &[], &req, date!(2021 - 12 - 30), Decimal::ZERO, &[], &Terms::default());
        assert_eq!(s.gratuity, d("0.00"));
        // The worker who did not serve the notice owes it: nothing is paid for it.
        let owes = SettlementIn { notice_by_worker: true, ..req };
        assert_eq!(compute(&e, &[], &owes, last, Decimal::ZERO, &[], &Terms::default()).notice_pay, d("0.00"));
    }

    #[test]
    fn total_service_in_years_months_and_days() {
        assert_eq!(service(date!(2021 - 01 - 01), date!(2026 - 12 - 31)), (6, 0, 0));
        assert_eq!(service(date!(2020 - 02 - 01), date!(2026 - 11 - 20)), (6, 9, 20));
        assert_eq!(service(date!(2026 - 01 - 15), date!(2026 - 03 - 20)), (0, 2, 6));
        assert_eq!(service_label((6, 0, 0)), bi("6 years", "6 سنوات"));
    }
}
