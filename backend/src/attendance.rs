//! Time and attendance: work schedules with calendar exceptions (public holidays, days off, short days,
//! Ramadan hours, events), clocking in and out with breaks, edit requests and manager corrections, leave with
//! the Labour Law's balances, monthly timesheets a manager approves, and the overtime and unpaid-absence lines
//! they suggest to payroll. Rules and legal sources: docs/ATTENDANCE.md; the arithmetic is in `calc`.
//!
//! Who: a member linked to an employee record (`employees.user_id`; any role, the `employee` role included)
//! clocks, asks for edits and leave and sees only their own time (`attendance/me…`). Owners and admins manage
//! schedules, see who is in, correct, approve and report (the attendance area); pay amounts are payroll's
//! (the payroll area). Nobody but the owner approves their own requests or timesheet.
//!
//! Sealed with the company key: the settings, every punch, request, leave type, date range and figure.
pub mod calc;
pub mod hijri;

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use self::calc::{DayLine, Exception, FORGOTTEN_AFTER, LeaveDay, Pay, Punch, PunchKind, Rates, Schedule, Totals, UAE};
use crate::access::Area;
use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::payroll::{Employee, month_bounds};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

/// The bell reminds an employee still clocked in this long after their planned end.
const REMIND_AFTER: Duration = Duration::hours(1);

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Policy {
    /// Minutes after the planned start before a clock-in counts as late.
    pub grace_minutes: u32,
    pub rates: Rates,
    /// How annual leave days are counted: `calendar` days (the law's "thirty days", Art. 29(1); public holidays
    /// inside the leave are part of it, Art. 29(7)) or `working` days (more favourable, allowed by Art. 29(7)).
    /// The law does not say; the app asks, and counts calendar days until the company has chosen.
    pub annual_leave_days: Option<String>,
    /// Keep the network prefix (IPv4 /24, IPv6 /48) of each punch made in the app.
    pub record_network: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self { grace_minutes: 5, rates: Rates::default(), annual_leave_days: None, record_network: false }
    }
}

/// An employee's attendance profile.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Person {
    /// `None`: the company's first schedule.
    pub schedule_id: Option<Uuid>,
    /// No paid sick leave until then (Decree-Law Art. 31(2)). `None`: the end set on the People profile.
    pub probation_end: Option<String>,
    /// Overtime shown but not paid. Executive Regulation Art. 15(4) exempts supervisors with the employer's
    /// authority (and others) from the maximum hours; whether overtime pay falls away too is the company's
    /// reading, so it is set per person, never assumed.
    pub overtime_exempt: bool,
    /// Days added to or taken off the annual leave balance: leave carried in from before the app, a correction.
    pub annual_adjustment: Decimal,
}

impl Person {
    /// Changes with any of them.
    fn revision(&self) -> String {
        let of = Self { annual_adjustment: self.annual_adjustment.normalize(), ..self.clone() };
        crate::crypto::hex(&crate::crypto::sha256(&serde_json::to_vec(&of).expect("serialises"))[..8])
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Settings {
    pub policy: Policy,
    pub schedules: Vec<Schedule>,
    pub exceptions: Vec<Exception>,
    pub people: BTreeMap<Uuid, Person>,
}

impl Settings {
    fn schedule_of(&self, employee: Uuid) -> Option<&Schedule> {
        let id = self.people.get(&employee).and_then(|p| p.schedule_id);
        id.and_then(|id| self.schedules.iter().find(|s| s.id == id)).or(self.schedules.first())
    }

    fn person(&self, employee: Uuid) -> Person {
        self.people.get(&employee).cloned().unwrap_or_default()
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        let r = &self.policy.rates;
        let min = calc::minimum();
        for (k, have, law) in [
            ("overtime", r.overtime, min.overtime),
            ("night", r.night, min.night),
            ("rest_day", r.rest_day, min.rest_day),
            ("holiday", r.holiday, min.holiday),
        ] {
            // The company may pay more than the law, never less.
            e.decimal(&format!("policy.rates.{k}"), have, law, Decimal::from(5), 2);
        }
        if !["basic", "fixed"].contains(&r.basis.as_str()) {
            e.add("policy.rates.basis", "invalid");
        }
        if self.policy.grace_minutes > 120 {
            e.add("policy.grace_minutes", "out_of_range");
        }
        e.opt(
            "policy.annual_leave_days",
            &self.policy.annual_leave_days,
            |x| ["working", "calendar"].contains(&x),
            "invalid",
        );
        if self.schedules.len() > 50 || self.exceptions.len() > 2000 {
            e.add("schedules", "too_many");
        }
        for (i, s) in self.schedules.iter().enumerate() {
            e.text(&format!("schedules.{i}.name"), &s.name, 1, 80);
            for (d, h) in s.days.iter().enumerate() {
                let Some(h) = h else { continue };
                let f = format!("schedules.{i}.days.{d}");
                if calc::parse_time(&h.start).is_none() || calc::parse_time(&h.end).is_none() {
                    e.add(f, "invalid_time");
                } else if h.normal() == 0 || h.break_minutes > 240 {
                    e.add(f, "out_of_range");
                }
            }
        }
        for (i, x) in self.exceptions.iter().enumerate() {
            let f = |k: &str| format!("exceptions.{i}.{k}");
            if !calc::EXCEPTION_KINDS.contains(&x.kind.as_str()) {
                e.add(f("kind"), "invalid");
            }
            e.text(&f("name"), &x.name, 1, 120);
            match (v::parse_date(&x.from), v::parse_date(&x.to)) {
                (Some(a), Some(b)) if a <= b && (b - a).whole_days() <= 366 => {}
                (Some(_), Some(_)) => e.add(f("to"), "out_of_range"),
                _ => e.add(f("from"), "invalid_date"),
            }
            match x.kind.as_str() {
                "short_day" if !x.hours.is_some_and(|h| h >= Decimal::ZERO && h < Decimal::from(24)) => {
                    e.add(f("hours"), "required")
                }
                "ramadan" if x.hours.is_some_and(|h| h < Decimal::from(2) || h > Decimal::from(12)) => {
                    // Executive Regulation Art. 15(2): at least two hours less.
                    e.add(f("hours"), "out_of_range")
                }
                "event"
                    if !(x.start.as_deref().and_then(calc::parse_time).is_some()
                        && x.end.as_deref().and_then(calc::parse_time).is_some()) =>
                {
                    e.add(f("start"), "invalid_time")
                }
                _ => {}
            }
        }
        e.finish()
    }
}

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Settings, Option<OffsetDateTime>)> {
    let row: Option<(Vec<u8>, OffsetDateTime)> =
        sqlx::query_as("SELECT data, updated_at FROM attendance_settings WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    match row {
        Some((data, at)) => Ok((open_doc(&ctx.dek, "attendance_settings", ctx.id, &data)?, Some(at))),
        None => Ok((Settings::default(), None)),
    }
}

/// The settings for a change, read under the company row's lock (two admins never overwrite each other);
/// `version` (when given) must still be the stored one.
/// The settings with the probation end of the People profile where none is set here, as pay and balances count it.
async fn effective_settings(st: &AppState, ctx: &CompanyCtx, employee: Option<Uuid>) -> AppResult<Settings> {
    let mut settings = load_settings(st, ctx).await?.0;
    for (id, end) in crate::people::probation_ends(st, ctx, employee).await? {
        settings.people.entry(id).or_default().probation_end.get_or_insert(end);
    }
    Ok(settings)
}

async fn settings_for_update(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    version: Option<Option<OffsetDateTime>>,
) -> AppResult<Settings> {
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR NO KEY UPDATE").bind(ctx.id).execute(&mut *conn).await?;
    let row: Option<(Vec<u8>, OffsetDateTime)> =
        sqlx::query_as("SELECT data, updated_at FROM attendance_settings WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&mut *conn)
            .await?;
    if version.is_some_and(|v| v != row.as_ref().map(|r| r.1)) {
        return Err(AppError::conflict("changed", "The attendance settings were changed meanwhile; reload them"));
    }
    Ok(row.map(|(d, _)| open_doc(&ctx.dek, "attendance_settings", ctx.id, &d)).transpose()?.unwrap_or_default())
}

async fn store_settings(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &Settings) -> AppResult<OffsetDateTime> {
    s.validate()?;
    Ok(sqlx::query_scalar(
        "INSERT INTO attendance_settings (company_id, data) VALUES ($1, $2) ON CONFLICT (company_id) \
         DO UPDATE SET data = EXCLUDED.data, \
                       updated_at = greatest(now(), attendance_settings.updated_at + interval '1 microsecond') \
         RETURNING updated_at",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "attendance_settings", ctx.id, s))
    .fetch_one(conn)
    .await?)
}

// ---------------------------------------------------------------------------
// Shifts, leave and approved timesheets
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
struct EditRequest {
    punches: Vec<Punch>,
    reason: String,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

/// A change to a shift's punches, kept with the shift (the audit log holds only its id).
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Change {
    /// `corrected`, `deleted`, `request_approved`, `request_rejected` or `auto_closed`.
    what: String,
    by: Option<Uuid>,
    by_name: String,
    at: String,
    reason: Option<String>,
    before: Vec<Punch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<EditRequest>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct ShiftDoc {
    punches: Vec<Punch>,
    request: Option<EditRequest>,
    history: Vec<Change>,
    deleted: bool,
}

struct Shift {
    id: Uuid,
    employee_id: Uuid,
    day: Date,
    doc: ShiftDoc,
}

impl Shift {
    fn correct(&mut self, ctx: &CompanyCtx, punches: Vec<Punch>, reason: String) {
        let before = std::mem::replace(&mut self.doc.punches, punches);
        let action = if self.doc.deleted { "deleted" } else { "corrected" };
        let mut item = change(ctx, action, Some(reason), before);
        // Keep the proposal with the change that superseded it, never in the decision queue.
        item.request = self.doc.request.take();
        self.doc.history.push(item);
    }

    fn open(&self) -> bool {
        !self.doc.punches.is_empty() && calc::state(&self.doc.punches) != "out"
    }

    /// Still open long after its clock-in: the clock-out was forgotten.
    fn forgotten(&self, now: OffsetDateTime) -> bool {
        self.open() && self.doc.punches.first().is_some_and(|p| now - p.at > FORGOTTEN_AFTER)
    }

    fn flagged(&self, now: OffsetDateTime) -> bool {
        self.forgotten(now) || self.doc.punches.iter().any(|p| p.source == "auto")
    }

    fn to_json(&self, now: OffsetDateTime) -> Value {
        json!({ "id": self.id, "employee_id": self.employee_id, "day": self.day.to_string(), "punches": self.doc.punches,
                "state": calc::state(&self.doc.punches), "forgotten": self.forgotten(now),
                "auto_closed": self.doc.punches.iter().any(|p| p.source == "auto"),
                "request": self.doc.request, "history": self.doc.history })
    }
}

fn decode_shift(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Shift> {
    let id: Uuid = r.get("id");
    let mut doc: ShiftDoc = open_doc(&ctx.dek, "attendance_shifts", id, r.get::<Vec<u8>, _>("data").as_slice())?;
    // A prior correction can already have superseded a proposal on an older shift.
    if let Some(request) = &doc.request {
        if let Some(c) = doc.history.iter_mut().find(|c| {
            matches!(c.what.as_str(), "corrected" | "deleted")
                && OffsetDateTime::parse(&c.at, &time::format_description::well_known::Rfc3339)
                    .is_ok_and(|at| at >= request.at)
        }) {
            c.request = doc.request.take();
        }
    }
    Ok(Shift { id, employee_id: r.get("employee_id"), day: r.get("day"), doc })
}

const SHIFT_COLS: &str = "SELECT id, employee_id, day, data FROM attendance_shifts";

/// Active and removed shifts starting in `from..=to`, of one employee or of everyone.
async fn load_shifts(
    st: &AppState,
    ctx: &CompanyCtx,
    employee: Option<Uuid>,
    from: Date,
    to: Date,
) -> AppResult<(Vec<Shift>, Vec<Shift>)> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SHIFT_COLS} WHERE company_id = $1 AND ($2::uuid IS NULL OR employee_id = $2) AND day BETWEEN $3 AND $4 \
         ORDER BY day, created_at"
    )))
    .bind(ctx.id)
    .bind(employee)
    .bind(from)
    .bind(to)
    .fetch_all(&st.db)
    .await?;
    let shifts = rows.iter().map(|r| decode_shift(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    Ok(shifts.into_iter().partition(|s| !s.doc.deleted))
}

/// Open shifts or shifts with an edit request waiting, of one employee or of everyone.
async fn load_flagged(st: &AppState, ctx: &CompanyCtx, employee: Option<Uuid>, pending: bool) -> AppResult<Vec<Shift>> {
    let column = if pending { "pending" } else { "open" };
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SHIFT_COLS} WHERE company_id = $1 AND ($2::uuid IS NULL OR employee_id = $2) AND {column} ORDER BY day"
    )))
    .bind(ctx.id)
    .bind(employee)
    .fetch_all(&st.db)
    .await?;
    let mut shifts = rows.iter().map(|r| decode_shift(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    if pending {
        shifts.retain(|s| s.doc.request.is_some());
    }
    Ok(shifts)
}

async fn shift_for_update(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Shift> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!("{SHIFT_COLS} WHERE id = $1 AND company_id = $2 FOR UPDATE")))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(AppError::not_found)?;
    let shift = decode_shift(ctx, &r)?;
    if shift.doc.deleted {
        return Err(AppError::not_found());
    }
    Ok(shift)
}

async fn write_shift(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &Shift) -> AppResult<()> {
    let done = sqlx::query(
        "INSERT INTO attendance_shifts (id, company_id, employee_id, day, open, pending, data) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (id) DO UPDATE \
         SET day = EXCLUDED.day, open = EXCLUDED.open, pending = EXCLUDED.pending, data = EXCLUDED.data, updated_at = now()",
    )
    .bind(s.id)
    .bind(ctx.id)
    .bind(s.employee_id)
    .bind(s.day)
    .bind(s.open())
    .bind(!s.doc.deleted && s.doc.request.is_some())
    .bind(seal_doc(&ctx.dek, "attendance_shifts", s.id, &s.doc))
    .execute(conn)
    .await;
    match done {
        Err(sqlx::Error::Database(d)) if d.is_unique_violation() => {
            Err(AppError::conflict("already_in", "This employee is already clocked in"))
        }
        r => r.map(|_| ()).map_err(Into::into),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Decision {
    status: String,
    by: Uuid,
    by_name: String,
    at: String,
    comment: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct LeaveDoc {
    kind: String,
    from: String,
    to: String,
    note: Option<String>,
    /// `other` leave: paid or not, as agreed.
    paid: bool,
    requested_by: Option<Uuid>,
    decision: Option<Decision>,
}

struct Leave {
    id: Uuid,
    employee_id: Uuid,
    status: String,
    doc: LeaveDoc,
}

impl Leave {
    fn range(&self) -> (Date, Date) {
        let d = |s: &str| v::parse_date(s).expect("validated leave dates");
        (d(&self.doc.from), d(&self.doc.to))
    }

    fn to_json(&self, settings: &Settings) -> Value {
        json!({ "id": self.id, "employee_id": self.employee_id, "status": self.status, "kind": self.doc.kind,
                "from": self.doc.from, "to": self.doc.to, "note": self.doc.note, "paid": self.doc.paid,
                "days": self.days(settings), "decision": self.doc.decision })
    }

    /// Days the request covers: calendar days, except annual leave counted in working days when the company
    /// chose so (rest days and public holidays then do not count).
    fn days(&self, settings: &Settings) -> u32 {
        self.days_from(settings, Date::MIN)
    }

    /// The days of the request from `first` on.
    fn days_from(&self, settings: &Settings, first: Date) -> u32 {
        let (from, to) = self.range();
        let schedule = settings.schedule_of(self.employee_id);
        let working = self.doc.kind == "annual" && settings.policy.annual_leave_days.as_deref() == Some("working");
        dates(from.max(first), to)
            .filter(|d| !working || calc::plan(schedule, &settings.exceptions, self.employee_id, *d).kind == "work")
            .count() as u32
    }
}

fn dates(from: Date, to: Date) -> impl Iterator<Item = Date> {
    std::iter::successors(Some(from), |d| d.next_day()).take_while(move |d| *d <= to)
}

async fn load_leave(st: &AppState, ctx: &CompanyCtx, employee: Option<Uuid>) -> AppResult<Vec<Leave>> {
    let rows = sqlx::query(
        "SELECT id, employee_id, status, data FROM leave_requests \
         WHERE company_id = $1 AND ($2::uuid IS NULL OR employee_id = $2) ORDER BY created_at",
    )
    .bind(ctx.id)
    .bind(employee)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Leave {
                id,
                employee_id: r.get("employee_id"),
                status: r.get("status"),
                doc: open_doc(&ctx.dek, "leave_requests", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect()
}

/// Approved leave of one employee, day by day, with its pay: sick days after probation by their order in the
/// service year (Decree-Law Art. 31(3); during probation unpaid and not counted, Art. 31(2)), maternity by its
/// order in one unbroken leave (Art. 30(1): per birth, whatever the anniversary), the others paid in full
/// except unpaid leave and `other` leave agreed unpaid.
fn leave_by_day(leaves: &[Leave], e: &Employee, person: &Person) -> BTreeMap<Date, LeaveDay> {
    let joining = v::parse_date(&e.data.joining_date).unwrap_or(Date::MIN);
    let probation = person.probation_end.as_deref().and_then(v::parse_date);
    let mut approved: Vec<&Leave> = leaves.iter().filter(|l| l.status == "approved" && l.employee_id == e.id).collect();
    approved.sort_by_key(|l| l.range().0);
    let mut out = BTreeMap::new();
    let mut sick: HashMap<i32, u32> = HashMap::new();
    // The last maternity day and its number: adjacent requests continue one leave.
    let mut maternity: Option<(Date, u32)> = None;
    for l in approved {
        let (from, to) = l.range();
        for d in dates(from, to) {
            let pay = match l.doc.kind.as_str() {
                "sick" if probation.is_some_and(|p| d <= p) => Pay::Unpaid,
                "sick" => {
                    let n = sick.entry(calc::service_year(joining, d)).or_default();
                    *n += 1;
                    calc::sick_pay(*n)
                }
                "maternity" => {
                    let n = match maternity {
                        Some((last, n)) if last.next_day() == Some(d) => n + 1,
                        _ => 1,
                    };
                    maternity = Some((d, n));
                    calc::maternity_pay(n)
                }
                "unpaid" => Pay::Unpaid,
                "other" if !l.doc.paid => Pay::Unpaid,
                _ => Pay::Full,
            };
            out.insert(d, LeaveDay { kind: l.doc.kind.clone(), pay });
        }
    }
    out
}

/// A month's timesheet as approved.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub(crate) struct Approved {
    pub totals: Totals,
    pub days: Vec<DayLine>,
    pub overtime_exempt: bool,
    pub approved_by: String,
    pub approved_at: String,
    /// Worked out when read for payroll (`approved_until`), never stored: the sick and maternity days, each with its pay as
    /// the leave stands now.
    #[serde(skip)]
    pub recounted: Vec<(String, Pay)>,
}

pub(crate) struct Sheet {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub month: Date,
    pub data: Approved,
}

impl Sheet {
    /// The month with its leave days at their pay of now, for the first run that takes it; `recounted` keeps those whose
    /// pay is another than approved.
    pub(crate) fn current(mut self) -> Self {
        let a = &mut self.data;
        a.recounted.retain(|(day, pay)| {
            let d = a.days.iter_mut().find(|d| d.date == *day);
            d.is_some_and(|d| d.leave_pay.replace(*pay) != Some(*pay))
        });
        if !a.recounted.is_empty() {
            a.totals = calc::totals(&a.days, a.totals.daily_normal);
        }
        self
    }
}

async fn load_sheets(
    st: &AppState,
    ctx: &CompanyCtx,
    employee: Option<Uuid>,
    month: Option<Date>,
) -> AppResult<Vec<Sheet>> {
    let rows = sqlx::query(
        "SELECT id, employee_id, month, data FROM attendance_timesheets \
         WHERE company_id = $1 AND ($2::uuid IS NULL OR employee_id = $2) AND ($3::date IS NULL OR month = $3) \
         ORDER BY month",
    )
    .bind(ctx.id)
    .bind(employee)
    .bind(month)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Sheet {
                id,
                employee_id: r.get("employee_id"),
                month: r.get("month"),
                data: open_doc(&ctx.dek, "attendance_timesheets", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect()
}

/// Approved timesheets payroll can suggest pay from: every month up to `until` (a run pays earlier months'
/// overtime too, as companies that pay it a month late do), with the rates to price them.
pub(crate) async fn approved_until(st: &AppState, ctx: &CompanyCtx, until: Date) -> AppResult<(Vec<Sheet>, Rates)> {
    let mut sheets = load_sheets(st, ctx, None, None).await?;
    sheets.retain(|s| s.month <= until);
    // Sick and maternity days are paid by their order, which leave recorded since for earlier days changes.
    let ordered = |d: &DayLine| matches!(d.leave.as_deref(), Some("sick" | "maternity"));
    let settings = effective_settings(st, ctx, None).await?;
    if sheets.iter().any(|s| s.data.days.iter().any(ordered)) {
        let leaves = load_leave(st, ctx, None).await?;
        for e in employees(st, ctx).await? {
            let paid = leave_by_day(&leaves, &e, &settings.person(e.id));
            for s in sheets.iter_mut().filter(|s| s.employee_id == e.id) {
                let days = s.data.days.iter().filter(|d| ordered(d));
                let now = days.filter_map(|d| {
                    let now = paid.get(&v::parse_date(&d.date)?).filter(|l| d.leave.as_ref() == Some(&l.kind))?;
                    Some((d.date.clone(), now.pay))
                });
                s.data.recounted = now.collect();
            }
        }
    }
    Ok((sheets, settings.policy.rates))
}

/// The days of approved months whose pay the approved `leave` changed by moving them on in the order they are paid
/// (`leave_by_day`), as `{ month, days }`: the next pay run proposes the difference (`payroll::recount`).
async fn moved_days(st: &AppState, ctx: &CompanyCtx, e: &Employee, leave: Uuid) -> AppResult<Vec<Value>> {
    let person = effective_settings(st, ctx, Some(e.id)).await?.person(e.id);
    let mut leaves = load_leave(st, ctx, Some(e.id)).await?;
    let now = leave_by_day(&leaves, e, &person);
    leaves.retain(|l| l.id != leave);
    let before = leave_by_day(&leaves, e, &person);
    let moved = |d: &DayLine| {
        let day = v::parse_date(&d.date)?;
        Some(before.get(&day)?.pay != now.get(&day)?.pay)
    };
    let sheets = load_sheets(st, ctx, Some(e.id), None).await?;
    let months = sheets.iter().map(|s| (s.month, s.data.days.iter().filter(|d| moved(d) == Some(true)).count()));
    Ok(months.filter(|(_, n)| *n > 0).map(|(m, n)| json!({ "month": month_key(m), "days": n })).collect())
}

/// Shifts and leave are locked in a month whose timesheet was approved: reopen it to change them. Takes the
/// employee's row lock until the transaction ends, so changes to one employee's time and the approval of
/// their month (`approve_timesheet`) never interleave. A shift's own lock is taken before it.
async fn ensure_open_months(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    employee: Uuid,
    from: Date,
    to: Date,
) -> AppResult<()> {
    lock_employee(&mut *conn, ctx, employee).await?;
    let locked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM attendance_timesheets WHERE company_id = $1 AND employee_id = $2 \
         AND month BETWEEN date_trunc('month', $3::date)::date AND $4)",
    )
    .bind(ctx.id)
    .bind(employee)
    .bind(from)
    .bind(to)
    .fetch_one(conn)
    .await?;
    if locked {
        return Err(AppError::conflict("timesheet_approved", "This month's timesheet is approved; reopen it first"));
    }
    Ok(())
}

async fn lock_employee(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, employee: Uuid) -> AppResult<()> {
    sqlx::query("SELECT 1 FROM employees WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE")
        .bind(employee)
        .bind(ctx.id)
        .execute(conn)
        .await?;
    Ok(())
}

/// One employee's shifts never cover the same time (the day's figures would count it twice). Shifts starting
/// the day before or after count too, a night shift ending the next day; a running shift up to its last punch.
async fn ensure_no_overlap(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    s: &Shift,
    punches: &[Punch],
) -> AppResult<()> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SHIFT_COLS} WHERE company_id = $1 AND employee_id = $2 AND day BETWEEN $3 AND $4 AND id <> $5"
    )))
    .bind(ctx.id)
    .bind(s.employee_id)
    .bind(s.day - Duration::days(1))
    .bind(s.day + Duration::days(1))
    .bind(s.id)
    .fetch_all(conn)
    .await?;
    let worked = |p: &[Punch]| calc::intervals(p, p.last().map_or(OffsetDateTime::UNIX_EPOCH, |x| x.at));
    let mine = worked(punches);
    for r in &rows {
        let other = decode_shift(ctx, r)?;
        if worked(&other.doc.punches).iter().any(|(a, b)| mine.iter().any(|(c, d)| a < d && c < b)) {
            return Err(AppError::field("punches", "overlap"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Computing days, months and balances
// ---------------------------------------------------------------------------

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc().to_offset(UAE)
}

fn employed(e: &Employee, d: Date) -> bool {
    e.data.active_in(d, d).is_some()
}

/// The days of `from..=to` an employee was employed in, with their figures.
fn lines(
    s: &Settings,
    e: &Employee,
    shifts: &[Shift],
    leave: &BTreeMap<Date, LeaveDay>,
    from: Date,
    to: Date,
    now: OffsetDateTime,
) -> Vec<DayLine> {
    let schedule = s.schedule_of(e.id);
    let rules = calc::DayRules { grace_minutes: s.policy.grace_minutes, shifts: schedule.is_some_and(|x| x.shifts) };
    dates(from, to)
        .filter(|d| employed(e, *d))
        .map(|d| {
            let plan = calc::plan(schedule, &s.exceptions, e.id, d);
            // A public holiday inside a leave stays a holiday, paid (Art. 28(1)), but not inside unpaid leave, which is
            // neither service nor contribution time (Arts. 30(2), 33(2)).
            let leave = leave.get(&d).filter(|l| plan.kind != "holiday" || l.pay == Pay::Unpaid && l.kind != "sick");
            let day: Vec<calc::ShiftIn> = shifts
                .iter()
                .filter(|x| x.day == d && x.employee_id == e.id)
                .map(|x| calc::ShiftIn {
                    punches: &x.doc.punches,
                    forgotten: x.flagged(now),
                    pending: x.doc.request.is_some(),
                })
                .collect();
            calc::day(&plan, &day, leave, &rules, now)
        })
        .collect()
}

fn daily_normal(s: &Settings, employee: Uuid) -> u32 {
    s.schedule_of(employee).map_or(8 * 60, Schedule::daily_normal)
}

/// One employee's month: the approved timesheet, or the figures as they stand.
struct Month {
    days: Vec<DayLine>,
    totals: Totals,
    exempt: bool,
    approved: Option<(Uuid, String, String)>,
}

impl Month {
    fn to_json(&self) -> Value {
        json!({ "days": self.days, "totals": self.totals, "overtime_exempt": self.exempt,
                "status": if self.approved.is_some() { "approved" } else { "open" },
                "approved_by": self.approved.as_ref().map(|a| &a.1), "approved_at": self.approved.as_ref().map(|a| &a.2) })
    }
}

struct Book {
    settings: Settings,
    shifts: Vec<Shift>,
    deleted_shifts: Vec<Shift>,
    leaves: Vec<Leave>,
    sheets: Vec<Sheet>,
    /// Absent days of every approved month, per employee: only for balances (`with_absences`).
    absences: HashMap<Uuid, Vec<Date>>,
    /// Payroll's facts the balances need (`with_absences`).
    payroll: crate::payroll::LeaveFacts,
    now: OffsetDateTime,
}

impl Book {
    /// Everything a month needs, for one employee or everyone.
    async fn load(st: &AppState, ctx: &CompanyCtx, employee: Option<Uuid>, first: Date) -> AppResult<Self> {
        let (from, to) = month_bounds(first);
        let (shifts, deleted_shifts) = load_shifts(st, ctx, employee, from, to).await?;
        Ok(Self {
            settings: effective_settings(st, ctx, employee).await?,
            shifts,
            deleted_shifts,
            leaves: load_leave(st, ctx, employee).await?,
            sheets: load_sheets(st, ctx, employee, Some(from)).await?,
            absences: HashMap::new(),
            payroll: crate::payroll::LeaveFacts {
                full_time: Decimal::from(48),
                encashed: HashMap::new(),
                unpaid: HashMap::new(),
            },
            now: now(),
        })
    }

    /// Adds the absent days of every approved month and payroll's facts, which annual leave balances need.
    /// `approving`: a run about to be approved (`payroll::leave_facts`).
    async fn with_absences(
        mut self,
        st: &AppState,
        ctx: &CompanyCtx,
        employee: Option<Uuid>,
        approving: Option<Uuid>,
    ) -> AppResult<Self> {
        for x in load_sheets(st, ctx, employee, None).await? {
            self.absences
                .entry(x.employee_id)
                .or_default()
                .extend(x.data.days.iter().filter(|day| day.absent).filter_map(|day| v::parse_date(&day.date)));
        }
        self.payroll = crate::payroll::leave_facts(st, ctx, approving).await?;
        Ok(self)
    }

    fn month(&self, e: &Employee, first: Date) -> Month {
        let (from, to) = month_bounds(first);
        if let Some(x) = self.sheets.iter().find(|x| x.employee_id == e.id && x.month == from) {
            let a = &x.data;
            return Month {
                days: a.days.clone(),
                totals: a.totals.clone(),
                exempt: a.overtime_exempt,
                approved: Some((x.id, a.approved_by.clone(), a.approved_at.clone())),
            };
        }
        let leave = leave_by_day(&self.leaves, e, &self.settings.person(e.id));
        let days = lines(&self.settings, e, &self.shifts, &leave, from, to, self.now);
        let totals = calc::totals(&days, daily_normal(&self.settings, e.id));
        Month { days, totals, exempt: self.settings.person(e.id).overtime_exempt, approved: None }
    }

    /// Annual leave (Decree-Law Art. 29) and this service year's sick leave (Art. 31), as of `as_of`.
    fn balances(&self, e: &Employee, as_of: Date) -> Value {
        self.leave_balances(e, as_of).0
    }

    fn leave_balances(&self, e: &Employee, as_of: Date) -> (Value, AnnualBalance) {
        let person = self.settings.person(e.id);
        let mine: Vec<&Leave> = self.leaves.iter().filter(|l| l.employee_id == e.id).collect();
        let sum = |kind: &str, status: &str| -> u32 {
            mine.iter().filter(|l| l.doc.kind == kind && l.status == status).map(|l| l.days(&self.settings)).sum()
        };
        let joining = v::parse_date(&e.data.joining_date).unwrap_or(as_of);
        let until = e.data.end_date.as_deref().and_then(v::parse_date).map_or(as_of, |end| end.min(as_of));
        // Art. 33(2) excludes unpaid leave from service, also when recorded as `other` leave. Count it and approved absences only
        // inside the service interval used to earn this balance, even on a later approval.
        let leave = leave_by_day(&self.leaves, e, &person);
        let service = joining..=until;
        let unpaid = leave.iter().filter(|(d, l)| service.contains(d) && l.without_pay()).count();
        let absent = self.absences.get(&e.id).into_iter().flatten().filter(|d| service.contains(d)).count();
        // Unpaid days typed on a run are no service either. They have no dates: of a month's, those leave or an approved
        // absence dates are counted above (sick days past the paid ones stay service).
        let known = |month: Date| {
            let (first, last) = month_bounds(month);
            let days = leave.range(first..=last).filter(|(_, l)| l.pay == Pay::Unpaid).count();
            let absences = self.absences.get(&e.id).into_iter().flatten();
            (days + absences.filter(|d| (first..=last).contains(*d)).count()) as u32
        };
        let runs = self.payroll.unpaid.get(&e.id).into_iter().flatten().filter(|(month, ..)| *month <= until);
        let typed: u32 = runs.map(|(month, days, brought)| days.saturating_sub(known(*month).max(*brought))).sum();
        let unpaid = (unpaid + absent) as u32 + typed;
        // A part-time worker's leave is their hours' share (Executive Regulation Art. 18).
        let a_year = calc::annual_days(e.data.hours_per_week, self.payroll.full_time);
        let accrued = calc::annual_accrued(joining, until, unpaid, a_year);
        // Days paid in cash instead (Executive Regulation Art. 19(1)), by approved payroll runs.
        let payouts = self.payroll.encashed.get(&e.id).into_iter().flatten();
        let encashed: Decimal = payouts.clone().map(|(_, days)| days).sum();
        let later: Decimal = payouts.filter(|(on, _)| *on > as_of).map(|(_, days)| days).sum();
        let taken = Decimal::from(sum("annual", "approved"));
        // Approved annual leave after `as_of`: taken from the balance already, still unused on that day.
        let ahead: u32 = mine
            .iter()
            .filter(|l| l.doc.kind == "annual" && l.status == "approved")
            .map(|l| l.days_from(&self.settings, as_of.next_day().expect("a day")))
            .sum();
        let year = calc::service_year(joining, until);
        let sick = |pay: Pay| {
            leave
                .iter()
                .filter(|(d, l)| {
                    service.contains(d) && l.kind == "sick" && l.pay == pay && calc::service_year(joining, **d) == year
                })
                .count()
        };
        let available = round2(accrued + person.annual_adjustment - taken - encashed);
        let settlement = available + Decimal::from(ahead);
        // What is earned in the first six months cannot be taken yet, but is owed all the same.
        let earned = calc::annual_earned(joining, until, unpaid, a_year);
        let unused = settlement + later + earned - accrued;
        let annual = AnnualBalance { available, settlement, unused, waiting: earned > accrued };
        let report = json!({
            "annual": { "accrued": accrued, "adjustment": person.annual_adjustment, "taken": taken, "encashed": encashed,
                        "pending": sum("annual", "pending"), "ahead": ahead,
                        "balance": available,
                        "counts": self.settings.policy.annual_leave_days },
            "sick": { "full": sick(Pay::Full), "half": sick(Pay::Half), "unpaid": sick(Pay::Unpaid), "max": 90 },
        });
        (report, annual)
    }
}

/// Approved future leave and payouts reserve days, but do not reduce a prior provision.
#[derive(Clone, Copy, Default)]
pub(crate) struct AnnualBalance {
    pub available: Decimal,
    pub unused: Decimal,
    /// The first six months of service, whose days cannot be taken yet, are not over (unpaid days are no service).
    pub waiting: bool,
    // A leaver will never take future leave. Still reserve every approved payout.
    settlement: Decimal,
}

/// Annual leave days not taken at `as_of`, for a leaver's final settlement (`payroll::settlement`; leave approved
/// for after the last day is never taken); `None` when the company keeps no leave here (no attendance settings): the
/// balance would count every day accrued as unused.
pub(crate) async fn annual_balance(
    st: &AppState,
    ctx: &CompanyCtx,
    e: &Employee,
    as_of: Date,
) -> AppResult<Option<Decimal>> {
    let balances = annual_balances(st, ctx, std::slice::from_ref(e), as_of, None).await?;
    Ok(balances.and_then(|b| b.get(&e.id).map(|x| x.settlement)))
}

/// The same for several employees, with the days still unused on `as_of` (the balance and the approved leave after
/// it and what the first six months earned): leave encashment and the leave-salary provision (`payroll::approve_run`,
/// whose run is `approving`).
pub(crate) async fn annual_balances(
    st: &AppState,
    ctx: &CompanyCtx,
    employees: &[Employee],
    as_of: Date,
    approving: Option<Uuid>,
) -> AppResult<Option<HashMap<Uuid, AnnualBalance>>> {
    let used: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM attendance_settings WHERE company_id = $1)")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if !used {
        return Ok(None);
    }
    let first = as_of.replace_day(1).expect("day 1");
    let one = (employees.len() == 1).then(|| employees[0].id);
    let book = Book::load(st, ctx, one, first).await?.with_absences(st, ctx, one, approving).await?;
    Ok(Some(employees.iter().map(|e| (e.id, book.leave_balances(e, as_of).1)).collect()))
}

/// The days of a week each employee's schedule has work on, which the Daily Wage of the DIFC Employment Law divides by.
#[derive(Default)]
pub(crate) struct Weeks(Settings);

impl Weeks {
    /// Five where no schedule says otherwise.
    pub fn work_days(&self, employee: Uuid) -> u32 {
        let days = self.0.schedule_of(employee).map(|s| s.days.iter().flatten().filter(|h| h.normal() > 0).count());
        days.filter(|n| *n > 0).map_or(5, |n| n as u32)
    }

    /// The work days in `days` of an annual leave balance, which holds calendar days unless the company counts working
    /// ones (`Policy.annual_leave_days`).
    pub fn in_work_days(&self, employee: Uuid, days: Decimal) -> Decimal {
        match self.0.policy.annual_leave_days.as_deref() {
            Some("working") => days,
            _ => days * Decimal::from(self.work_days(employee)) / Decimal::from(7),
        }
    }
}

pub(crate) async fn weeks(st: &AppState, ctx: &CompanyCtx) -> AppResult<Weeks> {
    Ok(Weeks(load_settings(st, ctx).await?.0))
}

async fn employees(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Employee>> {
    crate::payroll::load_employees(st, ctx).await
}

/// The employee record this member clocks as.
async fn me(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Employee>> {
    let id: Option<Uuid> = sqlx::query_scalar("SELECT id FROM employees WHERE company_id = $1 AND user_id = $2")
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .fetch_optional(&st.db)
        .await?;
    match id {
        Some(id) => Ok(Some(crate::payroll::load_employee(st, ctx, id).await?)),
        None => Ok(None),
    }
}

async fn me_or_404(st: &AppState, ctx: &CompanyCtx) -> AppResult<Employee> {
    me(st, ctx).await?.ok_or_else(|| {
        AppError::new(StatusCode::NOT_FOUND, "not_linked", "Ask an admin to link you to your employee record")
    })
}

/// Whether this member is linked to an employee record (the app shows them the clock).
pub(crate) async fn linked(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM employees WHERE company_id = $1 AND user_id = $2)")
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .fetch_one(&st.db)
        .await?)
}

/// The member linked to an employee, for the rule that nobody decides on their own time.
async fn user_of(st: &AppState, ctx: &CompanyCtx, employee: Uuid) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar("SELECT user_id FROM employees WHERE company_id = $1 AND id = $2")
        .bind(ctx.id)
        .bind(employee)
        .fetch_optional(&st.db)
        .await?
        .flatten())
}

/// Admins and the owner decide; nobody but the owner decides on their own time or leave.
async fn ensure_can_decide(st: &AppState, ctx: &CompanyCtx, employee: Uuid) -> AppResult<()> {
    manage(ctx, true)?;
    if ctx.role != Role::Owner && user_of(st, ctx, employee).await? == Some(ctx.auth.user_id) {
        return Err(AppError::conflict("own_request", "Another admin or the owner must decide on your own time"));
    }
    Ok(())
}

/// Managing attendance: owners and admins with the attendance area (`access.rs` checks it on the route too).
fn manage(ctx: &CompanyCtx, write: bool) -> AppResult<()> {
    ctx.require(Role::Admin)?;
    ctx.need(Area::Attendance, write)
}

fn month_of(s: Option<&str>) -> AppResult<Date> {
    match s {
        Some(m) => v::parse_date(&format!("{m}-01")).ok_or_else(|| AppError::field("month", "invalid")),
        None => Ok(now().date().replace_day(1).expect("day 1")),
    }
}

fn month_key(d: Date) -> String {
    format!("{:04}-{:02}", d.year(), u8::from(d.month()))
}

/// The network a punch came from, without the host: IPv4 /24, IPv6 /48 (enough to tell the office network
/// from elsewhere, not to identify a device).
fn network(ip: &str) -> Option<String> {
    match ip.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(a) => {
            let o = a.octets();
            Some(format!("{}.{}.{}.0/24", o[0], o[1], o[2]))
        }
        std::net::IpAddr::V6(a) => {
            let s = a.segments();
            Some(format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2]))
        }
    }
}

fn clean(note: Option<String>) -> Option<String> {
    note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty())
}

fn change(ctx: &CompanyCtx, what: &str, reason: Option<String>, before: Vec<Punch>) -> Change {
    Change {
        what: what.into(),
        by: Some(ctx.auth.user_id),
        by_name: ctx.auth.name.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
        reason,
        before,
        request: None,
    }
}

/// Closes a forgotten shift where the day's figures end it (`calc::forgotten_end`: the planned end, never
/// before its last punch), flagged `auto` for a correction.
fn auto_close(s: &mut Shift, settings: &Settings) {
    let plan = calc::plan(settings.schedule_of(s.employee_id), &settings.exceptions, s.employee_id, s.day);
    let last = s.doc.punches.last().map_or(s.day.midnight().assume_offset(UAE), |p| p.at);
    let first = s.doc.punches.first().map_or(last, |p| p.at);
    let at = calc::forgotten_end(&plan, first, last);
    let before = s.doc.punches.clone();
    let p = |kind| Punch { kind, at, source: "auto".into(), note: None, network: None };
    if calc::state(&s.doc.punches) == "break" {
        s.doc.punches.push(p(PunchKind::BreakEnd));
    }
    s.doc.punches.push(p(PunchKind::Out));
    s.doc.history.push(Change {
        what: "auto_closed".into(),
        by: None,
        by_name: String::new(),
        at: rfc3339(OffsetDateTime::now_utc()),
        reason: None,
        before,
        request: None,
    });
}

// ---------------------------------------------------------------------------
// The employee's own time
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct MonthQuery {
    month: Option<String>,
}

async fn me_json(st: &AppState, ctx: &CompanyCtx, e: &Employee, first: Date) -> AppResult<Value> {
    let book = Book::load(st, ctx, Some(e.id), first).await?.with_absences(st, ctx, Some(e.id), None).await?;
    let now = book.now;
    let today = now.date();
    let s = &book.settings;
    let schedule = s.schedule_of(e.id);
    let open = load_flagged(st, ctx, Some(e.id), false).await?.into_iter().next();
    let (today_shifts, _) = load_shifts(st, ctx, Some(e.id), today, today).await?;
    let leave = leave_by_day(&book.leaves, e, &s.person(e.id));
    let line = lines(s, e, &today_shifts, &leave, today, today, now).pop();
    let running = open.as_ref().filter(|o| !o.forgotten(now));
    let remind = open.as_ref().is_some_and(|o| {
        o.forgotten(now)
            || calc::plan(schedule, &s.exceptions, e.id, o.day).end.is_some_and(|end| now > end + REMIND_AFTER)
    });
    let mine: Vec<Value> = book.leaves.iter().rev().map(|l| l.to_json(s)).collect();
    Ok(json!({
        "linked": true, "employee": { "id": e.id, "name": e.data.name }, "now": rfc3339(now),
        "today": { "plan": calc::plan(schedule, &s.exceptions, e.id, today), "line": line, "leave": leave.get(&today).map(|l| &l.kind) },
        "state": running.map_or("out", |o| calc::state(&o.doc.punches)),
        "open": open.map(|o| o.to_json(now)), "remind": remind,
        "month": month_key(first), "sheet": book.month(e, first).to_json(),
        "shifts": book.shifts.iter().map(|x| x.to_json(now)).collect::<Vec<_>>(),
        "leave": mine, "balances": book.balances(e, today),
        "schedule": schedule.map(|x| json!({ "name": x.name, "days": x.days })),
        "record_network": s.policy.record_network, "annual_leave_days": s.policy.annual_leave_days,
    }))
}

async fn get_me(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<MonthQuery>) -> AppResult<Json<Value>> {
    let first = month_of(q.month.as_deref())?;
    match me(&st, &ctx).await? {
        Some(e) => Ok(Json(me_json(&st, &ctx, &e, first).await?)),
        None => Ok(Json(json!({ "linked": false }))),
    }
}

#[derive(Deserialize)]
struct PunchIn {
    action: PunchKind,
    note: Option<String>,
}

/// Clock in or out, start or end a break, now. Clocking in closes a forgotten shift at its planned end.
async fn post_punch(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<PunchIn>) -> AppResult<Json<Value>> {
    let e = me_or_404(&st, &ctx).await?;
    let note = clean(req.note);
    let mut errors = Errors::default();
    errors.opt_text("note", &note, 200);
    errors.finish()?;
    let now = now();
    if !employed(&e, now.date()) {
        return Err(AppError::conflict("not_employed", "You are not employed on this date"));
    }
    let (settings, _) = load_settings(&st, &ctx).await?;
    let punch = Punch {
        kind: req.action,
        at: now,
        source: if ctx.auth.token.is_some() { "api" } else { "app" }.into(),
        note,
        network: settings.policy.record_network.then(|| network(&ctx.auth.ip)).flatten(),
    };
    let mut tx = ctx.begin(&st.db).await?;
    let open = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SHIFT_COLS} WHERE company_id = $1 AND employee_id = $2 AND open FOR UPDATE"
    )))
    .bind(ctx.id)
    .bind(e.id)
    .fetch_optional(&mut *tx)
    .await?
    .map(|r| decode_shift(&ctx, &r))
    .transpose()?;
    ensure_open_months(&mut tx, &ctx, e.id, now.date(), now.date()).await?;
    let shift = match (req.action, open) {
        (PunchKind::In, Some(s)) if !s.forgotten(now) => {
            return Err(AppError::conflict("already_in", "You are already clocked in"));
        }
        (PunchKind::In, forgotten) => {
            if let Some(mut old) = forgotten {
                auto_close(&mut old, &settings);
                write_shift(&mut tx, &ctx, &old).await?;
            }
            Shift {
                id: Uuid::now_v7(),
                employee_id: e.id,
                day: now.date(),
                doc: ShiftDoc { punches: vec![punch], ..Default::default() },
            }
        }
        (_, None) => return Err(AppError::conflict("not_in", "You are not clocked in")),
        (_, Some(s)) if s.forgotten(now) => {
            return Err(AppError::conflict(
                "forgotten",
                "Your last clock-out was missed: clock in, then ask for a correction",
            ));
        }
        (_, Some(mut s)) => {
            s.doc.punches.push(punch);
            calc::check(&s.doc.punches)
                .map_err(|_| AppError::conflict("invalid_order", "That does not follow your last punch"))?;
            s
        }
    };
    write_shift(&mut tx, &ctx, &shift).await?;
    tx.commit().await?;
    Ok(Json(me_json(&st, &ctx, &e, now.date().replace_day(1).expect("day 1")).await?))
}

#[derive(Deserialize)]
struct PunchTime {
    kind: PunchKind,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

/// Punches typed by a person, checked: in order, within 24 hours, starting on `day` (UAE date).
fn typed_punches(list: Vec<PunchTime>, day: Date, source: &str, closed: bool) -> AppResult<Vec<Punch>> {
    let punches: Vec<Punch> = list
        .into_iter()
        .map(|p| Punch { kind: p.kind, at: p.at.to_offset(UAE), source: source.into(), note: None, network: None })
        .collect();
    if punches.len() > 40 {
        return Err(AppError::field("punches", "too_many"));
    }
    let open = calc::check(&punches).map_err(|c| AppError::field("punches", c))?;
    if closed && open {
        return Err(AppError::field("punches", "open"));
    }
    if punches[0].at.date() != day {
        return Err(AppError::field("punches", "wrong_day"));
    }
    if punches.iter().any(|p| p.at > now()) {
        return Err(AppError::field("punches", "future"));
    }
    Ok(punches)
}

#[derive(Deserialize)]
struct RequestIn {
    shift_id: Option<Uuid>,
    date: Option<String>,
    punches: Vec<PunchTime>,
    #[serde(default)]
    reason: String,
}

/// An employee's change to a past shift, or a missed day: it waits for a manager.
async fn post_request(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<RequestIn>,
) -> AppResult<Json<Value>> {
    let e = me_or_404(&st, &ctx).await?;
    let reason = req.reason.trim().to_string();
    let mut errors = Errors::default();
    errors.text("reason", &reason, 1, 500);
    errors.finish()?;
    let now = now();
    let mut tx = ctx.begin(&st.db).await?;
    let mut shift = match req.shift_id {
        Some(id) => {
            let s = shift_for_update(&mut tx, &ctx, id).await?;
            if s.employee_id != e.id {
                return Err(AppError::not_found());
            }
            if s.open() && !s.forgotten(now) {
                return Err(AppError::conflict("shift_running", "Clock out before you change this shift"));
            }
            s
        }
        None => {
            let day =
                req.date.as_deref().and_then(v::parse_date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
            if !employed(&e, day) {
                return Err(AppError::field("date", "not_employed"));
            }
            Shift { id: Uuid::now_v7(), employee_id: e.id, day, doc: ShiftDoc::default() }
        }
    };
    let punches = typed_punches(req.punches, shift.day, "request", true)?;
    ensure_open_months(&mut tx, &ctx, e.id, shift.day, shift.day).await?;
    ensure_no_overlap(&mut tx, &ctx, &shift, &punches).await?;
    shift.doc.request = Some(EditRequest { punches, reason, at: OffsetDateTime::now_utc().to_offset(UAE) });
    write_shift(&mut tx, &ctx, &shift).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.edit_requested", json!({ "shift_id": shift.id, "employee_id": e.id })).await;
    Ok(Json(me_json(&st, &ctx, &e, shift.day.replace_day(1).expect("day 1")).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LeaveIn {
    employee_id: Option<Uuid>,
    kind: String,
    from: String,
    to: String,
    note: Option<String>,
    paid: bool,
}

/// Records a leave request (`pending`) or a manager's entry (`approved`), refusing overlaps and approved months.
async fn insert_leave(st: &AppState, ctx: &CompanyCtx, e: &Employee, req: LeaveIn, approved: bool) -> AppResult<Leave> {
    let note = clean(req.note);
    let mut errors = Errors::default();
    if !calc::LEAVE_KINDS.contains(&req.kind.as_str()) {
        errors.add("kind", "invalid");
    }
    errors.opt_text("note", &note, 500);
    let (from, to) = match (v::parse_date(&req.from), v::parse_date(&req.to)) {
        (Some(a), Some(b)) if a <= b && (b - a).whole_days() < 366 => (a, b),
        (Some(_), Some(_)) => {
            errors.add("to", "out_of_range");
            (Date::MIN, Date::MIN)
        }
        _ => {
            errors.add("from", "invalid_date");
            (Date::MIN, Date::MIN)
        }
    };
    if from != Date::MIN && !(employed(e, from) && employed(e, to)) {
        errors.add("from", "not_employed");
    }
    errors.finish()?;
    let id = Uuid::now_v7();
    let doc = LeaveDoc {
        kind: req.kind,
        from: from.to_string(),
        to: to.to_string(),
        note,
        paid: req.paid,
        requested_by: Some(ctx.auth.user_id),
        decision: approved.then(|| Decision {
            status: "approved".into(),
            by: ctx.auth.user_id,
            by_name: ctx.auth.name.clone(),
            at: rfc3339(OffsetDateTime::now_utc()),
            comment: None,
        }),
    };
    let status = if approved { "approved" } else { "pending" };
    let mut tx = ctx.begin(&st.db).await?;
    ensure_open_months(&mut tx, ctx, e.id, from, to).await?;
    // Checked under the employee's lock: two requests at once never both pass.
    let overlaps = load_leave(st, ctx, Some(e.id))
        .await?
        .iter()
        .any(|l| ["pending", "approved"].contains(&l.status.as_str()) && l.range().0 <= to && from <= l.range().1);
    if overlaps {
        return Err(AppError::field("from", "overlap"));
    }
    sqlx::query("INSERT INTO leave_requests (id, company_id, employee_id, status, data) VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(ctx.id)
        .bind(e.id)
        .bind(status)
        .bind(seal_doc(&ctx.dek, "leave_requests", id, &doc))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let action = if approved { "attendance.leave_recorded" } else { "attendance.leave_requested" };
    ctx.audit(&st.db, action, json!({ "leave_id": id, "employee_id": e.id })).await;
    // Leave a manager records is approved at once.
    crate::rules::emit(st, ctx.id, "leave", id, status_event(status), &[], &[]).await;
    Ok(Leave { id, employee_id: e.id, status: status.into(), doc })
}

async fn post_my_leave(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<LeaveIn>) -> AppResult<Response> {
    let e = me_or_404(&st, &ctx).await?;
    let first = v::parse_date(&req.from).unwrap_or_else(|| now().date()).replace_day(1).expect("day 1");
    insert_leave(&st, &ctx, &e, req, false).await?;
    Ok((StatusCode::CREATED, Json(me_json(&st, &ctx, &e, first).await?)).into_response())
}

/// Cancels a leave request: the employee their own pending one, a manager any pending or approved one.
async fn cancel_leave(st: &AppState, ctx: &CompanyCtx, id: Uuid, own: Option<Uuid>) -> AppResult<()> {
    let leaves = load_leave(st, ctx, own).await?;
    let l = leaves.iter().find(|l| l.id == id).ok_or_else(AppError::not_found)?;
    let allowed = if own.is_some() { ["pending"].as_slice() } else { ["pending", "approved"].as_slice() };
    if !allowed.contains(&l.status.as_str()) {
        return Err(AppError::conflict("not_cancellable", "This leave can no longer be cancelled"));
    }
    if own.is_none() {
        ensure_can_decide(st, ctx, l.employee_id).await?;
    }
    let (from, to) = l.range();
    let mut tx = ctx.begin(&st.db).await?;
    ensure_open_months(&mut tx, ctx, l.employee_id, from, to).await?;
    let done = sqlx::query("UPDATE leave_requests SET status = 'cancelled', updated_at = now() WHERE id = $1 AND company_id = $2 AND status = $3")
        .bind(id)
        .bind(ctx.id)
        .bind(&l.status)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("changed", "This leave was changed meanwhile; reload it"));
    }
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.leave_cancelled", json!({ "leave_id": id, "employee_id": l.employee_id })).await;
    Ok(())
}

async fn delete_my_leave(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let e = me_or_404(&st, &ctx).await?;
    cancel_leave(&st, &ctx, id, Some(e.id)).await?;
    Ok(Json(me_json(&st, &ctx, &e, now().date().replace_day(1).expect("day 1")).await?))
}

// ---------------------------------------------------------------------------
// Managing: settings, people, the team, corrections and decisions
// ---------------------------------------------------------------------------

async fn settings_json(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let (s, version) = load_settings(st, ctx).await?;
    let links: HashMap<Uuid, (Option<Uuid>, OffsetDateTime)> =
        sqlx::query_as::<_, (Uuid, Option<Uuid>, OffsetDateTime)>(
            "SELECT id, user_id, updated_at FROM employees WHERE company_id = $1",
        )
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?
        .into_iter()
        .map(|(id, user, at)| (id, (user, at)))
        .collect();
    // The People profile's probation end counts where none is set here: shown to those who reach People.
    let probation = match ctx.reaches(Area::People, false) {
        true => crate::people::probation_ends(st, ctx, None).await?,
        false => HashMap::new(),
    };
    let people: Vec<Value> = employees(st, ctx)
        .await?
        .iter()
        .map(|e| {
            let mut o = serde_json::to_value(s.person(e.id)).expect("serialises");
            o["employee_id"] = json!(e.id);
            o["name"] = json!(e.data.name);
            o["department"] = json!(e.data.department);
            o["end_date"] = json!(e.data.end_date);
            let link = links.get(&e.id);
            o["user_id"] = json!(link.and_then(|l| l.0));
            o["updated_at"] = json!(link.map(|l| rfc3339(l.1)));
            o["revision"] = json!(s.people.get(&e.id).cloned().unwrap_or_default().revision());
            o["people_probation_end"] = json!(probation.get(&e.id));
            o
        })
        .collect();
    let schedules: Vec<Value> = s
        .schedules
        .iter()
        .map(|x| {
            let mut o = serde_json::to_value(x).expect("serialises");
            // Decree-Law Art. 17(1): at most 8 normal hours a day and 48 a week (the Cabinet may allow more in
            // some sectors, so it is a warning); Art. 18: a day over 5 hours needs at least an hour of breaks.
            let daily = x.days.iter().flatten().map(calc::Hours::normal).max().unwrap_or(0);
            let short_break = x.days.iter().flatten().any(|h| h.normal() > 5 * 60 && h.break_minutes < 60);
            o["weekly_minutes"] = json!(x.weekly_normal());
            o["over_legal"] = json!(daily > 8 * 60 || x.weekly_normal() > 48 * 60);
            o["short_break"] = json!(short_break);
            o
        })
        .collect();
    Ok(json!({ "version": version.map(rfc3339), "policy": s.policy, "schedules": schedules, "exceptions": s.exceptions,
               "people": people, "minimum": calc::minimum() }))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    manage(&ctx, false)?;
    Ok(Json(settings_json(&st, &ctx).await?))
}

#[derive(Deserialize)]
struct SettingsIn {
    version: Option<String>,
    policy: Policy,
    schedules: Vec<Schedule>,
    exceptions: Vec<Exception>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut req): Input<SettingsIn>,
) -> AppResult<Json<Value>> {
    manage(&ctx, true)?;
    let version = v::version(&req.version)?;
    for s in req.schedules.iter_mut().filter(|s| s.id.is_nil()) {
        s.id = Uuid::now_v7();
    }
    for x in req.exceptions.iter_mut() {
        x.name = x.name.trim().to_string();
        if x.id.is_nil() {
            x.id = Uuid::now_v7();
        }
    }
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = settings_for_update(&mut tx, &ctx, Some(version)).await?;
    // Exceptions change past months' figures: not those of an approved timesheet.
    let changed: Vec<&Exception> = req
        .exceptions
        .iter()
        .filter(|x| !s.exceptions.contains(x))
        .chain(s.exceptions.iter().filter(|x| !req.exceptions.contains(x)))
        .collect();
    for x in changed {
        if let (Some(from), Some(to)) = (v::parse_date(&x.from), v::parse_date(&x.to)) {
            let locked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM attendance_timesheets WHERE company_id = $1 \
                 AND month BETWEEN date_trunc('month', $2::date)::date AND $3 AND (cardinality($4::uuid[]) = 0 OR employee_id = ANY($4)))",
            )
            .bind(ctx.id)
            .bind(from)
            .bind(to)
            .bind(&x.employees)
            .fetch_one(&mut *tx)
            .await?;
            if locked {
                return Err(AppError::conflict(
                    "timesheet_approved",
                    "A timesheet in these dates is approved; reopen it first",
                ));
            }
        }
    }
    let ids: Vec<Uuid> = req.schedules.iter().map(|x| x.id).collect();
    for p in s.people.values_mut() {
        p.schedule_id = p.schedule_id.filter(|id| ids.contains(id));
    }
    (s.policy, s.schedules, s.exceptions) = (req.policy, req.schedules, req.exceptions);
    store_settings(&mut tx, &ctx, &s).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.settings_updated", json!({})).await;
    Ok(Json(settings_json(&st, &ctx).await?))
}

#[derive(Deserialize)]
struct PersonIn {
    user_id: Option<Uuid>,
    /// Of the employee as read: another link is saved only over that version (`payroll::unchanged`).
    updated_at: Option<String>,
    /// Of these settings of the person as read ([`Person::revision`]). Left out: the last write wins.
    revision: Option<String>,
    #[serde(flatten)]
    person: Person,
}

/// An employee's schedule, probation, overtime exemption and leave adjustment, and the member who clocks as them.
/// Nobody but the owner changes their own (`ensure_can_decide`). The link decides whose HR record
/// `people/me` shows, so changing it needs the People area too.
async fn put_person(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<PersonIn>,
) -> AppResult<Json<Value>> {
    ensure_can_decide(&st, &ctx, id).await?;
    crate::payroll::load_employee(&st, &ctx, id).await?;
    let mut e = Errors::default();
    e.opt("probation_end", &req.person.probation_end, |d| v::parse_date(d).is_some(), "invalid_date");
    e.decimal("annual_adjustment", req.person.annual_adjustment, Decimal::from(-365), Decimal::from(365), 2);
    if let Some(u) = req.user_id {
        let member: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM memberships WHERE company_id = $1 AND user_id = $2)")
                .bind(ctx.id)
                .bind(u)
                .fetch_one(&st.db)
                .await?;
        if !member {
            e.add("user_id", "not_member");
        }
    }
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = settings_for_update(&mut tx, &ctx, None).await?;
    if req.person.schedule_id.is_some_and(|x| !s.schedules.iter().any(|y| y.id == x)) {
        return Err(AppError::field("schedule_id", "not_found"));
    }
    if req.revision.is_some_and(|seen| seen != s.people.get(&id).cloned().unwrap_or_default().revision()) {
        return Err(crate::payroll::employee_changed());
    }
    s.people.insert(id, req.person);
    store_settings(&mut tx, &ctx, &s).await?;
    let link: Option<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM employees WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(AppError::not_found)?;
    if link != req.user_id {
        // People edits the link too: one made there since is not undone from an old copy, and another link is another
        // version of the profile.
        crate::payroll::unchanged(&mut tx, &ctx, id, &req.updated_at).await?;
        ctx.need(Area::People, true)?;
        // Linking oneself would let an admin approve their own time: the owner only (as people.rs).
        if ctx.role != Role::Owner && req.user_id == Some(ctx.auth.user_id) {
            return Err(AppError::conflict("own_request", "Another admin or the owner must change your own link"));
        }
        let linked = sqlx::query("UPDATE employees SET user_id = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(req.user_id)
            .execute(&mut *tx)
            .await;
        if let Err(sqlx::Error::Database(d)) = &linked {
            if d.is_unique_violation() {
                return Err(AppError::field("user_id", "linked_elsewhere"));
            }
        }
        linked?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.person_updated", json!({ "employee_id": id, "user_id": req.user_id })).await;
    Ok(Json(settings_json(&st, &ctx).await?))
}

#[derive(Deserialize)]
struct YearQuery {
    year: i32,
}

async fn get_holidays(ctx: CompanyCtx, Query(q): Query<YearQuery>) -> AppResult<Json<Value>> {
    manage(&ctx, false)?;
    Ok(Json(json!({ "year": q.year, "holidays": holidays(q.year) })))
}

/// Today for everyone: who is in, on a break, out, on leave; and what waits for a decision.
async fn team_json(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let now = now();
    let today = now.date();
    let s = effective_settings(st, ctx, None).await?;
    let open = load_flagged(st, ctx, None, false).await?;
    let (shifts, _) = load_shifts(st, ctx, None, today, today).await?;
    let leaves = load_leave(st, ctx, None).await?;
    let staff = employees(st, ctx).await?;
    let names: HashMap<Uuid, &str> = staff.iter().map(|e| (e.id, e.data.name.as_str())).collect();
    let people: Vec<Value> = staff
        .iter()
        .filter(|e| employed(e, today))
        .map(|e| {
            let leave = leave_by_day(&leaves, e, &s.person(e.id));
            let line = lines(&s, e, &shifts, &leave, today, today, now).pop().unwrap_or_default();
            let mine = open.iter().find(|o| o.employee_id == e.id);
            let running = mine.filter(|o| !o.forgotten(now));
            let state = match (running, line.leave.as_ref()) {
                (Some(o), _) => calc::state(&o.doc.punches).to_string(),
                (None, Some(_)) => "leave".into(),
                (None, None) if line.kind != "work" => line.kind.clone(),
                _ => "out".into(),
            };
            json!({ "employee_id": e.id, "name": e.data.name, "department": e.data.department, "state": state,
                    "since": running.and_then(|o| o.doc.punches.last()).map(|p| rfc3339(p.at)),
                    "forgotten": mine.is_some_and(|o| o.forgotten(now)), "line": line,
                    "plan": calc::plan(s.schedule_of(e.id), &s.exceptions, e.id, today) })
        })
        .collect();
    let requests: Vec<Value> = load_flagged(st, ctx, None, true)
        .await?
        .iter()
        .map(|x| {
            let mut o = x.to_json(now);
            o["name"] = json!(names.get(&x.employee_id));
            o
        })
        .collect();
    let pending: Vec<Value> = leaves
        .iter()
        .filter(|l| l.status == "pending")
        .map(|l| {
            let mut o = l.to_json(&s);
            o["name"] = json!(names.get(&l.employee_id));
            o
        })
        .collect();
    Ok(json!({ "now": rfc3339(now), "people": people, "requests": requests, "leave": pending }))
}

async fn get_team(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    manage(&ctx, false)?;
    Ok(Json(team_json(&st, &ctx).await?))
}

#[derive(Deserialize)]
struct CorrectionIn {
    employee_id: Option<Uuid>,
    date: Option<String>,
    punches: Vec<PunchTime>,
    #[serde(default)]
    reason: String,
}

fn reason_of(reason: &str) -> AppResult<String> {
    let r = reason.trim().to_string();
    let mut e = Errors::default();
    e.text("reason", &r, 1, 500);
    e.finish()?;
    Ok(r)
}

/// A manager adds a shift (for example a day the employee forgot to clock), with a reason.
async fn post_shift(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CorrectionIn>,
) -> AppResult<Response> {
    let reason = reason_of(&req.reason)?;
    let employee = req.employee_id.ok_or_else(|| AppError::field("employee_id", "required"))?;
    ensure_can_decide(&st, &ctx, employee).await?;
    let e = crate::payroll::load_employee(&st, &ctx, employee).await?;
    let day = req.date.as_deref().and_then(v::parse_date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    if !employed(&e, day) {
        return Err(AppError::field("date", "not_employed"));
    }
    let punches = typed_punches(req.punches, day, "manager", false)?;
    let mut shift =
        Shift { id: Uuid::now_v7(), employee_id: employee, day, doc: ShiftDoc { punches, ..Default::default() } };
    shift.doc.history.push(change(&ctx, "corrected", Some(reason), Vec::new()));
    let mut tx = ctx.begin(&st.db).await?;
    ensure_open_months(&mut tx, &ctx, employee, day, day).await?;
    ensure_no_overlap(&mut tx, &ctx, &shift, &shift.doc.punches).await?;
    write_shift(&mut tx, &ctx, &shift).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.corrected", json!({ "shift_id": shift.id, "employee_id": employee })).await;
    Ok((StatusCode::CREATED, Json(shift.to_json(now()))).into_response())
}

/// A manager corrects a shift's punches with a reason; no punches deletes it.
async fn put_shift(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CorrectionIn>,
) -> AppResult<Response> {
    let reason = reason_of(&req.reason)?;
    manage(&ctx, true)?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut shift = shift_for_update(&mut tx, &ctx, id).await?;
    ensure_can_decide(&st, &ctx, shift.employee_id).await?;
    ensure_open_months(&mut tx, &ctx, shift.employee_id, shift.day, shift.day).await?;
    if req.punches.is_empty() {
        shift.doc.deleted = true;
        shift.correct(&ctx, Vec::new(), reason);
        write_shift(&mut tx, &ctx, &shift).await?;
        tx.commit().await?;
        ctx.audit(&st.db, "attendance.shift_deleted", json!({ "shift_id": id, "employee_id": shift.employee_id }))
            .await;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let punches = typed_punches(req.punches, shift.day, "manager", false)?;
    ensure_no_overlap(&mut tx, &ctx, &shift, &punches).await?;
    shift.correct(&ctx, punches, reason);
    write_shift(&mut tx, &ctx, &shift).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.corrected", json!({ "shift_id": id, "employee_id": shift.employee_id })).await;
    Ok(Json(shift.to_json(now())).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecisionIn {
    request_at: Option<String>,
    comment: Option<String>,
}

fn comment_of(approve: bool, comment: Option<String>) -> AppResult<Option<String>> {
    let c = clean(comment);
    let mut e = Errors::default();
    if approve {
        e.opt_text("comment", &c, 500);
    } else {
        e.text("comment", c.as_deref().unwrap_or(""), 1, 500);
    }
    e.finish()?;
    Ok(c)
}

async fn decide_request(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    approve: bool,
    decision: DecisionIn,
) -> AppResult<Value> {
    manage(ctx, true)?;
    let comment = comment_of(approve, decision.comment)?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut shift = shift_for_update(&mut tx, ctx, id).await?;
    ensure_can_decide(st, ctx, shift.employee_id).await?;
    ensure_open_months(&mut tx, ctx, shift.employee_id, shift.day, shift.day).await?;
    let request = shift
        .doc
        .request
        .take()
        .ok_or_else(|| AppError::conflict("no_request", "This shift has no edit request waiting"))?;
    let reviewed = decision.request_at.ok_or_else(|| AppError::field("request_at", "required"))?;
    if reviewed != rfc3339(request.at) {
        return Err(AppError::conflict("changed", "The correction request changed. Reload the team"));
    }
    if approve {
        ensure_no_overlap(&mut tx, ctx, &shift, &request.punches).await?;
    }
    let what = if approve { "request_approved" } else { "request_rejected" };
    let before =
        if approve { std::mem::replace(&mut shift.doc.punches, request.punches) } else { shift.doc.punches.clone() };
    shift.doc.history.push(change(ctx, what, comment.or(Some(request.reason)), before));
    if shift.doc.punches.is_empty() {
        sqlx::query("DELETE FROM attendance_shifts WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .execute(&mut *tx)
            .await?;
    } else {
        write_shift(&mut tx, ctx, &shift).await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, &format!("attendance.{what}"), json!({ "shift_id": id, "employee_id": shift.employee_id })).await;
    team_json(st, ctx).await
}

async fn approve_request(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide_request(&st, &ctx, id, true, req).await?))
}

async fn reject_request(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide_request(&st, &ctx, id, false, req).await?))
}

/// Every leave request, and each employee's balances.
async fn get_leave(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    manage(&ctx, false)?;
    let today = now().date();
    let book = Book::load(&st, &ctx, None, today.replace_day(1).expect("day 1"))
        .await?
        .with_absences(&st, &ctx, None, None)
        .await?;
    let staff = employees(&st, &ctx).await?;
    let names: HashMap<Uuid, &str> = staff.iter().map(|e| (e.id, e.data.name.as_str())).collect();
    let requests: Vec<Value> = book
        .leaves
        .iter()
        .rev()
        .map(|l| {
            let mut o = l.to_json(&book.settings);
            o["name"] = json!(names.get(&l.employee_id));
            o
        })
        .collect();
    let balances: Vec<Value> = staff
        .iter()
        .filter(|e| employed(e, today))
        .map(|e| {
            let mut o = book.balances(e, today);
            o["employee_id"] = json!(e.id);
            o["name"] = json!(e.data.name);
            o
        })
        .collect();
    Ok(Json(
        json!({ "requests": requests, "balances": balances, "annual_leave_days": book.settings.policy.annual_leave_days }),
    ))
}

/// A manager records leave for an employee (a sick day phoned in): approved at once.
async fn post_leave(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<LeaveIn>) -> AppResult<Response> {
    let employee = req.employee_id.ok_or_else(|| AppError::field("employee_id", "required"))?;
    ensure_can_decide(&st, &ctx, employee).await?;
    let e = crate::payroll::load_employee(&st, &ctx, employee).await?;
    let l = insert_leave(&st, &ctx, &e, req, true).await?;
    let (s, _) = load_settings(&st, &ctx).await?;
    let mut out = l.to_json(&s);
    out["moved"] = json!(moved_days(&st, &ctx, &e, l.id).await?);
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

async fn decide_leave(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    approve: bool,
    comment: Option<String>,
) -> AppResult<Value> {
    manage(ctx, true)?;
    let comment = comment_of(approve, comment)?;
    let mut l = load_leave(st, ctx, None).await?.into_iter().find(|l| l.id == id).ok_or_else(AppError::not_found)?;
    ensure_can_decide(st, ctx, l.employee_id).await?;
    if l.status != "pending" {
        return Err(AppError::conflict("not_pending", "This leave request is not waiting for a decision"));
    }
    let status = if approve { "approved" } else { "rejected" };
    l.doc.decision = Some(Decision {
        status: status.into(),
        by: ctx.auth.user_id,
        by_name: ctx.auth.name.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
        comment,
    });
    let (from, to) = l.range();
    let mut tx = ctx.begin(&st.db).await?;
    ensure_open_months(&mut tx, ctx, l.employee_id, from, to).await?;
    let done = sqlx::query("UPDATE leave_requests SET status = $3, data = $4, updated_at = now() WHERE id = $1 AND company_id = $2 AND status = 'pending'")
        .bind(id)
        .bind(ctx.id)
        .bind(status)
        .bind(seal_doc(&ctx.dek, "leave_requests", id, &l.doc))
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("changed", "This leave request was changed meanwhile; reload it"));
    }
    tx.commit().await?;
    ctx.audit(&st.db, &format!("attendance.leave_{status}"), json!({ "leave_id": id, "employee_id": l.employee_id }))
        .await;
    let mut out = team_json(st, ctx).await?;
    if approve {
        crate::rules::emit(st, ctx.id, "leave", id, "approved", &[], &[]).await;
        let e = crate::payroll::load_employee(st, ctx, l.employee_id).await?;
        out["moved"] = json!(moved_days(st, ctx, &e, id).await?);
    }
    Ok(out)
}

/// The automation rule event of leave stored with this status (docs/CUSTOMIZATION.md).
fn status_event(status: &str) -> &'static str {
    if status == "approved" { "approved" } else { "requested" }
}

async fn approve_leave(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide_leave(&st, &ctx, id, true, req.comment).await?))
}

async fn reject_leave(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide_leave(&st, &ctx, id, false, req.comment).await?))
}

async fn delete_leave(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    manage(&ctx, true)?;
    cancel_leave(&st, &ctx, id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Timesheets and reports
// ---------------------------------------------------------------------------

/// Every employee's figures for a month, as approved or as they stand.
async fn month_rows(st: &AppState, ctx: &CompanyCtx, first: Date) -> AppResult<Vec<(Employee, Month)>> {
    let (from, to) = month_bounds(first);
    let book = Book::load(st, ctx, None, first).await?;
    Ok(employees(st, ctx)
        .await?
        .into_iter()
        .filter(|e| e.data.active_in(from, to).is_some())
        .map(|e| {
            let m = book.month(&e, first);
            (e, m)
        })
        .collect())
}

/// The day an employee's month ends: its last day, or the last working day of who leaves in it.
fn closes(e: &Employee, first: Date) -> Date {
    let (from, to) = month_bounds(first);
    e.data.active_in(from, to).map_or(to, |(_, last)| last)
}

async fn get_timesheets(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<MonthQuery>,
) -> AppResult<Json<Value>> {
    manage(&ctx, false)?;
    let first = month_of(q.month.as_deref())?;
    let rows: Vec<Value> = month_rows(&st, &ctx, first)
        .await?
        .iter()
        .map(|(e, m)| {
            json!({ "employee_id": e.id, "name": e.data.name, "department": e.data.department, "totals": m.totals,
                    "status": if m.approved.is_some() { "approved" } else { "open" },
                    "closed": closes(e, first) < now().date() })
        })
        .collect();
    Ok(Json(json!({ "month": month_key(first), "closed": month_bounds(first).1 < now().date(), "employees": rows })))
}

async fn get_timesheet(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<MonthQuery>,
) -> AppResult<Json<Value>> {
    manage(&ctx, false)?;
    let first = month_of(q.month.as_deref())?;
    let e = crate::payroll::load_employee(&st, &ctx, id).await?;
    let book = Book::load(&st, &ctx, Some(id), first).await?.with_absences(&st, &ctx, Some(id), None).await?;
    let (from, to) = month_bounds(first);
    let leave: Vec<Value> = book
        .leaves
        .iter()
        .filter(|l| l.range().0 <= to && from <= l.range().1)
        .map(|l| l.to_json(&book.settings))
        .collect();
    Ok(Json(json!({
        "employee": { "id": e.id, "name": e.data.name, "department": e.data.department },
        "month": month_key(first), "closed": closes(&e, first) < book.now.date(), "sheet": book.month(&e, first).to_json(),
        "shifts": book.shifts.iter().map(|x| x.to_json(book.now)).collect::<Vec<_>>(), "leave": leave,
        "deleted_shifts": book.deleted_shifts.iter().map(|x| x.to_json(book.now)).collect::<Vec<_>>(),
        "balances": book.balances(&e, to.min(book.now.date())),
    })))
}

/// Approved timesheets, newest first (the automation rule tester picks one).
async fn get_approved(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    manage(&ctx, false)?;
    let rows: Vec<(Uuid, Uuid, Date)> = sqlx::query_as(
        "SELECT id, employee_id, month FROM attendance_timesheets WHERE company_id = $1 \
         ORDER BY month DESC, created_at DESC LIMIT 200",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let names: HashMap<Uuid, String> = employees(&st, &ctx).await?.into_iter().map(|e| (e.id, e.data.name)).collect();
    let list: Vec<Value> = rows
        .iter()
        .map(|(id, e, m)| json!({ "id": id, "employee_id": e, "name": names.get(e), "month": month_key(*m) }))
        .collect();
    Ok(Json(json!({ "timesheets": list })))
}

#[derive(Deserialize)]
struct MonthIn {
    month: String,
}

/// A manager approves a month that has ended, or the last one of a leaver once their last working day has (their final
/// pay is due within 14 days of it: Decree-Law 33/2021 Art. 53), when no edit request, leave request or open shift is
/// left in it.
async fn approve_timesheet(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<MonthIn>,
) -> AppResult<Json<Value>> {
    let first = month_of(Some(&req.month))?;
    ensure_can_decide(&st, &ctx, id).await?;
    let (from, to) = month_bounds(first);
    let mut tx = ctx.begin(&st.db).await?;
    // The figures are read under the locks every change to them takes (the settings' company row, then the
    // employee's: `ensure_open_months`), so the month stored is the month as it is.
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR NO KEY UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    lock_employee(&mut tx, &ctx, id).await?;
    let e = crate::payroll::load_employee(&st, &ctx, id).await?;
    if closes(&e, first) >= now().date() {
        return Err(AppError::conflict("period_open", "A month can be approved once it has ended"));
    }
    if e.data.active_in(from, to).is_none() {
        return Err(AppError::conflict("not_employed", "This employee was not employed in this month"));
    }
    let book = Book::load(&st, &ctx, Some(id), first).await?;
    let m = book.month(&e, first);
    if m.approved.is_some() {
        return Err(AppError::conflict("already_approved", "This timesheet is already approved"));
    }
    let open_shift = book.shifts.iter().any(Shift::open);
    let pending_leave = book.leaves.iter().any(|l| l.status == "pending" && l.range().0 <= to && from <= l.range().1);
    if m.totals.pending > 0 || open_shift || pending_leave {
        return Err(AppError::conflict("unresolved", "Decide the open requests and correct missing clock-outs first"));
    }
    let data = Approved {
        totals: m.totals,
        days: m.days,
        overtime_exempt: m.exempt,
        approved_by: ctx.auth.name.clone(),
        approved_at: rfc3339(OffsetDateTime::now_utc()),
        recounted: Vec::new(),
    };
    let sheet = Uuid::now_v7();
    let inserted = sqlx::query(
        "INSERT INTO attendance_timesheets (id, company_id, employee_id, month, data) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (company_id, employee_id, month) DO NOTHING",
    )
    .bind(sheet)
    .bind(ctx.id)
    .bind(id)
    .bind(from)
    .bind(seal_doc(&ctx.dek, "attendance_timesheets", sheet, &data))
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(AppError::conflict("already_approved", "This timesheet is already approved"));
    }
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.timesheet_approved", json!({ "employee_id": id, "month": month_key(from) })).await;
    crate::rules::emit(&st, ctx.id, "timesheet", sheet, "approved", &[], &[]).await;
    get_timesheet(State(st), ctx, Path((Uuid::nil(), id)), Query(MonthQuery { month: Some(month_key(from)) })).await
}

async fn reopen_timesheet(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<MonthIn>,
) -> AppResult<Json<Value>> {
    let first = month_of(Some(&req.month))?;
    ensure_can_decide(&st, &ctx, id).await?;
    let sheet = load_sheets(&st, &ctx, Some(id), Some(first)).await?.pop().ok_or_else(AppError::not_found)?;
    let mut tx = ctx.begin(&st.db).await?;
    // A payroll run took its figures: give them back there first (Payroll → run → Attendance).
    if crate::payroll::uses_timesheet(&mut tx, &ctx, sheet.id).await? {
        return Err(AppError::conflict(
            "in_payroll",
            "A payroll run uses this timesheet; remove it from the run first",
        ));
    }
    sqlx::query("DELETE FROM attendance_timesheets WHERE id = $1 AND company_id = $2")
        .bind(sheet.id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "attendance.timesheet_reopened", json!({ "employee_id": id, "month": month_key(first) })).await;
    get_timesheet(State(st), ctx, Path((Uuid::nil(), id)), Query(MonthQuery { month: Some(month_key(first)) })).await
}

#[derive(Deserialize)]
struct ReportQuery {
    from: Option<String>,
    to: Option<String>,
    format: Option<String>,
}

fn hours(m: u32) -> String {
    format!("{:.2}", f64::from(m) / 60.0)
}

/// Hours per employee and month, and per department, with overtime cost for members who reach payroll.
async fn get_report(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ReportQuery>) -> AppResult<Response> {
    manage(&ctx, false)?;
    let to = month_of(q.to.as_deref())?;
    let from = match q.from.as_deref() {
        Some(_) => month_of(q.from.as_deref())?,
        None => to,
    };
    if from > to
        || (to.year() - from.year()) * 12 + i32::from(u8::from(to.month())) - i32::from(u8::from(from.month())) >= 12
    {
        return Err(AppError::field("from", "out_of_range"));
    }
    let format = q.format.unwrap_or_else(|| "json".into());
    if !["json", "csv", "xlsx"].contains(&format.as_str()) {
        return Err(AppError::field("format", "invalid"));
    }
    // Overtime cost reveals pay: only for members who reach payroll (`access.rs`, docs/ATTENDANCE.md).
    let costs = ctx.reaches(Area::Payroll, false);
    let rates = load_settings(&st, &ctx).await?.0.policy.rates;
    let mut rows = Vec::new();
    let mut first = from;
    while first <= to {
        for (e, m) in month_rows(&st, &ctx, first).await? {
            // shortcut: changes of pay saved without a first day count for every month; price past months from their payroll
            // runs if those matter.
            let pay = e.data.over(first, month_bounds(first).1);
            let cost = costs.then(|| calc::overtime_pay(&m.totals, &rates, pay.basic, pay.fixed(), m.exempt));
            rows.push((month_key(first), e, m, cost));
        }
        first = month_bounds(first).1.next_day().expect("a day");
    }
    let header = [
        "Month",
        "Employee",
        "Department",
        "Expected hours",
        "Worked hours",
        "Overtime hours",
        "Night overtime hours",
        "Rest-day hours",
        "Holiday hours",
        "Late minutes",
        "Absent days",
        "Paid leave days",
        "Half-pay days",
        "Unpaid leave days",
        "Status",
        "Overtime cost (AED)",
    ];
    let cells = |(month, e, m, cost): &(String, Employee, Month, Option<Decimal>)| -> Vec<String> {
        let t = &m.totals;
        vec![
            month.clone(),
            e.data.name.clone(),
            e.data.department.clone().unwrap_or_default(),
            hours(t.expected),
            hours(t.worked),
            hours(t.overtime),
            hours(t.night),
            hours(t.rest_day),
            hours(t.holiday),
            t.late.to_string(),
            t.absent_days.to_string(),
            t.paid_leave_days.to_string(),
            t.half_pay_days.to_string(),
            t.unpaid_leave_days.to_string(),
            if m.approved.is_some() { "approved" } else { "open" }.into(),
            cost.map(|c| c.to_string()).unwrap_or_default(),
        ]
    };
    let width = if costs { header.len() } else { header.len() - 1 };
    let table: Vec<Vec<String>> = rows.iter().map(|r| cells(r)[..width].to_vec()).collect();
    let mut departments: BTreeMap<String, (Totals, Decimal)> = BTreeMap::new();
    for (_, e, m, cost) in &rows {
        let d = departments.entry(e.data.department.clone().unwrap_or_default()).or_default();
        let t = &m.totals;
        (d.0.expected, d.0.worked, d.0.overtime, d.0.night, d.0.rest_day, d.0.holiday) = (
            d.0.expected + t.expected,
            d.0.worked + t.worked,
            d.0.overtime + t.overtime,
            d.0.night + t.night,
            d.0.rest_day + t.rest_day,
            d.0.holiday + t.holiday,
        );
        d.1 += cost.unwrap_or_default();
    }
    let file = format!("attendance-{}-{}", month_key(from), month_key(to));
    ctx.audit(&st.db, "attendance.report", json!({ "format": format })).await;
    match format.as_str() {
        "csv" => {
            let rows = table.iter().map(|r| r.iter().map(|c| Value::String(c.clone())).collect());
            Ok(crate::io::download(
                "text/csv; charset=utf-8",
                format!("{file}.csv"),
                crate::io::csv(&header[..width], rows),
            ))
        }
        "xlsx" => {
            let sheet = crate::io::Sheet {
                title: "Time and attendance".into(),
                note: format!("{} to {}", month_key(from), month_key(to)),
                header: header[..width].iter().map(|h| h.to_string()).collect(),
                numeric: (0..width).map(|i| (3..14).contains(&i) || i == 15).collect(),
                rows: table,
                strong: Vec::new(),
            };
            Ok(crate::io::download(crate::io::XLSX_TYPE, format!("{file}.xlsx"), crate::io::xlsx(&[sheet])))
        }
        _ => {
            let employees: Vec<Value> = rows
                .iter()
                .map(|(month, e, m, cost)| {
                    json!({ "month": month, "employee_id": e.id, "name": e.data.name, "department": e.data.department,
                            "totals": m.totals, "status": if m.approved.is_some() { "approved" } else { "open" }, "overtime_cost": cost })
                })
                .collect();
            let departments: Vec<Value> = departments
                .iter()
                .map(
                    |(d, (t, c))| json!({ "department": d, "totals": t, "overtime_cost": costs.then_some(round2(*c)) }),
                )
                .collect();
            Ok(Json(json!({ "from": month_key(from), "to": month_key(to), "costs": costs, "rows": employees, "departments": departments })).into_response())
        }
    }
}

// ---------------------------------------------------------------------------
// The notification bell
// ---------------------------------------------------------------------------

/// Bell notices: a forgotten or overdue clock-out for the member's own shift, and for managers what waits
/// for their decision (counted without opening anything).
pub(crate) async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let mut out = Vec::new();
    let now = now();
    if let Some(e) = me(st, ctx).await? {
        if let Some(open) = load_flagged(st, ctx, Some(e.id), false).await?.into_iter().next() {
            let (s, _) = load_settings(st, ctx).await?;
            let end = calc::plan(s.schedule_of(e.id), &s.exceptions, e.id, open.day).end;
            if open.forgotten(now) || end.is_some_and(|end| now > end + REMIND_AFTER) {
                out.push(json!({ "code": "clock_out_missing", "date": open.day.to_string(), "key": format!("clock:{}", open.id),
                                 "href": format!("/c/{}/time", ctx.id), "tone": "warn" }));
            }
        }
    }
    if ctx.role >= Role::Admin && ctx.reaches(Area::Attendance, false) {
        let shifts = load_flagged(st, ctx, None, true).await?.len() as i64;
        let n = shifts
            + sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM leave_requests WHERE company_id = $1 AND status = 'pending'",
            )
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
        if n > 0 {
            let today = now.date();
            out.push(json!({ "code": "attendance_pending", "date": today.to_string(), "n": n, "key": format!("attendance:{today}:{n}"),
                             "href": format!("/c/{}/time?tab=team", ctx.id), "tone": "info" }));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/attendance";
    Router::new()
        .route(&format!("{p}/me"), get(get_me))
        .route(&format!("{p}/me/punch"), post(post_punch))
        .route(&format!("{p}/me/requests"), post(post_request))
        .route(&format!("{p}/me/leave"), post(post_my_leave))
        .route(&format!("{p}/me/leave/{{id}}"), axum::routing::delete(delete_my_leave))
        .route(&format!("{p}/settings"), get(get_settings).put(put_settings))
        .route(&format!("{p}/people/{{id}}"), put(put_person))
        .route(&format!("{p}/holidays"), get(get_holidays))
        .route(&format!("{p}/team"), get(get_team))
        .route(&format!("{p}/shifts"), post(post_shift))
        .route(&format!("{p}/shifts/{{id}}"), put(put_shift))
        .route(&format!("{p}/shifts/{{id}}/approve"), post(approve_request))
        .route(&format!("{p}/shifts/{{id}}/reject"), post(reject_request))
        .route(&format!("{p}/leave"), get(get_leave).post(post_leave))
        .route(&format!("{p}/leave/{{id}}"), axum::routing::delete(delete_leave))
        .route(&format!("{p}/leave/{{id}}/approve"), post(approve_leave))
        .route(&format!("{p}/leave/{{id}}/reject"), post(reject_leave))
        .route(&format!("{p}/timesheets"), get(get_timesheets))
        .route(&format!("{p}/timesheets/approved"), get(get_approved))
        .route(&format!("{p}/timesheets/{{id}}"), get(get_timesheet))
        .route(&format!("{p}/timesheets/{{id}}/approve"), post(approve_timesheet))
        .route(&format!("{p}/timesheets/{{id}}/reopen"), post(reopen_timesheet))
        .route(&format!("{p}/report"), get(get_report))
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "get_attendance_today",
        description: "Who is clocked in, on a break, out or on leave today, and the edit and leave requests waiting for a decision. Admins only.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || json!({ "type": "object", "properties": {} }),
    },
    Tool {
        name: "get_timesheets",
        description: "Each employee's month: expected, worked, overtime, night, rest-day and holiday hours, lateness, absences, leave days and approval status. Admins only.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || json!({ "type": "object", "properties": { "month": { "type": "string", "description": "YYYY-MM, default this month" } } }),
    },
];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "attendance_settings.data",
        aad: "attendance_settings",
        select: "SELECT company_id AS id, data FROM attendance_settings WHERE company_id = $1",
        update: "UPDATE attendance_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "attendance_shifts.data",
        aad: "attendance_shifts",
        select: "SELECT id, data FROM attendance_shifts WHERE company_id = $1",
        update: "UPDATE attendance_shifts SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "leave_requests.data",
        aad: "leave_requests",
        select: "SELECT id, data FROM leave_requests WHERE company_id = $1",
        update: "UPDATE leave_requests SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "attendance_timesheets.data",
        aad: "attendance_timesheets",
        select: "SELECT id, data FROM attendance_timesheets WHERE company_id = $1",
        update: "UPDATE attendance_timesheets SET data = $2 WHERE id = $1",
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    let tool = TOOLS.iter().find(|t| t.name == name)?;
    if let Err(e) = ctx.require(tool.min_role).and_then(|_| manage(ctx, false)) {
        return Some(Err(e));
    }
    Some(run_tool(st, ctx, name, input).await)
}

async fn run_tool(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> AppResult<ToolOutput> {
    let none: Option<ChatAction> = None;
    match name {
        "get_attendance_today" => Ok((team_json(st, ctx).await?, none)),
        _ => {
            let first = month_of(input["month"].as_str().filter(|m| !m.is_empty()))?;
            let rows: Vec<Value> = month_rows(st, ctx, first)
                .await?
                .iter()
                .map(|(e, m)| {
                    json!({ "employee": e.data.name, "department": e.data.department, "totals": m.totals,
                                      "status": if m.approved.is_some() { "approved" } else { "open" } })
                })
                .collect();
            Ok((json!({ "month": month_key(first), "minutes": "all durations are minutes", "employees": rows }), none))
        }
    }
}

// ---------------------------------------------------------------------------
// UAE public holidays
// ---------------------------------------------------------------------------

/// The public holidays of the private sector (Cabinet Resolution No. 27 of 2024; paid, Decree-Law Art. 28(1)),
/// as suggestions an admin confirms: Islamic holidays follow the moon sighting, so their dates are the expected
/// ones of the Umm al-Qura calendar (`moon: true`, `hijri::to_gregorian`, years 2019–2076), every occurrence that
/// touches the year. Ramadan is suggested too, for its reduced hours (Executive Regulation Art. 15(2)).
pub fn holidays(year: i32) -> Vec<Value> {
    let fixed = |name: &str, from: &str, to: &str| json!({ "kind": "holiday", "name": name, "from": format!("{year}-{from}"), "to": format!("{year}-{to}"), "moon": false });
    let mut islamic = Vec::new();
    for h in hijri::years() {
        let g = |m: u8, d: u8| hijri::to_gregorian(h, m, d);
        let ramadan_end = g(10, 1).and_then(Date::previous_day);
        let new_year = hijri::to_gregorian(h + 1, 1, 1);
        for (kind, name, from, to) in [
            ("ramadan", "Ramadan", g(9, 1), ramadan_end),
            // 1–3 Shawwal, and 30 Ramadan when the month has 30 days (in a month of 29, that is 1 Shawwal), 9 Dhu al-Hijjah, 10–12 Dhu al-Hijjah, 1 Muharram, 12 Rabi al-Awwal (Art. 1).
            ("holiday", "Eid Al Fitr", g(9, 30), g(10, 3)),
            ("holiday", "Arafah Day", g(12, 9), g(12, 9)),
            ("holiday", "Eid Al Adha", g(12, 10), g(12, 12)),
            ("holiday", "Hijri New Year", new_year, new_year),
            ("holiday", "Prophet's Birthday", g(3, 12), g(3, 12)),
        ] {
            if let (Some(from), Some(to)) = (from, to) {
                if from.year() == year || to.year() == year {
                    islamic.push((from, json!({ "kind": kind, "name": name, "from": from.to_string(), "to": to.to_string(), "moon": true })));
                }
            }
        }
    }
    islamic.sort_by_key(|(from, _)| *from);
    let mut out = vec![fixed("New Year's Day", "01-01", "01-01")];
    out.extend(islamic.into_iter().map(|(_, h)| h));
    out.push(fixed("National Day", "12-02", "12-03"));
    out
}
