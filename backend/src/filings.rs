//! Tax filings: VAT 201 prefill and the Corporate Tax filing pack, with a review workflow
//! (checklist confirmed by accountants → approval snapshot → filed), exports and the period lock.
//!
//! There is no public EmaraTax filing API (see docs/TAX-FILING.md): filing is manual on EmaraTax with
//! our figures, or through an FTA-approved integrator behind the `http` bridge.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use base64::Engine;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use time::{Date, Duration, Month, OffsetDateTime, Weekday};
use uuid::Uuid;

use crate::ai::{self, Part};
use crate::calc::round2;
use crate::company::{CompanyCtx, CompanyProfile, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, StoredExpense};
use crate::invoices::{self, Stored};
use crate::validate::{self as v, Errors, Input, InputOr};
use crate::{AppState, asp, corporate_tax, excise, ledger, mail, qfzp, recovery, rfc3339, transfer_pricing};

// ---------------------------------------------------------------------------
// Calendar
// ---------------------------------------------------------------------------

pub(crate) fn month_index(d: Date) -> i32 {
    d.year() * 12 + d.month() as i32 - 1
}

pub(crate) fn first_of(index: i32) -> Date {
    let month = Month::try_from((index.rem_euclid(12) + 1) as u8).expect("1..=12");
    Date::from_calendar_date(index.div_euclid(12), month, 1).expect("valid date")
}

pub(crate) fn last_of(index: i32) -> Date {
    first_of(index + 1) - Duration::days(1)
}

/// The official holidays of the Federal Government a company's statutory deadlines skip: the server's list
/// (`public_holidays`, kept by the operator) with the company's own corrections (`company_holidays`). Company
/// attendance holidays are not in it: they are the company's working calendar, not the law's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Holidays(std::sync::Arc<std::collections::BTreeSet<Date>>);

impl Holidays {
    pub fn of(days: impl IntoIterator<Item = Date>) -> Self {
        Self(std::sync::Arc::new(days.into_iter().collect()))
    }

    /// "Any day of the week, except weekends and official holidays of the Federal Government" (Business Day: VAT
    /// Executive Regulation Art. 1; Ministerial Decision 243/2025 Art. 1). The UAE weekend is Saturday and Sunday.
    pub fn is_business_day(&self, d: Date) -> bool {
        !matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday) && !self.0.contains(&d)
    }
}

/// `d`, or the next Business Day when it is not one: a return or payment due on a weekend or an official holiday is
/// due on "the first business day thereafter" (FTA VAT Returns User Guide 2.1; Tax Procedures Law Art. 49).
pub fn business_day(h: &Holidays, mut d: Date) -> Date {
    while !h.is_business_day(d) {
        d = d.next_day().expect("valid date");
    }
    d
}

/// The last day of a period of `n` Business Days counted from the day after `d` (the 20 Business Days of a voluntary
/// disclosure from the day the error was found: Executive Regulation of the Tax Procedures Law Art. 10(1)).
pub fn business_days_after(h: &Holidays, mut d: Date, n: u32) -> Date {
    for _ in 0..n {
        d = business_day(h, d.next_day().expect("valid date"));
    }
    d
}

/// The holidays company `company`'s deadlines skip ([`Holidays`]).
pub async fn holidays(db: &PgPool, company: Uuid) -> AppResult<Holidays> {
    let days: Vec<Date> = sqlx::query_scalar(
        "SELECT day FROM public_holidays p WHERE NOT EXISTS \
           (SELECT 1 FROM company_holidays c WHERE c.company_id = $1 AND c.day = p.day AND NOT c.holiday) \
         UNION SELECT day FROM company_holidays WHERE company_id = $1 AND holiday",
    )
    .bind(company)
    .fetch_all(db)
    .await?;
    Ok(Holidays::of(days))
}

/// FTA Decision 5/2023 Art. 2. A change of financial year has a single approved
/// short or extended period. Its first day also records the old year-end boundary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CtTransition {
    #[serde(with = "corporate_tax::iso_date")]
    pub start: Date,
    #[serde(with = "corporate_tax::iso_date")]
    pub end: Date,
}

/// The FTA assigned other VAT periods from `start` on (Executive Regulation Art. 62(2)-(3)): of `months` months, the
/// first one ending on `end` when it is shorter or longer. The periods before `start` stay as they were.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct VatChange {
    #[serde(with = "corporate_tax::iso_date")]
    pub start: Date,
    pub months: i32,
    #[serde(default, with = "corporate_tax::iso_date_opt", skip_serializing_if = "Option::is_none")]
    pub end: Option<Date>,
}

#[derive(Clone, Debug)]
pub struct Settings {
    /// The first VAT periods; `vat_changes` has the later ones in date order (`vat_grid`).
    pub vat_months: i32,
    pub vat_anchor: Date,
    pub vat_first_end: Option<Date>,
    pub vat_changes: Vec<VatChange>,
    pub vat_final: Option<Date>,
    pub ct_year_end_month: i32,
    pub reminders: bool,
    /// First Corporate Tax period when it is not a regular 12-month year (6 to 18 months).
    pub ct_first: Option<(Date, Date)>,
    pub ct_uae_formation: bool,
    pub ct_transitions: Vec<CtTransition>,
    /// Retailers in the Tax Refunds for Tourists Scheme report the refunds in box 2 (Cabinet Decision 41/2018).
    pub tourist_refunds: bool,
    /// `rc_policy`.
    pub rc_declarations: String,
    /// What due dates skip.
    pub holidays: Holidays,
}

impl Settings {
    pub(crate) fn ct_started(&self, day: Date) -> bool {
        self.ct_first.is_none_or(|(first, _)| day >= first)
    }

    pub(crate) fn ct_irregular(&self, start: Date) -> bool {
        self.ct_first.is_some_and(|(first, _)| first == start) || self.ct_transitions.iter().any(|t| t.start == start)
    }

    /// The VAT calendar in force on `d`: its first day (without an end, any day of its stagger), the length of its periods
    /// in months and the end of an odd first period.
    pub(crate) fn vat_grid(&self, d: Date) -> (Date, i32, Option<Date>) {
        match self.vat_changes.iter().rfind(|c| c.start <= d) {
            Some(c) => (c.start, c.months, c.end),
            None => (self.vat_anchor, self.vat_months, self.vat_first_end),
        }
    }

    pub(crate) fn registered(&self, d: Date) -> bool {
        (self.vat_first_end.is_none() || d >= self.vat_anchor) && self.vat_final.is_none_or(|x| d <= x)
    }
}

/// Whether the company is registered for VAT on the day a purchase counts in the return (`ExpenseData::tax_point`): a
/// late bill of the final period keeps its input tax. The last day of registration ends it; without one, the profile
/// says whether the company is registered, from the first assigned VAT period on. Any other calendar only sets the
/// stagger (a company with Corporate Tax alone has one too).
pub(crate) async fn purchase_registration(st: &AppState, ctx: &CompanyCtx) -> AppResult<impl Fn(Date) -> bool + use<>> {
    let cal = settings(&st.db, ctx.id).await?;
    let current = cal.as_ref().is_some_and(|s| s.vat_final.is_some()) || ctx.profile(&st.db).await?.vat_registered;
    Ok(move |day| current && cal.as_ref().is_none_or(|s| s.registered(day)))
}

pub async fn settings(db: &PgPool, company: Uuid) -> AppResult<Option<Settings>> {
    let r = sqlx::query(
        "SELECT vat_period_months, vat_first_period_start, vat_first_period_end, vat_final_period_end, vat_changes, ct_year_end_month, reminders, ct_first_period_start, \
         ct_first_period_end, ct_uae_formation, ct_transitions, tourist_refund_scheme, rc_declarations FROM companies WHERE id = $1",
    )
    .bind(company)
    .fetch_one(db)
    .await?;
    let (m, a, c): (Option<i32>, Option<Date>, Option<i32>) =
        (r.get("vat_period_months"), r.get("vat_first_period_start"), r.get("ct_year_end_month"));
    Ok(match (m, a, c) {
        (Some(vat_months), Some(vat_anchor), Some(ct_year_end_month)) => {
            let first: (Option<Date>, Option<Date>) = (r.get("ct_first_period_start"), r.get("ct_first_period_end"));
            Some(Settings {
                vat_months,
                vat_anchor,
                vat_first_end: r.get("vat_first_period_end"),
                // Checked when saved; a backup file could bring anything, and a period of no months would not end.
                vat_changes: serde_json::from_value::<Vec<VatChange>>(r.try_get("vat_changes")?)
                    .ok()
                    .filter(|c| invalid_vat_change(c, None, None).is_none())
                    .unwrap_or_default(),
                vat_final: r.get("vat_final_period_end"),
                ct_year_end_month,
                reminders: r.get("reminders"),
                ct_first: first.0.zip(first.1),
                ct_uae_formation: r.get("ct_uae_formation"),
                ct_transitions: r.try_get::<sqlx::types::Json<Vec<CtTransition>>, _>("ct_transitions")?.0,
                tourist_refunds: r.get("tourist_refund_scheme"),
                rc_declarations: r.get("rc_declarations"),
                holidays: holidays(db, company).await?,
            })
        }
        _ => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Period {
    pub start: Date,
    pub end: Date,
    pub due: Date,
}

pub(crate) fn vat_due(h: &Holidays, end: Date) -> Date {
    business_day(h, end + Duration::days(28))
}

/// VAT period containing `d`. Returns are due 28 days after the period ends.
pub fn vat_period(s: &Settings, d: Date) -> Period {
    // ER Art. 62. A legacy anchor only fixes the stagger. An assigned end also fixes registration.
    let (anchor, months, first_end) = s.vat_grid(d);
    let a = first_end.map_or(month_index(anchor), |end| month_index(end) + 1);
    let k = (month_index(d) - a).div_euclid(months);
    let mut start = first_of(a + k * months);
    let mut end = last_of(a + (k + 1) * months - 1);
    if let Some(first) = first_end {
        if d < anchor {
            end = end.min(anchor.previous_day().unwrap_or(d));
        } else if d <= first {
            (start, end) = (anchor, first);
        } else if start <= first {
            start = first.next_day().unwrap_or(d);
        }
    }
    if let Some(next) = s.vat_changes.iter().find(|c| d < c.start) {
        end = end.min(next.start.previous_day().unwrap_or(d));
    }
    if let Some(last) = s.vat_final {
        if d <= last { end = end.min(last) } else { start = start.max(last.next_day().unwrap_or(d)) }
    }
    Period { start, end, due: vat_due(&s.holidays, end) }
}

/// The first of `changes` that is no VAT calendar, with its field and error: in date order, none before the registration
/// (`first`, with an assigned first period) or after its last day, each on the 1st of a month or with the end of its first
/// period, a month's last day.
pub(crate) fn invalid_vat_change(
    changes: &[VatChange],
    first: Option<Date>,
    last: Option<Date>,
) -> Option<(usize, &'static str, &'static str)> {
    let mut before = None;
    for (i, c) in changes.iter().enumerate() {
        if !(2018..2200).contains(&c.start.year())
            || first.is_some_and(|d| c.start < d)
            || before.is_some_and(|d| c.start <= d)
            || last.is_some_and(|d| c.start > d)
        {
            return Some((i, "start", "out_of_range"));
        }
        if ![1, 3, 12].contains(&c.months) {
            return Some((i, "months", "invalid"));
        }
        match c.end {
            None if c.start.day() != 1 => return Some((i, "end", "required")),
            // At most a year and the days before its first full month.
            Some(end) if end < c.start || month_index(end) > month_index(c.start) + 12 => {
                return Some((i, "end", "out_of_range"));
            }
            Some(end) if end.next_day().is_none_or(|n| n.day() != 1) => return Some((i, "end", "not_month_end")),
            _ => {}
        }
        before = Some(c.start);
    }
    None
}

/// The changes of the VAT calendar of a member (`own`) of a VAT group whose representative's calendar is `rep`, which
/// files one return for all: the representative's from the day it `joined` to the day it `left`. Its own ones before and
/// after stay, and a calendar that has the group's periods already gets none. `leaving`: the day it left is recorded
/// now, so the group's changes after it, which it took as a member, are not its own.
pub(crate) fn vat_changes_in_group(
    own: &Settings,
    rep: &Settings,
    joined: Date,
    left: Option<Date>,
    leaving: bool,
) -> Vec<VatChange> {
    let until = |s: &Settings, last: Date| Settings {
        vat_changes: s.vat_changes.iter().filter(|c| c.start <= last).cloned().collect(),
        vat_final: None,
        ..s.clone()
    };
    let grid = |s: &Settings| (s.vat_grid(joined).1, vat_period(s, joined).end);
    let (mine, group) = (until(own, joined), until(rep, joined));
    let mut out = mine.vat_changes.clone();
    if grid(&mine) != grid(&group) {
        out.retain(|c| c.start < joined);
        let (months, end) = grid(&group);
        let regular = joined.day() == 1 && end == last_of(month_index(joined) + months - 1);
        out.push(VatChange { start: joined, months, end: (!regular).then_some(end) });
    }
    let member = |d: Date| d > joined && left.is_none_or(|l| d <= l);
    out.extend(rep.vat_changes.iter().filter(|c| member(c.start)).cloned());
    let after = own.vat_changes.iter().filter(|c| left.is_some_and(|l| c.start > l));
    out.extend(after.filter(|c| !leaving || !rep.vat_changes.contains(c)).cloned());
    out
}

/// Replaces the VAT calendar changes of company `c`, whose row `tx` holds, and the periods of the returns it has not
/// approved yet with them. `Err` with the number of the change that would move a filed or approved return or closed
/// books; the caller names the field. A return begun for a period that is gone goes with it.
pub(crate) async fn move_vat_periods(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    c: &CompanyCtx,
    old: &Settings,
    changes: &[VatChange],
) -> AppResult<Result<(), usize>> {
    let both = [(&old.vat_changes[..], changes), (changes, &old.vat_changes[..])];
    let moved = both.into_iter().flat_map(|(a, b)| a.iter().filter(|x| !b.contains(x))).map(|x| x.start).min();
    let Some(day) = moved else { return Ok(Ok(())) };
    let new = Settings { vat_changes: changes.to_vec(), ..old.clone() };
    let rows: Vec<(Date, Date, String)> = sqlx::query_as(
        "SELECT period_start, period_end, status FROM filings WHERE company_id = $1 AND kind = 'vat' AND period_end >= $2",
    )
    .bind(c.id)
    .bind(day)
    .fetch_all(&mut *tx)
    .await?;
    let fixed = |status: &str| matches!(status, "approved" | "submitted" | "filed");
    if locked_until(&st.db, c.id).await?.is_some_and(|lock| day <= lock) || rows.iter().any(|r| fixed(&r.2)) {
        return Ok(Err(changes.iter().position(|x| x.start >= day).unwrap_or_default()));
    }
    for (start, end, _) in rows {
        let p = vat_period(&new, start);
        if p.start != start {
            sqlx::query("DELETE FROM filings WHERE company_id = $1 AND kind = 'vat' AND period_start = $2")
                .bind(c.id)
                .bind(start)
                .execute(&mut *tx)
                .await?;
        } else if p.end != end {
            sqlx::query(
                "UPDATE filings SET period_end = $3, due_date = $4 \
                 WHERE company_id = $1 AND kind = 'vat' AND period_start = $2",
            )
            .bind(c.id)
            .bind(start)
            .bind(p.end)
            .bind(p.due)
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query("UPDATE companies SET vat_changes = $2 WHERE id = $1")
        .bind(c.id)
        .bind(sqlx::types::Json(changes))
        .execute(&mut *tx)
        .await?;
    Ok(Ok(()))
}

/// Financial year containing `d` (or the company's first Tax Period, 6 to 18 months). Corporate Tax
/// returns and payment are due 9 months after the period ends (CT Law Art. 48).
pub fn ct_period(s: &Settings, d: Date) -> Period {
    let (start, end) = ct_bounds(s.ct_year_end_month, s.ct_first, &s.ct_transitions, d);
    ct_interval(s, start, end)
}

/// The first day of the first Corporate Tax period starting on or after `day`.
fn next_ct_start(s: &Settings, day: Date) -> Date {
    let p = ct_period(s, day);
    let next = if p.start == day { day } else { p.end.next_day().unwrap_or(p.end) };
    s.ct_first.map(|(first, _)| first).filter(|first| *first >= day).map_or(next, |first| first.min(next))
}

pub(crate) fn ct_interval(s: &Settings, start: Date, end: Date) -> Period {
    // FTA Decision 7/2024 Art. 2 covers both filing and payment.
    let deadline = if s.ct_uae_formation && s.ct_first == Some((start, end)) && postponable(start, end) {
        time::macros::date!(2024 - 12 - 31)
    } else {
        last_of(month_index(end) + 9)
    };
    Period { start, end, due: business_day(&s.holidays, deadline) }
}

fn postponable(start: Date, end: Date) -> bool {
    start >= time::macros::date!(2023 - 06 - 01) && end <= time::macros::date!(2024 - 02 - 29)
}

pub(crate) fn ct_bounds(
    year_end: i32,
    first: Option<(Date, Date)>,
    changes: &[CtTransition],
    day: Date,
) -> (Date, Date) {
    if let Some(dates) = first.filter(|(a, b)| *a <= day && day <= *b) {
        return dates;
    }
    let mut month = year_end;
    if let Some(t) = changes.iter().find(|t| day <= t.end) {
        if day >= t.start {
            return (t.start, t.end);
        }
        month = (t.start.month() as i32 - 2).rem_euclid(12) + 1;
    }
    let x = month_index(day);
    let end_index = x + (month - 1 - x).rem_euclid(12);
    let mut start = first_of(end_index - 11);
    if let Some((_, end)) = first.filter(|(_, b)| start <= *b && *b < day) {
        start = end.next_day().expect("earlier than day");
    }
    (start, last_of(end_index))
}

pub(crate) fn valid_ct_calendar(
    mut year_end: i32,
    first: Option<(Date, Date)>,
    changes: &[CtTransition],
    natural: bool,
) -> bool {
    if natural
        && (year_end != 12 || !changes.is_empty() || first.is_some_and(|(a, b)| !corporate_tax::natural_period(a, b)))
    {
        return false;
    }
    let mut next = None;
    for t in changes.iter().rev() {
        if !(1900..2200).contains(&t.start.year())
            || !(1900..2200).contains(&t.end.year())
            || t.start.day() != 1
            || t.end.month() as i32 != year_end
            || t.end != last_of(month_index(t.end))
            || next.is_some_and(|d| d <= t.end)
            || !corporate_tax::period_length(t.start, t.end, 6, 18)
        {
            return false;
        }
        next = Some(t.start);
        year_end = (t.start.month() as i32 - 2).rem_euclid(12) + 1;
    }
    first.is_none_or(|(a, b)| {
        b.month() as i32 == year_end
            && b == last_of(month_index(b))
            && next.is_none_or(|d| d > b)
            && corporate_tax::period_length(a, b, 6, 18)
    })
}

/// The year end month, the first Tax Period when it is not a regular year, and the changes of the financial year.
pub(crate) type CtCalendar = (i32, Option<(Date, Date)>, Vec<CtTransition>);

/// The calendar in a row with the `ct_*` columns of `companies` it is kept in.
pub(crate) fn ct_calendar(row: &sqlx::postgres::PgRow) -> AppResult<CtCalendar> {
    Ok((
        row.get::<Option<i32>, _>("ct_year_end_month").unwrap_or(12),
        row.get::<Option<Date>, _>("ct_first_period_start").zip(row.get("ct_first_period_end")),
        row.try_get::<sqlx::types::Json<Vec<CtTransition>>, _>("ct_transitions")?.0,
    ))
}

/// The last day the records of `day` are kept for Corporate Tax: 7 years after its Tax Period ends (Decree-Law 47/2022
/// Art. 56(1)).
pub(crate) fn ct_records_until((year_end, first, changes): &CtCalendar, day: Date) -> Date {
    last_of(month_index(ct_bounds(*year_end, *first, changes, day).1) + 7 * 12)
}

/// Read under the company lock, including for a draft opened before the calendar changed.
pub(crate) async fn calendar_in(tx: &mut sqlx::PgConnection, id: Uuid) -> AppResult<CtCalendar> {
    let row = sqlx::query("SELECT ct_year_end_month, ct_first_period_start, ct_first_period_end, ct_transitions FROM companies WHERE id=$1")
        .bind(id).fetch_one(tx).await?;
    ct_calendar(&row)
}

pub(crate) async fn election_period(tx: &mut sqlx::PgConnection, id: Uuid, from: Date) -> AppResult<Option<Date>> {
    let (month, first, changes) = calendar_in(tx, id).await?;
    if from < corporate_tax::sbr_window().0
        || first.is_some_and(|(start, _)| from < start)
        || ct_bounds(month, first, &changes, from).0 != from
    {
        return Err(AppError::field("realisation.from", "not_period_start"));
    }
    Ok(first.map(|(start, _)| start))
}

pub(crate) async fn check_natural_calendar(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    let (month, first, changes) = calendar_in(tx, ctx.id).await?;
    if !valid_ct_calendar(month, first, &changes, true) {
        return Err(AppError::field("entity", "natural_person_calendar"));
    }
    Ok(())
}

pub fn period_of(kind: &str, s: &Settings, d: Date) -> Period {
    if kind == "vat" { vat_period(s, d) } else { ct_period(s, d) }
}

/// A day of the last VAT or CT period that has ended by `today`: the day before today's period, or for a company whose
/// VAT registration ended before it, its last day (the final period, which may end mid-month: `vat_final`).
fn last_ended(kind: &str, s: &Settings, today: Date) -> Date {
    let before = period_of(kind, s, today).start - Duration::days(1);
    match s.vat_final.filter(|_| kind == "vat") {
        Some(last) => before.min(last),
        None => before,
    }
}

pub fn today() -> Date {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
}

// ---------------------------------------------------------------------------
// Period lock (filed VAT periods and closed books are read-only)
// ---------------------------------------------------------------------------

/// Date ranges closed to changes: each filed VAT period and, as one range, every date up to the
/// "close the books" date (docs/LEDGER.md "Closing the books"). Every module's lock check goes through here.
pub async fn filed_vat_periods(db: &PgPool, company: Uuid) -> AppResult<Vec<(Date, Date)>> {
    let mut out = filed_vat_returns(db, company).await?;
    out.extend(books_closed_until(db, company).await?.map(|d| (Date::MIN, d)));
    Ok(out)
}

/// Whether a filed VAT return reports `date`: closed books alone are none, and its VAT can still go into it.
pub(crate) async fn is_filed(db: &PgPool, company: Uuid, date: Option<Date>) -> AppResult<bool> {
    let Some(date) = date else { return Ok(false) };
    Ok(filed_vat_returns(db, company).await?.iter().any(|(s, e)| *s <= date && date <= *e))
}

/// Whether an approved or filed VAT return covers one of `days`.
pub(crate) async fn in_vat_return(db: &PgPool, company: Uuid, days: &[Date]) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM filings, unnest($2::date[]) AS day WHERE company_id = $1 AND kind = 'vat' \
         AND status IN ('approved', 'submitted', 'filed') AND day BETWEEN period_start AND period_end)",
    )
    .bind(company)
    .bind(days)
    .fetch_one(db)
    .await?)
}

async fn filed_vat_returns(db: impl sqlx::PgExecutor<'_>, company: Uuid) -> AppResult<Vec<(Date, Date)>> {
    let rows = sqlx::query(
        // A VAT group member's periods are filed by its representative (`vat_group_periods`); its own return of a period
        // it joined or left within (a day the FTA set) closes only the days it reported (`begin_for`).
        "SELECT COALESCE(reported_from, period_start) AS period_start, \
                COALESCE(reported_until, period_end) AS period_end \
         FROM filings WHERE company_id = $1 AND kind = 'vat' AND status = 'filed' \
         UNION ALL SELECT period_start, period_end FROM vat_group_periods WHERE company_id = $1",
    )
    .bind(company)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|r| (r.get("period_start"), r.get("period_end"))).collect())
}

/// What issuing a domestic reverse-charge supply without its conditions does (`invoices::rc_unmet`): `refuse` (the
/// default), or `warn`, issued and flagged in the VAT return (`domestic_reverse_charge_conditions`).
pub async fn rc_policy(db: &PgPool, company: Uuid) -> AppResult<String> {
    Ok(sqlx::query_scalar("SELECT rc_declarations FROM companies WHERE id = $1")
        .bind(company)
        .fetch_optional(db)
        .await?
        .unwrap_or_else(|| "refuse".into()))
}

/// The "close the books up to" date an owner or admin set, if any.
pub async fn books_closed_until(db: impl sqlx::PgExecutor<'_>, company: Uuid) -> AppResult<Option<Date>> {
    Ok(sqlx::query_scalar("SELECT books_closed_until FROM companies WHERE id = $1")
        .bind(company)
        .fetch_optional(db)
        .await?
        .flatten())
}

/// "Corrections by adjusting entries only" is on (docs/LEDGER.md "Corrections by adjusting entries").
pub async fn adjusting_only(db: &PgPool, company: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT adjusting_entries_only FROM companies WHERE id = $1")
        .bind(company)
        .fetch_optional(db)
        .await?
        .unwrap_or(false))
}

/// `409 adjusting_entries_only`: a posted `what` is corrected by reversing it, not by an edit or a deletion.
pub fn adjusting_entries_only(what: &str) -> AppError {
    AppError::conflict(
        "adjusting_entries_only",
        format!("Corrections by adjusting entries only is on: reverse this {what} and enter it again"),
    )
}

/// The first day from `d` on outside the closed `ranges` ([`filed_vat_periods`]): where money that moved on a
/// closed day but is only learnt of now (a provider's charge or refund) is booked.
pub fn first_open_day(ranges: &[(Date, Date)], mut d: Date) -> Date {
    while let Some((_, end)) = ranges.iter().find(|(s, e)| *s <= d && d <= *e) {
        let Some(next) = end.next_day() else { break };
        d = next;
    }
    d
}

pub async fn locked_until(db: &PgPool, company: Uuid) -> AppResult<Option<Date>> {
    Ok(filed_vat_periods(db, company).await?.into_iter().map(|(_, e)| e).max())
}

pub async fn is_locked(db: &PgPool, company: Uuid, date: Option<Date>) -> AppResult<bool> {
    let Some(date) = date else { return Ok(false) };
    Ok(filed_vat_periods(db, company).await?.iter().any(|(s, e)| *s <= date && date <= *e))
}

pub async fn ensure_unlocked(db: &PgPool, company: Uuid, date: Date) -> AppResult<()> {
    ensure_unlocked_all(db, company, [date]).await
}

/// `409 period_locked` when any of `dates` is in a filed VAT period or in closed books.
pub async fn ensure_unlocked_all(db: &PgPool, company: Uuid, dates: impl IntoIterator<Item = Date>) -> AppResult<()> {
    let locked = filed_vat_periods(db, company).await?;
    if dates.into_iter().any(|d| locked.iter().any(|(s, e)| *s <= d && d <= *e)) {
        return Err(AppError::conflict(
            "period_locked",
            "This date is in a closed period: its VAT return is filed or the books are closed",
        ));
    }
    Ok(())
}

/// `ensure_unlocked_all` read in the caller's transaction.
pub(crate) async fn ensure_unlocked_in(
    db: &mut sqlx::PgConnection,
    company: Uuid,
    dates: impl IntoIterator<Item = Date>,
) -> AppResult<()> {
    let dates: Vec<Date> = dates.into_iter().collect();
    if dates.is_empty() {
        return Ok(());
    }
    ensure_books_open(&mut *db, company, dates.iter().copied()).await?;
    let filed = filed_vat_returns(&mut *db, company).await?;
    if dates.iter().any(|d| filed.iter().any(|(s, e)| s <= d && d <= e)) {
        return Err(AppError::conflict("period_locked", "The VAT return of this date is filed"));
    }
    Ok(())
}

/// The closed days money cannot be booked on, for `first_open_day`: closed books; with `relief`, of an invoice with a bad
/// debt written off, those of filed VAT returns too (a receipt recovers it, and its VAT falls due that day).
pub(crate) async fn closed_to_money(db: &PgPool, company: Uuid, relief: bool) -> AppResult<Vec<(Date, Date)>> {
    if relief {
        return filed_vat_periods(db, company).await;
    }
    Ok(books_closed_until(db, company).await?.map(|d| (Date::MIN, d)).into_iter().collect())
}

/// `409 period_locked` when any of `dates` is in closed books: for entries no VAT return reads (money received, paid or
/// moved, a bank line booked without VAT, salaries, a journal beside the VAT accounts). A filed VAT return keeps its
/// documents and its tax (`ensure_unlocked_all`); the bank's lines of its quarter are often reconciled after it.
pub(crate) async fn ensure_books_open(
    db: impl sqlx::PgExecutor<'_>,
    company: Uuid,
    dates: impl IntoIterator<Item = Date>,
) -> AppResult<()> {
    let closed = books_closed_until(db, company).await?;
    if closed.is_some_and(|until| dates.into_iter().any(|d| d <= until)) {
        return Err(AppError::conflict("period_locked", "The books are closed up to this day or a later one"));
    }
    Ok(())
}

/// `409 period_locked` when the VAT return of `date` is filed; closed books do not matter (`InvoiceDoc::retaxed_on`: its
/// tax is reported on a day nothing posts on).
pub(crate) async fn ensure_vat_unfiled(db: &PgPool, company: Uuid, date: Date) -> AppResult<()> {
    let filed = filed_vat_periods(db, company).await?;
    if filed.iter().any(|(s, e)| *s != Date::MIN && *s <= date && date <= *e) {
        return Err(AppError::conflict("period_locked", "The VAT return of this date is filed"));
    }
    Ok(())
}

/// `409 ct_return_approved` when an approved or filed Corporate Tax return, the company's or its Tax Group's, counted the
/// books of one of `days` (from, to). Such a return locks no period (docs/CORPORATE-TAX.md "Filing"): this is for taking
/// back an entry it was approved with.
pub(crate) async fn ensure_ct_open(st: &AppState, ctx: &CompanyCtx, days: &[(Date, Date)]) -> AppResult<()> {
    let mut counted: Vec<(Date, Date)> = sqlx::query_as(
        "SELECT period_start, period_end FROM filings WHERE company_id = $1 AND kind = 'ct' \
         AND status IN ('approved', 'submitted', 'filed')",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    for g in crate::tax_group::memberships(st, ctx).await? {
        counted.extend(g.filed_intervals());
    }
    if counted.iter().any(|(s, e)| days.iter().any(|(from, to)| s <= to && from <= e)) {
        return Err(AppError::conflict(
            "ct_return_approved",
            "The Corporate Tax return of this period is approved or filed with it: reopen that return first",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Figures
// ---------------------------------------------------------------------------

const EMIRATE_BOXES: [(&str, &str); 7] =
    [("1a", "AUH"), ("1b", "DXB"), ("1c", "SHJ"), ("1d", "AJM"), ("1e", "UAQ"), ("1f", "RAK"), ("1g", "FUJ")];
pub(crate) fn emirate_row(id: &str) -> bool {
    EMIRATE_BOXES.iter().any(|(b, _)| *b == id)
}

/// FTA Decision 8/2024 Art. 2 applies to the change in each box of
/// one return, including multiple corrections of the same emirate.
pub(crate) fn disclosure_for_boxes<'a>(
    rows: impl Iterator<Item = (&'a str, Decimal, Decimal)>,
    difference: Decimal,
) -> bool {
    let mut boxes = BTreeMap::<&str, Decimal>::new();
    let mut vat = Decimal::ZERO;
    for (id, amount, tax) in rows {
        if emirate_row(id) {
            vat += tax;
        } else if !matches!(id, "4" | "5") {
            continue;
        }
        *boxes.entry(id).or_default() += amount;
    }
    let mut up = false;
    let mut down = false;
    for (id, amount) in boxes {
        if emirate_row(id) {
            up |= amount > Decimal::ZERO;
            down |= amount < Decimal::ZERO;
        } else if difference.is_zero() && !amount.is_zero() {
            return true;
        }
    }
    up && down && vat.is_zero()
}

/// The VAT 201 box of standard-rated supplies made in `emirate` (1b when unknown).
pub(crate) fn emirate_box(emirate: Option<&str>) -> &'static str {
    EMIRATE_BOXES.iter().find(|(_, e)| Some(*e) == emirate).map_or("1b", |(b, _)| *b)
}
/// Adjustment columns a VAT return takes; `7` is box 7's VAT as returns stored it before `box7` (`ImportAdjustment`).
/// Input tax has one adjustment column, box 9's: EmaraTax's VAT 201 (the online form and its offline template) has none
/// in box 10, and the FTA VAT Returns User Guide describes one for the inputs section (`fold_box10`).
const VAT_ADJUSTABLE: [&str; 9] = ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "7", "9"];
/// Boxes a correction of an earlier return can go in: output figures (`OA`) and input figures (9, 10: `IA`). Box 6 only
/// from a voluntary disclosure: EmaraTax prefills it from customs, so a return's own import corrections go in box 7
/// (`update`).
const CORRECTION_BOXES: [&str; 13] = ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "3", "4", "5", "6", "9", "10"];
/// Above this net difference in payable tax for one earlier period a return cannot correct it: a voluntary disclosure
/// is needed (Executive Regulation of the Tax Procedures Law, Cabinet Decision 74/2023 as amended by 17/2026, Art. 10).
const CORRECTION_LIMIT: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);

/// An error of an earlier VAT return corrected in this one: its net amount and VAT go in the Amount and VAT columns of
/// its box (FTA "VAT User Guide | Returns" (2021), boxes 1 and 9; the RD's tax codes `OA` and `IA`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Correction {
    /// First day of the return being corrected.
    pub period: String,
    #[serde(rename = "box")]
    pub box_id: String,
    /// The e-commerce part of a standard-rated supplies box (VATP033).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub online: bool,
    /// Net amount of the correction in AED, signed.
    pub amount: Decimal,
    /// Its VAT in AED, signed.
    pub vat: Decimal,
    pub note: String,
    /// The day the error was found: the return it belongs in follows from it (`correction_later_than_required`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found_on: Option<String>,
}

/// Excise return boxes a correction of an earlier month can go in (B096): the tax due on imports, production and
/// releases (1-4), stockpiling (5) and the deductible tax (7); the totals 6 and 8 follow.
const EXCISE_CORRECTION_BOXES: [&str; 6] = ["1", "2", "3", "4", "5", "7"];

/// An error of an earlier Tax Period with a tax impact of AED 10,000 or less, corrected in this Corporate Tax return
/// (return fields 9.5.1-9.5.4, FTA guide CTGTXR1 §9.5; Executive Regulation of the Tax Procedures Law Art. 10(1)(b)):
/// `increase` is the underlying correction, before retesting relief. Above AED 10,000 of tax a voluntary disclosure corrects it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CtError {
    /// First day of the earlier Tax Period.
    pub period: String,
    pub increase: Decimal,
    /// Change to gross revenue, independent of the change to taxable income (MD 73 Art. 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revenue: Option<Decimal>,
    pub description: String,
}

/// A box EmaraTax fills in itself, as the portal shows it: box 2 from the Tax Refunds for Tourists Scheme's operator,
/// box 6 from customs (FTA VAT Returns User Guide, boxes 2 and 6).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Prefilled {
    pub amount: Decimal,
    pub vat: Decimal,
}

/// Box 7, adjustments to goods imported: what completes or corrects box 6 as customs prefilled it ("adjust the net
/// amount field and/or the VAT amount field": FTA VAT Returns User Guide, box 7), with the customs declaration.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ImportAdjustment {
    pub amount: Decimal,
    pub vat: Decimal,
    pub reference: Option<String>,
    pub note: String,
}

/// What the app a company came from (or its records before it) holds of the return whose period its cut-over falls in: a
/// period has one return, and the documents brought over are in none here (`in_returns`; docs/MIGRATION.md).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PreviousApp {
    /// The first day of the return's period and the cut-over.
    pub from: String,
    pub to: String,
    /// Amount and VAT by box (`CORRECTION_BOXES`; `1b_online`: box 1b's e-commerce supplies, on top of `1b`), as its VAT
    /// report has them for those days. Empty: confirmed that there were none.
    pub boxes: BTreeMap<String, Prefilled>,
}

/// The day a company's books were brought over, when it falls in a return's period or the dates of a file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CutOver {
    company: Uuid,
    /// The first day of the period.
    from: Date,
    pub on: Date,
    /// Days of the period follow it: the return is this app's, with the figures of the days before (`PreviousApp`).
    within: bool,
}

/// The cut-over of `ctx` in `p`: its move's or its opening items' (one a company: `opening::cutover_conflict`); without
/// one, the day of an opening journal typed by hand (`ledger::opening_journal`), with no document of the company's own
/// dated on or before it.
async fn cut_over(st: &AppState, ctx: &CompanyCtx, p: &Period) -> AppResult<Option<CutOver>> {
    let marked: Option<Date> = sqlx::query_scalar(
        "SELECT min(day) FROM ( \
           SELECT to_date(source_id, 'YYYY-MM-DD') AS day FROM migration_records WHERE company_id = $1 AND kind = 'opening' \
           UNION ALL SELECT imported_cutover FROM invoices WHERE company_id = $1 AND deleted_at IS NULL \
           UNION ALL SELECT imported_cutover FROM expenses WHERE company_id = $1 AND deleted_at IS NULL) days",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    let inside = |d: &Date| p.start <= *d && *d <= p.end;
    let on = match marked {
        Some(day) => Some(day).filter(inside),
        None => match ledger::opening_journal(st, ctx).await?.filter(inside) {
            Some(day) => {
                let bought: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND date <= $2)",
                )
                .bind(ctx.id)
                .bind(day)
                .fetch_one(&st.db)
                .await?;
                let sold = !bought
                    && invoices::load_all(st, ctx)
                        .await?
                        .iter()
                        .any(|s| s.issued() && v::parse_date(&s.doc.input.issue_date).is_some_and(|d| d <= day));
                (!bought && !sold).then_some(day)
            }
            None => None,
        },
    };
    Ok(on.map(|on| CutOver { company: ctx.id, from: p.start, on, within: on < p.end }))
}

/// `entered` without what was entered for other days: another cut-over needs its own figures, none has no days before it.
fn still_previous(entered: BTreeMap<Uuid, PreviousApp>, cutovers: &[CutOver]) -> BTreeMap<Uuid, PreviousApp> {
    let days = |c: &CutOver, x: &PreviousApp| x.from == c.from.to_string() && x.to == c.on.to_string();
    let holds = |id: &Uuid, x: &PreviousApp| cutovers.iter().any(|c| c.within && c.company == *id && days(c, x));
    entered.into_iter().filter(|(id, x)| holds(id, x)).collect()
}

/// Whether the return of `day` that reports a document brought over at `cutover` is one of this app: the period holds the
/// cut-over, and the return, once filed, has the previous app's figures. Else that app filed it. `member`: the company in
/// its VAT group on `day`, whose representative files the return and enters the figures (sealed with its own key).
pub(crate) async fn reported_here(
    st: &AppState,
    ctx: &CompanyCtx,
    member: Option<(&crate::vat_group::Group, &crate::vat_group::Member)>,
    day: Date,
    cutover: Date,
) -> AppResult<bool> {
    let filer = member.map_or(ctx.id, |(g, _)| g.representative);
    let filed: Option<(Date, Date)> = sqlx::query_as(
        "SELECT period_start, period_end FROM filings WHERE company_id = $1 AND kind = 'vat' AND status = 'filed' \
         AND $2 BETWEEN period_start AND period_end",
    )
    .bind(filer)
    .bind(day)
    .fetch_optional(&st.db)
    .await?;
    let period = match filed {
        Some((start, end)) => Period { start, end, due: end },
        None => match settings(&st.db, filer).await? {
            Some(s) => vat_period(&s, day),
            None => return Ok(false),
        },
    };
    let days = member.and_then(|(_, m)| m.part(&period)).unwrap_or(period);
    if days.end <= cutover {
        return Ok(false);
    }
    if filed.is_none() || filer != ctx.id {
        return Ok(true);
    }
    let stored = stored_returns(&st.db, ctx, "vat", (period.start, period.end), false).await?;
    Ok(stored
        .iter()
        .any(|(_, d)| d.previous_app.get(&ctx.id).is_some_and(|x| x.to == cutover.to_string() && !x.boxes.is_empty())))
}

/// The figures of `figures["previous_app"]` as rows of the return's tables and files, named as what they are.
pub(crate) fn previous_rows(figures: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for x in figures["previous_app"].as_array().into_iter().flatten() {
        let days = format!(
            "from the previous app, {} to {}",
            x["from"].as_str().unwrap_or_default(),
            x["to"].as_str().unwrap_or_default()
        );
        for b in x["boxes"].as_array().into_iter().flatten() {
            let id = b["box"].as_str().unwrap_or_default();
            let (of, online) = id.strip_suffix("_online").map_or((id, ""), |b| (b, " (e-commerce)"));
            let label = format!("Included in box {of}{online}, {days}: {}", vat_label(of));
            out.push(
                json!({ "box": format!("previous_{id}"), "label": label, "amount": b["amount"], "vat": b["vat"] }),
            );
        }
        if x["boxes"].as_array().is_some_and(Vec::is_empty) {
            let label = format!("Confirmed: no figures {days}");
            out.push(json!({ "box": "previous_none", "label": label }));
        }
    }
    out
}

/// What the previous app's figures of a return (`previous_app`) add to `column` of the boxes `of` takes.
pub(crate) fn previous_sum(figures: &Value, column: &str, of: impl Fn(&str) -> bool) -> Decimal {
    let rows = figures["previous_app"].as_array().into_iter().flatten();
    rows.flat_map(|x| x["boxes"].as_array().into_iter().flatten())
        .filter(|b| b["box"].as_str().is_some_and(|b| of(b.trim_end_matches("_online"))))
        .filter_map(|b| b[column].as_str()?.parse::<Decimal>().ok())
        .sum()
}

impl Correction {
    /// The RD's tax code: `IA` for input tax (boxes 9 and 10), `OA` for output figures.
    pub fn code(&self) -> &'static str {
        if self.input() { "IA" } else { "OA" }
    }
    fn input(&self) -> bool {
        self.box_id == "9" || self.box_id == "10"
    }
    /// What it changes the payable tax by.
    fn payable(&self) -> Decimal {
        if self.input() { -self.vat } else { self.vat }
    }
}
pub const VAT_CHECKLIST: [&str; 5] =
    ["sales_complete", "purchases_complete", "imports_reverse_charge", "adjustments_reviewed", "figures_reconciled"];
pub const CT_CHECKLIST: [&str; 5] =
    ["revenue_complete", "expenses_complete", "adjustments_reviewed", "sbr_decision", "financials_ready"];

/// EmaraTax VAT 201 box labels (used in exports).
pub(crate) const VAT_LABELS: [(&str, &str); 20] = [
    ("1a", "Standard rated supplies in Abu Dhabi"),
    ("1b", "Standard rated supplies in Dubai"),
    ("1c", "Standard rated supplies in Sharjah"),
    ("1d", "Standard rated supplies in Ajman"),
    ("1e", "Standard rated supplies in Umm Al Quwain"),
    ("1f", "Standard rated supplies in Ras Al Khaimah"),
    ("1g", "Standard rated supplies in Fujairah"),
    ("2", "Tax refunds provided to tourists under the tax refunds for tourists scheme"),
    ("3", "Supplies subject to the reverse charge provisions"),
    ("4", "Zero rated supplies"),
    ("5", "Exempt supplies"),
    ("6", "Goods imported into the UAE"),
    ("7", "Adjustments to goods imported into the UAE"),
    ("8", "Totals"),
    ("9", "Standard rated expenses"),
    ("10", "Supplies subject to the reverse charge provisions"),
    ("11", "Totals"),
    ("12", "Total value of due tax for the period"),
    ("13", "Total value of recoverable tax for the period"),
    ("14", "Payable tax for the period"),
];

fn zero() -> Decimal {
    round2(Decimal::ZERO)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct VatBox {
    pub box_id: String,
    pub amount: Option<Decimal>,
    pub vat: Option<Decimal>,
    pub adjustment: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Check {
    pub code: String,
    pub severity: String,
    pub count: usize,
    pub refs: Vec<String>,
    /// What the check lists beyond its references, read live (a loan's true-up: its shares).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

fn check(out: &mut Vec<Check>, code: &str, severity: &str, refs: Vec<String>) {
    if !refs.is_empty() {
        out.push(Check { code: code.into(), severity: severity.into(), count: refs.len(), refs, detail: None });
    }
}

/// Art. 62(1) puts an increase in the period of discovery. Other sales use supply or issue.
pub(crate) fn tax_date(s: &Stored) -> Option<Date> {
    let i = &s.doc.input;
    v::parse_date(s.doc.debit_tax_date.as_deref().or(i.supply_date.as_deref()).unwrap_or(&i.issue_date))
}

/// CT Law Arts. 34 and 40. VAT group registration does not consolidate
/// Corporate Tax returns. A CT group makes its own eliminations in group_tp.
fn ct_document(s: &Stored) -> bool {
    s.imported.is_none() && !s.doc.input.agent()
}

/// Whether a document belongs in this company's VAT returns (the return and the VAT summary select alike): not
/// one brought over at a cut-over, reported in the previous app's returns (docs/MIGRATION.md), nor one billed as
/// a disclosed agent, the principal's supply in the principal's return (Decree-Law Art. 9(1)).
pub(crate) fn in_returns(s: &Stored) -> bool {
    ct_document(s) && !s.doc.intra_group
}

fn sign(s: &Stored) -> Decimal {
    if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE }
}

/// A bad debt written off or recovered in a return's period, with what the return and the FAF show of its invoice.
#[derive(Clone)]
pub(crate) struct BadDebtRow {
    pub emirate: Option<String>,
    pub invoice: Uuid,
    pub number: String,
    pub customer: String,
    pub trn: Option<String>,
    pub event: invoices::BadDebt,
}

pub(crate) fn delivery(s: &Stored) -> Option<&str> {
    let delivery = s.doc.input.delivery.as_ref()?;
    let code = match &delivery.address {
        Some(a) => a.emirate.as_deref().filter(|_| a.country == "AE"),
        None => delivery.emirate.as_deref(),
    };
    code.filter(|e| EMIRATE_BOXES.iter().any(|(_, code)| code == e))
}

/// Art. 72 and VATP033. A qualifying online sale goes to its destination. A missing destination
/// keeps the establishment fallback and is flagged separately in the return.
pub(crate) fn reporting_emirate<'a>(s: &'a Stored, establishment: Option<&'a str>, split: bool) -> &'a str {
    let digital = split && s.doc.input.flag(crate::pint_ae::FLAG_ECOMMERCE);
    digital.then(|| delivery(s)).flatten().or(s.doc.input.emirate.as_deref()).or(establishment).unwrap_or("DXB")
}

/// Whether the VAT period containing a sale uses destination reporting (VATP033).
pub(crate) async fn ecommerce_dates(st: &AppState, ctx: &CompanyCtx) -> AppResult<impl Fn(Date) -> bool + use<>> {
    let cal = settings(&st.db, ctx.id).await?;
    let rules = recovery::load(st, ctx).await?.ecommerce;
    Ok(move |date| {
        cal.as_ref().is_some_and(|cal| {
            let start = vat_period(cal, date).start;
            rules.iter().any(|e| e.applies(cal, start))
        })
    })
}

struct Inputs {
    ref_companies: BTreeMap<Uuid, Uuid>,
    ecommerce: Vec<recovery::Ecommerce>,
    invoices: Vec<Stored>,
    drafts: Vec<Stored>,
    /// Sales billed before the registration still to be answered, with the draft that charges each again
    /// (`invoices::charge::unanswered`).
    unanswered: std::collections::HashMap<Uuid, Option<Uuid>>,
    expenses: Vec<StoredExpense>,
    /// A transfer pricing schedule's: those the books recognise before the period they are billed in (`tp_inputs`).
    across: Vec<Uuid>,
    /// Self-assessments due in the period, including those recovered later (Arts. 25, 48, 55).
    liabilities: Vec<StoredExpense>,
    /// Expenses dated in the period that still wait for approval (not counted).
    pending: Vec<Uuid>,
    /// VAT returns: purchases dated after today, whatever the period: a mistyped year leaves them out of every return.
    ahead: Vec<Uuid>,
    /// VAT returns: invoices issued in the period but dated after it.
    issued_ahead: Vec<Uuid>,
    /// Issued invoices of other periods (the wash-up of a tax year reads them).
    others: Vec<Stored>,
    /// One apportionment per VAT period, also for a report spanning several returns.
    recovery: Vec<recovery::Figures>,
    residual: recovery::Residual,
    /// Income booked straight from bank lines dated in the period (`vat_inputs`).
    income: Vec<crate::bank::Income>,
    /// Corrections of earlier returns reported in this one.
    corrections: Vec<Correction>,
    /// The returns among them another taxable person filed (`foreign_corrections`).
    foreign: Vec<String>,
    /// By the first day of each return they correct, what other filed returns raised its tax by already
    /// (`disclosures::corrected_in_returns`).
    corrected_before: BTreeMap<String, Decimal>,
    /// The first days of the returns a submitted disclosure restated.
    disclosed: std::collections::BTreeSet<String>,
    /// Purchases of the period claiming input tax more than one period after the one they could first be claimed in
    /// (`vat_inputs`).
    late: Vec<Uuid>,
    /// Input tax deferred until verified past the last return that could recover it, not marked handled.
    expired: Vec<Uuid>,
    /// Purchases whose input tax the supplier charged and FTA Decision 13/2026 wants verified, not verified yet, with
    /// that input tax (`verification::at_risk`).
    unverified: Vec<(Uuid, Decimal)>,
    /// Boxes 2 and 6 as EmaraTax prefills them, and box 7 (VAT returns).
    prefilled: BTreeMap<String, Prefilled>,
    box7: Option<ImportAdjustment>,
    /// The days the books were brought over within the period (a VAT group's return: its members' too), and the figures
    /// entered from the apps before it, by company.
    cutovers: Vec<CutOver>,
    previous_app: BTreeMap<Uuid, PreviousApp>,
    /// `FilingData::out_of_scope_sales`.
    out_of_scope_sales: std::collections::BTreeSet<Uuid>,
    /// Manual journals dated in the period that credit an income account (`income_outside_documents`).
    income_journals: Vec<Uuid>,
    /// The return's period and the VAT calendar, for the return a correction belongs in.
    period: Period,
    calendar: Option<Settings>,
    /// VAT returns: the self-billed documents issued in the period (purchases, but e-invoices we issue) and the day
    /// e-invoicing applies to the company (`einvoicing_golive`).
    self_billed: Vec<Stored>,
    mandatory: std::collections::HashSet<Uuid>,
    zero_missing: Vec<String>,
    missing: (Vec<String>, Vec<String>),
    /// VAT returns: every purchase in the books up to the period's end (not brought over at a cut-over), for the
    /// changes of input tax dated in the period and the cash limits over 12 months (`vat_inputs`).
    history: Vec<StoredExpense>,
    /// VAT returns: what says a purchase came as an e-invoice (`einvoice_sources`).
    einvoicing: Option<Box<EinvoiceSources>>,
    /// Older purchases `history` could not read.
    unreadable: Vec<Uuid>,
    /// Bad debts written off, and recovered, in the period (whatever the invoice's own period), with the emirate of
    /// the supply: the relief and the VAT due again (`InvoiceDoc::bad_debts`).
    bad_debts: Vec<BadDebtRow>,
    /// Issued invoices with standard-rated VAT still unpaid more than six months after their supply by the period's
    /// end: their VAT can be relieved once written off and the customer told (`bad_debt_candidates`).
    bad_debt_candidates: Vec<Uuid>,
    /// Issued invoices whose taxed retention is still held at the period's end (`retention::untaxed`).
    retention_held: Vec<Uuid>,
    rc_unmet: Vec<String>,
    /// Items that went missing from a designated zone in the period, or were used up there (`inventory::zone_shortages`).
    zone_shortages: Vec<Uuid>,
    /// The return that ends the VAT registration: by company, the stock and the fixed assets at cost it still owns on that
    /// day (`owned_at_end`).
    owned: Vec<(Uuid, Decimal, Decimal)>,
    /// A VAT group's return: the partial exemption adjustments (wash-up, actual use, capital assets scheme) its
    /// members' books post: the group's, shared over them, and a member's own wash-up the group does not report (the
    /// tax year that ended the day before it joined) (`group_inputs`; `entered`).
    members_adjustment: Option<Decimal>,
    /// A VAT group's return: the tax years its members ended by joining (`MemberYear`).
    member_years: Vec<MemberYear>,
    /// A VAT group's return: the members whose such year the group's filed first return left out, with its amount
    /// (`unreported_years`).
    unreported_years: Vec<(Uuid, Decimal)>,
    /// A VAT group's return: what each member keeps of it once approved (`vat_group::keep_shares`).
    shares: Vec<(Uuid, crate::vat_group::Share)>,
    /// A VAT group's return: the days of the period whose input tax changes of each member's purchases it reports, the
    /// member's days in the group (`group_inputs`); its own return reports the others.
    history_days: std::collections::HashMap<Uuid, Period>,
}

/// The cut-overs in the days the VAT return of `p` reports: the company's own, or each member's of a VAT group's.
async fn cut_overs(st: &AppState, ctx: &CompanyCtx, p: &Period) -> AppResult<Vec<CutOver>> {
    let Some((g, members)) = crate::vat_group::participants(st, ctx, p.start, p.end).await? else {
        return Ok(cut_over(st, ctx, &Box::pin(own_days(st, ctx, p)).await?).await?.into_iter().collect());
    };
    let mut out = Vec::new();
    for c in &members {
        let days = g.member(c.id).and_then(|m| m.part(p)).unwrap_or(*p);
        out.extend(cut_over(st, c, &days).await?);
    }
    Ok(out)
}

/// What a VAT group's return reports of the tax year member `company` ended by joining, the day before (Executive
/// Regulation Art. 55(4)(b)): that year's wash-up and actual-use adjustment, due in the first Tax Period of the next
/// one (55(9)-(11)), which is the group's, and the shares of it deferred until verified, as they are released. In box 9's
/// adjustment, as the member's books post it (`recovery::postings_net_of_assets`): its input tax is the
/// representative's now (Art. 12(1)(a), (g)).
#[derive(Serialize, Clone, Debug)]
struct MemberYear {
    company: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    annual: Option<recovery::Annual>,
    released: Decimal,
    adjustment: Decimal,
}

impl MemberYear {
    /// `periods`: the member's own figures of its days in the return, of its own tax years only
    /// (`recovery::Settings::group_year`).
    fn of(company: Uuid, periods: &[recovery::Figures]) -> Option<Self> {
        let annual = periods.iter().find_map(|r| r.annual.clone());
        let released: Decimal = periods.iter().map(|r| r.released).sum();
        let adjustment = annual.as_ref().map_or(Decimal::ZERO, recovery::Annual::total) + released;
        (annual.is_some() || !released.is_zero()).then_some(Self { company, annual, released, adjustment })
    }
}

/// What the check `expense_without_einvoice` reads (Decree-Law Art. 55(1)(c), 65(5)).
struct EinvoiceSources {
    /// The company's go-live on the e-invoicing system (`einvoicing_golive`).
    golive: Date,
    /// Purchases a received e-invoice was converted into (`inbound_invoices.expense_id`) or a self-billed invoice
    /// booked.
    linked: std::collections::HashSet<Uuid>,
    /// By supplier TRN, the day it is on the system: its profile's `einvoicing_since` (`true`), else the date of the
    /// first purchase converted from one of its e-invoices (`false`: known from then on, not before).
    since: std::collections::HashMap<String, (Date, bool)>,
}

async fn inputs(st: &AppState, ctx: &CompanyCtx, p: &Period, include: fn(&Stored) -> bool) -> AppResult<Inputs> {
    let all = invoices::load_all(st, ctx).await?;
    let in_period = |s: &Stored| tax_date(s).is_some_and(|d| d >= p.start && d <= p.end);
    let (mut invoices, mut drafts, mut others) = (Vec::new(), Vec::new(), Vec::new());
    let (mut bad_debts, mut bad_debt_candidates) = (Vec::new(), Vec::new());
    let retention_held = crate::retention::untaxed(&all, p.end);
    // Issued in the period and dated after it, but for one credited in full since.
    let credited = |id: Uuid| -> Decimal {
        let of = |n: &&Stored| n.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id) == Some(id);
        let notes = all.iter().filter(|n| n.issued() && n.kind == "credit_note").filter(of);
        notes.map(|n| n.doc.totals().tax_inclusive).sum()
    };
    let ahead = |s: &&Stored| {
        include(s)
            && s.issued()
            && !s.doc.input.credit()
            && s.issued_day().is_some_and(|d| p.start <= d && d <= p.end)
            && tax_date(s).is_some_and(|d| d > p.end)
            && credited(s.id) < s.doc.totals().tax_inclusive
    };
    let issued_ahead = all.iter().filter(ahead).map(|s| s.id).collect();
    let unanswered = invoices::charge::unanswered(&all, in_period);
    for s in all {
        // A document brought over at a cut-over is written off here too: its relief is this company's.
        if s.issued() && !s.doc.input.agent() {
            let events = s.doc.bad_debts().events.into_iter().filter(|e| p.start <= e.date && e.date <= p.end);
            let buyer = s.doc.customer.as_ref().map(|c| &c.data);
            bad_debts.extend(events.map(|event| BadDebtRow {
                emirate: s.doc.input.emirate.clone(),
                invoice: s.id,
                number: s.number.clone().unwrap_or_default(),
                customer: buyer.map(|c| c.legal_name().to_string()).unwrap_or_default(),
                trn: buyer.and_then(|c| c.trn.clone()),
                event,
            }));
            let t = s.doc.totals();
            let taxed = !(t.tax_total_aed + t.margin_vat_aed).is_zero();
            let due = taxed && !t.due.is_zero() && crate::vat_records::relief_from(&s).is_some_and(|d| d < p.end);
            if due && crate::vat_records::writable(&s).is_ok() {
                bad_debt_candidates.push(s.id);
            }
        }
        if !include(&s) {
            continue;
        }
        if s.status == "issued" && in_period(&s) {
            invoices.push(s);
        } else if s.status == "issued" {
            others.push(s);
        } else if s.status == "draft"
            && v::parse_date(&s.doc.input.issue_date).is_some_and(|d| d >= p.start && d <= p.end)
        {
            drafts.push(s);
        }
    }
    let mut expenses = expenses::load_range(st, ctx, Some(p.start), Some(p.end)).await?;
    expenses.retain(|e| e.imported.is_none()); // reported in the previous app's returns
    let pending = expenses::pending_ids(&st.db, ctx, p.start, p.end).await?;
    let documents = Inputs { invoices, drafts, others, unanswered, issued_ahead, ..Inputs::empty(*p) };
    Ok(Inputs { expenses, pending, bad_debts, bad_debt_candidates, retention_held, ..documents })
}

impl Inputs {
    /// The return's sales billed out of scope because the company was not registered then, although its registration took
    /// effect by their date of supply: it owes the tax on those that were taxable (Executive Regulation Art. 7(4), (7)).
    /// One credited in full, or charged its VAT (`invoices::charge`), is answered.
    fn unregistered_sales(&self) -> Vec<&Stored> {
        let mut sales: Vec<&Stored> = self.invoices.iter().filter(|s| self.unanswered.contains_key(&s.id)).collect();
        sales.sort_by_key(|s| tax_date(s));
        sales
    }

    fn empty(period: Period) -> Self {
        Self {
            ref_companies: BTreeMap::new(),
            ecommerce: Vec::new(),
            invoices: Vec::new(),
            drafts: Vec::new(),
            unanswered: Default::default(),
            expenses: Vec::new(),
            across: Vec::new(),
            liabilities: Vec::new(),
            pending: Vec::new(),
            ahead: Vec::new(),
            issued_ahead: Vec::new(),
            others: Vec::new(),
            recovery: Vec::new(),
            residual: Default::default(),
            income: Vec::new(),
            corrections: Vec::new(),
            foreign: Vec::new(),
            corrected_before: BTreeMap::new(),
            disclosed: Default::default(),
            late: Vec::new(),
            expired: Vec::new(),
            unverified: Vec::new(),
            prefilled: BTreeMap::new(),
            box7: None,
            cutovers: Vec::new(),
            previous_app: BTreeMap::new(),
            out_of_scope_sales: Default::default(),
            income_journals: Vec::new(),
            period,
            calendar: None,
            self_billed: Vec::new(),
            mandatory: Default::default(),
            zero_missing: Vec::new(),
            missing: Default::default(),
            history: Vec::new(),
            einvoicing: None,
            unreadable: Vec::new(),
            bad_debts: Vec::new(),
            bad_debt_candidates: Vec::new(),
            retention_held: Vec::new(),
            rc_unmet: Vec::new(),
            zone_shortages: Vec::new(),
            owned: Vec::new(),
            members_adjustment: None,
            member_years: Vec::new(),
            unreported_years: Vec::new(),
            shares: Vec::new(),
            history_days: Default::default(),
        }
    }
}

/// The e-invoicing facts of `history`'s purchases (`EinvoiceSources`).
async fn einvoice_sources(
    st: &AppState,
    ctx: &CompanyCtx,
    history: &[StoredExpense],
    golive: Date,
) -> AppResult<EinvoiceSources> {
    let mut linked: std::collections::HashSet<Uuid> =
        sqlx::query_scalar("SELECT expense_id FROM inbound_invoices WHERE company_id = $1 AND expense_id IS NOT NULL")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?
            .into_iter()
            .collect();
    linked.extend(invoices::self_billed_expenses(st, ctx).await?);
    let mut since: std::collections::HashMap<String, (Date, bool)> = std::collections::HashMap::new();
    for e in history.iter().filter(|e| linked.contains(&e.id)) {
        if let (Some(trn), Some(d)) = (e.data.supplier_trn.clone(), v::parse_date(&e.data.date)) {
            let first = since.entry(trn).or_insert((d, false));
            first.0 = first.0.min(d);
        }
    }
    for s in crate::suppliers::load_all(st, ctx).await? {
        if let (Some(trn), Some(d)) = (s.data.trn, s.data.einvoicing_since.as_deref().and_then(v::parse_date)) {
            since.insert(trn, (d, true));
        }
    }
    Ok(EinvoiceSources { golive, linked, since })
}

// ---------------------------------------------------------------------------
// Deferring unverified input VAT (B177)
// ---------------------------------------------------------------------------

/// What a filed VAT return's approved figures say of deferred input tax: the purchases it deferred and those it
/// released, with the day (`figures["input_vat"]["changes"]`).
#[derive(Default)]
struct Deferred {
    deferred: std::collections::HashMap<Uuid, Decimal>,
    released: std::collections::HashMap<Uuid, Date>,
}

/// The days a purchase's input tax (box 9) is out of the returns under "defer input VAT until verified" (FTA Decision
/// 13/2026 Arts. 3-7; Decree-Law 8/2017 Art. 54 (bis)): from its tax point `tp` until the release (`None`: not yet).
/// - Its own return takes it when the checks were complete by that return's due date (`verified`), and always once
///   that return is filed without deferring it.
/// - The second eligible period can take it if still open and verified by its due date, or on its
///   first day if verification is no longer required; split by a VAT group membership (a day the FTA set), the part
///   still open from that day. A later recovery needs a voluntary disclosure.
///
/// `on_at(day)`: checks are required under the setting that day; `filed(day)`: what the filed return reporting `day`
/// deferred and released (a VAT group member's days in the group follow the representative's setting and returns, the
/// others its own, also within one period when the FTA set the day); `released`: the day a filed or approved return
/// released it, which counts whatever the setting is now; `recovered`: the approved return of `tp` did not defer it.
#[allow(clippy::too_many_arguments)]
fn deferral_window<'a>(
    cal: &Settings,
    membership: &crate::vat_group::Membership,
    received: Date,
    tp: Date,
    id: Uuid,
    verified: Option<Date>,
    on_at: impl Fn(Date) -> bool,
    filed: impl Fn(Date) -> Option<&'a Deferred>,
    released: Option<Date>,
    recovered: bool,
) -> Option<(Date, Option<Date>)> {
    let own = vat_period(cal, tp);
    // The representative keeps the calendar deadline. A standalone return
    // ending at accession has its own verification cut-off.
    let standalone = |p: &Period| membership.own(p, &cal.holidays).ok().flatten();
    let due = standalone(&own).filter(|p| p.start <= tp && tp <= p.end).map_or(own.due, |p| p.due);
    match filed(tp) {
        Some(f) if !f.deferred.contains_key(&id) => return None,
        Some(_) => {}
        // Its later return took it already (`released`): its own, worked out again, does not take it once more.
        None if released.is_none() && (recovered || !on_at(tp) || verified.is_some_and(|c| c <= due)) => return None,
        None => {}
    }
    // A prior release remains in the books even if it was outside today's window.
    if let Some(day) = released {
        return Some((tp, Some(day)));
    }
    // Art. 55(2), VATP017 p. 4: only the immediately following return can still recover it.
    let next = vat_period(cal, vat_period(cal, received).end.next_day()?);
    if next.start <= own.start {
        return Some((tp, None));
    }
    // A VAT group member's next period may be split on a day the FTA set, each part its side's return (`filed`, `on_at`):
    // the release is the first day of a part still open on which the checks are no longer required, or by which they
    // were completed (by the next return's due date), whichever return is filed first.
    let part = standalone(&next);
    let mut day = next.start;
    let release = loop {
        let period = part.filter(|p| p.start <= day && day <= p.end).unwrap_or(next);
        let done = verified.is_some_and(|d| d <= period.due && d.min(period.end) <= day);
        if filed(day).is_none() && (!on_at(day) || done) {
            break Some(day);
        }
        match day.next_day().filter(|d| *d <= next.end) {
            Some(d) => day = d,
            None => break None,
        }
    };
    Some((tp, release))
}

/// A VAT group member read for the group's return: the representative filing it, the member's membership and the
/// group's purchases by supplier (`verification::GroupSupply`).
pub(crate) type Filer<'a> = (&'a CompanyCtx, &'a crate::vat_group::Member, &'a [crate::verification::GroupSupply]);

/// The deferral of every purchase it applies to (`deferral_window`), worked out from the verification records, the VAT
/// calendar and the filed returns each time. Nothing at all for a company that never switched it on. A VAT group
/// member's periods in the group are filed by the representative, whose setting decides them (read in plaintext, so the
/// member's own books follow it too) and whose filed returns say what was deferred and released then, read only with
/// its key (`group`: it, the member's membership and the group's purchases its checks count).
pub(crate) async fn deferrals(
    st: &AppState,
    ctx: &CompanyCtx,
    group: Option<Filer<'_>>,
) -> AppResult<std::collections::HashMap<Uuid, expenses::Deferral>> {
    deferrals_with(st, ctx, group, None).await
}

/// `deferrals`, with the company's own setting as saved or (`setting`) as it would be.
async fn deferrals_with(
    st: &AppState,
    ctx: &CompanyCtx,
    group: Option<Filer<'_>>,
    setting: Option<bool>,
) -> AppResult<std::collections::HashMap<Uuid, expenses::Deferral>> {
    let mut out = std::collections::HashMap::new();
    let (mut own_on, mut own_since): (bool, Option<Date>) =
        sqlx::query_as("SELECT defer_unverified_vat, defer_unverified_vat_since FROM companies WHERE id = $1")
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    if let Some(on) = setting {
        (own_on, own_since) = (on, own_since.or_else(|| Some(today())));
    }
    // The representative's setting is plaintext: a member's own books follow it for its days in the group too, without
    // the representative's key; its filed returns are read only with it (`group`).
    let membership = match group {
        Some((rep, m, _)) => Some((rep.id, m.clone())),
        None => Box::pin(crate::vat_group::load(st, ctx)).await?.and_then(|g| {
            let rep = g.representative;
            g.member(ctx.id).filter(|_| rep != ctx.id).cloned().map(|m| (rep, m))
        }),
    };
    let (rep_on, rep_since): (bool, Option<Date>) = match &membership {
        Some((rep, _)) => {
            sqlx::query_as("SELECT defer_unverified_vat, defer_unverified_vat_since FROM companies WHERE id = $1")
                .bind(rep)
                .fetch_one(&st.db)
                .await?
        }
        None => (false, None),
    };
    let Some(cal) = settings(&st.db, ctx.id).await? else { return Ok(out) };
    // What the group's filed returns deferred and released of its purchases, as it keeps them: also without the
    // registration (a restored member), whatever its own setting, and in the group's return of a registration again
    // after a restore (its days before it are another return's), with its days in groups (`Membership`).
    let kept = kept_deferrals(st, ctx, &cal).await?;
    let days = crate::vat_group::Membership::load(st, ctx).await?;
    let kept_any = kept.values().any(|d| !d.deferred.is_empty() || !d.released.is_empty());
    if own_since.is_none() && rep_since.is_none() && !kept_any {
        return Ok(out);
    }
    // Its own filed returns and, read with its key, the representative's (of the days of the registration read): each
    // for the days it reports.
    let own = recorded_deferrals(st, ctx).await?;
    let rep = match group {
        Some((representative, ..)) => recorded_deferrals(st, representative).await?,
        None => Default::default(),
    };
    let registered = |d: Date| group.is_some() && membership.as_ref().is_some_and(|(_, m)| m.covers(d));
    let in_group = |d: Date| registered(d) || days.theirs(d);
    let filed = |d: Date| {
        let returns = match (in_group(d), registered(d)) {
            (false, _) => &own[0],
            (true, true) => &rep[0],
            (true, false) => &kept,
        };
        returns.get(&vat_period(&cal, d).start)
    };
    // A return approved and not filed yet: what it released or recovered is taken once too.
    // shortcut: a member's own books, read without its representative's key, know the group's filed returns only.
    let approved = |d: Date| {
        let returns = match (in_group(d), registered(d)) {
            (false, _) => &own[1],
            (true, true) => &rep[1],
            (true, false) => return None,
        };
        returns.get(&vat_period(&cal, d).start)
    };
    let setting_at = |d: Date| if in_group(d) { rep_on } else { own_on };
    let from = crate::verification::in_force();
    let rules_from = crate::ledger::rules(st, ctx).await?.credited;
    let calendar = crate::vat_group::Membership::default();
    let purchases = expenses::load_range(st, ctx, Some(from), None).await?;
    let assessor = crate::verification::Assessor::load_in(st, ctx, from, group.map(|g| g.2)).await?;
    for e in purchases.iter().filter(|e| e.imported.is_none() && !e.data.credit_note) {
        let a = assessor.assess(e.id, &e.data);
        // Only the input tax the supplier charged on standard-rated lines, residual input tax too (`a.vat`), and only
        // where the decision asks for checks.
        let Some(mut tp) = e.data.tax_point() else { continue };
        let mut received = e.data.received().unwrap_or(tp);
        // A bill the cash limit took claims its input tax the day it is paid another way: deferred from then, and its
        // two returns counted from that one's.
        if e.data.cash_blocked() {
            let Some(day) = e.data.cash_released_on() else { continue };
            (tp, received) = (day, day);
        }
        // A lower current volume removes the check requirement, never the filed suspension.
        let needed = a.need != crate::verification::Level::None && !a.vat.is_zero();
        let on_at = |d: Date| needed && setting_at(d);
        let verified = assessor.verified_on(&a, &e.data);
        let returns = own.iter().chain(&rep).chain([&kept]).flat_map(|r| r.values());
        let released = returns.filter_map(|f| f.released.get(&e.id)).min().copied();
        let recovered = approved(tp).is_some_and(|f| !f.deferred.contains_key(&e.id));
        let periods = if rules_from.is_some_and(|first| tp < first) { &calendar } else { &days };
        let window = deferral_window(&cal, periods, received, tp, e.id, verified, on_at, filed, released, recovered);
        if let Some(w) = window {
            // The filed return's amount is the record; until then, what the purchase holds now (`input_vat_changes_with`).
            let amount = filed(tp).and_then(|f| f.deferred.get(&e.id)).copied();
            out.insert(e.id, expenses::Deferral { from: w.0, until: w.1, amount, credits: Vec::new() });
        }
    }
    // What a marketplace gave back of a fee is no longer deferred (Decree-Law Art. 63(2)): the credit takes back the
    // input tax itself, whether the fee's was recovered before, is recovered later or never is.
    if !out.is_empty() {
        // Either may have been corrected since by a copy of it (`expenses::reverse`).
        let now = |id: Uuid| purchases.iter().find(|e| e.id == id || e.data.corrects == Some(id));
        for (fee, credit, share) in crate::marketplaces::fee_credits(st, ctx).await? {
            if let Some((fee, credit)) = now(fee).zip(now(credit))
                && let Some(w) = out.get_mut(&fee.id)
                && let Some(day) = credit.data.tax_point()
            {
                w.credits.push((day, -credit.data.totals().recoverable_vat_aed * share));
            }
        }
    }
    Ok(out)
}

/// What `ctx`'s VAT returns deferred and released (`Deferred`), by the first day of each: those filed, and those
/// approved and not filed yet.
async fn recorded_deferrals(
    st: &AppState,
    ctx: &CompanyCtx,
) -> AppResult<[std::collections::HashMap<Date, Deferred>; 2]> {
    let rows = sqlx::query(
        "SELECT period_start, status, data FROM filings \
         WHERE company_id = $1 AND kind = 'vat' AND status IN ('approved', 'submitted', 'filed')",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out = [std::collections::HashMap::new(), std::collections::HashMap::new()];
    for r in rows {
        let start: Date = r.get("period_start");
        let aad = filing_aad(ctx.id, "vat", start);
        let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &r.get::<Vec<u8>, _>("data"))
            .map_err(|_| AppError::internal(format!("cannot decrypt {aad}")))?;
        let data: FilingData =
            serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("filing data: {e}")))?;
        let not_filed = usize::from(r.get::<String, _>("status") != "filed");
        out[not_filed].insert(start, data.approved.as_ref().map(|a| deferred_of(&a.figures)).unwrap_or_default());
    }
    Ok(out)
}

/// What a VAT return's figures deferred and released (`figures["input_vat"]["changes"]`).
fn deferred_of(figures: &Value) -> Deferred {
    let mut d = Deferred::default();
    for c in figures["input_vat"]["changes"].as_array().into_iter().flatten() {
        let Some(id) = c["expense_id"].as_str().and_then(|x| x.parse::<Uuid>().ok()) else { continue };
        match (c["reason"].as_str(), c["date"].as_str().and_then(v::parse_date)) {
            (Some("deferred"), _) => {
                if let Ok(amount) = serde_json::from_value::<Decimal>(c["box9"].clone()) {
                    d.deferred.insert(id, -amount);
                }
            }
            (Some("released"), Some(day)) => {
                d.released.insert(id, day);
            }
            _ => {}
        }
    }
    d
}

/// What its VAT group's filed returns deferred and released of a member's purchases, as the member keeps them
/// (`vat_group::Share`), by the first day of each filed for it (`vat_group_periods`, written as the representative
/// files): its own books and later returns read them without the representative's key or the registration, which a
/// restored company has not.
async fn kept_deferrals(
    st: &AppState,
    ctx: &CompanyCtx,
    cal: &Settings,
) -> AppResult<std::collections::HashMap<Date, Deferred>> {
    let days: Vec<(Date, Date)> = sqlx::query_as(
        "SELECT period_start, period_end FROM vat_group_periods WHERE company_id = $1 AND NOT representative",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out = std::collections::HashMap::new();
    for share in crate::vat_group::shares(st, ctx).await? {
        let start = vat_period(cal, share.start).start;
        if days.iter().any(|(a, _)| vat_period(cal, *a).start == start) {
            let (deferred, released) = (share.deferred.into_iter().collect(), share.released.into_iter().collect());
            out.insert(start, Deferred { deferred, released });
        }
    }
    Ok(out)
}

/// `inputs` and the period's input tax apportionment, which reads the tax year before it too (the wash-up). `filer`: the
/// representative and the membership of a VAT group member whose return it files (`deferrals`).
async fn vat_inputs(st: &AppState, ctx: &CompanyCtx, p: &Period, filer: Option<Filer<'_>>) -> AppResult<Inputs> {
    let mut inp = inputs(st, ctx, p, in_returns).await?;
    let group = crate::vat_group::load(st, ctx).await?;
    let internal = |e: &StoredExpense| group.as_ref().is_some_and(|g| g.internal_purchase(ctx.id, &e.data));
    if let Some(g) = &group {
        let internal_sales: std::collections::HashSet<Uuid> =
            inp.invoices.iter().chain(&inp.others).filter(|s| g.internal_sale(ctx.id, s)).map(|s| s.id).collect();
        let external = |s: &Stored| !internal_sales.contains(&s.id);
        inp.invoices.retain(external);
        inp.others.retain(external);
        inp.bad_debts.retain(|r| !internal_sales.contains(&r.invoice));
        inp.bad_debt_candidates.retain(|id| !internal_sales.contains(id));
        inp.retention_held.retain(|id| !internal_sales.contains(id));
        // Supplies between members are disregarded (Decree-Law Art. 14(4)): out of the boxes, and of the cash
        // limits and input tax changes `history` reads.
        inp.expenses.retain(|e| !internal(e));
    }
    let in_period = |s: &Stored| tax_date(s).is_some_and(|d| d >= p.start && d <= p.end);
    let due = |e: &&StoredExpense| e.data.liability_day().is_some_and(|d| p.start <= d && d <= p.end);
    inp.liabilities = inp.expenses.iter().filter(due).cloned().collect();
    inp.liabilities
        .extend(expenses::earlier_liabilities(st, ctx, p.start, p.end).await?.into_iter().filter(|e| !internal(e)));
    inp.self_billed = invoices::load_self_billed(st, ctx)
        .await?
        .into_iter()
        .filter(|s| s.issued() && s.imported.is_none() && in_period(s))
        .collect();
    let mut buyers = None;
    for s in &inp.invoices {
        let date = invoices::supplied_on(s);
        if invoices::rc_unmet(&s.doc, date, None).is_empty() {
            continue;
        }
        if buyers.is_none() {
            buyers = Some(crate::customers::load_all(&st.db, ctx).await?);
        }
        let current = buyers.iter().flatten().find(|c| Some(c.id) == s.doc.input.customer_id);
        if !invoices::rc_unmet(&s.doc, date, current).is_empty() {
            inp.rc_unmet.push(s.id.to_string());
        }
    }
    // MD 244/2025 Art. 5 as amended: determine scope per member before consolidation.
    let live_from = einvoicing_golive(st, ctx, p.start, p.end).await?;
    inp.mandatory =
        crate::mandate::einvoices(inp.invoices.iter().chain(&inp.self_billed), live_from).map(|s| s.id).collect();
    let income = crate::bank::income(st, ctx).await?;
    inp.income = income.iter().filter(|i| p.start <= i.date && i.date <= p.end).cloned().collect();
    inp.income_journals = ledger::income_journals(st, ctx, p.start, p.end).await?;
    inp.cutovers = cut_over(st, ctx, p).await?.into_iter().collect();
    inp.ahead = expenses::dated_after(st, ctx, today()).await?;
    inp.zone_shortages = crate::inventory::zone_shortages(st, ctx, p.start, p.end).await?;
    // Input tax changes of bills of any age dated in the period, 12 months of cash payments. An older purchase that
    // cannot be read leaves them out and is listed (`expense_unreadable`); the period's own stop the return (`inputs`).
    // shortcut: reads every purchase up to the period's end; keep a plaintext "settled on" day to read only the bills
    // still open and the last 13 months when companies keep years of purchases.
    let (history, unreadable) = expenses::load_readable(st, ctx, p.end).await?;
    // A bill brought over counts once its input tax is known: what it changes after the cut-over is this company's.
    let ours = |e: &StoredExpense| e.imported.is_none() || !e.data.vat_amount.is_zero();
    (inp.history, inp.unreadable) = (history.into_iter().filter(|e| ours(e) && !internal(e)).collect(), unreadable);
    // The purchases whose input tax the return claims: a bill the cash limit took claims it in the return of the day it
    // is paid another way (`cash_released_on`), not in its tax point's.
    let claimed: Vec<StoredExpense> = inp
        .expenses
        .iter()
        .filter(|e| !e.data.cash_blocked())
        .chain(inp.history.iter().filter(|e| e.data.cash_released_on().is_some_and(|d| p.start <= d && d <= p.end)))
        .cloned()
        .collect();
    inp.unverified = crate::verification::at_risk(st, ctx, &claimed, filer.map(|f| f.2)).await?;
    let windows = Box::pin(deferrals(st, ctx, filer)).await?;
    for e in &mut inp.history {
        e.deferral = windows.get(&e.id).cloned();
    }
    let sources = einvoice_sources(st, ctx, &inp.history, live_from).await?;
    inp.missing =
        einvoice_missing(&sources, &inp.expenses, &|e| standard_purchase(e) && !sources.linked.contains(&e.id));
    inp.einvoicing = Some(Box::new(sources));
    inp.zero_missing = inp
        .income
        .iter()
        .filter(|i| i.treatment == "zero" && i.date >= live_from && i.einvoice_reason.is_none())
        .map(|i| i.id.to_string())
        .collect();
    let Some(cal) = settings(&st.db, ctx.id).await? else { return Ok(inp) };
    inp.late = claimed_late(&cal, &inp.expenses, p);
    // Historical purchases are absent from this period's expenses. Flag expired suspensions for voluntary disclosure,
    // including any legacy late release, until marked handled (`expenses::mark_late_recovery`).
    inp.expired.extend(inp.history.iter().filter(|e| e.data.late_recovery.is_none()).filter_map(|e| {
        let expenses::Deferral { from, until: release, amount, credits } = e.deferral.as_ref()?;
        let (from, release) = (*from, *release);
        // Credits took all of it back: nothing is left to disclose.
        let back: Decimal = credits.iter().map(|c| c.1).sum();
        if !back.is_zero() && back >= amount.unwrap_or_else(|| e.data.supplier_input_vat()) {
            return None;
        }
        // A bill the cash limit took counts from the day it claimed its input tax (`deferrals`).
        let received = if e.data.cash_blocked() { from } else { e.data.received()? };
        let next = vat_period(&cal, vat_period(&cal, received).end.next_day()?);
        (next.end < p.start && release.is_none_or(|d| d >= p.start)).then_some(e.id)
    }));
    inp.calendar = Some(cal.clone());
    let s = recovery::load(st, ctx).await?;
    inp.ecommerce = s.ecommerce.iter().filter(|x| x.applies(&cal, p.start)).cloned().collect();
    // The purchases of the tax year before the period (its wash-up) up to the period's end, and of the tax year of each
    // purchase released from deferral in it (its share of that year's wash-up waited for it); the scheme's assets bring
    // their own purchase.
    let released =
        |e: &&StoredExpense| e.deferral.as_ref().and_then(|w| w.until).is_some_and(|u| p.start <= u && u <= p.end);
    let from = inp
        .history
        .iter()
        .filter(released)
        .filter_map(|e| e.data.tax_point())
        .chain(p.start.previous_day())
        .map(|d| recovery::tax_year(&s, &cal, d).0)
        .min()
        .unwrap_or(p.start);
    let (mut expenses, disposals, capital) = ledger::recovery_sources(st, ctx, from, p.end).await?;
    expenses.retain(|e| !internal(e)); // as in the boxes
    for e in &mut expenses {
        e.deferral = windows.get(&e.id).cloned();
    }
    let invoices = inp.invoices.iter().chain(&inp.others).collect();
    // A cash-blocked purchase may first be claimed in a later tax year.
    expenses.extend(
        inp.history
            .iter()
            .filter(|e| {
                e.data.tax_point().is_some_and(|d| d < from) && e.data.cash_released_on().is_some_and(|d| d >= from)
            })
            .cloned(),
    );
    let history = recovery::Docs {
        assigned: None,
        invoices,
        expenses: &inp.history,
        disposals: &disposals,
        capital: &capital,
        income: &income,
    };
    inp.residual = Box::pin(residual_bills(st, ctx, &s, &cal, &history)).await?;
    let docs = recovery::Docs { assigned: Some(&inp.residual), expenses: &expenses, ..history };
    inp.recovery = recovery::for_range(&s, &cal, &docs, p.start, p.end);
    // A member that left its VAT group keeps its share of the group's later wash-up (`vat_group::Share::left`): its books
    // post it on the day the group's return reports it, which this return does not (so it is in `entered`).
    let r = &inp.residual;
    let pooled = |d: Date| r.windows.iter().any(|(a, b)| *a <= d && d <= *b);
    let kept: Decimal =
        r.adjustments.iter().filter(|a| p.start <= a.on && a.on <= p.end && !pooled(a.on)).map(|a| a.amount).sum();
    if filer.is_none() && !kept.is_zero() {
        inp.members_adjustment = Some(inp.recovery.iter().map(|r| r.adjustment).sum::<Decimal>() + kept);
    }
    Ok(inp)
}

/// Purchases a return for `p` claims later than VATP017 allows: input tax is recovered in the first period in which
/// the tax invoice is received (and payment intended, Decree-Law Art. 55(1); Executive Regulation Art. 54(2)), or in
/// the next one; a later claim needs a voluntary disclosure for one of those two returns instead.
fn claimed_late(cal: &Settings, expenses: &[StoredExpense], p: &Period) -> Vec<Uuid> {
    // What the return recovers of it: a purchase used for exempt supplies recovers nothing, so it is never late.
    let recovers = |e: &StoredExpense| {
        let t = e.data.totals();
        !(t.recoverable_vat_aed + t.residual_vat_aed).is_zero()
    };
    expenses
        .iter()
        .filter(|e| !e.data.credit_note && recovers(e))
        .filter(|e| {
            let Some(received) = e.data.received() else { return false };
            let first = vat_period(cal, received);
            first.end.next_day().is_some_and(|d| vat_period(cal, d).end < p.start)
        })
        .map(|e| e.id)
        .collect()
}

/// The documents and VAT figures a return for `[start, end]` uses, so other exports (the FTA Audit
/// File) select exactly the same documents and can reconcile with it.
pub(crate) struct VatSnapshot {
    pub residual: recovery::Residual,
    pub invoices: Vec<Stored>,
    pub expenses: Vec<StoredExpense>,
    pub liabilities: Vec<StoredExpense>,
    pub income: Vec<crate::bank::Income>,
    /// Corrections reported in the returns of the dates, with the last day of the return reporting each.
    pub corrections: Vec<(Date, Correction)>,
    /// A return of the dates has a box 7 figure (it adjusts imports without a document).
    pub box7: bool,
    /// Bad debts written off and recovered in the dates (the VAT due again on a recovery is a supply row of the FAF).
    pub bad_debts: Vec<BadDebtRow>,
    /// The cut-overs in the dates: their opening journals are no document of a return (`vat_accounts`).
    pub(crate) cutovers: Vec<CutOver>,
    pub drafts: usize,
    pub pending: usize,
    pub figures: Value,
    /// A VAT group's: the partial exemption adjustments its members' books post (`entered`).
    pub members_adjustment: Option<Decimal>,
    /// The VAT periods with residual input tax the dates cut (`PeriodCut`).
    pub cuts: Vec<PeriodCut>,
}

/// A VAT period only part of which is in the dates of a file: the books move all it did not recover of its residual
/// input tax to 7260 on its last day, while the purchases in the dates carry their own share of it.
pub(crate) struct PeriodCut {
    pub start: Date,
    pub end: Date,
    /// Not recovered of the period's residual input tax, and of its purchases in the dates.
    pub lost: Decimal,
    pub in_dates: Decimal,
}

impl PeriodCut {
    /// The input tax the books of the dates `(from, to)` hold in other dates than the purchases it belongs to: the part
    /// of its last day's entry of the purchases on the other side of the cut (an asset's share is in its cost from the
    /// day it is bought: `capital_vat`).
    pub(crate) fn timing(&self, accrual: &[ledger::Posting], (from, to): (Date, Date)) -> Decimal {
        let capitalised = |a: Date, b: Date| -> Decimal {
            let entries = accrual.iter().filter(|p| p.source == "capital_vat" && a <= p.date && p.date <= b);
            let lines = entries.flat_map(|p| p.lines.iter()).filter(|l| l.account == ledger::acct::VAT_INPUT);
            lines.map(|l| l.credit - l.debit).sum()
        };
        let booked = if self.end <= to { self.lost - capitalised(self.start, self.end) } else { Decimal::ZERO };
        booked + capitalised(self.start.max(from), self.end.min(to)) - self.in_dates
    }
}

pub(crate) async fn vat_snapshot(st: &AppState, ctx: &CompanyCtx, start: Date, end: Date) -> AppResult<VatSnapshot> {
    snapshot(st, ctx, start, end, None).await
}
async fn snapshot_inputs(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &Period,
    group: Option<&(crate::vat_group::Group, Vec<CompanyCtx>)>,
) -> AppResult<Inputs> {
    if let Some((g, members)) = group {
        Box::pin(group_inputs(st, ctx, p, g, members)).await
    } else {
        Box::pin(vat_inputs(st, ctx, p, None)).await
    }
}

pub(crate) async fn snapshot(
    st: &AppState,
    ctx: &CompanyCtx,
    start: Date,
    end: Date,
    group: Option<&(crate::vat_group::Group, Vec<CompanyCtx>)>,
) -> AppResult<VatSnapshot> {
    let p = Period { start, end, due: end };
    let mut inp = Box::pin(snapshot_inputs(st, ctx, &p, group)).await?;
    // A file can start or end inside a return. The percentage and the allocation
    // of rounding differences are still those for the entire VAT period (ER Art. 55).
    let mut cuts = Vec::new();
    if let Some(cal) = &inp.calendar {
        let own = recovery::load(st, ctx).await?;
        for (a, b) in recovery::sections(cal, start, end) {
            // A period joined or left within is two parts, each apportioned and booked at its own end.
            let whole = if group.is_some() { vat_period(cal, a) } else { recovery::period_part(&own, cal, a) };
            if (a, b) == (whole.start, whole.end) {
                continue;
            }
            let residual = |e: &&StoredExpense, from: Date| {
                e.data.tax_point().is_some_and(|d| from <= d && d <= b) && e.data.residual_by_box() != [zero(); 2]
            };
            // The entry of the period's last day is in the dates: it holds the purchases before them too.
            let booked_from = if whole.end <= b { whole.start } else { a };
            if !inp.history.iter().any(|e| residual(&e, booked_from)) {
                continue;
            }
            let full = Box::pin(snapshot_inputs(st, ctx, &whole, group)).await?;
            let Some(rate) = full.recovery.first().map(|r| &r.period) else { continue };
            let purchases: Vec<_> = inp.expenses.iter().filter(|e| residual(e, a)).collect();
            let recovered = |e: &&StoredExpense| full.residual.recovered.get(&e.id).map_or(zero(), |x| x.0 + x.1);
            let lost = |e: &&StoredExpense| e.data.totals().residual_vat_aed - recovered(e);
            cuts.push(PeriodCut {
                start: whole.start,
                end: whole.end,
                lost: rate.not_recoverable(),
                in_dates: purchases.iter().filter(|e| !e.data.cash_blocked()).map(lost).sum(),
            });
            let day = a.to_string();
            let Some(r) = inp.recovery.iter_mut().find(|r| r.period.start == day) else { continue };
            r.period.percent = rate.percent;
            r.period.computed = rate.computed;
            r.period.recoverable = zero();
            r.period.recoverable_box10 = zero();
            for e in purchases {
                if let Some(&(nine, ten)) = full.residual.recovered.get(&e.id) {
                    inp.residual.recovered.insert(e.id, (nine, ten));
                    if !e.data.cash_blocked() {
                        r.period.recoverable += nine + ten;
                        r.period.recoverable_box10 += ten;
                    }
                }
            }
        }
    }
    let stored = stored_returns(&st.db, ctx, "vat", (start, end), true).await?;
    let mut corrections: Vec<(Date, Correction)> =
        stored.iter().flat_map(|(to, data)| data.corrections.iter().map(|c| (*to, c.clone()))).collect();
    // Voluntary disclosures submitted in the dates: their rows are reported on their submission day (B095).
    corrections.extend(crate::disclosures::submitted_corrections(st, ctx, "vat", start, end).await?);
    let box7 = stored.iter().any(|(_, d)| {
        d.box7.as_ref().is_some_and(|x| !x.amount.is_zero() || !x.vat.is_zero())
            || d.adjustments.get("7").is_some_and(|x| !x.is_zero())
    });
    inp.corrections = corrections.iter().map(|(_, c)| c.clone()).collect();
    // A company has one cut-over, so one return holds its previous app's figures: as approved, or while that cut-over holds.
    for (to, d) in stored.iter().filter(|(_, d)| !d.previous_app.is_empty()) {
        if let Some(a) = &d.approved {
            let kept = a.figures["previous_app"].as_array().into_iter().flatten();
            let kept: Vec<Uuid> = kept.filter_map(|x| x["company"].as_str()?.parse().ok()).collect();
            inp.previous_app.extend(d.previous_app.clone().into_iter().filter(|(id, _)| kept.contains(id)));
            continue;
        }
        let mut cutovers = Vec::new();
        for (id, x) in &d.previous_app {
            let Some(start) = v::parse_date(&x.from) else { continue };
            let member = group.and_then(|(_, members)| members.iter().find(|m| m.id == *id));
            if let Some(c) = member.or((*id == ctx.id).then_some(ctx)) {
                cutovers.extend(cut_over(st, c, &Period { start, end: *to, due: *to }).await?);
            }
        }
        inp.previous_app.extend(still_previous(d.previous_app.clone(), &cutovers));
    }
    let (figures, _) = vat_figures(&ctx.profile(&st.db).await?, &inp, &BTreeMap::new(), false);
    Ok(VatSnapshot {
        residual: inp.residual,
        drafts: inp.drafts.len(),
        pending: inp.pending.len(),
        figures,
        invoices: inp.invoices,
        expenses: inp.expenses,
        liabilities: inp.liabilities,
        income: inp.income,
        corrections,
        box7,
        cutovers: inp.cutovers,
        bad_debts: inp.bad_debts,
        members_adjustment: inp.members_adjustment,
        cuts,
    })
}

/// The corrections of earlier returns that the `kind` returns of `[start, end]` report, with the last day of each
/// (the Excise FAF lists them: B096).
pub(crate) async fn corrections_of(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
    end: Date,
) -> AppResult<Vec<(Date, Correction)>> {
    let stored = stored_returns(&st.db, ctx, kind, (start, end), false).await?;
    Ok(stored.into_iter().flat_map(|(to, data)| data.corrections.into_iter().map(move |c| (to, c))).collect())
}

/// Stock acquired before registration can appear only in the EX203D, without an excise event.
pub(crate) async fn excise_stockpile_in_use(st: &AppState, ctx: &CompanyCtx, item: Uuid) -> AppResult<bool> {
    let saved = stored_returns(&st.db, ctx, "excise", (first_of(1900 * 12), Date::MAX), false).await?;
    Ok(saved.iter().any(|(_, data)| data.approved.is_some() && data.stockpile.iter().any(|r| r.item_id == item)))
}

/// The approved EX203D schedules: by day and item, the units on hand it was worked out on and its tax. The return of the
/// period starting on `but` is left out.
pub(crate) async fn excise_schedules(
    st: &AppState,
    ctx: &CompanyCtx,
    but: Option<Date>,
) -> AppResult<Vec<excise::Raised>> {
    let saved = stored_returns(&st.db, ctx, "excise", (first_of(1900 * 12), Date::MAX), false).await?;
    // An excise period is a calendar month.
    let approved = saved.iter().filter(|(end, _)| but.is_none_or(|d| end.replace_day(1).ok() != Some(d)));
    let approved = approved.filter_map(|(_, data)| Some(&data.approved.as_ref()?.figures["declarations"]["stockpile"]));
    Ok(approved.flat_map(|lines| excise::Raised::of(lines.as_array().map_or(&[][..], Vec::as_slice))).collect())
}

/// The returns of `kind` filed for periods starting after `after`, oldest first, with their approved figures.
pub(crate) async fn filed_after(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    after: Date,
) -> AppResult<Vec<(Value, Period)>> {
    let starts: Vec<Date> = sqlx::query_scalar(
        "SELECT period_start FROM filings WHERE company_id = $1 AND kind = $2 AND period_start > $3 AND status = 'filed' \
         ORDER BY period_start",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(after)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(starts.len());
    for start in starts {
        out.push(filed_figures(st, ctx, kind, start).await?);
    }
    Ok(out)
}

/// A filed return's approved figures and its period (with the due date it was filed against): what a voluntary
/// disclosure corrects. `409 not_filed` for a return not filed here. Read as filed, not through today's calendar: the
/// books post disclosures from it, and a calendar changed or an excise registration ended later must not stop them.
pub(crate) async fn filed_figures(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
) -> AppResult<(Value, Period)> {
    let row: Option<(Date, Date, Date, Vec<u8>)> = sqlx::query_as(
        "SELECT COALESCE(reported_from, period_start), COALESCE(reported_until, period_end), due_date, data \
         FROM filings WHERE company_id = $1 AND kind = $2 AND period_start = $3 \
         AND status = 'filed'",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(start)
    .fetch_optional(&st.db)
    .await?;
    let not_filed = || AppError::conflict("not_filed", "Only a filed return is corrected by a voluntary disclosure");
    let (from, end, due, enc) = row.ok_or_else(not_filed)?;
    let aad = filing_aad(ctx.id, kind, start);
    let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &enc)
        .map_err(|_| AppError::internal(format!("cannot decrypt {aad}")))?;
    let data: FilingData =
        serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("filing data: {e}")))?;
    let figures = ct_working_copy(kind, &data).ok_or_else(not_filed)?;
    Ok((figures, Period { start: from, end, due }))
}

/// A return's approved figures to correct. Older single-amount foreign tax claims kept the foreign tax paid in
/// adjustments, only the capped credit in the result: the original amount is supplied on this working copy.
fn ct_working_copy(kind: &str, data: &FilingData) -> Option<Value> {
    let mut figures = data.approved.as_ref()?.figures.clone();
    if kind == "ct"
        && let Some(paid) = data.adjustments.get("foreign_tax_credit")
        && figures["inputs"]["foreign_tax"].as_array().is_none_or(Vec::is_empty)
    {
        figures["inputs"]["foreign_tax"] = json!([{ "tax_paid": paid }]);
    }
    Some(figures)
}

/// What later filed returns corrected by row or late invoice, with the last day of the return that took it.
/// A return has its other sales in hand. A disclosure reads the same sales of the original filer.
pub(crate) async fn filed_corrections(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
    sales: Option<&[Stored]>,
) -> AppResult<Vec<(Date, Correction)>> {
    // Match invoices to the days actually reported, including a member's part of a split VAT period.
    let periods: Vec<(Date, Date, Date, Date)> = sqlx::query_as(
        "SELECT period_start, period_end, COALESCE(reported_from, period_start), COALESCE(reported_until, period_end) \
         FROM filings WHERE company_id = $1 AND kind = $2 AND (period_start = $3 OR (period_start > $3 AND status = 'filed'))",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(start)
    .fetch_all(&st.db)
    .await?;
    let original = periods.iter().find(|p| p.0 == start);
    let ours = |d: Date| start <= d && d <= original.map_or(start, |p| p.1);
    let later = (start.next_day().expect("period start"), Date::MAX);
    let stored = stored_returns(&st.db, ctx, kind, later, false).await?;
    let mut out = Vec::new();
    let mut filed = BTreeMap::new();
    for (to, data) in stored.into_iter().filter(|(_, data)| data.is_filed()) {
        let rows = data.corrections.into_iter().filter(|c| v::parse_date(&c.period).is_some_and(ours));
        out.extend(rows.map(|c| (to, c)));
        let split = data.approved.as_ref().is_some_and(|a| a.figures["emirate_split"].is_array());
        filed.insert(to, (split, data.approved.and_then(|a| v::version(&Some(a.at)).ok().flatten())));
    }
    let Some(&(_, end, from, until)) = original.filter(|_| kind == "vat" && !filed.is_empty()) else {
        return Ok(out);
    };
    let mut include = |s: &Stored| {
        if !s.late_supply_date().is_some_and(|d| from <= d && d <= until) {
            return;
        }
        let Some(day) = tax_date(s) else { return };
        let Some(&(_, to, _, _)) = periods.iter().find(|p| p.2 <= day && day <= p.3) else { return };
        let Some(&(split, approved)) = filed.get(&to) else { return };
        // Issued after the figures that were filed: they do not hold it.
        let issued = v::version(&s.doc.issued_at).ok().flatten();
        if issued.zip(approved).is_some_and(|(issued, approved)| issued > approved) {
            return;
        }
        let home = s.doc.seller.as_ref().and_then(|p| p.address.emirate.as_deref());
        sale_boxes(s, home, split, |id, amount, vat, online| {
            out.push((
                to,
                Correction {
                    period: start.to_string(),
                    box_id: id.into(),
                    amount,
                    vat,
                    online,
                    note: s.number.clone().unwrap_or_default(),
                    ..Default::default()
                },
            ));
        });
    };
    if let Some(sales) = sales {
        sales.iter().for_each(include);
    } else {
        let group = crate::vat_group::participants(st, ctx, start, end).await?;
        let members = group.as_ref().map_or(std::slice::from_ref(ctx), |(_, m)| m.as_slice());
        for c in members {
            for s in invoices::load_all(st, c).await? {
                if s.issued()
                    && in_returns(&s)
                    && group.as_ref().is_none_or(|(g, _)| {
                        tax_date(&s).is_some_and(|d| g.member(c.id).is_some_and(|m| m.covers(d)))
                            && !g.internal_sale(c.id, &s)
                    })
                {
                    include(&s);
                }
            }
        }
    }
    Ok(out)
}

/// A submitted disclosure must not repeat a correction a later return still open carries. It starts from what filed ones
/// corrected (`filed_corrections`, `ct_with_errors`). A row that takes a disclosed late sale off again is no repetition:
/// it lowers what the disclosure raises.
pub(crate) async fn ensure_uncorrected(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    disclosure: &crate::disclosures::Stored,
) -> AppResult<()> {
    let start = disclosure.period_start;
    let end: Option<Date> =
        sqlx::query_scalar("SELECT period_end FROM filings WHERE company_id = $1 AND kind = $2 AND period_start = $3")
            .bind(ctx.id)
            .bind(&disclosure.kind)
            .bind(start)
            .fetch_optional(&mut *tx)
            .await?;
    let same = |p: &str| v::parse_date(p).is_some_and(|d| d >= start && d <= end.unwrap_or(start));
    let repeats = |c: &Correction, r: &crate::disclosures::Row| {
        c.box_id == r.box_id && (c.amount * r.amount > Decimal::ZERO || c.vat * r.vat > Decimal::ZERO)
    };
    for (_, data) in
        stored_returns(tx, ctx, &disclosure.kind, (start.next_day().expect("period start"), Date::MAX), false).await?
    {
        // What a filed return corrected stays there: the disclosure starts from it (`filed_corrections`).
        if !data.is_filed()
            && (data.corrections.iter().any(|c| same(&c.period) && disclosure.data.rows.iter().any(|r| repeats(c, r)))
                || data.ct_errors.iter().any(|c| same(&c.period)))
        {
            return Err(AppError::conflict("already_corrected", "A later return already includes this correction"));
        }
    }
    Ok(())
}

/// The errors of earlier Tax Periods in the stored Corporate Tax returns from `from` on that `keep` takes.
async fn stored_ct_errors(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    keep: impl Fn(Date, &FilingData) -> bool,
) -> AppResult<Vec<CtError>> {
    let stored = stored_returns(&st.db, ctx, "ct", (from, Date::MAX), false).await?;
    Ok(stored.into_iter().filter(|(end, data)| keep(*end, data)).flat_map(|(_, data)| data.ct_errors).collect())
}

/// What the errors of the Tax Period starting `start` add to its taxable income and revenue.
fn error_sums(rows: &[CtError], start: Date) -> (Decimal, Decimal) {
    rows.iter()
        .filter(|x| v::parse_date(&x.period) == Some(start))
        .fold((Decimal::ZERO, Decimal::ZERO), |(i, r), x| (i + x.increase, r + x.revenue.unwrap_or_default()))
}

/// A filed Corporate Tax return's approved `figures` with the errors of its period that later filed returns corrected:
/// what its first disclosure starts from, as the errors of one period are tested together (Executive Regulation of the
/// Tax Procedures Law, Art. 10(1)). `corrected_in_returns`: what they changed its Payable Tax by.
// shortcut: interest and R&D credit those errors took stay out of the disclosure's own carry, although the later return
// was taxed on them; hand them on as `losses_settled` once a company needs a disclosure after such an error.
pub(crate) async fn ct_with_errors(
    st: &AppState,
    ctx: &CompanyCtx,
    figures: Value,
    start: Date,
    end: Date,
) -> AppResult<Value> {
    let rows = stored_ct_errors(st, ctx, start, |_, data| data.is_filed()).await?;
    let (increase, revenue) = error_sums(&rows, start);
    if increase.is_zero() {
        return Ok(figures);
    }
    let mut out = crate::disclosures::ct_corrected(&figures, (increase, &[], revenue), end, None, None);
    if let (Some(filed), Some(mut r)) = (ct_result(&figures), ct_result(&out)) {
        r.losses_settled = corporate_tax::losses_taken(&filed.losses_after, &r.losses_after);
        out["ct_result"] = json!(r);
    }
    let payable = |f: &Value| f["payable"].as_str().and_then(|x| x.parse().ok()).unwrap_or(Decimal::ZERO);
    out["corrected_in_returns"] = json!(round2(payable(&out) - payable(&figures)));
    Ok(out)
}

/// Returns wholly in the range, with the last day of each; `reported`: those whose last day is in it (the day their
/// return-level figures, corrections and box 7, are reported on: an audit file of part of a period has them once), a
/// VAT group member's own return of the days before it joined within a period ending the day before (kept when it is
/// filed, `reported_until`; until then from the registration).
async fn stored_returns<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    ctx: &CompanyCtx,
    kind: &str,
    (start, end): (Date, Date),
    reported: bool,
) -> AppResult<Vec<(Date, FilingData)>> {
    let rows = sqlx::query(
        "SELECT period_start, period_end, data FROM ( \
           SELECT f.period_start, f.data, CASE WHEN $5 THEN NULL ELSE f.period_start END AS first_day, \
                  CASE WHEN NOT $5 THEN f.period_end WHEN f.reported_until IS NOT NULL THEN f.reported_until \
                       WHEN c.vat_group_from > f.period_start AND c.vat_group_from <= f.period_end \
                       THEN c.vat_group_from - 1 \
                       ELSE coalesce((SELECT min(g.period_start) - 1 FROM vat_group_periods g \
                                      WHERE g.company_id = f.company_id AND NOT g.representative \
                                        AND g.period_start > f.period_start AND g.period_start <= f.period_end), \
                                     f.period_end) END AS period_end \
           FROM filings f JOIN companies c ON c.id = f.company_id WHERE f.company_id = $1 AND f.kind = $4) r \
         WHERE coalesce(first_day, period_end) >= $2 AND period_end <= $3 ORDER BY period_start",
    )
    .bind(ctx.id)
    .bind(start)
    .bind(end)
    .bind(kind)
    .bind(reported)
    .fetch_all(db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let (from, to): (Date, Date) = (r.get("period_start"), r.get("period_end"));
        let aad = filing_aad(ctx.id, kind, from);
        let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &r.get::<Vec<u8>, _>("data"))
            .map_err(|_| AppError::internal(format!("cannot decrypt {aad}")))?;
        let data: FilingData =
            serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("filing data: {e}")))?;
        out.push((to, data));
    }
    Ok(out)
}

/// Use the recovery approved for the original VAT period (`recovery::residual_bills`). A legacy return may also have
/// been filed without the reduction. Do not book it retrospectively or recover it a second time (`flag_legacy`).
pub(crate) async fn residual_bills(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &recovery::Settings,
    cal: &Settings,
    docs: &recovery::Docs<'_>,
) -> AppResult<recovery::Residual> {
    let returned = Box::pin(returned(st, ctx, cal, docs.expenses)).await?;
    let mut r = returned.as_ref().map(|(frozen, _)| recovery::residual_bills(s, cal, docs, frozen)).unwrap_or_default();
    // A VAT group member's purchases of the group's approved returns recovered what the group allocated them, and its
    // books post the group's yearly adjustments of those periods (Executive Regulation Art. 12(1)(g)); after it leaves,
    // its own returns take back or recover again from what the group recovered (Art. 54(2), 55(7)).
    for share in crate::vat_group::shares(st, ctx).await? {
        for e in docs.expenses {
            if let Some(amounts) = share.recovered.get(&e.id) {
                r.recovered.insert(e.id, *amounts);
                r.legacy.remove(&e.id);
                r.pooled.insert(e.id);
            }
        }
        r.adjustments.extend(share.adjustments);
        if !share.left {
            r.windows.push((share.start, share.end));
        }
    }
    // Its own filed returns report its own days only: a change on a day in its group was the group's to report.
    if let Some((_, filed)) = &returned {
        let days = crate::vat_group::Membership::load(st, ctx).await?;
        let own = |_: &StoredExpense, d: Date| !days.theirs(d);
        flag_legacy(cal, docs.expenses, filed, &mut r, own);
    }
    Ok(r)
}

/// From the first VAT period holding a purchase of `expenses` with residual input tax (`None`: there is none): the
/// recovery percentage each approved return froze, and the input VAT changes each filed one reported.
async fn returned(
    st: &AppState,
    ctx: &CompanyCtx,
    cal: &Settings,
    expenses: &[StoredExpense],
) -> AppResult<Option<(BTreeMap<Date, Decimal>, BTreeMap<Date, Value>)>> {
    let residual = |e: &&StoredExpense| e.imported.is_none() && e.data.residual_by_box() != [Decimal::ZERO; 2];
    let Some(first) = expenses.iter().filter(residual).filter_map(|e| e.data.tax_point()).min() else {
        return Ok(None);
    };
    let (mut frozen, mut filed) = (BTreeMap::new(), BTreeMap::new());
    for (end, data) in stored_returns(&st.db, ctx, "vat", (vat_period(cal, first).start, Date::MAX), false).await? {
        let Some(a) = &data.approved else { continue };
        let percent = a.figures["recovery"]["percent"].as_str().and_then(|v| v.parse().ok()).unwrap_or_default();
        frozen.insert(end, percent);
        if data.is_filed() {
            filed.insert(end, a.figures["input_vat"]["changes"].clone());
        }
    }
    Ok(Some((frozen, filed)))
}

/// Marks the purchases a filed return (`filed`, input VAT changes by period end) reported without the residual part of
/// their later changes: those keep their direct changes only. `reports(e, day)`: this company's return of `day` reports
/// `e`'s changes (a VAT group's reports a member's only while it is one).
fn flag_legacy(
    cal: &Settings,
    purchases: &[StoredExpense],
    filed: &BTreeMap<Date, Value>,
    r: &mut recovery::Residual,
    reports: impl Fn(&StoredExpense, Date) -> bool,
) {
    if filed.is_empty() {
        return;
    }
    for e in purchases {
        let Some(&amounts) = r.recovered.get(&e.id) else { continue };
        let direct = e.input_vat_changes();
        for c in e.input_vat_changes_with(amounts) {
            let Some(rows) = filed.get(&vat_period(cal, c.date).end).filter(|_| reports(e, c.date)) else { continue };
            if direct.contains(&c) {
                continue;
            }
            let recorded = rows.as_array().into_iter().flatten().any(|r| {
                r["expense_id"] == json!(e.id)
                    && r["date"] == c.date.to_string()
                    && r["box9"] == json!(c.box9)
                    && r["box10"] == json!(c.box10)
            });
            if !recorded {
                r.legacy.insert(e.id);
                break;
            }
        }
    }
}

/// A sale's output boxes, including the online part of box 1. Reverse charge sales have no output box.
fn sale_boxes(
    s: &Stored,
    establishment: Option<&str>,
    split: bool,
    mut add: impl FnMut(&'static str, Decimal, Decimal, bool),
) -> (Decimal, bool) {
    let box1 = emirate_box(Some(reporting_emirate(s, establishment, split)));
    let online = split && s.doc.input.flag(crate::pint_ae::FLAG_ECOMMERCE);
    let (fx, t) = (s.doc.fx(), s.doc.totals());
    let (mut rc, mut margin) = (zero(), false);
    for b in t.breakdown {
        let amount = sign(s) * round2(b.taxable * fx);
        match b.category.as_str() {
            "S" => add(box1, amount, sign(s) * round2(b.tax * fx), online),
            // VATGPM1 §6.2: selling price less the VAT on the margins, and that VAT.
            "N" => {
                margin = true;
                let vat = sign(s) * t.margin_vat_aed;
                add(box1, amount - vat, vat, online);
            }
            "Z" => add("4", amount, zero(), false),
            "E" => add("5", amount, zero(), false),
            "AE" => rc += amount,
            _ => {}
        }
    }
    (rc, margin)
}

fn vat_figures(
    profile: &CompanyProfile,
    inp: &Inputs,
    adj: &BTreeMap<String, Decimal>,
    refund: bool,
) -> (Value, Vec<Check>) {
    let mut rows: BTreeMap<&str, (Decimal, Decimal)> = BTreeMap::new();
    let mut add = |b: &'static str, amount: Decimal, vat: Decimal| {
        let e = rows.entry(b).or_insert((zero(), zero()));
        e.0 += amount;
        e.1 += vat;
    };
    let split = !inp.ecommerce.is_empty();
    let mut online = BTreeMap::<&str, (Decimal, Decimal, Decimal)>::new();
    let mut missing = Vec::new();
    let mut rc_sales = zero();
    let mut margin_scheme = false;
    let mut late = BTreeMap::<String, Vec<Correction>>::new();
    for s in &inp.invoices {
        let period = inp.calendar.as_ref().zip(s.late_supply_date()).map(|(cal, d)| vat_period(cal, d).start);
        let (rc, margin) = sale_boxes(s, profile.address.emirate.as_deref(), split, |id, amount, vat, digital| {
            add(id, amount, vat);
            if let Some(start) = period {
                late.entry(start.to_string()).or_default().push(Correction {
                    box_id: id.into(),
                    amount,
                    vat,
                    online: digital,
                    ..Default::default()
                });
            }
            if digital {
                if delivery(s).is_none() && missing.last() != Some(&s.id.to_string()) {
                    missing.push(s.id.to_string())
                }
                let row = online.entry(id).or_insert((zero(), zero(), zero()));
                row.0 += amount;
                row.1 += vat;
            }
        });
        rc_sales += rc;
        margin_scheme |= margin;
    }
    // VAT Decree-Law Arts. 25 and 48. A later Art. 55 claim moves only the input side.
    for d in inp.liabilities.iter().flat_map(|e| e.data.parts()).filter(|d| d.self_assessed()) {
        add(if d.treatment == "import_goods" { "6" } else { "3" }, d.vat_base_aed(), d.totals().vat_aed);
    }
    // Line by line: one bill can mix standard, exempt and reverse-charge supplies, each in its own box.
    for d in inp.expenses.iter().flat_map(|e| e.data.parts()) {
        let (d, t) = (&d, d.totals());
        // The input tax this document recovers itself (residual input tax is added below at the period's percentage),
        // with the full net value of a purchase that recovers any of it: the FTA VAT Returns User Guide, boxes 9 and 10
        // ("only entitled to recover half … declare 1 million AED in the 'amount' column and 25,000 AED").
        let net = if t.recoverable_vat_aed.is_zero() { zero() } else { d.vat_base_aed() };
        match (d.treatment.as_str(), d.customs.as_str()) {
            // Import VAT paid at customs is recovered like VAT on a tax invoice: no FTA text names its box; box 9 follows
            // VATP012, where the statement of VAT paid at import is "recovered via Box 9".
            ("standard", _) | ("import_goods", "paid_at_customs") if !t.recoverable_vat_aed.is_zero() => {
                add("9", net, t.recoverable_vat_aed)
            }
            ("reverse_charge", _) | ("import_goods", "reverse_charge") => add("10", net, t.recoverable_vat_aed),
            // Goods bought to resell under the profit margin scheme: their price in box 9, without VAT, in the
            // period they are bought (VATGPM1 section 6.3).
            ("margin_goods", _) => {
                margin_scheme = true;
                add("9", t.net_aed, zero());
            }
            // Goods under a customs suspension or in a designated zone are not imported yet (Executive Regulation
            // Art. 47(1)): no VAT until their release is recorded as an import.
            _ => {}
        }
    }
    for r in &inp.recovery {
        let (net9, vat9, net10, vat10) = r.period.boxes();
        add("9", net9, vat9);
        add("10", net10, vat10);
    }
    // Input tax of bills that changed after their tax point, on a day of this period (`input_vat_changes`), the reverse
    // charge's too: box 9's adjustment column, the only input one (FTA VAT Returns User Guide, box 9: unpaid six months
    // after the due date, recovered again when paid).
    let mut changes: Vec<(&StoredExpense, expenses::InputVatChange)> = inp
        .history
        .iter()
        .flat_map(|e| {
            let p = inp.history_days.get(&e.id).unwrap_or(&inp.period);
            e.input_vat_changes_with(inp.residual.of(e.id))
                .into_iter()
                .filter(|c| p.start <= c.date && c.date <= p.end)
                .map(move |c| (e, c))
        })
        .collect();
    // A purchase deferred until verified of which the return recovers nothing now (residual input tax at 0%): its hold
    // and its release are recorded all the same, at nil, as its share of the year's wash-up waits with it
    // (`recovery::deferred_shares`; `deferred_of` reads them once filed).
    for e in &inp.history {
        let (Some(w), p) = (&e.deferral, inp.history_days.get(&e.id).unwrap_or(&inp.period)) else { continue };
        for (day, reason) in [(Some(w.from), "deferred"), (w.until, "released")] {
            if let Some(date) = day.filter(|d| p.start <= *d && *d <= p.end)
                && !changes.iter().any(|(x, c)| x.id == e.id && c.reason == reason)
            {
                let (box9, box10, suspended, cost) = (zero(), zero(), zero(), zero());
                changes.push((e, expenses::InputVatChange { date, reason, box9, box10, suspended, cost }));
            }
        }
    }
    changes.sort_by_key(|(e, c)| (c.date, e.id));
    let (auto9, auto10) = changes.iter().fold((zero(), zero()), |(a, b), (_, c)| (a + c.box9, b + c.box10));
    // Income booked straight from a bank line, by its treatment (docs/TAX-FILING.md "Income outside invoices").
    for i in &inp.income {
        match i.treatment.as_str() {
            "zero" => add("4", i.aed, zero()),
            "exempt" => add("5", i.aed, zero()),
            _ => {}
        }
    }
    for c in &inp.corrections {
        if let Some(b) = CORRECTION_BOXES.iter().find(|b| **b == c.box_id) {
            add(b, round2(c.amount), round2(c.vat));
            if split && c.online && emirate_row(b) {
                let row = online.entry(b).or_insert((zero(), zero(), zero()));
                row.0 += round2(c.amount);
                row.1 += round2(c.vat);
            }
        }
    }
    // The days of the period before the company's cut-over, from its previous app's VAT report.
    for (k, x) in inp.previous_app.values().flat_map(|x| &x.boxes) {
        let id = k.trim_end_matches("_online");
        let Some(b) = CORRECTION_BOXES.iter().find(|b| **b == id) else { continue };
        add(b, x.amount, x.vat);
        if split && id != k.as_str() {
            let row = online.entry(b).or_insert((zero(), zero(), zero()));
            row.0 += x.amount;
            row.1 += x.vat;
        }
    }
    // Bad debts in the emirate box of the supply (Decree-Law Art. 64; FTA VATP024): the relief in the adjustment column,
    // VAT only and negative as that column takes it; on a payment after the write-off the VAT is due again, in the VAT
    // column (the adjustment column takes no positive amount: FTA VAT Returns User Guide, boxes 1a-1g).
    let mut relief: BTreeMap<&str, Decimal> = BTreeMap::new();
    for r in &inp.bad_debts {
        let sale = split
            .then(|| {
                inp.invoices
                    .iter()
                    .chain(&inp.others)
                    .find(|s| s.id == r.invoice && s.doc.input.flag(crate::pint_ae::FLAG_ECOMMERCE))
            })
            .flatten();
        let b = emirate_box(sale.and_then(delivery).or(r.emirate.as_deref()).or(profile.address.emirate.as_deref()));
        if sale.is_some() {
            let row = online.entry(b).or_insert((zero(), zero(), zero()));
            if r.event.written_off { row.2 -= r.event.vat } else { row.1 += r.event.vat }
        }
        match r.event.written_off {
            true => *relief.entry(b).or_insert_with(zero) -= r.event.vat,
            false => add(b, zero(), r.event.vat),
        }
    }

    let a = |b: &str| adj.get(b).copied().unwrap_or_else(zero);
    let get = |b: &str| rows.get(b).copied().unwrap_or((zero(), zero()));
    let mut boxes: Vec<VatBox> = Vec::new();
    let mut push = |b: &str, amount: Option<Decimal>, vat: Option<Decimal>, adjustment: Option<Decimal>| {
        boxes.push(VatBox { box_id: b.into(), amount, vat, adjustment })
    };
    let (mut out_amount, mut out_vat, mut out_adj) = (zero(), zero(), zero());
    let mut details = Vec::new();
    for (b, _) in EMIRATE_BOXES {
        let (amount, vat) = get(b);
        let mut adjustment = a(b) + relief.get(b).copied().unwrap_or_else(zero);
        if split {
            let (net, tax, bad) = online.get(b).copied().unwrap_or((zero(), zero(), zero()));
            let manual = a(&format!("{b}_online"));
            adjustment += manual;
            for (kind, label, n, v, x) in [
                ("online", "E-commerce", net, tax, bad + manual),
                ("other", "Other standard-rated supplies", amount - net, vat - tax, adjustment - bad - manual),
            ] {
                details.push(
                    json!({ "box": format!("{b}_{kind}"), "label": label, "amount": n, "vat": v, "adjustment": x }),
                );
            }
        }
        push(b, Some(amount), Some(vat), Some(adjustment));
        (out_amount, out_vat, out_adj) = (out_amount + amount, out_vat + vat, out_adj + adjustment);
    }
    // Boxes 2 and 6 as EmaraTax prefills them, when entered: the tourist refunds the scheme's operator reported (zero or
    // negative, lowering the output tax) and the imports customs reported; box 6 is otherwise the imports recorded here.
    let prefilled = |b: &str| inp.prefilled.get(b).map(|p| (round2(p.amount), round2(p.vat)));
    let (amount2, vat2) = prefilled("2").unwrap_or((zero(), zero()));
    push("2", Some(amount2), Some(vat2), None);
    (out_amount, out_vat) = (out_amount + amount2, out_vat + vat2);
    for b in ["3", "4", "5", "6"] {
        let (amount, vat) = if b == "6" { prefilled(b).unwrap_or(get(b)) } else { get(b) };
        let vat_col = if b == "4" || b == "5" { None } else { Some(vat) };
        push(b, Some(amount), vat_col, None);
        (out_amount, out_vat) = (out_amount + amount, out_vat + vat);
    }
    // Box 7 has no adjustment column: a net amount and its VAT, both signed, in box 8's totals. Returns stored before it
    // had an amount keep their VAT-only figure (`adjustments["7"]`).
    let (amount7, vat7) = inp.box7.as_ref().map_or((zero(), a("7")), |x| (round2(x.amount), round2(x.vat)));
    push("7", Some(amount7), Some(vat7), None);
    (out_amount, out_vat) = (out_amount + amount7, out_vat + vat7);
    push("8", Some(out_amount), Some(out_vat), Some(out_adj));
    let (in9, in10) = (get("9"), get("10"));
    // The partial exemption wash-up and actual-use adjustments and the capital assets scheme go in box 9's adjustment
    // column (Executive Regulation Art. 55(9)-(11), 58(15)-(16); VATGIT1; FTA "VAT User Guide | Returns" (2021), box 9).
    // A VAT group's return has each member's own last tax year there too (`MemberYear`).
    let wash_up = inp.recovery.iter().fold(zero(), |sum, r| sum + r.adjustment);
    let own_years = inp.member_years.iter().fold(zero(), |sum, y| sum + y.adjustment);
    let (in_amount, in_vat, in_adj) = (in9.0 + in10.0, in9.1 + in10.1, a("9") + wash_up + own_years + auto9 + auto10);
    push("9", Some(in9.0), Some(in9.1), Some(in_adj));
    push("10", Some(in10.0), Some(in10.1), None);
    push("11", Some(in_amount), Some(in_vat), Some(in_adj));
    let due = out_vat + out_adj;
    let recoverable = in_vat + in_adj;
    push("12", None, Some(due), None);
    push("13", None, Some(recoverable), None);
    push("14", None, Some(due - recoverable), None);

    let mut checks = Vec::new();
    check(&mut checks, "drafts_in_period", "warning", inp.drafts.iter().map(|s| s.id.to_string()).collect());
    let reported = inp.income.iter().filter(|i| i.treatment != "out_of_scope");
    check(&mut checks, "bank_income", "info", reported.map(|i| i.id.to_string()).collect());
    // Of it, lines in box 5 because nobody chose a treatment: interest a bank pays on a deposit is outside the scope
    // (VATP010), and choosing one, exempt too, answers it.
    let unchosen = inp.income.iter().filter(|i| i.unchosen);
    check(&mut checks, "bank_income_treatment_unchosen", "warning", unchosen.map(|i| i.id.to_string()).collect());
    // Of it, zero-rated income on or after the e-invoicing go-live that records no reason (a consumer, an exclusion;
    // B065): a supply that needs an e-invoice (MD 243/2025 Art. 3, 6(1)). Lines booked before the guard have none.
    check(&mut checks, "bank_income_zero_rated", "warning", inp.zero_missing.clone());
    correction_checks(&mut checks, inp, &late);
    check(&mut checks, "correction_other_taxable_person", "error", inp.foreign.clone());
    // One return covers the whole period (Executive Regulation Art. 62), the days before the cut-over too, whose
    // documents are not here.
    let unreported: Vec<&CutOver> =
        inp.cutovers.iter().filter(|c| c.within && !inp.previous_app.contains_key(&c.company)).collect();
    check(&mut checks, PREVIOUS_MISSING, "error", unreported.iter().map(|c| c.company.to_string()).collect());
    if let Some(c) = checks.iter_mut().find(|c| c.code == PREVIOUS_MISSING) {
        c.detail = Some(cut_over_rows(unreported.into_iter()));
    }
    // One whose charge is a draft waits for it, whatever was said of it.
    let charge = |s: &Stored| inp.unanswered.get(&s.id).copied().flatten();
    let sales = inp.unregistered_sales().into_iter();
    let sales = sales.filter(|s| charge(s).is_some() || !inp.out_of_scope_sales.contains(&s.id));
    let sales: Vec<&Stored> = sales.collect();
    check(&mut checks, UNREGISTERED_SALES, "error", sales.iter().map(|s| s.id.to_string()).collect());
    if let Some(c) = checks.iter_mut().find(|c| c.code == UNREGISTERED_SALES) {
        let row = |s: &&Stored| {
            let customer = s.doc.customer.as_ref().map(|c| c.data.name.clone());
            json!({ "id": s.id, "number": s.number, "date": tax_date(s).map(|d| d.to_string()), "customer": customer,
                    "currency": s.doc.input.currency, "amount": s.doc.totals().tax_inclusive, "charge": charge(s) })
        };
        c.detail = Some(sales.iter().map(row).collect());
    }
    check(&mut checks, "expense_pending_approval", "warning", inp.pending.iter().map(Uuid::to_string).collect());
    check(&mut checks, "expense_dated_ahead", "warning", inp.ahead.iter().map(Uuid::to_string).collect());
    // The tax invoice issued is their date of supply (Decree-Law Art. 25(7)), when the buyer had it before the period ended.
    check(&mut checks, "invoice_dated_ahead", "warning", inp.issued_ahead.iter().map(Uuid::to_string).collect());
    // Purchases one of whose lines matches.
    let lines = |f: &dyn Fn(&expenses::ExpenseData) -> bool| -> Vec<String> {
        inp.expenses.iter().filter(|e| e.data.parts().iter().any(f)).map(|e| e.id.to_string()).collect()
    };
    let std_line = |d: &expenses::ExpenseData| d.treatment == "standard";
    // Income a manual journal credits reaches no box: VAT reads documents (RD 3.2.2; docs/TAX-FILING.md).
    check(
        &mut checks,
        "income_outside_documents",
        "warning",
        inp.income_journals.iter().map(Uuid::to_string).collect(),
    );
    if let Some((amount6, vat6)) = prefilled("6").filter(|p| *p != get("6")) {
        let (recorded, box7) = (get("6"), (amount7, vat7));
        let explained = box7 == (recorded.0 - amount6, recorded.1 - vat6);
        let mut imports: Vec<String> = inp
            .liabilities
            .iter()
            .filter(|e| e.data.parts().iter().any(|d| d.treatment == "import_goods" && d.self_assessed()))
            .map(|e| e.id.to_string())
            .collect();
        // No import recorded (customs reported one this company did not book): name box 6 itself.
        if imports.is_empty() {
            imports.push("6".into());
        }
        check(&mut checks, "box6_differs_from_customs", if explained { "info" } else { "warning" }, imports);
    }
    check(
        &mut checks,
        "expense_missing_trn",
        "error",
        lines(&|d| {
            std_line(d) && d.supplier_trn.is_none() && !d.claimable_vat_aed().is_zero() && d.attribution != "exempt"
        }),
    );
    check(
        &mut checks,
        "expense_vat_mismatch",
        "warning",
        lines(&|d| std_line(d) && (d.vat_amount - round2(d.net_amount * Decimal::new(5, 2))).abs() > Decimal::ONE),
    );
    // Received reverse-charge invoices converted before the recipient's VAT was computed show the supplier's 0.
    check(
        &mut checks,
        "expense_reverse_charge_no_vat",
        "warning",
        lines(&|d| d.self_assessed() && d.vat_amount.is_zero() && !d.net_amount.is_zero()),
    );
    check(
        &mut checks,
        "blocked_input_claimed",
        "warning",
        lines(&|d| {
            ["entertainment", "vehicles"].contains(&d.category.as_str())
                && !d.claimable_vat_aed().is_zero()
                && d.attribution != "exempt"
        }),
    );
    // Employee benefits from Cabinet Decision 149/2026 on: input tax only under an exception of Art. 53(1)(c), and
    // health insurance only for the employee, one spouse and three children under 18.
    check(
        &mut checks,
        "employee_benefit_input_claimed",
        "warning",
        lines(&|d| {
            let (Some(on), b) = (d.tax_point(), d.employee_benefit.clone().unwrap_or_default()) else { return false };
            let days = d.service_period().map(|(s, e)| (e - s).whole_days() + 1);
            d.category == "employee_benefits"
                && on >= expenses::benefits_rule_from()
                && !d.claimable_vat_aed().is_zero()
                && d.attribution != "exempt"
                && b.assess(on, days) != Ok(None)
        }),
    );
    check(&mut checks, "input_tax_recovered_late", "warning", inp.late.iter().map(Uuid::to_string).collect());
    check(&mut checks, "deferred_input_tax_expired", "warning", inp.expired.iter().map(Uuid::to_string).collect());
    // A warning, never a figure: Decree-Law Art. 54 (bis) lets the FTA deny input tax the buyer did not verify as FTA
    // Decision 13/2026 says; deferring it is the company's choice (docs/SUPPLIERS.md "Verification").
    let unverified = inp.unverified.iter().map(|(id, _)| id.to_string()).collect();
    check(&mut checks, "input_tax_supplier_unverified", "warning", unverified);
    check(&mut checks, "expense_unreadable", "error", inp.unreadable.iter().map(Uuid::to_string).collect());
    let adjusted: std::collections::BTreeSet<Uuid> = changes
        .iter()
        .filter(|(_, c)| !matches!(c.reason, "deferred" | "released" | "credited"))
        .map(|(e, _)| e.id)
        .collect();
    check(&mut checks, "input_tax_adjusted", "info", adjusted.iter().map(Uuid::to_string).collect());
    // Deferred until verified (B177): out of box 9 here, and released here (docs/TAX-FILING.md).
    let by_reason = |r: &str| changes.iter().filter(|(_, c)| c.reason == r).map(|(e, _)| e.id.to_string()).collect();
    check(&mut checks, "input_tax_deferred", "info", by_reason("deferred"));
    check(&mut checks, "input_tax_released", "info", by_reason("released"));
    // Cash payments (Executive Regulation Art. 54(3); MD 256/2026 Art. 3-4; docs/TAX-FILING.md "Cash payments").
    let of = |f: &dyn Fn(&StoredExpense) -> bool| -> Vec<String> {
        inp.expenses.iter().filter(|e| f(e)).map(|e| e.id.to_string()).collect()
    };
    check(&mut checks, "input_tax_cash_over_limit", "error", of(&|e| !e.data.cash_blocked_vat().is_zero()));
    let named = |ids: Vec<Uuid>| ids.iter().map(Uuid::to_string).collect();
    let review = expenses::cash_review(&inp.history, &inp.expenses, |id| {
        let p = inp.history_days.get(&id).unwrap_or(&inp.period);
        (p.start, p.end)
    });
    check(&mut checks, "input_tax_cash_over_aggregate", "error", named(review.aggregate));
    check(&mut checks, "cash_part_paid", "warning", named(review.partial));
    check(&mut checks, "cash_split_suspected", "warning", named(review.split));
    // Evidence of input tax (Decree-Law Art. 55(1)): a tax invoice on file, in e-invoice form once the supplier and the
    // company are on the e-invoicing system (Art. 55(1)(c), 65(5)), and for the reverse charge and imports the documents
    // that replaced the self-invoice from 1 January 2026 (Art. 48(1) as replaced by Decree-Law 16/2025).
    let linked = |e: &StoredExpense| inp.einvoicing.as_ref().is_some_and(|s| s.linked.contains(&e.id));
    let claimed = |d: &expenses::ExpenseData| !d.claimable_vat_aed().is_zero() && d.attribution != "exempt";
    check(
        &mut checks,
        "expense_without_tax_invoice",
        "warning",
        of(&|e| standard_purchase(e) && e.attachment_type.is_none() && !linked(e)),
    );
    let rc_from = Date::from_calendar_date(2026, Month::January, 1).expect("valid");
    check(
        &mut checks,
        "expense_reverse_charge_undocumented",
        "warning",
        of(&|e| {
            !e.data.credit_note
                && v::parse_date(&e.data.date).is_some_and(|d| d >= rc_from)
                && e.data.parts().iter().any(|d| {
                    let import = d.treatment == "import_goods";
                    (import || d.treatment == "reverse_charge")
                        && claimed(d)
                        && (e.attachment_type.is_none() || (import && d.permit_no.is_none()))
                })
        }),
    );
    let (warning, info) = &inp.missing;
    let severity = if warning.is_empty() { "info" } else { "warning" };
    check(&mut checks, "expense_without_einvoice", severity, warning.iter().chain(info).cloned().collect());
    check(
        &mut checks,
        "customer_missing_trn",
        "info",
        inp.invoices
            .iter()
            .filter(|s| {
                s.doc.customer.as_ref().is_some_and(|c| {
                    c.data.kind == "business" && c.data.trn.is_none() && c.data.address.country == "AE"
                }) && s.doc.input.lines.iter().any(|l| l.tax_category == "S")
            })
            .map(|s| s.id.to_string())
            .collect(),
    );
    // Tax invoices and tax credit notes issued after the VAT law's 14 days (or a simplified one after its date of
    // supply): AED 2,500 a case (Decree-Law Art. 67(1), 62(2); Cabinet Decision 40/2017 Table 3 items 4-5).
    let late = |credit: bool| -> Vec<String> {
        let late = inp.invoices.iter().filter(|s| s.doc.issued_late_days.is_some() && s.doc.input.credit() == credit);
        late.map(|s| s.id.to_string()).collect()
    };
    check(&mut checks, "invoice_issued_late", "warning", late(false));
    check(&mut checks, "credit_note_issued_late", "warning", late(true));
    // From the company's go-live (`einvoicing_golive`), its sales and self-billed documents but a consumer's
    // simplified invoices (pint_ae::consumer) and the transactions MD 197/2026 excludes.
    let einvoices = || inp.invoices.iter().chain(&inp.self_billed).filter(|s| inp.mandatory.contains(&s.id));
    check(
        &mut checks,
        "einvoice_not_sent",
        "info",
        // Sent through a provider's live service: a sandbox or test transmission reaches neither the buyer nor the
        // FTA (EInvoiceState::sent, MD 243/2025 Art. 6(5), (7)).
        einvoices().filter(|s| !s.doc.einvoice.sent()).map(|s| s.id.to_string()).collect(),
    );
    // Sent, but the provider has not confirmed that the FTA has its tax data: the person must make sure it does (MoF
    // E-invoicing Guidelines App. 3 §15.3, MD 243/2025 Art. 6(6)). A provider that never says is listed too.
    let unreported = |s: &&Stored| {
        let r = s.doc.einvoice.reporting.as_ref().map(|r| r.status.as_str());
        s.doc.einvoice.sent() && !matches!(r, Some("reported" | "not_required"))
    };
    check(
        &mut checks,
        "einvoice_not_reported",
        "info",
        einvoices().filter(unreported).map(|s| s.id.to_string()).collect(),
    );
    if !rc_sales.is_zero() {
        check(&mut checks, "domestic_reverse_charge_sales", "info", vec![rc_sales.to_string()]);
    }
    // Issued without the buyer's declarations or a verified registration (warned only, or before the check existed):
    // the supply is standard rated, its VAT due in box 1 (VATP047).
    check(&mut checks, "domestic_reverse_charge_conditions", "error", inp.rc_unmet.clone());
    check(&mut checks, "bad_debt_candidates", "info", inp.bad_debt_candidates.iter().map(Uuid::to_string).collect());
    // No tax invoice can bill it after the last day (Decree-Law Art. 65(1)): its VAT goes in this return, by a release
    // supplied on that day, or in a disclosure.
    if inp.calendar.as_ref().is_some_and(|c| c.vat_final == Some(inp.period.end)) {
        let held = inp.retention_held.iter().map(Uuid::to_string).collect();
        check(&mut checks, "retention_vat_undeclared", "warning", held);
        // What the company owns on that day is a deemed supply at its cost (Decree-Law Arts. 11(4), 37), but for the cases of
        // Art. 12, which the books cannot tell.
        let last = |s: &&Stored| s.kind == "invoice" && s.doc.deemed && tax_date(s) == Some(inp.period.end);
        if !inp.invoices.iter().any(|s| last(&s)) {
            let companies = inp.owned.iter().map(|x| x.0.to_string()).collect();
            check(&mut checks, "goods_owned_at_deregistration", "warning", companies);
            if let Some(c) = checks.iter_mut().find(|c| c.code == "goods_owned_at_deregistration") {
                let row = |x: &(Uuid, Decimal, Decimal)| json!({ "company": x.0, "stock": x.1, "assets": x.2 });
                c.detail = Some(inp.owned.iter().map(row).collect());
            }
        }
    }
    let short = inp.zone_shortages.iter().map(Uuid::to_string).collect();
    check(&mut checks, "designated_zone_shortage", "info", short);
    // Exports whose goods were not shown to have left by their deadline: taxed at 5% as a supply in the State
    // (Executive Regulation Art. 30(9)), unless a debit note charges it already.
    let on = inp.period.end.min(today());
    let charged = crate::vat_records::charged_exports(inp.invoices.iter().chain(&inp.others), on);
    let overdue =
        inp.invoices.iter().chain(&inp.others).filter(|s| invoices::export_overdue(s, on, charged.contains(&s.id)));
    check(&mut checks, "export_evidence_missing", "warning", overdue.map(|s| s.id.to_string()).collect());
    // Goods between two designated zones are outside the scope while they stay under customs control (Decree-Law Art.
    // 51(1)): 5% on them may be tax that was not due (docs/TAX-FILING.md "Designated zones").
    let zoned = |s: &&Stored| {
        s.doc.seller.as_ref().is_some_and(|p| p.designated_zone.is_some())
            && s.doc.customer.as_ref().is_some_and(|c| c.data.designated_zone.is_some())
            && s.doc.input.lines.iter().any(|l| l.tax_category == "S" && l.item_type == "G")
    };
    check(
        &mut checks,
        "dz_goods_standard_rated",
        "warning",
        inp.invoices.iter().filter(zoned).map(|s| s.id.to_string()).collect(),
    );
    let mut recovered: Vec<String> =
        inp.bad_debts.iter().filter(|r| !r.event.written_off).map(|r| r.invoice.to_string()).collect();
    recovered.dedup();
    check(&mut checks, "bad_debt_recovered", "info", recovered);
    let unreported = inp.unreported_years.iter().map(|(c, _)| c.to_string()).collect();
    check(&mut checks, "member_year_unreported", "warning", unreported);
    if let Some(c) = checks.iter_mut().find(|c| c.code == "member_year_unreported") {
        let rows = inp.unreported_years.iter().map(|(c, x)| json!({ "company": c, "amount": x }));
        c.detail = Some(json!(rows.collect::<Vec<_>>()));
    }
    let ids =
        |f: &dyn Fn(&StoredExpense) -> bool| inp.expenses.iter().filter(|e| f(e)).map(|e| e.id.to_string()).collect();
    if inp.recovery.iter().any(|r| !r.period.computed) {
        let residual = ids(&|e| !e.data.totals().residual_vat_aed.is_zero());
        check(&mut checks, "expense_recovery_percent_unknown", "warning", residual);
    }
    let suspended = ids(&|e| e.data.parts().iter().any(|d| d.treatment == "import_goods" && d.customs == "suspended"));
    check(&mut checks, "expense_import_suspended", "info", suspended);

    let mut figures = json!({
        "emirate": profile.address.emirate.as_deref().unwrap_or("DXB"), // the company's; supplies may be elsewhere
        "boxes": boxes.iter().map(|b| json!({ "box": b.box_id, "amount": b.amount, "vat": b.vat, "adjustment": b.adjustment })).collect::<Vec<_>>(),
        // Boxes 9 and 10 hold the full net value behind the VAT recovered (`changed_since` reads approvals without it).
        "input_net": "full",
        "payable": due - recoverable,
        "refund_requested": refund && due - recoverable < Decimal::ZERO,
        "documents": {
            "invoices": inp.invoices.iter().filter(|s| s.kind == "invoice").count(),
            "credit_notes": inp.invoices.iter().filter(|s| s.kind == "credit_note").count(),
            "expenses": inp.expenses.len(),
        },
        "reverse_charge_sales": rc_sales,
        // The return asks whether the profit margin scheme was used in the period: answer Yes when true. That is
        // how the FTA is told the scheme is applied (Decree-Law Art. 43(1); VATGPM1 section 6.1).
        "profit_margin_scheme": margin_scheme,
    });
    match inp.recovery.as_slice() {
        [] => {}
        [r] => figures["recovery"] = json!(r),
        periods => {
            figures["recovery"] = json!({
                "periods": periods,
                "recoverable": periods.iter().map(|r| r.period.recoverable).sum::<Decimal>(),
                "adjustment": wash_up,
            })
        }
    }
    if !inp.member_years.is_empty() {
        figures["member_years"] = json!(inp.member_years);
    }
    // Only when there is something: figures approved before would otherwise read as changed since approval. No names:
    // the AI review gets the figures.
    let cash_blocked: Decimal = inp.expenses.iter().map(|e| e.data.cash_blocked_vat()).sum();
    if !changes.is_empty() || !cash_blocked.is_zero() {
        let rows: Vec<Value> = changes
            .iter()
            .map(|(e, c)| json!({ "expense_id": e.id, "date": c.date.to_string(), "reason": c.reason, "box9": c.box9, "box10": c.box10 }))
            .collect();
        figures["input_vat"] =
            json!({ "box9": auto9, "box10": auto10, "changes": rows, "cash_blocked_vat": cash_blocked });
        let total = |r: &str| changes.iter().filter(|(_, c)| c.reason == r).map(|(_, c)| c.box9.abs()).sum::<Decimal>();
        let (deferred, released) = (total("deferred"), total("released"));
        if !deferred.is_zero() || !released.is_zero() {
            figures["input_vat"]["deferred"] = json!(deferred);
            figures["input_vat"]["released"] = json!(released);
        }
    }
    // Box 6 shows customs' figure: the imports recorded here, and box 7 as the difference, for the user to accept.
    if let Some((amount6, vat6)) = prefilled("6") {
        let recorded = get("6");
        figures["recorded_6"] = json!({ "amount": recorded.0, "vat": recorded.1 });
        figures["box7_proposed"] = json!({ "amount": recorded.0 - amount6, "vat": recorded.1 - vat6 });
    }
    if let Some(x) = inp.box7.as_ref().filter(|x| !x.amount.is_zero() || !x.vat.is_zero()) {
        figures["import_adjustment"] = json!({ "reference": x.reference, "note": x.note });
    }
    if !inp.previous_app.is_empty() {
        let row = |(company, x): (&Uuid, &PreviousApp)| {
            let boxes = x.boxes.iter().map(|(b, f)| json!({ "box": b, "amount": f.amount, "vat": f.vat }));
            json!({ "company": company, "from": x.from, "to": x.to, "boxes": boxes.collect::<Vec<_>>() })
        };
        figures["previous_app"] = inp.previous_app.iter().map(row).collect();
    }
    // Only when there is some: returns approved before keep their figures as they were.
    if !relief.is_empty() {
        figures["bad_debt_relief"] = json!(relief);
    }
    if split {
        figures["emirate_split"] = json!(details);
        figures["ecommerce"] = json!(inp.ecommerce);
        check(&mut checks, "delivery_emirate_missing", "warning", missing);
    }
    (figures, checks)
}

fn standard_purchase(e: &StoredExpense) -> bool {
    !e.data.credit_note
        && e.data
            .parts()
            .iter()
            .any(|d| d.treatment == "standard" && !d.claimable_vat_aed().is_zero() && d.attribution != "exempt")
}

/// Purchases typed in although their supplier's tax invoice was due as an e-invoice (`expense_without_einvoice`, as
/// `(warning, information)` refs): domestic, from a supplier with a TRN, dated from the company's go-live. A warning
/// from the supplier's day on the system (its profile's `einvoicing_since`, before which none is listed, or the first
/// of its e-invoices converted here) and from 1 July 2027, when every business is on it (MD 244/2025 as amended by MD
/// 66/2026); information from 1 January 2027 while the supplier's phase is unknown. The exclusions of MD 243/2025 Art.
/// 4 (as replaced by MD 197/2026) carry no UAE VAT (exempt, zero-rated or outside the scope), so `typed` never takes
/// them; a profile date later than everyone's silences a supplier the Minister excludes.
fn einvoice_missing(
    s: &EinvoiceSources,
    expenses: &[StoredExpense],
    typed: &dyn Fn(&StoredExpense) -> bool,
) -> (Vec<String>, Vec<String>) {
    let first = |m| Date::from_calendar_date(2027, m, 1).expect("valid");
    let (everyone, earliest) = (first(Month::July), first(Month::January));
    let (mut warning, mut info) = (Vec::new(), Vec::new());
    for e in expenses.iter().filter(|e| e.data.supplier_country == "AE" && typed(e)) {
        let (Some(trn), Some(date)) = (e.data.supplier_trn.as_ref(), v::parse_date(&e.data.date)) else { continue };
        if date < s.golive {
            continue;
        }
        let warn = match s.since.get(trn) {
            Some((since, true)) if date < *since => continue,
            Some((since, from_profile)) if *from_profile || date >= *since => true,
            _ if date >= everyone => true,
            _ if date >= earliest => false,
            _ => continue,
        };
        if warn { &mut warning } else { &mut info }.push(e.id.to_string());
    }
    (warning, info)
}

/// Corrections of one return that change its tax by `net` go beyond AED 10,000, the amount by which it was less than it
/// should have been (Executive Regulation of the Tax Procedures Law Art. 10(1)): with what filed returns raised it by
/// `before`. A lowering is measured on its own.
pub(crate) fn over_limit(net: Decimal, before: Decimal) -> bool {
    let whole = if net > Decimal::ZERO { net + before.max(Decimal::ZERO) } else { net };
    whole.abs() > CORRECTION_LIMIT
}

/// The periods of `corrections` whose returns another taxable person files than the VAT return of `p`
/// (`vat_group::Membership::filer`).
async fn foreign_corrections(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &Period,
    corrections: &[Correction],
) -> AppResult<Vec<String>> {
    let Some(cal) = settings(&st.db, ctx.id).await?.filter(|_| !corrections.is_empty()) else { return Ok(Vec::new()) };
    let m = crate::vat_group::Membership::load(st, ctx).await?;
    let here = m.filer(p);
    let other = |c: &&Correction| v::parse_date(&c.period).is_some_and(|d| m.filer(&vat_period(&cal, d)) != here);
    let mut out: Vec<String> = corrections.iter().filter(other).map(|c| c.period.clone()).collect();
    out.sort();
    out.dedup();
    Ok(out)
}

/// Where the law sends the corrections of each earlier return (Executive Regulation of the Tax Procedures Law, Cabinet
/// Decision 74/2023 as amended by 17/2026, Art. 10(1); FTA Decision 8/2024 Art. 1-2):
/// - payable tax raised by more than AED 10,000: a voluntary disclosure, not this return (blocks approval);
/// - payable tax lowered by more than AED 10,000: not this return either (blocks approval): the regulation gives a
///   lowering no in-return route and the FTA VAT Returns User Guide (boxes 1 and 9) takes errors of AED 10,000 or less
///   either way, so a disclosure, optional for the taxpayer (Tax Procedures Law Art. 10(3)), is the route;
/// - no difference in tax, but supplies moved between emirates or zero-rated or exempt supplies misreported: a voluntary
///   disclosure (blocks approval);
/// - payable tax lowered by AED 10,000 or less: this return may take it, a voluntary disclosure is optional
///   (information);
/// - found on a day when an earlier return was not due yet: that return, or the one of the period it was found in,
///   whichever is earlier, takes it (Art. 10(1)(b)(1)).
///
/// Late sales and rows change the same boxes of the original return. Only a row can block approval. A row with a minus
/// takes a late sale off that a disclosure restated: without the disclosure it would be declared nowhere, without the row
/// twice (warning).
fn correction_checks(out: &mut Vec<Check>, inp: &Inputs, sales: &BTreeMap<String, Vec<Correction>>) {
    let (cal, p) = (inp.calendar.as_ref(), &inp.period);
    // By the return each corrects: rows saved before `update` asked for its first day name any day of it.
    let mut by_period: BTreeMap<String, Vec<&Correction>> = BTreeMap::new();
    for c in &inp.corrections {
        let start = cal.zip(v::parse_date(&c.period)).map(|(cal, d)| vat_period(cal, d).start.to_string());
        by_period.entry(start.unwrap_or_else(|| c.period.clone())).or_default().push(c);
    }
    let (mut disclose, mut no_difference, mut favour, mut late) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for period in sales.keys() {
        by_period.entry(period.clone()).or_default();
    }
    let mut warning = false;
    for (period, rows) in &by_period {
        let all = rows.iter().copied().chain(sales.get(period).into_iter().flatten());
        let net = all.clone().map(Correction::payable).sum();
        let over = over_limit(net, inp.corrected_before.get(period).copied().unwrap_or_default());
        let boxes = all.map(|c| (c.box_id.as_str(), c.amount, c.vat));
        let required = disclosure_for_boxes(boxes, net);
        let late_in = |b: &str| sales.get(period).into_iter().flatten().any(|s| s.box_id == b);
        let off = rows.iter().any(|c| c.amount < Decimal::ZERO && late_in(&c.box_id));
        warning |= sales.contains_key(period) && (over || required || off != inp.disclosed.contains(period));
        if rows.is_empty() {
            continue;
        }
        if over {
            disclose.push(period.to_string());
        } else if required {
            no_difference.push(period.to_string());
        } else if net < Decimal::ZERO {
            favour.push(period.to_string());
        }
        let Some(cal) = cal else { continue };
        // The return that should hold an error found on `found`: the one of an earlier period not due yet, else the one
        // of the period it was found in.
        let belongs = |found: Date| {
            let here = vat_period(cal, found);
            let before = here.start.previous_day().map(|d| vat_period(cal, d));
            before.filter(|b| found < b.due && b.start.to_string() != **period).map_or(here.start, |b| b.start)
        };
        if rows.iter().filter_map(|c| c.found_on.as_deref().and_then(v::parse_date)).any(|f| belongs(f) < p.start) {
            late.push(period.to_string());
        }
    }
    check(out, "correction_needs_voluntary_disclosure", "error", disclose);
    check(out, "correction_no_tax_difference", "error", no_difference);
    check(out, "correction_in_taxpayers_favour", "info", favour);
    check(out, "correction_later_than_required", "warning", late);
    let invoices = inp.invoices.iter().filter(|s| s.late_supply_date().is_some()).map(|s| s.id.to_string());
    check(out, "late_supplies", if warning { "warning" } else { "info" }, invoices.collect());
}

/// The return's period holds the company's cut-over and says nothing of the days before it (`PreviousApp`): entered or
/// confirmed as none before approval; on a return approved or filed without them, `PREVIOUS_UNREPORTED`.
const PREVIOUS_MISSING: &str = "previous_app_figures_missing";
const PREVIOUS_UNREPORTED: &str = "previous_app_figures_unreported";

/// Sales of the period billed without VAT before the company was registered (`Inputs::unregistered_sales`), not answered.
const UNREGISTERED_SALES: &str = "sales_before_registration";

fn cut_over_rows<'a>(rows: impl Iterator<Item = &'a CutOver>) -> Value {
    rows.map(|c| json!({ "company": c.company, "from": c.from.to_string(), "to": c.on.to_string() })).collect()
}

/// The corrections of an earlier return that this return can no longer take once another one was filed with corrections of
/// it, although it could when it was approved: together above AED 10,000 (`over_limit`). `409 correction_limit` as it is
/// submitted, or marked filed unless the user confirms that the FTA has it so (`accept_changes`).
fn corrections_still_fit(checks: &[Check]) -> AppResult<()> {
    let over = ["correction_needs_voluntary_disclosure", "excise_correction_needs_voluntary_disclosure"];
    let Some(c) = checks.iter().find(|c| over.contains(&c.code.as_str())) else { return Ok(()) };
    Err(AppError::conflict(
        "correction_limit",
        format!(
            "With what another return filed since corrected, the corrections of the returns from {} are above AED 10,000: reopen this return, remove them and make a voluntary disclosure, or confirm that it was filed as approved",
            c.refs.join(", ")
        ),
    ))
}

/// Checks of a VAT return that stop its approval: what they flag goes to the FTA as a voluntary disclosure instead.
const DISCLOSURE_CHECKS: [&str; 5] = [
    "correction_other_taxable_person",
    "correction_needs_voluntary_disclosure",
    "correction_no_tax_difference",
    "excise_correction_needs_voluntary_disclosure",
    "ct_correction_needs_voluntary_disclosure",
];

/// A VAT figure: `column` (`amount`, `vat` or `adjustment`) of box `b` of `figures`, 0 when empty.
pub(crate) fn box_value(figures: &Value, b: &str, column: &str) -> Decimal {
    let row = figures["boxes"].as_array().into_iter().flatten().find(|x| x["box"] == b);
    row.and_then(|x| x[column].as_str()).and_then(|x| x.parse().ok()).unwrap_or_default()
}

/// What a return's figures add to boxes 12 and 13 that books nothing on `basis`: adjustment columns (not the partial
/// exemption adjustments, which post, nor on the accrual basis the input tax changes of bills, `ledger::
/// input_vat_postings`), boxes 2 and 7, box 6 as customs prefilled it, and corrections of earlier returns. A VAT
/// group's return apportions residual input tax over all its members (Executive Regulation Art. 12(1)(g)); read as
/// the group, the members' books hold what it recovered of each purchase (`Books::load_in_group`) but post their yearly
/// adjustments at their own figures (`members_adjustment`): the difference from the group's books nothing either.
pub(crate) fn entered(
    figures: &Value,
    corrections: &[Correction],
    basis: ledger::Basis,
    members_adjustment: Option<Decimal>,
    accrual_expenses: Option<&std::collections::HashSet<Uuid>>,
) -> (Decimal, Decimal) {
    let num = |v: &Value| v.as_str().and_then(|x| x.parse::<Decimal>().ok()).unwrap_or_default();
    let bills = &figures["input_vat"];
    let booked = match accrual_expenses {
        Some(accrual) => bills["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| {
                c["expense_id"].as_str().and_then(|x| x.parse::<Uuid>().ok()).is_some_and(|id| accrual.contains(&id))
            })
            .map(|c| num(&c["box9"]) + num(&c["box10"]))
            .sum(),
        None if basis == ledger::Basis::Accrual => num(&bills["box9"]) + num(&bills["box10"]),
        None => Decimal::ZERO,
    };
    let customs =
        figures["recorded_6"].is_object().then(|| box_value(figures, "6", "vat") - num(&figures["recorded_6"]["vat"]));
    let (oa, ia) = corrections.iter().fold((Decimal::ZERO, Decimal::ZERO), |(o, i), c| {
        if c.input() { (o, i + round2(c.vat)) } else { (o + round2(c.vat), i) }
    });
    // Bad-debt relief books (`ledger::write_off_postings`): it is no entered figure.
    let relief: Decimal = figures["bad_debt_relief"].as_object().into_iter().flat_map(|m| m.values()).map(num).sum();
    let output = box_value(figures, "8", "adjustment") - relief
        + box_value(figures, "2", "vat")
        + box_value(figures, "7", "vat")
        + customs.unwrap_or_default()
        + oa;
    let pooled = members_adjustment.map_or(Decimal::ZERO, |books| num(&figures["recovery"]["adjustment"]) - books);
    let input = box_value(figures, "11", "adjustment") - num(&figures["recovery"]["adjustment"]) - booked + ia + pooled;
    (output, input)
}

/// The VAT accounts of the books against boxes 12 and 13 (RD 3.2.3: the returns reconcile with the accounting records).
/// The books' side (`books`, on the company's basis): what entries dated in `[start, end]` credit to 2100 and debit to
/// 1300, VAT paid to or refunded by the FTA (bank lines on 2100) and what an opening journal brought over (`opening`)
/// left out; residual input tax moved to 7260 at the period's end stays in, so 1300 holds what is
/// recovered. The difference is split by cause: `entered` (figures of the return that book nothing) and `timing`: the VAT of the return's documents (`in_return`, as the accrual entries carry
/// it) not in the books of the period (a date of supply in another period; on the cash basis, not paid yet), less
/// other returns' documents in them, and of a period the dates cut the part of its last day's entry that belongs to the
/// other side (`cut`: `PeriodCut::timing`). `previous_app`, in a period holding a cut-over (`cutovers`): the VAT of the
/// figures the return has from the previous app; what `opening` holds beyond it is of returns that app filed.
/// `unexplained` is what is left.
pub(crate) fn vat_accounts(
    (accrual, books, basis): (&[ledger::Posting], &[ledger::Posting], ledger::Basis),
    (start, end): (Date, Date),
    in_return: &std::collections::HashSet<Uuid>,
    figures: &Value,
    entered: (Decimal, Decimal),
    cut: Decimal,
    cutovers: &[CutOver],
) -> Value {
    let vat = |p: &ledger::Posting| -> (Decimal, Decimal) {
        let sum =
            |code: &str| -> Decimal { p.lines.iter().filter(|l| l.account == code).map(|l| l.debit - l.credit).sum() };
        (-sum(ledger::acct::VAT_OUTPUT), sum(ledger::acct::VAT_INPUT))
    };
    let (mut held, mut timing) = ((Decimal::ZERO, Decimal::ZERO), (Decimal::ZERO, Decimal::ZERO));
    // A bill's input VAT changes belong to the return of their own day, as the period's own entries do.
    let document = |p: &ledger::Posting| p.source_id.is_some() && p.source != ledger::INPUT_VAT;
    // ER Art. 55 allocations belong to their VAT period. On the cash basis the same
    // VAT moves out of 1300 only as the purchase is paid, possibly in a later period.
    let recovery = |p: &ledger::Posting| matches!(p.source, "vat_recovery" | "capital_vat");
    // Payments to the FTA (bank lines) and voluntary disclosures (another return's tax) are not this return's.
    let settlement = |p: &ledger::Posting| matches!(p.source, "bank" | "disclosure" | "journal");
    // Only an opening journal and the reversal of a journal reach the VAT accounts (`ledger::post_journal`).
    let journals = books.iter().filter(|p| p.source == "journal" && start <= p.date && p.date <= end);
    let opening = journals.map(vat).fold((Decimal::ZERO, Decimal::ZERO), |a, x| (a.0 + x.0, a.1 + x.1));
    let before = |of: fn(&str) -> bool| previous_sum(figures, "vat", of);
    let previous = (before(|b| !matches!(b, "9" | "10")), before(|b| matches!(b, "9" | "10")));
    let shown = !cutovers.is_empty() || figures["previous_app"].is_array();
    for p in books.iter().filter(|p| !settlement(p) && start <= p.date && p.date <= end) {
        let (output, input) = vat(p);
        held = (held.0 + output, held.1 + input);
        // A document's entries here are replaced below by all its VAT; entries of no document are the period's own.
        if document(p) || recovery(p) {
            timing = (timing.0 - output, timing.1 - input);
        }
    }
    // A bad debt's entries belong to the return of their own date, whichever return holds the invoice.
    let ours = |p: &&ledger::Posting| match p.source {
        "bad_debt" | "bad_debt_recovered" => start <= p.date && p.date <= end,
        _ if recovery(p) => start <= p.date && p.date <= end,
        _ => document(p) && p.source_id.is_some_and(|id| in_return.contains(&id)),
    };
    for p in accrual.iter().filter(|p| !settlement(p)).filter(ours) {
        let (output, input) = vat(p);
        timing = (timing.0 + output, timing.1 + input);
    }
    timing.1 += cut;
    // Sums that cancel out can be a negative zero: shown as 0.00.
    let aed = |d: Decimal| if d.is_zero() { zero() } else { round2(d) };
    let side = |ret: Decimal,
                books: Decimal,
                entered: Decimal,
                timing: Decimal,
                previous: Decimal,
                opening: Decimal| {
        let left = aed(ret - books - entered - timing - previous);
        let mut row = json!({ "books": aed(books), "return": aed(ret), "entered": aed(entered), "timing": aed(timing),
                              "opening": aed(opening), "unexplained": left });
        if shown {
            row["previous_app"] = json!(aed(previous));
        }
        (row, left.is_zero())
    };
    let (output, out_ok) = side(box_value(figures, "12", "vat"), held.0, entered.0, timing.0, previous.0, opening.0);
    let (input, in_ok) = side(box_value(figures, "13", "vat"), held.1, entered.1, timing.1, previous.1, opening.1);
    json!({ "basis": basis, "output": output, "input": input, "ok": out_ok && in_ok })
}

/// [`vat_accounts`] of a VAT return: its figures as shown against the books on the company's basis.
async fn vat_accounts_of(st: &AppState, ctx: &CompanyCtx, f: &Ctx, shown: &Value, inp: &Inputs) -> AppResult<Value> {
    let basis = ledger::settings(st, ctx).await?.basis;
    let group = crate::vat_group::participants(st, ctx, f.period.start, f.period.end).await?;
    // A VAT group's return reads each member's books, the representative's too, as the group (`Books::load_in_group`).
    let in_group = |id: Uuid| group.as_ref().and_then(|(g, _)| Some((ctx, g.member(id)?, &inp.residual)));
    let books = Box::pin(ledger::Books::load_in_group(st, ctx, in_group(ctx.id))).await?;
    let (mut accrual, mut held) = (books.postings(ledger::Basis::Accrual), books.postings(basis));
    let mut period = (f.period.start, f.period.end);
    let mut mixed = false;
    let mut accrual_ids: std::collections::HashSet<Uuid> = if basis == ledger::Basis::Accrual {
        books.expenses().iter().map(|e| e.id).collect()
    } else {
        Default::default()
    };
    if let Some((g, members)) = &group {
        for c in members.iter().filter(|c| c.id != ctx.id) {
            let member_basis = ledger::settings(st, c).await?.basis;
            let b = Box::pin(ledger::Books::load_in_group(st, c, in_group(c.id))).await?;
            // A member in the group for part of the period (a day the FTA set): its entries of those days.
            let days = |p: &ledger::Posting| g.member(c.id).is_some_and(|m| m.covers(p.date));
            accrual.extend(b.postings(ledger::Basis::Accrual).into_iter().filter(days));
            held.extend(b.postings(member_basis).into_iter().filter(days));
            if member_basis != basis {
                mixed = true;
            }
            if member_basis == ledger::Basis::Accrual {
                accrual_ids.extend(b.expenses().iter().map(|e| e.id));
            }
        }
    } else {
        let own = Box::pin(own_days(st, ctx, &f.period)).await?;
        period = (own.start, own.end);
    }
    let ids = inp.invoices.iter().map(|s| s.id).chain(inp.expenses.iter().map(|e| e.id)).collect();
    let entered = entered(shown, &f.data.corrections, basis, inp.members_adjustment, mixed.then_some(&accrual_ids));
    Ok(vat_accounts((&accrual, &held, basis), period, &ids, shown, entered, Decimal::ZERO, &inp.cutovers))
}

/// Corporate Tax for the period from the ledger (both bases), the company CT profile and this
/// return's choices, after replaying earlier Tax Periods for the loss pool and the relief test.
/// Filed or approved earlier periods use their approved snapshot, so later corrections to the books
/// do not change what was already filed.
/// CT Law Art. 39(1)(a) and MD 24/2026 Art. 5(1)(a) from the shareholder register for the Tax Period `p`: each loss or
/// R&D credit carried in is tested from the start of the period it arose in to the end of `p`, so the test is made from
/// the start of every earlier Tax Period (and of those of the opening losses), not only of those carried in now: one a
/// disclosure restores later meets it too. A test that fails from one day fails from every earlier one, so the latest
/// failing period's end is the cut (`corporate_tax::Input::continuity_cut`). Returns whether the register said who held
/// the company on any of those days, and the cut. The same or a similar business carried on after the change (Art.
/// 39(1)(b)) is the user's judgement, not the register's: the return's own answer wins (the caller's).
async fn register_cut(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settings,
    profile: &corporate_tax::Profile,
    p: &Period,
) -> AppResult<(bool, Option<Date>)> {
    let mut periods = earlier_periods(s, profile, p.start);
    periods.extend(
        profile
            .opening_losses
            .iter()
            .filter(|l| corporate_tax::valid_loss_origin(profile.entity, s.ct_first, l.origin_end))
            .map(|l| ct_period(s, l.origin_end))
            .filter(|q| q.end < p.start),
    );
    periods.sort_by_key(|q| std::cmp::Reverse(q.start));
    periods.dedup_by_key(|q| q.start);
    let starts: Vec<Date> = periods.iter().map(|q| q.start).collect();
    let keeps = crate::registers::continuity_keeps(st, ctx, &starts, p.end).await?;
    let cut = periods.iter().zip(&keeps).find(|(_, k)| **k == Some(false)).map(|(q, _)| q.end);
    Ok((keeps.iter().any(Option::is_some), cut))
}

/// The Tax Period starting `start` has a Corporate Tax return: it starts on or after 1 June 2023 and on or after the
/// company's first Tax Period (`earlier_periods`).
pub(crate) fn ct_applies(s: &Settings, start: Date) -> bool {
    start >= corporate_tax::sbr_window().0 && s.ct_started(start)
}

/// The status of the Corporate Tax return that covers `p` (`open` while there is none), and whether it is a Tax Group's,
/// which the Parent files for the group (Art. 40(4)-(5)): the group's that covers it (`tax_group::covering`; `filed`
/// once marked filed with the company in it), whatever its own return of that period says; else its own.
pub(crate) async fn ct_status(
    st: &AppState,
    ctx: &CompanyCtx,
    groups: &[crate::tax_group::Membership],
    p: Period,
) -> AppResult<(String, bool)> {
    if let Some(g) = crate::tax_group::covering(groups, p.start, p.end) {
        return Ok((if g.filed_for(p.start) { "filed" } else { "open" }.into(), true));
    }
    let own: Option<String> =
        sqlx::query_scalar("SELECT status FROM filings WHERE company_id = $1 AND kind = 'ct' AND period_start = $2")
            .bind(ctx.id)
            .bind(p.start)
            .fetch_optional(&st.db)
            .await?;
    Ok((own.unwrap_or_else(|| "open".into()), false))
}

/// A Corporate Tax return of the company's own is left to correct an error of its return starting `start` in, found on
/// `aware` (Executive Regulation of the Tax Procedures Law, Art. 10(1)(b)(1)): that of a later Tax Period ended by then,
/// neither due nor filed, or that of the period holding that day. A Tax Group's periods are the group's return's
/// (Art. 40(4)-(5) of the Corporate Tax Law).
pub(crate) async fn ct_return_left(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settings,
    start: Date,
    aware: Date,
) -> AppResult<bool> {
    let groups = crate::tax_group::memberships(st, ctx).await?;
    let mut q = ct_period(s, aware);
    if groups.is_empty() || q.start <= start {
        return Ok(true);
    }
    while q.start > start {
        let (status, grouped) = ct_status(st, ctx, &groups, q).await?;
        if !grouped && (q.end >= aware || (aware <= q.due && status != "filed")) {
            return Ok(true);
        }
        let Some(day) = q.start.previous_day() else { break };
        q = ct_period(s, day);
    }
    Ok(false)
}

/// Every Tax Period before `before`, oldest first, back to the first one (none before Corporate Tax started; the regular
/// year holding the day before a short first period overlaps it and is not one; a natural person's are calendar years).
fn earlier_periods(s: &Settings, profile: &corporate_tax::Profile, before: Date) -> Vec<Period> {
    let ct_start = corporate_tax::sbr_window().0;
    let mut earlier = Vec::new();
    let mut cursor = before;
    while let Some(prev_day) = cursor.previous_day() {
        let q = ct_period(s, prev_day);
        if q.start < ct_start
            || !s.ct_started(q.start)
            || (profile.entity == corporate_tax::Entity::NaturalPerson
                && !corporate_tax::natural_period(q.start, q.end))
        {
            break;
        }
        cursor = q.start;
        earlier.push(q);
    }
    earlier.reverse();
    earlier
}

/// Adds the revenue of `errors` to the periods they are of. A submitted disclosure (`corrected`) already holds it for a
/// row of a filed return (`ct_with_errors`).
fn correct_prior_sales(
    prior: &mut [corporate_tax::PriorPeriod],
    errors: &[CtError],
    filed: bool,
    corrected: &BTreeMap<Date, Value>,
) {
    for row in errors {
        if let Some(amount) = row.revenue
            && let Some(period) = prior.iter_mut().find(|p| Some(p.start) == v::parse_date(&row.period))
            && !(filed && corrected.contains_key(&period.start))
        {
            period.revenue += amount;
        }
    }
}

#[derive(Default)]
struct CtCorrections {
    total: Decimal,
    errors: Vec<Value>,
    missing_revenue: Vec<String>,
    over_limit: Vec<String>,
    /// Periods whose tax their errors do not change.
    no_effect: Vec<String>,
    /// Periods that lost the relief and are a Tax Loss without it, which their filed return carries nowhere.
    loss_unused: Vec<String>,
}

/// What the errors of earlier Tax Periods add to this return's Taxable Income (CTGTXR1 9.5.3) and, for the return itself
/// (`review`), each period's tax impact: of all its errors together, those other approved returns correct included
/// (Executive Regulation of the Tax Procedures Law, Art. 10(1)(b)). An error that leaves the period's tax as it was adds
/// only the losses it takes from those carried forward (Tax Procedures Law Art. 10(5)). The same adjustment applies on
/// the return and through an unapproved gap. A filed return keeps what it was filed with.
async fn ct_corrections(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settings,
    corrected: &BTreeMap<Date, Value>,
    f: &Ctx,
    review: bool,
) -> AppResult<CtCorrections> {
    let mut out = CtCorrections::default();
    if f.status == "filed"
        && let Some(kept) = f.data.approved.as_ref().map(|a| &a.figures["prior_period_errors"])
        && let (Some(total), Some(periods)) = (kept["total"].as_str(), kept["periods"].as_array())
    {
        (out.total, out.errors) = (total.parse().unwrap_or_default(), periods.clone());
        return Ok(out);
    }
    let mut by_period: BTreeMap<&str, Decimal> = BTreeMap::new();
    for x in &f.data.ct_errors {
        *by_period.entry(&x.period).or_default() += x.increase;
    }
    let others = if by_period.is_empty() {
        Vec::new()
    } else {
        let own = f.period.end;
        let from = corporate_tax::sbr_window().0;
        stored_ct_errors(st, ctx, from, |end, data| end != own && data.approved.is_some()).await?
    };
    for (period, increase) in &by_period {
        let start = v::parse_date(period).filter(|d| *d < f.period.start);
        let disclosed = start.and_then(|d| corrected.get(&d));
        let earlier = match start {
            Some(d) => match disclosed {
                Some(figures) => Some(figures.clone()),
                None => ct_working_copy("ct", &load(st, ctx, "ct", ct_period(s, d)).await?.data),
            },
            None => None,
        };
        let result = earlier.as_ref().and_then(ct_result);
        let rows = f.data.ct_errors.iter().filter(|x| x.period == *period);
        let revenue: Decimal = rows.clone().filter_map(|x| x.revenue).sum();
        // An omitted sale can disqualify this or a later election even when
        // the earlier return had no relief. Its own tax effect is still known then.
        let had_relief = result.as_ref().is_some_and(|r| r.sbr_applied);
        let incomplete = rows.clone().any(|x| x.revenue.is_none());
        let mut adjustment = *increase;
        let mut loss_unused = Decimal::ZERO;
        let impact = if incomplete && had_relief {
            None
        } else if let (Some(d), Some(figures), Some(filed)) = (start, &earlier, &result) {
            let p = ct_period(s, d);
            let carry = Box::pin(ct_carried_with(st, ctx, corrected, p.start)).await?;
            let with = |(more, sales), carry| {
                let revised = crate::disclosures::ct_corrected(figures, (more, &[], sales), p.end, carry, None);
                ct_result(&revised).ok_or_else(|| AppError::internal("Missing corrected CT figures"))
            };
            let had = if disclosed.is_some() { Default::default() } else { error_sums(&others, d) };
            let as_filed = carry.clone().map(|c| crate::disclosures::Carried { prior_high: None, ..c });
            let before = with((Decimal::ZERO, Decimal::ZERO), as_filed)?;
            let standing = if had.0.is_zero() { before.clone() } else { with(had, carry.clone())? };
            let after = with((had.0 + *increase, had.1 + revenue), carry)?;
            // Before R&D credits: those the error uses are no longer there for this return. Unused foreign tax credit
            // is lost either way (Art. 47(3)).
            let tax = |r: &corporate_tax::Result| r.tax - r.foreign_tax_credit;
            let taken = |r: &corporate_tax::Result| -> Decimal {
                let blocks = corporate_tax::losses_taken(&before.losses_after, &r.losses_after);
                blocks.iter().map(|b| b.amount).sum()
            };
            // Losing relief exposes the whole period's income. Losses still reach this return, so apply them only here.
            let exposed = |r: &corporate_tax::Result| {
                if r.sbr_applied { Decimal::ZERO } else { r.income_before_losses.max(Decimal::ZERO) }
            };
            // A natural person the error takes above AED 1m of turnover: the filed result cannot say what tax follows.
            let turnover = figures["inputs"]["turnover"].as_str().and_then(|x| x.parse().ok());
            let unknown = filed.warnings.iter().any(|w| w == "natural_person_below_threshold")
                && (incomplete
                    || turnover.unwrap_or(Decimal::ZERO) + had.1 + revenue
                        > Decimal::from(corporate_tax::NATURAL_PERSON_THRESHOLD));
            if !unknown && tax(&after) == tax(&standing) {
                adjustment = round2((taken(&after) - taken(&standing)).max(Decimal::ZERO));
                if before.sbr_applied && !after.sbr_applied {
                    loss_unused = round2(after.loss_created);
                }
                let list = if loss_unused > Decimal::ZERO { &mut out.loss_unused } else { &mut out.no_effect };
                list.push(period.to_string());
            } else if before.sbr_applied {
                adjustment = round2(exposed(&after) - exposed(&standing));
            }
            if review { Some(ct_error_impact(st, ctx, p, &before, &after).await?) } else { None }
        } else {
            Some(round2(*increase * corporate_tax::RATE))
        };
        out.total += adjustment;
        if !review {
            continue;
        }
        if incomplete && (had_relief || f.data.sbr_elected || f.period.end < corporate_tax::sbr_window().1) {
            out.missing_revenue.push(period.to_string());
        }
        if impact.is_some_and(|a| a > CORRECTION_LIMIT)
            || earlier.as_ref().is_some_and(|x| crate::disclosures::check_ct_regime(x).is_err())
        {
            out.over_limit.push(period.to_string());
        }
        let mut row = json!({ "period": period, "increase": adjustment, "tax_impact": impact, "filed_here": result.is_some(),
                              "descriptions": f.data.ct_errors.iter().filter(|x| x.period == *period).map(|x| &x.description).collect::<Vec<_>>() });
        if loss_unused > Decimal::ZERO {
            row["loss_unused"] = json!(loss_unused);
        }
        out.errors.push(row);
    }
    Ok(out)
}

/// The extra Payable Tax (Executive Regulation of the Tax Procedures Law, Art. 10(1)) of an error raising the Taxable
/// Income of the filed Corporate Tax return of period `p` from `before` to `after`: its tax on the increase, worked out
/// again as a disclosure does (losses included), less the credits it had left (foreign tax, R&D carried: those that
/// reach it now, `ct_carried_in`, when a disclosure of an earlier return changed them), plus the R&D
/// credit later filed returns then used beyond what is left (their tax rises by as much) that they did not already lack
/// without the error (an earlier disclosure's shortfall stays that disclosure's matter).
async fn ct_error_impact(
    st: &AppState,
    ctx: &CompanyCtx,
    p: Period,
    before: &corporate_tax::Result,
    after: &corporate_tax::Result,
) -> AppResult<Decimal> {
    let later = async |r: &corporate_tax::Result| -> AppResult<Decimal> {
        let short = crate::disclosures::rd_overused(st, ctx, p.start, &json!({ "ct_result": r }), None).await?;
        Ok(short.iter().map(|(_, a)| *a).sum())
    };
    let short = (later(after).await? - later(before).await?).max(Decimal::ZERO);
    Ok(round2(after.payable - before.payable + short))
}

/// A period's R&D Tax Credit input: the credits carried in and the claim on the company's pre-approved projects only;
/// returns the others.
fn rd_claim(input: &mut corporate_tax::Input, carried: &corporate_tax::RdCarry, approved: &[Uuid]) -> Vec<String> {
    input.rd_carried = carried.clone();
    let Some(c) = &mut input.rd else { return Vec::new() };
    let (kept, dropped) = std::mem::take(&mut c.projects).into_iter().partition(|p| approved.contains(&p.project_id));
    c.projects = kept;
    dropped.iter().map(|p: &corporate_tax::RdSpend| p.project_id.to_string()).collect()
}

/// The approved figures later periods carry a Corporate Tax return's pools from: none for one approved with an R&D claim
/// but neither sent nor filed by its due date, which the FTA no longer considers (CD 215/2025 Art. 9(3)): worked out
/// again as an open return is, its claim is late unless the FTA accepted it.
fn carried_from(past: &Ctx) -> Option<&Value> {
    let late = past.status == "approved" && rd_claim_in_time(past, today()).is_err();
    past.data.approved.as_ref().filter(|_| !late).map(|a| &a.figures)
}

/// A Corporate Tax result from a return's approved figures (or a disclosure's). One kept before `continuity_failed` was
/// recorded takes it from the return's answer, which alone decided when nothing was carried in (`register_cut`).
pub(crate) fn ct_result(figures: &Value) -> Option<corporate_tax::Result> {
    let mut r = corporate_tax::Result::deserialize(&figures["ct_result"]).ok()?;
    if figures["ct_result"].get("continuity_failed").is_none() {
        r.continuity_failed = r.taxable_person && figures["inputs"]["loss_continuity"] == json!(false);
    }
    // One kept before results had the turnover takes it from the return's answer, and a disclosure's moves it by what it
    // changed the revenue: the revenue of each basis stays the return's (`disclosures::ct_corrected`).
    if r.turnover.is_none() && figures["entity"] == "natural_person" {
        let amount = |v: &Value| v.as_str().and_then(|x| x.parse::<Decimal>().ok());
        let own = if r.basis == corporate_tax::Basis::Cash { "revenue_cash" } else { "revenue_accrual" };
        let change = amount(&figures[own]).map_or(Decimal::ZERO, |filed| r.revenue - filed);
        r.turnover = amount(&figures["inputs"]["turnover"]).map(|declared| declared + change);
    }
    Some(r)
}

/// The losses and R&D credits the filed Corporate Tax return starting `start` carries in now, when a submitted disclosure
/// of an earlier return changed them: the oldest such disclosure's corrected result passed through the returns approved
/// or filed after it (`corporate_tax::losses_through`, `rd_through`), as `ct_figures` replays them; a period between that
/// is neither approved nor filed here is worked out again from its books as its own return would (`ct_replay`). `None`
/// without one: the return's own as filed.
pub(crate) async fn ct_carried_in(
    st: &AppState,
    ctx: &CompanyCtx,
    start: Date,
) -> AppResult<Option<crate::disclosures::Carried>> {
    ct_carried_with(st, ctx, &ct_disclosed(st, ctx, None).await?, start).await
}

/// The Tax Losses the company's own latest Corporate Tax return marked filed for a period ending before `before`
/// carries forward, as the submitted disclosures of it or of an earlier return left them (`ct_carried_with`, as
/// `ct_carried_in` reads them), with its period: what it would declare as pre-grouping losses on joining a Tax Group
/// that day (CT Law Art. 37, 42(3)).
pub(crate) async fn ct_losses_left(
    st: &AppState,
    ctx: &CompanyCtx,
    before: Date,
) -> AppResult<Option<(Period, Decimal)>> {
    let row: Option<(Date, Date, Date)> = sqlx::query_as(
        "SELECT period_start, period_end, due_date FROM filings WHERE company_id = $1 AND kind = 'ct' \
         AND status = 'filed' AND period_end < $2 ORDER BY period_start DESC LIMIT 1",
    )
    .bind(ctx.id)
    .bind(before)
    .fetch_optional(&st.db)
    .await?;
    let Some((start, end, due)) = row else { return Ok(None) };
    let p = Period { start, end, due };
    let disclosed = ct_disclosed(st, ctx, None).await?;
    if let Some(after) = end.next_day()
        && let Some(carried) = ct_carried_with(st, ctx, &disclosed, after).await?
    {
        return Ok(Some((p, round2(carried.losses.iter().map(|b| b.amount).sum()))));
    }
    let filed = load(st, ctx, "ct", p).await?;
    let figures = filed.data.approved.as_ref().map(|a| &a.figures);
    Ok(figures.and_then(ct_result).map(|r| (p, round2(r.losses_after.iter().map(|b| b.amount).sum()))))
}

/// The figures of the submitted Corporate Tax disclosures by period, the last one of each (but `except`).
pub(crate) async fn ct_disclosed(
    st: &AppState,
    ctx: &CompanyCtx,
    except: Option<Uuid>,
) -> AppResult<BTreeMap<Date, Value>> {
    // In submission order: the last one of a period wins.
    Ok(crate::disclosures::load_all(st, ctx)
        .await?
        .into_iter()
        .filter(|d| d.kind == "ct" && d.status == "submitted" && Some(d.id) != except)
        .filter_map(|d| Some((d.period_start, d.data.figures?)))
        .collect())
}

/// CT Law Art. 37(1), (4). Insert a migrated balance once, at the first period
/// after it arose. An actual loss from that same period takes precedence over an
/// opening balance. An early snapshot may itself contain a future opening loss. Returns the dates of losses carried
/// from before the first Tax Period, which no return may use (Art. 37(3)(a)-(b); 42(5) for a Tax Group's).
fn bring_losses_forward(
    s: &Settings,
    losses: &mut Vec<corporate_tax::LossBlock>,
    profile: &corporate_tax::Profile,
    previous: Option<Date>,
    start: Date,
) -> Vec<Date> {
    let valid = |end| corporate_tax::valid_loss_origin(profile.entity, s.ct_first, end);
    // The first day of Corporate Tax stands for an unknown date (`corporate_tax::brought_in`), not for a loss of that day.
    let known = |end| valid(end) || end == corporate_tax::sbr_window().0;
    let invalid = losses.iter().map(|b| b.origin_end).filter(|end| !known(*end)).collect();
    losses.retain(|b| b.origin_end < start && known(b.origin_end));
    let known = losses.len();
    for block in &profile.opening_losses {
        if valid(block.origin_end)
            && block.origin_end < start
            && previous.is_none_or(|d| d <= block.origin_end)
            && !losses[..known].iter().any(|b| b.origin_end == block.origin_end)
        {
            losses.push(block.clone());
        }
    }
    invalid
}

/// `ct_carried_in` from the disclosures' figures `corrected` (`ct_disclosed`, with one not submitted yet among them).
pub(crate) async fn ct_carried_with(
    st: &AppState,
    ctx: &CompanyCtx,
    corrected: &BTreeMap<Date, Value>,
    start: Date,
) -> AppResult<Option<crate::disclosures::Carried>> {
    let groups = crate::tax_group::memberships(st, ctx).await?;
    let group_disclosed = groups.iter().any(|g| g.has_disclosure_before(start));
    let first_own = corrected.range(..start).next().and_then(|(p, f)| Some((*p, ct_result(f)?)));
    let disclosed = first_own.is_some() || group_disclosed;
    // Sales of an earlier period entered in the return of this period or a later one: they end this period's relief too
    // (MD 73/2023 Art. 2). `ct_replay` reads those of the returns before it.
    let mut sales = stored_ct_errors(st, ctx, start, |_, _| true).await?;
    sales.retain(|x| {
        x.revenue.is_some_and(|r| r > Decimal::ZERO)
            && v::parse_date(&x.period).is_some_and(|d| d < start && !corrected.contains_key(&d))
    });
    if !disclosed && sales.is_empty() {
        return Ok(None);
    }
    let s = require_settings(st, ctx).await?;
    let profile = corporate_tax::load_profile(st, ctx).await?;
    let replay = async || -> AppResult<Option<crate::disclosures::Carried>> {
        let books = ledger::Books::load(st, ctx).await?;
        let rd_projects: Vec<Uuid> = crate::projects::load_projects(st, ctx)
            .await?
            .into_iter()
            .filter(|p| p.data.rd.is_some())
            .map(|p| p.id)
            .collect();
        let derived = qfzp_postings(&profile, &books);
        let all = (&s, &profile, &books, &derived);
        let mut r = Box::pin(ct_replay(st, ctx, all, corrected, &rd_projects, start)).await?;
        correct_prior_sales(&mut r.prior, &sales, false, corrected);
        Ok(Some(crate::disclosures::Carried {
            losses: r.losses,
            rd: r.rd,
            interest: r.interest,
            prior_high: Some(corporate_tax::prior_above_limit(&r.prior, start)),
        }))
    };
    if group_disclosed || !sales.is_empty() {
        // Without a disclosure the filed return stands, unless those sales end its relief.
        return Ok(replay().await?.filter(|c| disclosed || c.prior_high == Some(true)));
    }
    let (first, r) = first_own.expect("checked");
    let mut q = ct_period(&s, first);
    if crate::tax_group::covering(&groups, q.start, q.end).is_some() {
        return replay().await;
    }
    // Only the first corrected period can vouch for the history preceding it.
    // Later snapshots may still reflect a breach that has since been reversed.
    let limit = Decimal::from(corporate_tax::SMALL_BUSINESS_LIMIT);
    let mut high = r.relief_revenue() > limit
        || r.sbr_blockers.iter().any(|b| b == "earlier_period_above_limit")
        || corporate_tax::prior_above_limit(&profile.history, first);
    let mut carried = crate::disclosures::Carried {
        losses: r.handed_on(),
        rd: r.rd_after,
        interest: r.interest_after,
        prior_high: Some(high),
    };
    while let Some(next) = q.end.next_day().filter(|d| *d < start) {
        bring_losses_forward(&s, &mut carried.losses, &profile, Some(q.start), next);
        q = ct_period(&s, next);
        if crate::tax_group::covering(&groups, q.start, q.end).is_some() {
            return replay().await;
        }
        let past = load(st, ctx, "ct", q).await?;
        let figures = corrected.get(&q.start).or(carried_from(&past));
        let Some(r) = figures.and_then(ct_result) else {
            return replay().await;
        };
        if past.data.ct_errors.iter().any(|x| x.revenue.is_some_and(|v| v > Decimal::ZERO)) {
            return replay().await;
        }
        high |= r.relief_revenue() > limit
            || (!corrected.contains_key(&q.start)
                && profile.history.iter().any(|h| h.start == q.start && h.revenue > limit));
        carried.prior_high = Some(high);
        carried.losses = corporate_tax::losses_through(&r, &carried.losses, q.end).0;
        carried.rd = corporate_tax::rd_through(&r, &carried.rd, q.end);
        carried.interest = corporate_tax::interest_through(&r, &carried.interest, q.end).0;
    }
    bring_losses_forward(&s, &mut carried.losses, &profile, Some(q.start), start);
    Ok((q.end.next_day() == Some(start)).then_some(carried))
}

/// A Tax Period's return for where a document's transfer pricing belongs (`schedule_period`).
struct Holder {
    period: Period,
    /// On the cash basis, or meant to be.
    cash: bool,
    /// Approved or filed: the documents recognised early that it holds (`Schedule::across`), `None` inside for one
    /// approved before returns said so. Open: `None`.
    kept: Option<Option<Vec<Uuid>>>,
}

/// The period whose schedule holds document `id`, billed in the one starting `billed` and recognised by the books from
/// `from` on (accrual basis, either basis): the first open return that recognises it, but a return approved with it keeps
/// it, and one approved without it leaves it to a later one. `returns`: oldest first.
fn schedule_period(id: Uuid, from: (Date, Date), billed: Date, returns: &[Holder]) -> Date {
    let mut open = None;
    for r in returns.iter().filter(|r| r.period.end >= from.1 && r.period.start <= billed) {
        let start = r.period.start;
        match &r.kept {
            Some(Some(held)) if held.contains(&id) => return start,
            Some(None) if start == billed => return start,
            None if (if r.cash { from.1 } else { from.0 }) <= r.period.end => open = open.or(Some(start)),
            _ => {}
        }
    }
    open.unwrap_or(billed)
}

/// The documents of a Tax Period's transfer pricing schedule: those billed in it, and those billed later whose cost or
/// income it recognises first (a service of December invoiced in January), each document in one schedule. The market
/// value is recorded there, and the periods after it take the document's share from it (`Gaps`). With no `parties` tagged
/// there is no schedule to share out.
async fn tp_inputs(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settings,
    profile: &corporate_tax::Profile,
    parties: &[transfer_pricing::Party],
    p: &Period,
) -> AppResult<Inputs> {
    let mut inp = Box::pin(inputs(st, ctx, p, ct_document)).await?;
    if parties.is_empty() {
        return Ok(inp);
    }
    let mut later = expenses::load_range(st, ctx, Some(p.end + Duration::days(1)), None).await?;
    later.retain(|e| e.imported.is_none());
    let period = |day: Date| ct_period(s, day);
    let sales = inp.invoices.iter().chain(&inp.others).map(|x| (x.id, ledger::sale_from(x), tax_date(x)));
    let purchases = inp.expenses.iter().chain(&later);
    let purchases = purchases.map(|e| (e.id, ledger::purchase_from(e), e.data.tax_point()));
    let early: Vec<(Uuid, (Date, Date), Date)> = sales
        .chain(purchases)
        .filter_map(|(id, from, billed)| Some((id, from?, period(billed.filter(|d| *d >= p.start)?).start)))
        .filter(|(_, from, billed)| from.1 < *billed)
        .collect();
    let Some(last) = early.iter().map(|x| x.2).max() else { return Ok(inp) };
    let groups = crate::tax_group::memberships(st, ctx).await?;
    let mut returns = Vec::new();
    for q in earlier_periods(s, profile, last).into_iter().chain([period(last)]) {
        let past = load(st, ctx, "ct", q).await?;
        let held = |a: &Value| Option::<Vec<Uuid>>::deserialize(&a["transfer_pricing"]["across"]).ok().flatten();
        let of_group = groups.iter().find_map(|g| g.tp_across(q.start)).map(Some);
        returns.push(Holder {
            period: q,
            cash: past.data.ct.basis.unwrap_or(profile.basis) == corporate_tax::Basis::Cash,
            kept: of_group.or_else(|| frozen_figures(&past).map(held)),
        });
    }
    let here: std::collections::HashMap<Uuid, bool> = early
        .into_iter()
        .map(|(id, from, billed)| (id, schedule_period(id, from, billed, &returns) == p.start))
        .collect();
    let stays = |id: &Uuid| here.get(id).copied().unwrap_or(true);
    let joins = |id: &Uuid| here.get(id).copied().unwrap_or(false);
    inp.invoices.retain(|x| stays(&x.id));
    inp.invoices.extend(std::mem::take(&mut inp.others).into_iter().filter(|x| joins(&x.id)));
    inp.expenses.retain(|e| stays(&e.id));
    inp.expenses.extend(later.into_iter().filter(|e| joins(&e.id)));
    inp.across = here.into_iter().filter_map(|(id, here)| here.then_some(id)).collect();
    inp.across.sort_unstable();
    Ok(inp)
}

/// A Tax Period's transfer pricing schedule from its documents (`inp`) and what its return recorded of each row, with
/// what the rows put on their documents (`transfer_pricing::Gaps`; `earlier`: the documents of the periods before): it
/// raises Taxable Income and, under Art. 34(1), reduces it. With no Market Value limit on payments to Connected Persons
/// (Art. 36(6)) their add-back goes: whether one was dropped. Then the documents whose counterparty needs confirmation.
fn transfer_pricing_of(
    profile: &corporate_tax::Profile,
    inp: &Inputs,
    data: &FilingData,
    earlier: &transfer_pricing::Gaps,
    adjustments: &mut BTreeMap<String, Decimal>,
) -> (transfer_pricing::Schedule, transfer_pricing::Gaps, bool, Vec<Uuid>) {
    let parties = &profile.related_parties;
    let (txns, ambiguous) =
        transfer_pricing::collect_checked(parties, &inp.invoices, &inp.expenses, &data.tp_overrides, &data.tp_manual);
    // One approved before returns named their early documents is worked out as it was then.
    let older = data.approved.as_ref().is_some_and(|a| a.figures["transfer_pricing"]["across"].is_null());
    let mut tp = transfer_pricing::schedule_as(parties, &txns, &data.tp_values, older);
    if !older {
        let mut across = inp.across.clone();
        across.retain(|id| txns.iter().any(|t| t.id == Some(*id)));
        tp.across = Some(across);
    }
    let mut dropped = false;
    if profile.connected_limit_exempt() {
        tp.without_connected_limit();
        dropped = adjustments.remove("connected_excess").is_some_and(|x| !x.is_zero());
    }
    let mut gaps = transfer_pricing::gaps(&tp, &txns);
    if data.approved.as_ref().is_some_and(|a| tp_at_once(&a.figures)) {
        gaps = gaps.at_once(&tp);
    } else {
        gaps.extend(earlier);
    }
    (tp, gaps, dropped, ambiguous)
}

/// A return approved when the whole difference of its documents was taxed in it (`Schedule::applied`).
fn tp_at_once(figures: &Value) -> bool {
    figures["transfer_pricing"]["applied"].is_null()
}

/// The return approved with `figures`, standing at `now` after its disclosures, taxed the whole difference of its
/// documents. One under Small Business Relief, or of no Taxable Person, taxed none of it.
fn taxed_at_once(figures: &Value, now: &Value) -> bool {
    tp_at_once(figures) && ct_result(now).is_none_or(|r| !r.sbr_applied && r.taxable_person)
}

/// What the values recorded in the return `past` put on its documents, for the periods after it that deduct their costs
/// or earn their income: nothing to add when a return already taxed the whole difference (`Gaps::taxed`). `removed`: the
/// documents a Tax Group eliminates.
async fn tp_carried(
    st: &AppState,
    ctx: &CompanyCtx,
    profile: &corporate_tax::Profile,
    past: &Ctx,
    groups: &[crate::tax_group::Membership],
    corrected: &BTreeMap<Date, Value>,
    removed: impl Fn(Uuid) -> bool,
) -> AppResult<transfer_pricing::Gaps> {
    if past.data.tp_values.is_empty() {
        return Ok(Default::default());
    }
    let q = past.period;
    let approved = past.data.approved.as_ref().map(|a| &a.figures);
    let taxed = match crate::tax_group::covering(groups, q.start, q.end) {
        Some(g) => g.taxed_at_once(q.start),
        None => approved.is_some_and(|a| taxed_at_once(a, corrected.get(&q.start).unwrap_or(a))),
    };
    // The rows as the return showed them: a purchase reversed since leaves the others their share.
    let shown = approved
        .and_then(|a| transfer_pricing::Schedule::deserialize(&a["transfer_pricing"]).ok())
        .filter(|s| !s.parties.is_empty());
    let parties = shown.as_ref().map_or(&profile.related_parties, |s| &s.parties);
    let s = require_settings(st, ctx).await?;
    let inp = Box::pin(tp_inputs(st, ctx, &s, profile, parties, &q)).await?;
    let data = &past.data;
    // shortcut: a company that left a Tax Group reads its shares with the group's own documents in the rows; pass
    // `removed` for it once a member's return can hold values of both.
    let mut txns =
        transfer_pricing::collect(parties, &inp.invoices, &inp.expenses, &data.tp_overrides, &data.tp_manual);
    txns.retain(|t| !t.id.is_some_and(&removed));
    let schedule = match shown {
        Some(s) => s,
        None => {
            let mut tp = transfer_pricing::schedule(parties, &txns, &data.tp_values);
            if profile.connected_limit_exempt() {
                tp.without_connected_limit();
            }
            tp
        }
    };
    let gaps = transfer_pricing::gaps(&schedule, &txns);
    Ok(if taxed { gaps.taxed() } else { gaps })
}

/// `tp_carried` of every Tax Period before `before`.
async fn tp_carried_into(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settings,
    profile: &corporate_tax::Profile,
    before: Date,
    removed: impl Fn(Uuid) -> bool,
) -> AppResult<transfer_pricing::Gaps> {
    let mut out = transfer_pricing::Gaps::default();
    let mut read = None;
    for q in earlier_periods(s, profile, before) {
        let past = load(st, ctx, "ct", q).await?;
        if past.data.tp_values.is_empty() {
            continue;
        }
        if read.is_none() {
            read = Some((crate::tax_group::memberships(st, ctx).await?, ct_disclosed(st, ctx, None).await?));
        }
        let (groups, corrected) = read.as_ref().expect("read above");
        out.extend(&tp_carried(st, ctx, profile, &past, groups, corrected, &removed).await?);
    }
    Ok(out)
}

type FreeZonePeriod = (qfzp::Result, Vec<qfzp::Line>);

/// CT Law Art. 18(2), MD 229/2025 Art. 5(2). Determine the effective status before computing
/// interest, losses, relief and credits, both on the current return and when replaying an open one.
fn ct_compute(
    s: &Settings,
    p: &Period,
    earlier: &[Period],
    data: &FilingData,
    lines: impl FnOnce(corporate_tax::Basis) -> Vec<qfzp::Line>,
    input: &mut corporate_tax::Input,
    failed: &mut Vec<Option<&'static str>>,
) -> (corporate_tax::Result, Option<FreeZonePeriod>) {
    // Art. 38(1)(d): held from the start of the Tax Period in which the loss arose. Held since the first Tax Period,
    // it was whatever period that is (`Input::undated`).
    let first = next_ct_start(s, corporate_tax::sbr_window().0);
    for t in &mut input.losses_transferred {
        t.from = t.from.map(|day| next_ct_start(s, day)).filter(|d| input.undated.is_empty() || *d > first);
    }
    if !input.qualifying_free_zone {
        return (corporate_tax::compute(input), None);
    }
    let lines = lines(corporate_tax::compute_basis(input));
    let mut q = qfzp::revenue(&lines, &data.ct.ip_assets);
    failed.push(qfzp_failure(q.de_minimis_met, &data.ct));
    let result = if let Some((i, why)) = qfzp::lost(failed) {
        let from = earlier.get(i).map_or(p.start, |x| x.start);
        let mut until = ct_period(s, from);
        for _ in 0..4 {
            until = ct_period(s, until.end.next_day().unwrap_or(until.end));
        }
        q.lose(from, why, until.end);
        input.qualifying_free_zone = false;
        let r = corporate_tax::compute(input);
        q.taxable_income = r.taxable_income;
        r
    } else {
        corporate_tax::compute_period(input, Some((&mut q, &data.adjustments)))
    };
    if !result.taxable_person {
        if let Some(reason) = failed.last_mut() {
            *reason = None;
        }
        return (result, None);
    }
    (result, Some((q, lines)))
}

/// A Qualifying Free Zone Person's revenue is classified in every period worked out: its postings derived once per basis
/// (accrual, cash); none for anyone else.
fn qfzp_postings(profile: &corporate_tax::Profile, books: &ledger::Books) -> [Vec<ledger::Posting>; 2] {
    if profile.qualifying_free_zone {
        [books.postings(ledger::Basis::Accrual), books.postings(ledger::Basis::Cash)]
    } else {
        Default::default()
    }
}

/// What the Tax Periods before `before` carry into it (`ct_replay`), oldest first.
struct Replay {
    earlier: Vec<Period>,
    basis: corporate_tax::BasisHistory,
    losses: Vec<corporate_tax::LossBlock>,
    prior: Vec<corporate_tax::PriorPeriod>,
    interest: Vec<corporate_tax::InterestBlock>,
    rd: corporate_tax::RdCarry,
    /// A Qualifying Free Zone Person: why each Tax Period failed a condition, if it did (`qfzp::lost`).
    failed: Vec<Option<&'static str>>,
    /// Open years of a natural person without a turnover that affect losses, credits or the relief threshold.
    missing_turnover: Vec<String>,
    /// All its open years without a turnover: a change of basis takes their timing differences.
    unconfirmed_years: Vec<String>,
    /// The dates of carried losses left out (`bring_losses_forward`).
    invalid_losses: Vec<Date>,
    /// The dates standing for losses out of a Tax Group whose own Tax Periods are not known
    /// (`tax_group::Membership::carry_out_from`).
    undated: Vec<Date>,
    /// Approved or filed periods whose losses no longer add up with what is carried into them now.
    losses_changed: Vec<String>,
    interest_changed: Vec<String>,
    /// Approved or filed periods with Small Business Relief.
    relief: Vec<Date>,
    /// The Tax Groups the company is or was in.
    groups: Vec<crate::tax_group::Membership>,
    /// The documents of those periods compared with their market value (`tp_carried`).
    gaps: transfer_pricing::Gaps,
    /// Impairments deducted before their holding qualified, still to take back (Art. 23(6)(b)).
    deducted: crate::participations::Deducted,
    /// Approved or filed periods that exempted income those had to leave taxed.
    impairment_missed: Vec<Date>,
}

/// Passes the impairments `deducted` before their holding qualified (Art. 23(6)(b)) through the return `past`, as `kept`
/// (its figures approved, or corrected by a disclosure) or worked out: whether what was kept exempts income that had to
/// be taxed. `others`: the holdings of the other members of its Tax Group. `asked`: the holdings whose impairment
/// joins `deducted` though the realisation basis may have left it out; all of them where its accounts `changed` since.
#[allow(clippy::too_many_arguments)]
fn pass_impairments(
    books: &ledger::Books,
    profile: &corporate_tax::Profile,
    others: &[&crate::participations::Participation],
    past: &Ctx,
    kept: Option<&Value>,
    deducted: &mut crate::participations::Deducted,
    changed: bool,
    asked: &mut Vec<Uuid>,
) -> bool {
    use crate::participations::{Line, recapture};
    let mut lines: Vec<Line> = match kept {
        Some(figures) => Vec::deserialize(&figures["participations"]["lines"]).unwrap_or_default(),
        None => {
            let (p, income) = (&past.period, &past.data.ct.participation_income);
            corporate_tax::participation_lines(books, profile, others, (p.start, p.end), income, deducted).0
        }
    };
    let unsure = |l: &&Line| l.kind == "impairment" && !l.exempt && !l.election && (l.unmatched || changed);
    asked.extend(lines.iter().filter(unsure).map(|l| l.participation));
    recapture(&mut lines, deducted, true)
}

/// The impairments of a Tax Group member's holdings deducted before the period starting `before` and not yet taken back
/// (`pass_impairments`): on its own until its stay began on `since`, from then on with the election of the group and the
/// holdings of the other members in each of its periods (`group`). And the holdings the user is asked about
/// (`pass_impairments`; `changed`: the accounts of the group's election are not those of a filed period's return).
/// shortcut: a member that left since and is out of the user's reach is left out, keep the balances with the filed return
/// if holdings that qualify only together with one appear in practice.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn impairments_into(
    st: &AppState,
    ctx: &CompanyCtx,
    books: &ledger::Books,
    profile: &corporate_tax::Profile,
    group: impl Fn(&Period) -> (corporate_tax::Profile, Vec<crate::participations::Participation>),
    changed: impl Fn(&Period) -> bool,
    since: Date,
    before: Date,
) -> AppResult<(crate::participations::Deducted, Vec<Uuid>)> {
    let (mut out, mut asked) = (crate::participations::Deducted::new(), Vec::new());
    if profile.participations.is_empty() {
        return Ok((out, asked));
    }
    let s = require_settings(st, ctx).await?;
    let corrected = ct_disclosed(st, ctx, None).await?;
    for q in earlier_periods(&s, profile, before) {
        let past = load(st, ctx, "ct", q).await?;
        if q.start >= since {
            let (profile, others) = group(&q);
            let others = others.iter().collect::<Vec<_>>();
            pass_impairments(books, &profile, &others, &past, None, &mut out, changed(&q), &mut asked);
            continue;
        }
        let kept = corrected.get(&q.start).or(carried_from(&past));
        // Small Business Relief deducts and exempts nothing (Art. 21(2)).
        if !kept.and_then(ct_result).map_or(past.data.sbr_elected, |r| r.sbr_applied || !r.taxable_person) {
            pass_impairments(books, profile, &[], &past, kept, &mut out, false, &mut asked);
        }
    }
    asked.retain(|id| out.get(id).is_some_and(|left| *left > Decimal::ZERO));
    Ok((out, asked))
}

/// What a company joining a Tax Group on `since` has earned or spent by then and its returns on the cash basis have not
/// taxed yet: the group's first period with it takes it in, as a change to the accrual basis does (CT Law Art. 20(6)).
pub(crate) async fn joins_from_cash(
    st: &AppState,
    ctx: &CompanyCtx,
    books: &ledger::Books,
    profile: &corporate_tax::Profile,
    since: Date,
) -> AppResult<Decimal> {
    let s = require_settings(st, ctx).await?;
    let Some(last) = earlier_periods(&s, profile, since).last().copied() else { return Ok(Decimal::ZERO) };
    let past = load(st, ctx, "ct", last).await?;
    let basis = carried_from(&past).and_then(ct_result).map(|r| r.basis).or(past.data.ct.basis);
    if basis.unwrap_or(profile.basis) != corporate_tax::Basis::Cash {
        return Ok(Decimal::ZERO);
    }
    let corrected = ct_disclosed(st, ctx, None).await?;
    let derived = qfzp_postings(profile, books);
    let replay = Box::pin(ct_replay(st, ctx, (&s, profile, books, &derived), &corrected, &[], since)).await?;
    Ok(replay.basis.accrual_brought_in())
}

/// Every Tax Period before `before`, oldest first, back to the first one (none before CT started): a loss is kept
/// however old (Art. 37), and the revenue of each counts for Small Business Relief. An approved or filed one (or one a
/// submitted disclosure corrected, `corrected`) carries its snapshot's pools forward (`carried_from`: not one whose R&D
/// claim was not sent by its due date); the others are worked out again
/// as their own return works them out (`ct_figures`): from the books (`derived`: a Qualifying Free Zone Person's
/// postings by basis), with their errors of earlier periods, their transfer pricing adjustments from their documents and
/// a Qualifying Free Zone Person's 0%/9% tax. A period a Tax Group's return covers (`tax_group::covering`) is the
/// group's (CT Law Art. 40(4)): its losses stay with the group, and after each stay the company carries on with what it
/// takes out of the group (`tax_group::Membership::carry_out`, Art. 42(6)-(7)). Its revenue and accounting basis count on.
async fn ct_replay(
    st: &AppState,
    ctx: &CompanyCtx,
    (s, profile, books, derived): (&Settings, &corporate_tax::Profile, &ledger::Books, &[Vec<ledger::Posting>; 2]),
    corrected: &BTreeMap<Date, Value>,
    rd_projects: &[Uuid],
    before: Date,
) -> AppResult<Replay> {
    let postings = |b: corporate_tax::Basis| &derived[usize::from(b == corporate_tax::Basis::Cash)];
    let earlier = earlier_periods(s, profile, before);
    let groups = crate::tax_group::memberships(st, ctx).await?;
    let mut losses = Vec::new();
    let mut previous = None;
    let mut basis = corporate_tax::BasisHistory::default();
    let mut prior = profile.history.clone();
    let mut interest: Vec<corporate_tax::InterestBlock> = Vec::new();
    let mut rd = corporate_tax::RdCarry::default();
    let (mut missing_turnover, mut unconfirmed_years, mut invalid_losses) = (Vec::new(), Vec::new(), Vec::new());
    let (mut failed, mut losses_changed) = (Vec::new(), Vec::new());
    let mut interest_changed = Vec::new();
    let mut relief = Vec::new();
    let mut gaps = transfer_pricing::Gaps::default();
    let (mut deducted, mut impairment_missed) = (crate::participations::Deducted::new(), Vec::new());
    // The group of the period before and that period's last day: a stay ends where the next period is not that group's.
    let mut stay: Option<(&crate::tax_group::Membership, Date)> = None;
    // The losses the company had when that stay began.
    let mut brought: Vec<corporate_tax::LossBlock> = Vec::new();
    let mut undated = Vec::new();
    let left = |g: &crate::tax_group::Membership, q: &Period| {
        !crate::tax_group::covering(&groups, q.start, q.end).is_some_and(|n| std::ptr::eq(n, g))
    };
    for (i, q) in earlier.iter().enumerate() {
        let q = *q;
        let begins = stay.is_none_or(|(g, _)| left(g, &q));
        if let Some((g, until)) = stay.filter(|(g, _)| left(g, &q)) {
            let ((l, int, r, lc, ic), day) = g.carry_out_from(until, &brought);
            (losses, interest, rd) = (l, int, r);
            losses_changed.extend(lc);
            interest_changed.extend(ic);
            undated.extend(day);
        }
        stay = crate::tax_group::covering(&groups, q.start, q.end).map(|g| (g, g.stay_end_for(q.start, q.end)));
        if stay.is_some() {
            if begins {
                brought = losses.clone();
                bring_losses_forward(s, &mut brought, profile, previous, q.start);
            }
            previous = Some(q.start);
            if profile.qualifying_free_zone {
                failed.push(None); // kept in step with `earlier` (`qfzp::lost`)
            }
            let past = load(st, ctx, "ct", q).await?;
            gaps.extend(&tp_carried(st, ctx, profile, &past, &groups, corrected, |_| false).await?);
            pass_impairments(books, profile, &[], &past, None, &mut deducted, false, &mut Vec::new());
            // Its revenue ends the relief like that of any earlier Tax Period (Art. 21(1)(a)); before the group's return
            // is marked filed, only its own books say it.
            let revenue = stay.and_then(|(g, _)| g.revenue_in(q.start)).unwrap_or_else(|| {
                let pl = books.profit_and_loss(q.start, q.end, ledger::Basis::Accrual);
                round2(pl.income_accrual_basis + pl.disposal_proceeds)
            });
            prior.push(corporate_tax::PriorPeriod { start: q.start, end: q.end, revenue });
            // A Tax Group is on the accrual basis: the history goes on through it, and on into the company's own periods.
            // shortcut: gains the group's realisation basis left out are read as taxed there; take them from the group's
            // return once a member under that election moves to the cash basis.
            basis.bring_forward(&corporate_tax::Result::default(), books, profile, q.start, q.end);
            basis.grouped = true;
            continue;
        }
        invalid_losses.extend(bring_losses_forward(s, &mut losses, profile, previous, q.start));
        previous = Some(q.start);
        let past = load(st, ctx, "ct", q).await?;
        correct_prior_sales(&mut prior, &past.data.ct_errors, past.status == "filed", corrected);
        let approved = carried_from(&past);
        let snapshot = corrected.get(&q.start).or(approved).and_then(ct_result);
        let filed = snapshot.is_some();
        if snapshot.as_ref().is_some_and(|r| r.sbr_applied) {
            relief.push(q.start);
        }
        let result: corporate_tax::Result = match snapshot {
            Some(r) => r,
            None => {
                let first = s.ct_irregular(q.start);
                // Its errors of earlier periods (return fields 9.5.1-9.5.4) and its transfer pricing adjustments, as its
                // own return adds them.
                let mut adj = past.data.adjustments.clone();
                let errors = ct_corrections(st, ctx, s, corrected, &past, false).await?.total;
                if !errors.is_zero() {
                    adj.insert("prior_period_errors".into(), errors);
                }
                let documents = Box::pin(tp_inputs(st, ctx, s, profile, &profile.related_parties, &q)).await?;
                let own = transfer_pricing_of(profile, &documents, &past.data, &gaps, &mut adj).1;
                let (mut input, _) = corporate_tax::period_input(
                    books,
                    profile,
                    &[],
                    q.start,
                    q.end,
                    first,
                    &basis.choices(&past.data.ct),
                    &adj,
                    own.clone(),
                    &deducted,
                    past.data.sbr_elected,
                    losses.clone(),
                    prior.clone(),
                    interest.clone(),
                );
                basis.apply(&mut input);
                if past.data.ct.loss_continuity.is_none() && !profile.listed {
                    input.continuity_cut = register_cut(st, ctx, s, profile, &q).await?.1;
                }
                rd_claim(&mut input, &rd, rd_projects);
                // Not approved yet, it is submitted today at the earliest, as this period's (CD 215/2025 Art. 9(3)).
                input.rd_late = today() > q.due;
                input.undated.clone_from(&undated);
                let (r, _) = ct_compute(
                    s,
                    &q,
                    &earlier[..i],
                    &past.data,
                    |basis| qfzp_lines(books, postings(basis), &q, profile, &past.data.qfzp_overrides, &own),
                    &mut input,
                    &mut failed,
                );
                r
            }
        };
        gaps.extend(&tp_carried(st, ctx, profile, &past, &groups, corrected, |_| false).await?);
        // Small Business Relief deducts and exempts nothing (Art. 21(2)).
        if result.taxable_person && !result.sbr_applied {
            let kept = corrected.get(&q.start).or(approved);
            if pass_impairments(books, profile, &[], &past, kept, &mut deducted, false, &mut Vec::new())
                && !corrected.contains_key(&q.start)
            {
                impairment_missed.push(q.start);
            }
        }
        // CD 49/2023 Art. 2 and CT Law Art. 37(3): an unconfirmed year cannot
        // supply or absorb tax losses. Keep the existing pool until turnover is known.
        let unconfirmed = !filed && result.warnings.iter().any(|w| w == "natural_person_turnover_missing");
        if unconfirmed
            && (result.loss_created > Decimal::ZERO
                || result.losses_used > Decimal::ZERO
                || result.revenue > Decimal::from(corporate_tax::SMALL_BUSINESS_LIMIT)
                || result.basis_change.is_some()
                || result.rd_after != rd)
        {
            missing_turnover.push(q.start.to_string());
        }
        if unconfirmed {
            unconfirmed_years.push(q.start.to_string());
        }
        if profile.qualifying_free_zone && filed {
            // ct_compute recorded open periods. Filed periods keep their approved answers.
            failed.push(match approved {
                Some(a) if a["qfzp"].is_object() => {
                    let inputs: corporate_tax::PeriodInputs =
                        serde_json::from_value(a["inputs"].clone()).unwrap_or_default();
                    qfzp_failure(a["qfzp"]["de_minimis_met"].as_bool().unwrap_or(true), &inputs)
                }
                _ => None,
            });
        }
        // A filed period keeps the credit it used; what a disclosure of an earlier one changed since passes through
        // it. The oldest one replayed hands on its own snapshot: what it carried in is not replayed.
        if !unconfirmed {
            rd = if filed && i > 0 { corporate_tax::rd_through(&result, &rd, q.end) } else { result.rd_after.clone() };
        }
        if result.taxable_person {
            basis.bring_forward(&result, books, profile, q.start, q.end);
            // So do the losses it used and transferred (Art. 37(4)).
            if !unconfirmed {
                losses = if filed && i > 0 {
                    let (through, fits) = corporate_tax::losses_through(&result, &losses, q.end);
                    if !fits {
                        losses_changed.push(q.start.to_string());
                    }
                    through
                } else {
                    result.handed_on()
                };
            }
            let earlier_disclosed =
                corrected.range(..q.start).next().is_some() || groups.iter().any(|g| g.has_disclosure_before(q.start));
            interest = if filed && earlier_disclosed {
                let (through, fits) = corporate_tax::interest_through(&result, &interest, q.end);
                if !fits {
                    interest_changed.push(q.start.to_string());
                }
                through
            } else {
                result.interest_after.clone()
            };
            if corrected.contains_key(&q.start) {
                prior.retain(|x| x.start != q.start);
            }
            if !prior.iter().any(|x| x.start == q.start) {
                prior.push(corporate_tax::PriorPeriod { start: q.start, end: q.end, revenue: result.relief_revenue() });
            }
        }
    }
    if let Some((g, until)) = stay.filter(|(g, _)| left(g, &ct_period(s, before))) {
        let ((l, int, r, lc, ic), day) = g.carry_out_from(until, &brought);
        (losses, interest, rd) = (l, int, r);
        losses_changed.extend(lc);
        interest_changed.extend(ic);
        undated.extend(day);
    }
    invalid_losses.extend(bring_losses_forward(s, &mut losses, profile, previous, before));
    Ok(Replay {
        earlier,
        basis,
        losses,
        prior,
        interest,
        rd,
        failed,
        missing_turnover,
        unconfirmed_years,
        invalid_losses,
        undated,
        losses_changed,
        interest_changed,
        relief,
        groups,
        gaps,
        deducted,
        impairment_missed,
    })
}

async fn ct_figures(st: &AppState, ctx: &CompanyCtx, f: &Ctx, inp: &Inputs) -> AppResult<(Value, Vec<Check>)> {
    let s = settings(&st.db, ctx.id)
        .await?
        .ok_or_else(|| AppError::conflict("not_configured", "Set up the tax calendar first"))?;
    let profile = corporate_tax::load_profile(st, ctx).await?;
    let books = ledger::Books::load(st, ctx).await?;
    // Art. 36(6): no Market Value limit on payments to Connected Persons, so no add-back of theirs either.
    let connected_exempt = profile.connected_limit_exempt();

    let rd_register: Vec<crate::projects::Project> =
        crate::projects::load_projects(st, ctx).await?.into_iter().filter(|p| p.data.rd.is_some()).collect();
    let rd_projects: Vec<Uuid> = rd_register.iter().map(|p| p.id).collect();
    let derived = qfzp_postings(&profile, &books);
    let postings = |b: corporate_tax::Basis| &derived[usize::from(b == corporate_tax::Basis::Cash)];
    // Submitted disclosures supersede the computation for carry-forward only. Approved and
    // filed returns continue to display exactly what was approved.
    let corrected = ct_disclosed(st, ctx, None).await?;
    let Replay {
        earlier,
        basis,
        losses,
        mut prior,
        interest,
        rd,
        mut failed,
        missing_turnover,
        unconfirmed_years,
        invalid_losses,
        undated,
        losses_changed,
        interest_changed,
        relief,
        groups,
        gaps: carried,
        deducted,
        mut impairment_missed,
    } = Box::pin(ct_replay(st, ctx, (&s, &profile, &books, &derived), &corrected, &rd_projects, f.period.start))
        .await?;

    let first = s.ct_irregular(f.period.start);
    // Errors of earlier Tax Periods raise this one's Taxable Income (return fields 9.5.1-9.5.4); each earlier period's
    // tax impact, from its filed result, decides whether a return may correct it (B096).
    let mut adjustments = f.data.adjustments.clone();
    let CtCorrections { total: errors_total, errors, over_limit, missing_revenue, no_effect, loss_unused } =
        ct_corrections(st, ctx, &s, &corrected, f, true).await?;
    correct_prior_sales(&mut prior, &f.data.ct_errors, f.status == "filed", &corrected);
    // MD 73/2023 Art. 2: one Tax Period above the limit ends the relief for all later ones, filed or not.
    let relief_lost =
        relief.into_iter().filter(|d| corporate_tax::prior_above_limit(&prior, *d)).map(|d| d.to_string()).collect();
    if !errors_total.is_zero() {
        adjustments.insert("prior_period_errors".into(), errors_total);
    }

    // Transfer pricing disclosure from the tagged counterparties, with what the return recorded of each row
    // (docs/CORPORATE-TAX.md): they change taxable income as far as this period's profit holds the documents.
    let documents = Box::pin(tp_inputs(st, ctx, &s, &profile, &profile.related_parties, &f.period)).await?;
    let (mut tp, gaps, connected_excess_dropped, ambiguous) =
        transfer_pricing_of(&profile, &documents, &f.data, &carried, &mut adjustments);
    let (untagged, unflagged) = transfer_pricing::flag_mismatches(&profile.related_parties, &documents.expenses);

    // One approved on the cash basis stays on it.
    let approved = f.data.approved.as_ref().and_then(|a| ct_result(&a.figures));
    let from_group = basis.grouped && approved.is_none_or(|r| r.basis != corporate_tax::Basis::Cash);
    let choices = if from_group { basis.choices(&f.data.ct) } else { std::borrow::Cow::Borrowed(&f.data.ct) };
    let (mut input, pl) = corporate_tax::period_input(
        &books,
        &profile,
        &[],
        f.period.start,
        f.period.end,
        first,
        &choices,
        &adjustments,
        gaps.clone(),
        &deducted,
        f.data.sbr_elected,
        losses,
        prior,
        interest,
    );
    basis.apply(&mut input);
    let missing_turnover = if input.basis_change.is_some() { unconfirmed_years } else { missing_turnover };
    // A filed or approved return is not rewritten (it keeps its snapshot).
    let mut from_register = false;
    // A return that says the losses continue while the register shows more than 50% changed hands: the answer
    // stands (the same business may have carried on, Art. 39(1)(b)), and a data check points at the register.
    let mut register_disagrees = false;
    let rd_dropped = rd_claim(&mut input, &rd, &rd_projects);
    input.undated = undated;
    // Approved, sent to the integrator or filed, the return keeps what it was approved with (`render`'s frozen ones).
    let open = !["approved", "submitted", "filed"].contains(&f.status.as_str());
    if open {
        // The claim goes with the return, submitted today at the earliest (CD 215/2025 Art. 9(3)).
        input.rd_late = today() > f.period.due;
    }
    // A listed company's losses and credits are not tested (Art. 39(3)): the register is not read.
    if open && !profile.listed {
        let (register, cut) = register_cut(st, ctx, &s, &profile, &f.period).await?;
        match f.data.ct.loss_continuity {
            None => (input.continuity_cut, from_register) = (cut, register),
            // The answer covers losses and credits alike.
            Some(true) => register_disagrees = cut.is_some(),
            Some(false) => {}
        }
    }
    let (r, q) = ct_compute(
        &s,
        &f.period,
        &earlier,
        &f.data,
        |basis| qfzp_lines(&books, postings(basis), &f.period, &profile, &f.data.qfzp_overrides, &gaps),
        &mut input,
        &mut failed,
    );
    let figures_on = if r.basis == corporate_tax::Basis::Cash {
        input.cash.as_ref().unwrap_or(&input.accrual)
    } else {
        &input.accrual
    };
    let ab = &figures_on.add_backs;
    if !gaps.whole {
        tp.applied = Some(transfer_pricing::Applied {
            upward: round2(ab.transfer_pricing),
            downward: round2(figures_on.tp_downward),
        });
    }
    let schedule = match &q {
        Some((qr, lines)) => Some(qfzp_schedule(st, ctx, f, inp, &profile, qr, lines, figures_on, &pl).await?),
        None => None,
    };
    let period = (f.period.start, f.period.end);
    let income = &f.data.ct.participation_income;
    let participation_lines = corporate_tax::participation_lines(&books, &profile, &[], period, income, &deducted).0;

    let mut checks = Vec::new();
    check(&mut checks, "drafts_in_period", "warning", inp.drafts.iter().map(|s| s.id.to_string()).collect());
    let reported = inp.income.iter().filter(|i| i.treatment != "out_of_scope");
    check(&mut checks, "bank_income", "info", reported.map(|i| i.id.to_string()).collect());
    check(&mut checks, "expense_pending_approval", "warning", inp.pending.iter().map(Uuid::to_string).collect());
    let closed = books.closing_entries(f.period.end);
    check(&mut checks, "ct_closing_entries", "warning", closed.iter().map(Uuid::to_string).collect());
    if register_disagrees {
        check(&mut checks, "ct_register_ownership_changed", "warning", vec!["registers".into()]);
    }
    if f.status == "filed" && s.ct_uae_formation && s.ct_first == Some((f.period.start, f.period.end)) {
        let due = ct_period(&s, f.period.start).due;
        if f.period.due != due {
            check(&mut checks, "ct_first_deadline_review", "warning", vec![due.to_string()]);
        }
    }
    let invalid: std::collections::BTreeSet<String> = profile
        .opening_losses
        .iter()
        .map(|b| b.origin_end)
        .filter(|end| !corporate_tax::valid_loss_origin(profile.entity, s.ct_first, *end))
        .chain(invalid_losses)
        .map(|end| end.to_string())
        .collect();
    check(&mut checks, "ct_opening_loss_invalid", "warning", invalid.into_iter().collect());
    check(&mut checks, "ct_prior_turnover_missing", "error", missing_turnover);
    check(&mut checks, "ct_filed_return_losses_changed", "warning", losses_changed);
    check(&mut checks, "ct_filed_return_interest_changed", "warning", interest_changed);
    check(&mut checks, "ct_filed_return_relief_lost", "warning", relief_lost);
    // Loans whose final settlement here trued up interest of earlier periods: shown, never adjusted by the app.
    let trued: Vec<_> = crate::facilities::trued_up(st, ctx, &s, (f.period.start, f.period.end), None)
        .await?
        .into_iter()
        .filter(|t| !t.periods.is_empty())
        .collect();
    let mut earlier: Vec<String> = trued.iter().flat_map(|t| t.periods.iter().map(|p| p.start.clone())).collect();
    earlier.sort();
    earlier.dedup();
    check(&mut checks, "ct_loan_interest_trued_up", "warning", earlier);
    // Beside the check, not in the figures: an approved return's snapshot would show an older list and older statuses.
    if let Some(c) = checks.last_mut().filter(|c| c.code == "ct_loan_interest_trued_up") {
        c.detail = Some(json!(trued));
    }
    // The Parent files the group's return (Art. 40(4)-(5)): approving this one is refused (`approve`).
    let grouped = crate::tax_group::covering(&groups, f.period.start, f.period.end).is_some();
    check(
        &mut checks,
        "ct_tax_group_member",
        "error",
        grouped.then(|| f.period.start.to_string()).into_iter().collect(),
    );
    // Errors of earlier Tax Periods saved before a Tax Group covered them (`update` takes no new one): the group's return
    // does not read a group period's; one naming a group's period is taxed here, so this return is not approved with it.
    let of_group = |p: &str| {
        v::parse_date(p).is_some_and(|d| crate::tax_group::covering(&groups, d, ct_period(&s, d).end).is_some())
    };
    let mut group_errors: Vec<String> =
        f.data.ct_errors.iter().map(|x| x.period.clone()).filter(|p| grouped || of_group(p)).collect();
    group_errors.sort();
    group_errors.dedup();
    check(&mut checks, "ct_errors_tax_group_period", if grouped { "warning" } else { "error" }, group_errors);
    let unfiled = groups.iter().filter_map(|g| g.unfiled_before(f.period.start)).collect();
    check(&mut checks, "ct_tax_group_not_filed", "warning", unfiled);
    let ceased = groups.iter().filter_map(|g| g.ceased_pre_grouping(f.period.start)).collect();
    check(&mut checks, "ct_tax_group_ceased_pre_grouping", "warning", ceased);
    let wanted_cash = f.data.ct.basis.unwrap_or(profile.basis) == corporate_tax::Basis::Cash;
    if from_group && wanted_cash {
        check(&mut checks, "ct_cash_basis_after_group", "warning", vec!["basis".into()]);
    }
    if r.basis_change.is_some_and(|c| c.approval_required) && !f.data.ct.basis_change_approved {
        check(&mut checks, "ct_basis_approval_required", "error", vec!["basis_change_approved".into()]);
    }
    for w in &r.warnings {
        let severity = if ["sbr_available", "period_before_ct", "natural_person_below_threshold", "exemption_pending"]
            .contains(&w.as_str())
        {
            "info"
        } else if w == "loss_transfer_exceeds_available" {
            "error"
        } else {
            "warning"
        };
        check(&mut checks, &format!("ct_{w}"), severity, vec![w.clone()]);
    }
    let connected_paid: Decimal = tp.connected.iter().map(|c| c.own_payment.unwrap_or(c.value)).sum();
    let connected_paid = pl.tax.connected_persons.max(connected_paid);
    let market_values =
        tp.connected.iter().any(|c| c.recorded.as_ref().is_some_and(|v| v.market_expenditure.is_some()));
    if connected_excess_dropped {
        check(&mut checks, "ct_connected_excess_exempt", "warning", vec!["connected_excess".into()]);
    }
    if !connected_exempt
        && connected_paid > Decimal::ZERO
        && !f.data.adjustments.contains_key("connected_excess")
        && !market_values
    {
        check(&mut checks, "ct_connected_persons_review", "warning", vec![connected_paid.to_string()]);
    }
    // Which of them the figure is about only the user knows: until said, their own add-backs stay whole.
    let typed = |k: &str| f.data.adjustments.get(k).copied();
    if pl.tax.connected_added
        && typed("connected_excess").is_some_and(|x| x > Decimal::ZERO)
        && typed("connected_excess_purchases").is_none()
    {
        let field = vec!["connected_excess_purchases".into()];
        check(&mut checks, "ct_connected_excess_purchases", "warning", field);
    }
    check(&mut checks, "ct_tp_ambiguous_party", "warning", ambiguous.iter().map(Uuid::to_string).collect());
    check(&mut checks, "ct_connected_untagged", "warning", untagged.iter().map(Uuid::to_string).collect());
    check(&mut checks, "ct_connected_unflagged", "warning", unflagged.iter().map(Uuid::to_string).collect());
    if tp.related_required {
        check(&mut checks, "ct_tp_disclosure_required", "info", vec![tp.related_total.to_string()]);
    }
    if tp.connected_required {
        check(&mut checks, "ct_connected_disclosure_required", "info", vec!["connected".into()]);
    }
    if !tp.downward_pending.is_zero() {
        check(&mut checks, "ct_tp_evidence_missing", "warning", vec![tp.downward_pending.to_string()]);
    }
    let documentation =
        transfer_pricing::documentation_required(r.revenue, profile.mne_member, profile.mne_group_revenue);
    check(&mut checks, "ct_tp_documentation_required", "info", documentation.iter().map(|w| w.to_string()).collect());
    let not_exempt = participation_lines.iter().filter(|l| !l.exempt).map(|l| l.reason.clone()).collect();
    check(&mut checks, "ct_participation_not_exempt", "warning", not_exempt);
    // An impairment or exchange difference that may also be among those the election's accounts leave out, under another
    // amount: only the user knows.
    let unclear = participation_lines.iter().filter(|l| l.unclear()).map(|l| l.name.clone()).collect();
    if r.basis == corporate_tax::Basis::Accrual {
        check(&mut checks, "ct_participation_unrealised", "warning", unclear);
    }
    // Each needs its own correction: a disclosure, or a row in a later return (`ct_errors`).
    if !impairment_missed.is_empty() {
        let rows = stored_ct_errors(st, ctx, corporate_tax::sbr_window().0, |_, _| true).await?;
        impairment_missed.retain(|d| !rows.iter().any(|x| v::parse_date(&x.period) == Some(*d)));
        let missed = impairment_missed.iter().map(Date::to_string).collect();
        check(&mut checks, "ct_filed_return_impairment", "warning", missed);
    }
    let clawbacks = crate::participations::clawbacks(&profile.participations, &[]);
    check(&mut checks, "ct_participation_clawback", "warning", clawbacks.iter().map(Uuid::to_string).collect());
    let undated = r.losses_after.iter().any(|b| input.undated.contains(&b.origin_end));
    if undated && f.data.ct.loss_transfers.iter().any(|t| t.direction == "out") {
        check(&mut checks, "ct_loss_period_unknown", "warning", vec!["loss_transfers".into()]);
    }
    if !can_transfer(&profile) && !f.data.ct.loss_transfers.is_empty() {
        check(&mut checks, "ct_loss_transfer_not_allowed", "error", vec!["loss_transfers".into()]);
    }
    if let Some((q, lines)) = &q {
        let unclassified: Vec<String> = lines
            .iter()
            .filter(|l| l.class.is_none())
            .map(|l| l.id.map(|i| i.to_string()).unwrap_or_default())
            .collect();
        check(&mut checks, "ct_qfzp_unclassified", "warning", unclassified);
        if !q.de_minimis_met {
            check(&mut checks, "ct_qfzp_de_minimis_breached", "error", vec![q.de_minimis_revenue.to_string()]);
        }
        // Taxed at the normal rates: names the Tax Period that failed (this one or an earlier one).
        check(&mut checks, "ct_qfzp_status_lost", "warning", q.status_lost_from.iter().cloned().collect());
        // Asked only while the status holds: a period it is lost for is taxed at the normal rates whatever the answers.
        let ct = &f.data.ct;
        let unanswered = qfzp::CONDITIONS
            .iter()
            .filter(|c| q.status_lost_from.is_none() && qfzp::answer(&ct.qfzp_conditions, ct.audited, c).is_none());
        check(&mut checks, "ct_qfzp_conditions_unanswered", "warning", unanswered.map(|c| c.to_string()).collect());
        if q.ip_revenue > Decimal::ZERO && ct.ip_assets.is_empty() {
            check(&mut checks, "ct_qfzp_ip_assets_missing", "warning", vec![q.ip_revenue.to_string()]);
        }
        let unkept = ct.ip_assets.iter().filter(|a| !a.records_kept).map(|a| a.name.clone()).collect();
        check(&mut checks, "ct_qfzp_ip_records", "warning", unkept);
    }
    if let Some(due) = schedule.as_ref().and_then(|s| s.aup_due.clone()) {
        check(&mut checks, "ct_qfzp_aup_due", "info", vec![due]);
    }
    if pl.tax.by_deductibility.get("pension").is_some_and(|v| *v > Decimal::ZERO) {
        check(&mut checks, "ct_pension_review", "info", vec!["pension".into()]);
    }
    check(&mut checks, "ct_error_revenue_required", "error", missing_revenue);
    check(&mut checks, "ct_correction_needs_voluntary_disclosure", "error", over_limit);
    check(&mut checks, "ct_error_loss_unused", "warning", loss_unused);
    check(&mut checks, "ct_error_no_tax_effect", "info", no_effect);
    if let Some((_, by)) = exemption_deadline(&profile, f.period.end, &s.holidays) {
        check(&mut checks, "ct_exemption_apply_by", "info", vec![by.to_string()]);
    }
    if let Some(rd) = &r.rd {
        if rd.lines.iter().any(|l| !l.spend_total.is_zero()) {
            check(&mut checks, "ct_rd_claim_blocked", "warning", rd.blockers.clone());
        }
        check(&mut checks, "ct_rd_project_not_approved", "warning", rd_dropped);
        // The claim goes with the Council's pre-approval, a declaration, the breakdown and audited accounts (CD 215/2025
        // Art. 9(1)).
        if rd.credit > Decimal::ZERO {
            check(&mut checks, "ct_rd_claim_documents", "info", vec!["rd".into()]);
            if f.data.ct.audited != Some(true) {
                check(&mut checks, "ct_rd_audit_required", "error", vec!["audited".into()]);
            }
        }
    }
    // Audited financial statements (CT Law Art. 54(2); MD 84/2025 Art. 2, before 2025 MD 82/2023): a person outside a
    // Tax Group with revenue above AED 50m, and every Qualifying Free Zone Person whatever its revenue; a Tax Group's
    // aggregated statements are its own return's (`tax_group`).
    let mut audit = crate::ct_schedule::audit_required(input.accrual.revenue, profile.qualifying_free_zone);
    if r.rd.as_ref().is_some_and(|s| s.credit > Decimal::ZERO) {
        audit.push("rd_claim".into());
    }
    if r.taxable_person && f.data.ct.audited != Some(true) {
        check(&mut checks, "ct_audit_required", "warning", audit.clone());
    }
    // The return as EmaraTax shows it (B117): the accounting schedule on the return's basis and the tax summary.
    let emaratax = if r.taxable_person {
        let basis = ledger_basis(r.basis);
        let own;
        let on_basis = if profile.qualifying_free_zone {
            postings(r.basis)
        } else {
            own = books.postings(basis);
            &own
        };
        let employees = crate::ct_schedule::employees(st, ctx, f.period.start, f.period.end).await?;
        let period = (f.period.start, f.period.end);
        let dividends = participation_lines.iter().filter(|l| l.kind == "dividend").map(|l| l.amount).sum();
        let mut sched = crate::ct_schedule::schedule(
            &books,
            on_basis,
            period,
            basis,
            &profile.interest_accounts,
            employees,
            dividends,
        );
        sched["audit"] = json!({ "required": audit, "audited": f.data.ct.audited, "opinion": f.data.ct.audit_opinion,
                                 "auditor": f.data.ct.auditor });
        Some((sched, crate::ct_schedule::summary(&r, ab)))
    } else {
        None
    };

    let mut figures = json!({
        "taxable_person": r.taxable_person,
        "entity": profile.entity,
        "first_period": s.ct_first.is_some_and(|(start, _)| start == f.period.start),
        "basis": r.basis,
        "basis_requested": input.basis,
        "basis_from_group": from_group,
        "revenue": r.revenue,
        "revenue_accrual": round2(input.accrual.revenue),
        "revenue_cash": round2(input.cash.as_ref().map(|c| c.revenue).unwrap_or_default()),
        "pnl": {
            "revenue": pl.revenue, "cost_of_sales": pl.cost_of_sales, "gross_profit": pl.gross_profit,
            "operating_expenses": pl.operating_expenses, "other_income": pl.other_income,
            "profit_before_tax": pl.profit_before_tax,
        },
        "accounting_profit": r.accounting_income,
        "add_backs": {
            "client_entertainment": round2(ab.client_entertainment),
            "client_entertainment_addback": round2(ab.client_entertainment / Decimal::TWO),
            "staff_entertainment": round2(pl.tax.by_deductibility.get("staff_entertainment").copied().unwrap_or_default()),
            "fines": round2(ab.fines), "donations_non_qualifying": round2(ab.donations_non_qualifying),
            "bribes": round2(ab.bribes), "distributions": round2(ab.distributions),
            "corporate_tax": round2(ab.corporate_tax), "foreign_tax": round2(ab.foreign_tax),
            "owner_drawings": round2(ab.owner_drawings), "private_use": round2(ab.private_use),
            "connected_excess": round2(ab.connected_excess), "pension_excess": round2(ab.pension_excess),
            "interest_specific": round2(ab.interest_specific), "other": round2(ab.other), "total": r.add_backs,
        },
        // Return section 9.2: interest expenditure and income (9.2.1), net of the Art. 31 add-back (Art. 30(5)).
        "interest": {
            "expense": round2(figures_on.interest_expense), "income": round2(figures_on.interest_income),
            "net": round2(figures_on.net_interest), "excluded": input.interest_excluded,
        },
        "connected_persons_paid": round2(connected_paid),
        "transfer_pricing": tp,
        "qfzp": q.as_ref().map(|(q, _)| q),
        "exempt_income": r.exempt_income,
        "other_deductions": r.other_deductions,
        "income_before_losses": r.income_before_losses,
        "sbr_eligible": r.sbr_eligible,
        "sbr_elected": r.sbr_applied,
        "sbr_blockers": r.sbr_blockers,
        "tax_without_sbr": r.tax_without_sbr,
        "losses": {
            "available": r.losses_available, "used": r.losses_used, "created": r.loss_created,
            "forfeited": r.losses_forfeited,
            "carried_forward": round2(r.losses_after.iter().map(|l| l.amount).sum()),
        },
        "taxable_income": r.taxable_income,
        "zero_rate_band": r.zero_rate_band,
        "tax_due": r.tax,
        "foreign_tax_credit": r.foreign_tax_credit,
        "payable": r.payable,
        "warnings": r.warnings,
        "inputs": f.data.ct,
        // What continuity was taken as (Art. 39; for R&D credits MD 24/2026 Art. 5, the same answer), and whether the
        // shareholder register said so (no answer stored).
        "loss_continuity": { "holds": input.listed || (input.loss_continuity && input.continuity_cut.is_none()),
                             "register": from_register, "listed": input.listed },
        // The full result, so later periods can carry losses forward from what was filed.
        "ct_result": r,
    });
    // Only when there are some: returns approved before keep their figures as they were.
    let undated: Decimal =
        r.losses_after.iter().filter(|b| input.undated.contains(&b.origin_end)).map(|b| b.amount).sum();
    if !undated.is_zero() {
        figures["losses"]["undated"] = json!(round2(undated));
    }
    if let Some(change) = r.basis_change {
        figures["basis_change"] = json!(change);
    }
    if profile.mne_member {
        figures["mne_member"] = json!(true);
    }
    if !errors.is_empty() {
        figures["add_backs"]["prior_period_errors"] = json!(round2(errors_total));
        figures["prior_period_errors"] = json!({ "total": round2(errors_total), "periods": errors });
    }
    for (key, amount) in [("transfer_pricing", ab.transfer_pricing), ("exempt_income_costs", ab.exempt_income_costs)] {
        if !amount.is_zero() {
            figures["add_backs"][key] = json!(round2(amount));
        }
    }
    if let Some(cap) = &r.interest {
        figures["interest_cap"] = json!(cap); // Schedule 19 (CTGTXR1 §19)
    }
    if !r.foreign_credits.is_empty() {
        figures["foreign_credits"] = json!(r.foreign_credits);
    }
    // The R&D Tax Credit's schedule, with the pre-approved projects and what the books hold for each in the period.
    if r.rd.is_some() || (!rd_register.is_empty() && f.period.start >= corporate_tax::rd_from()) {
        let mut projects = Vec::new();
        for p in &rd_register {
            let entries = crate::projects::load_entries(st, ctx, Some(p.id)).await?;
            let books = crate::projects::rd_books(&entries, &inp.expenses, p.id, f.period.start, f.period.end);
            projects
                .push(json!({ "id": p.id, "name": p.data.name, "code": p.data.code, "rd": p.data.rd, "books": books }));
        }
        figures["rd"] = json!(r.rd.clone().unwrap_or_default());
        figures["rd"]["projects"] = json!(projects);
    }
    if !participation_lines.is_empty() {
        // Line 9 only. Registered UAE dividends are already on line 8.
        figures["participations"] = json!({ "lines": participation_lines, "exempt": r.participation_exempt });
    }
    if let Some(e) = profile.realisation_on(f.period.start).filter(|_| r.basis == corporate_tax::Basis::Accrual) {
        figures["realisation"] =
            json!({ "option": e.option, "from": e.from, "unrealised": round2(input.accrual.unrealised) });
    }
    if !f.data.ct.loss_transfers.is_empty() {
        // Return schedules 17.2 (received) and 17.3 (transferred).
        figures["loss_transfers"] = json!({
            "lines": f.data.ct.loss_transfers, "received_used": r.losses_received,
            "received_unused": r.losses_received_unused, "transferred": r.losses_transferred,
        });
    }
    if let Some(sch) = &schedule {
        figures["qfzp_schedule"] = json!(sch);
    }
    if s.ct_first.is_some_and(|(start, _)| start == f.period.start) && r.taxable_person {
        figures["registration_waiver_by"] = json!(last_of(month_index(f.period.end) + 7).to_string());
    }
    if !figures_on.tp_revenue.is_zero() {
        figures["tp_revenue_adjustment"] = json!(round2(figures_on.tp_revenue));
    }
    if documentation.is_some() {
        figures["tp_documentation"] = json!(documentation);
    }
    if let Some((schedule, summary)) = emaratax {
        figures["accounting_schedule"] = schedule;
        figures["tax_summary"] = json!(summary);
    }
    Ok((figures, checks))
}

/// The Free Zone schedule of a Qualifying Free Zone Person's return besides the de minimis (CTGTXR1 §12.1.11-12.1.39;
/// docs/CORPORATE-TAX.md "Free Zone schedule"): revenue by counterparty from the customers' flags, full-time employees
/// on the period's first and last day from their work locations, costs in deriving Qualifying Income, outsourcing
/// providers from the suppliers, the confirmations, EBITDA and salaries per emirate and the AUP report's due date.
#[allow(clippy::too_many_arguments)]
async fn qfzp_schedule(
    st: &AppState,
    ctx: &CompanyCtx,
    f: &Ctx,
    inp: &Inputs,
    profile: &corporate_tax::Profile,
    q: &qfzp::Result,
    lines: &[qfzp::Line],
    figures: &corporate_tax::BasisFigures,
    pl: &ledger::ProfitAndLoss,
) -> AppResult<qfzp::Schedule> {
    use std::collections::HashMap;
    let ct = &f.data.ct;
    let mut s = qfzp::Schedule {
        activities: profile.qfzp_activities.clone(),
        qualifying_ip: q.ip_qualifying,
        ..Default::default()
    };
    let customers = crate::customers::load_all(&st.db, ctx).await?;
    let flags: HashMap<Uuid, bool> =
        customers.iter().filter(|c| c.data.free_zone_person).map(|c| (c.id, c.data.beneficial_recipient)).collect();
    qfzp::revenue_split(&mut s, lines, |id| flags.get(&id).copied(), q.de_minimis_met);

    // Full-time employees (not part-time or job sharing) employed on a day, and those located in a Free Zone then.
    let people = crate::people::load_all(st, ctx).await?;
    let count = |day: Date| {
        let on = people.iter().filter(|p| {
            let (from, to) = (v::parse_date(&p.data.joining_date), p.data.end_date.as_deref().and_then(v::parse_date));
            let part = matches!(p.hr.contract_type.as_deref(), Some("part_time" | "job_sharing"));
            !part && from.is_some_and(|d| d <= day) && to.is_none_or(|d| d >= day)
        });
        on.fold((0, 0), |(n, fz), p| (n + 1, fz + usize::from(p.hr.location_on(day).is_some_and(|w| w.free_zone))))
    };
    let ((n1, z1), (n2, z2)) = (count(f.period.start), count(f.period.end));
    (s.fte, s.fte_free_zone) = (qfzp::average(n1, n2), qfzp::average(z1, z2));
    s.all_in_free_zone = (n1 + n2 > 0).then_some(z1 == n1 && z2 == n2);

    // Costs in deriving Qualifying Income: the adviser's figures, else the qualifying share of the period's operating
    // costs (interest, a financing cost, and depreciation, of capital spent, left out) and of its capitalised purchases
    // (the share the computation taxes at 0%).
    let share = (Decimal::ONE_HUNDRED - q.non_qualifying_share) / Decimal::ONE_HUNDRED;
    let capex: Decimal = inp.expenses.iter().filter(|e| e.data.capitalize).map(|e| e.data.totals().net_aed).sum();
    let operating = pl.cost_of_sales + pl.operating_expenses - figures.interest_expense - figures.depreciation;
    s.opex = round2(ct.qfzp_opex.unwrap_or(operating.max(Decimal::ZERO) * share));
    s.capex = round2(ct.qfzp_capex.unwrap_or(capex * share));
    s.costs_by = if ct.qfzp_opex.is_some() || ct.qfzp_capex.is_some() { "manual" } else { "revenue_share" }.into();

    for p in crate::suppliers::load_all(st, ctx).await? {
        let Some(o) = &p.data.outsourcing else { continue };
        let theirs = |e: &&StoredExpense| match e.data.supplier_id {
            Some(id) => id == p.id,
            None => p.data.is(e.data.supplier_trn.as_deref(), &e.data.supplier_name),
        };
        let address = p.data.address.as_ref().map(|a| {
            [
                Some(a.street.as_str()),
                a.building.as_deref(),
                Some(a.city.as_str()),
                a.emirate.as_deref(),
                Some(a.country.as_str()),
            ]
            .into_iter()
            .flatten()
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
        });
        s.outsourcing.push(qfzp::Provider {
            name: p.data.name.clone(),
            address,
            ct_trn: o.ct_trn.clone(),
            spend: round2(inp.expenses.iter().filter(theirs).map(|e| e.data.totals().net_aed).sum()),
            fte: o.fte,
            supervised: o.supervised,
        });
    }
    for c in qfzp::CONDITIONS {
        s.confirmations.insert(c.into(), qfzp::answer(&ct.qfzp_conditions, ct.audited, c));
    }

    // 12.1.39: salaries by each employee's emirate in the month paid; EBITDA in proportion to the period's sales by the
    // emirate of the establishment that made them (the VAT return's, Executive Regulation Art. 72(2)), the rest in the
    // company's emirate. The FTA gives no method: this is the app's, for the adviser to confirm.
    let home = ctx.profile(&st.db).await?.address.emirate.unwrap_or_else(|| "DXB".into());
    let mut sales: BTreeMap<String, Decimal> = BTreeMap::new();
    for i in &inp.invoices {
        *sales.entry(i.doc.input.emirate.clone().unwrap_or_else(|| home.clone())).or_default() +=
            sign(i) * i.doc.booked_aed().0;
    }
    let payroll = crate::payroll::cost_by_employee(st, ctx, f.period.start, f.period.end).await?;
    let mut salaries: BTreeMap<String, Decimal> = BTreeMap::new();
    for (id, month, amount) in &payroll {
        let at = people.iter().find(|p| p.id == *id).and_then(|p| p.hr.location_on(*month)).map(|w| w.emirate.clone());
        *salaries.entry(at.unwrap_or_else(|| home.clone())).or_default() += *amount;
    }
    let ebitda =
        round2(figures.accounting_income + figures.interest_expense - figures.interest_income + figures.depreciation);
    let total: Decimal = sales.values().filter(|x| **x > Decimal::ZERO).sum();
    let mut emirates: Vec<String> = sales.keys().chain(salaries.keys()).cloned().collect();
    emirates.push(home.clone());
    emirates.sort();
    emirates.dedup();
    let mut left = ebitda;
    let last = emirates.len() - 1;
    for (i, e) in emirates.iter().enumerate() {
        let part = match (total > Decimal::ZERO, i == last) {
            (false, _) => {
                if *e == home {
                    ebitda
                } else {
                    round2(Decimal::ZERO)
                }
            }
            (true, true) => left,
            (true, false) => round2(ebitda * sales.get(e).copied().unwrap_or_default().max(Decimal::ZERO) / total),
        };
        left -= part;
        let pay = ctx.payroll_totals.then(|| round2(salaries.get(e).copied().unwrap_or_default()));
        if !part.is_zero() || pay.is_some_and(|p| !p.is_zero()) {
            s.emirates.push(qfzp::EmirateRow { emirate: e.clone(), ebitda: part, salaries: pay });
        }
    }

    // FTA Decision 6/2026: Tax Periods from 1 January 2026 of a distributor in or from a Designated Zone.
    let decision_6 = Date::from_calendar_date(2026, Month::January, 1).expect("valid");
    if profile.qfzp_activities.iter().any(|a| a == "distribution") && f.period.start >= decision_6 {
        s.aup_due = Some((f.period.due + Duration::days(30)).to_string());
    }
    Ok(s)
}

// ---------------------------------------------------------------------------
// Stored workflow state
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Confirmation {
    item: String,
    user_id: Uuid,
    name: String,
    at: String,
    note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Approved {
    by: String,
    at: String,
    figures: Value,
    /// The integrator's idempotency key for this approval; absent on approvals stored before it existed,
    /// which keep the former `<company>:<kind>:<start>` key so a retry is still recognised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    submission: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct FilingRecord {
    /// A plugin submission uses reference as its lookup ID. Only the separate
    /// answer holds a provider-reported FTA reference, never inferred from that ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin_answer: Option<Value>,
    reference: Option<String>,
    filed_at: Option<String>,
    paid_at: Option<String>,
    via: String,
    message: Option<String>,
    /// SHA-256 of the approved figures sent to the integrator, then of those filed (B167; `figures_hash`). Absent on
    /// records written before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    figures_sha256: Option<String>,
    /// Whether the integrator it went through said the FTA has it, once a person marked it filed. Absent on a return the
    /// integrator filed itself, and on records written before it: taken as said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmed: Option<bool>,
}

/// A filed mark corrected or taken back: what it said, who changed it and why.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct MarkChange {
    /// `corrected` or `taken_back`.
    action: String,
    reference: Option<String>,
    filed_at: Option<String>,
    reason: String,
    by: String,
    at: String,
}

impl MarkChange {
    fn new(ctx: &CompanyCtx, action: &str, mark: &FilingRecord, reason: &str) -> Self {
        Self {
            action: action.into(),
            reference: mark.reference.clone(),
            filed_at: mark.filed_at.clone(),
            reason: reason.trim().into(),
            by: ctx.auth.name.clone(),
            at: rfc3339(OffsetDateTime::now_utc()),
        }
    }
}

/// The approved figures as one hash: what was sent, and what was filed, are named by it next to the reference.
fn figures_hash(figures: &Value) -> String {
    crate::crypto::hex(&crate::crypto::sha256(&serde_json::to_vec(figures).expect("serialises")))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct FilingData {
    stockpile: Vec<excise::Stockpile>,
    adjustments: BTreeMap<String, Decimal>,
    notes: Option<String>,
    sbr_elected: bool,
    ct: corporate_tax::PeriodInputs,
    refund_requested: bool,
    checklist: Vec<Confirmation>,
    ai_review: Option<Value>,
    approved: Option<Approved>,
    filing: Option<FilingRecord>,
    /// Its filed marks corrected or taken back (`correct_filed`, `take_back`), oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    marks: Vec<MarkChange>,
    /// CT: a Qualifying Free Zone Person's class for a whole document (`qfzp::CLASSES`).
    qfzp_overrides: BTreeMap<Uuid, String>,
    /// CT: the transfer pricing type of a whole document (`transfer_pricing::TYPES`).
    tp_overrides: BTreeMap<Uuid, String>,
    /// CT: related-party transactions that have no document (loans, interest, benefits).
    tp_manual: Vec<transfer_pricing::Manual>,
    /// CT: the transfer pricing method and arm's length or Market Value recorded per schedule row
    /// (`transfer_pricing::value_key`).
    tp_values: BTreeMap<String, transfer_pricing::TpValue>,
    /// VAT: errors of earlier returns corrected in this one.
    corrections: Vec<Correction>,
    /// VAT: boxes 2 and 6 as EmaraTax prefills them (`Prefilled`).
    prefilled: BTreeMap<String, Prefilled>,
    /// VAT: box 7 (`ImportAdjustment`); returns stored before it keep their VAT in `adjustments["7"]`.
    box7: Option<ImportAdjustment>,
    /// VAT: the figures of the days before the cut-over, by company (`PreviousApp`).
    previous_app: BTreeMap<Uuid, PreviousApp>,
    /// VAT: sales billed before the company was registered (`Inputs::unregistered_sales`) that the user says were outside
    /// the scope of VAT.
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    out_of_scope_sales: std::collections::BTreeSet<Uuid>,
    /// CT: errors of earlier Tax Periods corrected in this return (`CtError`).
    ct_errors: Vec<CtError>,
}

impl FilingData {
    fn is_filed(&self) -> bool {
        self.filing.as_ref().is_some_and(|f| f.filed_at.is_some())
    }
}

struct Ctx {
    kind: String,
    period: Period,
    status: String,
    data: FilingData,
    /// `updated_at` of the row as loaded (`None`: no row yet); `save` writes only over that version.
    read_at: Option<OffsetDateTime>,
}

pub(crate) fn filing_aad(company: Uuid, kind: &str, start: Date) -> String {
    format!("filings:{company}:{kind}:{start}")
}

pub fn aad_for(company: Uuid, kind: &str, start: Date) -> String {
    filing_aad(company, kind, start)
}

/// `(start, end, paid on)` of the filed returns of `kind` with a payment date (the Excise FAF's TaxPaymentDate): the day
/// the FTA account shows the tax settled. Only filings predating the account rely on the date typed when filing.
pub(crate) async fn paid_periods(st: &AppState, ctx: &CompanyCtx, kind: &str) -> AppResult<Vec<(Date, Date, Date)>> {
    let entries = crate::tax_account::load(&st.db, ctx).await?;
    let account = crate::tax_account::compute(&entries, (st.filing_day)());
    let rows = sqlx::query(
        "SELECT period_start, period_end, data FROM filings WHERE company_id = $1 AND kind = $2 AND status = 'filed'",
    )
    .bind(ctx.id)
    .bind(kind)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let start: Date = r.get("period_start");
        if let Some(o) = account.obligation(kind, start) {
            if o.assessed > Decimal::ZERO
                && o.outstanding.is_zero()
                && let Some(paid) = o.settled_on
            {
                out.push((start, r.get("period_end"), paid));
            }
            continue;
        }
        let aad = filing_aad(ctx.id, kind, start);
        let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &r.get::<Vec<u8>, _>("data"))
            .map_err(|_| AppError::internal(format!("cannot decrypt {aad} (wrong key or tampered data)")))?;
        let data: FilingData =
            serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("filing data: {e}")))?;
        if let Some(paid) =
            data.filing.and_then(|f| f.paid_at).as_deref().and_then(v::parse_date).filter(|d| *d <= (st.filing_day)())
        {
            out.push((start, r.get("period_end"), paid));
        }
    }
    Ok(out)
}

async fn require_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    settings(&st.db, ctx.id)
        .await?
        .ok_or_else(|| AppError::conflict("tax_settings_missing", "Set up the tax calendar first"))
}

/// Resolves `kind` and `start` from the URL into a real period of this company. Excise periods are
/// calendar months of an excise-registered company and need no tax calendar.
async fn resolve(st: &AppState, ctx: &CompanyCtx, kind: &str, start: &str) -> AppResult<Period> {
    let date = v::parse_date(start).ok_or_else(AppError::not_found)?;
    let p = match kind {
        "vat" | "ct" => {
            let cal = require_settings(st, ctx).await?;
            if kind == "vat" && !cal.registered(date) {
                return Err(AppError::not_found());
            }
            let mut period = period_of(kind, &cal, date);
            // The calendar start remains the filing key. The standalone period can end at joining.
            if kind == "vat" && crate::vat_group::participants(st, ctx, period.start, period.end).await?.is_none() {
                period.due = Box::pin(own_days(st, ctx, &period)).await?.due;
            }
            if kind == "ct" {
                // Older installations could move the calendar across a frozen period. Keep the
                // original reachable and never offer another assessment covering the same days.
                let saved: Option<(Date, Date)> = sqlx::query_as(
                    "SELECT period_start, period_end FROM filings WHERE company_id=$1 AND kind='ct'
                     AND status IN ('approved','submitted','filed') AND period_start <= $2 AND period_end >= $3
                     ORDER BY (period_start = $4) DESC LIMIT 1",
                )
                .bind(ctx.id)
                .bind(period.end)
                .bind(period.start)
                .bind(date)
                .fetch_optional(&st.db)
                .await?;
                if let Some((start, end)) = saved {
                    if start != date {
                        return Err(AppError::not_found());
                    }
                    // Only filing freezes the due date. load() applies filed_due after resolution.
                    return Ok(ct_interval(&cal, start, end));
                }
                if !cal.ct_started(period.start)
                    || (corporate_tax::load_profile(st, ctx).await?.entity == corporate_tax::Entity::NaturalPerson
                        && !corporate_tax::natural_period(period.start, period.end))
                {
                    return Err(AppError::not_found());
                }
            }
            period
        }
        "excise" if excise::load_profile(st, ctx).await?.registered => {
            excise::period(date, &holidays(&st.db, ctx.id).await?)
        }
        "excise" => {
            // A company that no longer trades in these goods still needs its archived declarations.
            let (end, due): (Date, Date) = sqlx::query_as(
                "SELECT period_end,due_date FROM filings WHERE company_id=$1 AND kind='excise'
                 AND period_start=$2 AND status IN ('approved','submitted','filed')",
            )
            .bind(ctx.id)
            .bind(date)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(|| AppError::conflict("excise_not_registered", "Set up the excise registration first"))?;
            Period { start: date, end, due }
        }
        _ => return Err(AppError::not_found()),
    };
    if p.start != date {
        return Err(AppError::not_found());
    }
    Ok(p)
}

async fn load(st: &AppState, ctx: &CompanyCtx, kind: &str, p: Period) -> AppResult<Ctx> {
    let row = sqlx::query(
        "SELECT status, data, updated_at, due_date FROM filings WHERE company_id = $1 AND kind = $2 AND period_start = $3",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(p.start)
    .fetch_optional(&st.db)
    .await?;
    let mut p = p;
    let (status, data, read_at) = match row {
        Some(r) => {
            p.due = filed_due(Some((r.get::<String, _>("status").as_str(), r.get("due_date"))), p.due);
            let enc: Vec<u8> = r.get("data");
            let aad = filing_aad(ctx.id, kind, p.start);
            let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &enc)
                .map_err(|_| AppError::internal(format!("cannot decrypt {aad} (wrong key or tampered data)")))?;
            (
                r.get("status"),
                serde_json::from_slice::<FilingData>(&plain)
                    .map_err(|e| AppError::internal(format!("filing data: {e}")))?,
                Some(r.get("updated_at")),
            )
        }
        None => ("open".to_string(), FilingData::default(), None),
    };
    let mut data = data;
    if kind == "vat" {
        fold_box10(&mut data.adjustments);
    }
    Ok(Ctx { kind: kind.into(), period: p, status, data, read_at })
}

/// A box 10 adjustment a VAT return stored before 14 December 2026, in box 9's column: the inputs have one adjustment
/// column (`VAT_ADJUSTABLE`). Approved snapshots keep theirs; `current_form` reads them the same way.
fn fold_box10(adjustments: &mut BTreeMap<String, Decimal>) {
    if let Some(x) = adjustments.remove("10").filter(|x| !x.is_zero()) {
        *adjustments.entry("9".into()).or_insert_with(zero) += x;
    }
}

/// Writes `f` only over the version `load` read: a request that raced another change (marking the
/// return filed during a reopen or an AI review) gets `409 filing_changed` instead of undoing it.
async fn save(st: &AppState, ctx: &CompanyCtx, f: &mut Ctx) -> AppResult<()> {
    let mut tx = begin_for(st, ctx, f).await?;
    save_in(&mut tx, ctx, f).await?;
    tx.commit().await?;
    Ok(())
}

/// `save` with its audit entry in the same transaction (approving, submitting, filing: `crate::audit_tx`).
async fn save_audited(st: &AppState, ctx: &CompanyCtx, f: &mut Ctx, action: &str, mut details: Value) -> AppResult<()> {
    let mut tx = if f.status == "filed" && f.kind == "ct" {
        ctx.begin_exclusive(&st.db).await?
    } else {
        begin_for(st, ctx, f).await?
    };
    if f.status == "filed" {
        let (live, _, _) = Box::pin(figures(st, ctx, f)).await?;
        if f.data.approved.as_ref().is_none_or(|a| changed_since(&f.kind, &a.figures, &live)) {
            // The bridge already has this approval. Keep the receipt and require
            // confirmation without closing the period over changed books.
            tx.rollback().await?;
            f.status = "submitted".into();
            if let Some(r) = &mut f.data.filing {
                r.filed_at = None;
                r.plugin_answer = Some(json!({"status":"filed","reference":r.reference,"message":r.message}));
            }
            details["outcome"] = json!("submitted");
            details["changed_since_approval"] = json!(true);
            tx = begin_for(st, ctx, f).await?;
        }
    }
    save_in(&mut tx, ctx, f).await?;
    // An integrator answering that the FTA has the return files it as `mark_filed` does: in the FTA account, and its
    // period's files in the tax archive.
    let filed = f.status == "filed";
    if filed {
        let on = f.data.filing.as_ref().and_then(|r| r.filed_at.as_deref()).and_then(v::parse_date);
        assess_filed(&mut tx, ctx, f, on.unwrap_or_else(today)).await?;
    }
    ctx.audit_tx(&mut tx, action, details).await?;
    tx.commit().await?;
    if filed {
        notify_filed(st, ctx, f).await;
    }
    // Best effort, as for `mark_filed`: the return is filed whatever the archive does ("Archive again" redoes it).
    if filed && f.kind != "ct" {
        match ctx.refreshed(&st.db).await {
            Ok(fresh) => crate::return_file::archive_or_log(st, &fresh, &f.kind, f.period).await,
            Err(e) => tracing::warn!("tax archive of the {} return from {} not written: {e:?}", f.kind, f.period.start),
        }
    }
    Ok(())
}

async fn notify_filed(st: &AppState, ctx: &CompanyCtx, f: &Ctx) {
    let data =
        json!({ "object": "filing", "kind": f.kind, "period_start": f.period.start.to_string(), "status": "filed" });
    crate::webhooks::emit(st, ctx.id, "filing.filed", data).await;
}

/// What filing writes in its transaction (docs/TAX-FILING.md "FTA account"): the approved payable, as the FTA now holds
/// the company to it, paid on the payment date typed when filing (if any).
async fn assess_filed(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, f: &Ctx, filed_on: Date) -> AppResult<()> {
    let Some(approved) = f.data.approved.as_ref().map(|a| &a.figures) else { return Ok(()) };
    let payable = approved["payable"].as_str().and_then(|x| x.parse::<Decimal>().ok()).unwrap_or_default();
    let paid_on = f.data.filing.as_ref().and_then(|r| r.paid_at.as_deref()).and_then(v::parse_date);
    let refund = approved["refund_requested"].as_bool().unwrap_or(false);
    crate::tax_account::assess_return(tx, ctx, &f.kind, &f.period, payable, filed_on, paid_on, refund).await
}

/// The transaction that saves `f`. A filed VAT or Excise return closes its period (`filed_vat_periods`,
/// `excise::filed_periods`): filing it holds the company row `FOR UPDATE` and counts the filing, so a write that
/// checked the period lock before waits for it and is then refused (`CompanyCtx::begin`, `409 period_locked`).
async fn begin_for(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<crate::db::Tx> {
    if f.status != "filed" || f.kind == "ct" {
        return ctx.begin(&st.db).await;
    }
    let group = match f.kind.as_str() {
        "vat" => crate::vat_group::participants(st, ctx, f.period.start, f.period.end).await?,
        _ => None,
    };
    let others: Vec<&CompanyCtx> = group.iter().flat_map(|(_, m)| m.iter()).filter(|c| c.id != ctx.id).collect();
    // A VAT group's return locks every member's row with the representative's, in id order (`begin_exclusive_with`).
    let mut tx = ctx.begin_exclusive_with(&st.db, &others.iter().map(|c| c.id).collect::<Vec<_>>()).await?;
    for c in others {
        let changed = sqlx::query(
            "UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = $1 AND key_version = $2 AND filed_seq = $3",
        )
        .bind(c.id)
        .bind(c.key_version)
        .bind(c.filed_seq)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(AppError::conflict("company_changed", "Reload the group"));
        }
        // The days the group's return took: a member in it for part of the period keeps the rest for its own.
        let member = group.as_ref().and_then(|(g, _)| g.member(c.id));
        let days = member.and_then(|m| m.part(&f.period)).unwrap_or(f.period);
        sqlx::query("INSERT INTO vat_group_periods (company_id, period_start, period_end) VALUES ($1, $2, $3)")
            .bind(c.id)
            .bind(days.start)
            .bind(days.end)
            .execute(&mut *tx)
            .await?;
        c.audit_tx(
            &mut tx,
            "vat_group.filed",
            json!({ "representative": ctx.id, "period_start": f.period.start.to_string() }),
        )
        .await?;
    }
    sqlx::query("UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = $1").bind(ctx.id).execute(&mut *tx).await?;
    // The representative's days in the group too, marked: its own returns report them (`vat_group::Membership`).
    if group.is_some() {
        sqlx::query(
            "INSERT INTO vat_group_periods (company_id, period_start, period_end, representative) \
             VALUES ($1, $2, $3, true)",
        )
        .bind(ctx.id)
        .bind(f.period.start)
        .bind(f.period.end)
        .execute(&mut *tx)
        .await?;
    }
    // The days its own return reports (`own_days`) are what it closes, kept with it: the registration that decides them
    // may be gone later (a restored company).
    if f.kind == "vat" && group.is_none() {
        let days = Box::pin(own_days(st, ctx, &f.period)).await?;
        sqlx::query(
            "UPDATE filings SET reported_from = $3, reported_until = $4 \
             WHERE company_id = $1 AND kind = 'vat' AND period_start = $2",
        )
        .bind(ctx.id)
        .bind(f.period.start)
        .bind((days.start != f.period.start).then_some(days.start))
        .bind((days.end != f.period.end).then_some(days.end))
        .execute(&mut *tx)
        .await?;
    }
    Ok(tx)
}

/// Writes `f` only over the version it was read at, and takes the new version as `f`'s (`render`'s `updated_at`).
async fn save_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, f: &mut Ctx) -> AppResult<()> {
    if f.kind == "ct" && !matches!(f.status.as_str(), "submitted" | "filed") {
        let (month, first, changes) = calendar_in(tx, ctx.id).await?;
        let (start, end) = (f.period.start, f.period.end);
        if first.is_some_and(|(a, _)| start < a)
            || ct_bounds(month, first, &changes, start) != (start, end)
            || (corporate_tax::profile_on(&mut *tx, ctx).await?.entity == corporate_tax::Entity::NaturalPerson
                && !corporate_tax::natural_period(start, end))
        {
            return Err(AppError::conflict(
                "filing_changed",
                "The Corporate Tax calendar changed. Reload this return.",
            ));
        }
    }
    let json = zeroize::Zeroizing::new(serde_json::to_vec(&f.data).expect("filing serialises"));
    let enc = crate::crypto::encrypt(&ctx.dek, filing_aad(ctx.id, &f.kind, f.period.start).as_bytes(), &json);
    if f.status == "filed" {
        // A filed return is posted: what was filed goes into the posting chain (B159).
        let record = format!("{}:{}", f.kind, f.period.start);
        crate::chain::record(&mut *tx, ctx.id, "filings", &record, Some(&crate::crypto::sha256(&json))).await?;
    }
    let sql = if f.read_at.is_some() {
        "UPDATE filings SET period_end = $4, due_date = $5, status = $6, data = $7, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE company_id = $1 AND kind = $2 AND period_start = $3 AND updated_at = $8 RETURNING updated_at"
    } else {
        "INSERT INTO filings (company_id, kind, period_start, period_end, due_date, status, data) VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (company_id, kind, period_start) DO NOTHING RETURNING updated_at"
    };
    let mut q = sqlx::query_scalar(sql)
        .bind(ctx.id)
        .bind(&f.kind)
        .bind(f.period.start)
        .bind(f.period.end)
        .bind(f.period.due)
        .bind(&f.status)
        .bind(enc);
    if let Some(read_at) = f.read_at {
        q = q.bind(read_at);
    }
    let Some(at) = q.fetch_optional(tx).await? else {
        return Err(AppError::conflict("filing_changed", "This return was changed meanwhile; reload it"));
    };
    f.read_at = Some(at);
    Ok(())
}

/// The representative's VAT 201 pools the source documents before apportioning residual VAT.
async fn group_inputs(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &Period,
    g: &crate::vat_group::Group,
    members: &[CompanyCtx],
) -> AppResult<Inputs> {
    // Every member from the first joining on, read with its key (`vat_group::member_ctx`), and the group's purchases
    // from each supplier, read once: the group is one taxable person, so a member's checks count them all
    // (`verification::GroupSupply`).
    let from = g.members.iter().filter_map(|m| v::parse_date(&m.joined)).min().unwrap_or(p.start);
    let since = crate::verification::year_before(crate::verification::in_force().min(p.start));
    let (mut ctxs, mut supplies) = (Vec::new(), Vec::new());
    for m in &g.members {
        let joined = v::parse_date(&m.joined).unwrap();
        let left = m.left.as_deref().and_then(v::parse_date).unwrap_or(p.end);
        if left < from || joined > p.end {
            continue;
        }
        let c = match members.iter().find(|c| c.id == m.company) {
            Some(c) => c.clone(),
            None => crate::vat_group::member_ctx(st, ctx, g, m.company).await?,
        };
        let purchases = expenses::load_range(st, &c, Some(since), None).await?;
        supplies.extend(crate::verification::group_supplies(m, &purchases, since));
        ctxs.push((m, c));
    }
    let me = g.member(ctx.id).ok_or_else(|| AppError::conflict("vat_group_changed", "Review VAT group membership"))?;
    let mut all = vat_inputs(st, ctx, p, Some((ctx, me, &supplies))).await?;
    let mut member_years: Vec<MemberYear> = MemberYear::of(ctx.id, &all.recovery).into_iter().collect();
    // Whose each pooled purchase and asset is: what a member keeps of the return (`Share`).
    let mut whose: std::collections::HashMap<Uuid, Uuid> = Default::default();
    let cal = require_settings(st, ctx).await?;
    // The representative's partial exemption settings over every member's documents: the group's own tax years.
    let s = recovery::Settings { as_group: true, ..recovery::load(st, ctx).await? };
    // Whose each purchase is: the group's return reports a member's changes only while it is one.
    let mut owner = std::collections::HashMap::new();
    if let Some(me) = g.member(ctx.id) {
        owner.extend(all.history.iter().map(|e| (e.id, me)));
    }
    // Each pooled purchase's deferral until verified, as its member's return in the group works it out (`deferrals`):
    // its share of the group's wash-up waits with it (`recovery::group_adjustments`).
    let mut deferred: std::collections::HashMap<Uuid, expenses::Deferral> =
        all.history.iter().filter_map(|e| Some((e.id, e.deferral.clone()?))).collect();
    // An unpaid bill may be older than the wash-up year: its original period is pooled too (`from`).
    let (mut expenses, mut disposals, mut capital, mut income) = (vec![], vec![], vec![], vec![]);
    // Members that left before the period: their purchases of their days in still share the group's wash-up.
    let mut departed = Vec::new();
    for (m, c) in &ctxs {
        let (m, c) = (*m, c.clone());
        let joined = v::parse_date(&m.joined).unwrap();
        let left = m.left.as_deref().and_then(v::parse_date).unwrap_or(p.end);
        let (bills, sales, assets) = ledger::recovery_sources(st, &c, from.max(joined), p.end.min(left)).await?;
        let bills: Vec<StoredExpense> = bills
            .into_iter()
            .filter(|e| e.data.tax_point().is_some_and(|d| m.covers(d) && !g.internal_purchase(c.id, &e.data)))
            .collect();
        // Each asset the group's between its owner's joining and leaving, whatever day of the period those fall on (its
        // days in groups: also before a registration again after a restore).
        let in_group = Some(crate::vat_group::Membership::load(st, &c).await?.year_ends());
        let assets: Vec<recovery::CapitalAsset> =
            assets.into_iter().map(|a| recovery::CapitalAsset { in_group: in_group.clone(), ..a }).collect();
        whose.extend(bills.iter().map(|e| (e.id, c.id)).chain(assets.iter().map(|a| (a.id, c.id))));
        expenses.extend(bills);
        disposals.extend(sales.into_iter().filter(|(d, _)| m.covers(*d)));
        capital.extend(assets);
        income.extend(crate::bank::income(st, &c).await?.into_iter().filter(|i| m.covers(i.date)));
        let valid = |i: &Stored| tax_date(i).is_some_and(|d| m.covers(d));
        let emirate = c.profile(&st.db).await?.address.emirate;
        if c.id == ctx.id {
            all.others.retain(valid);
            continue;
        }
        // A member in the group for part of the period (a day the FTA set) brings its documents of those days only.
        let mut x = vat_inputs(st, &c, &m.part(p).unwrap_or(*p), Some((ctx, m, &supplies))).await?;
        deferred.extend(x.history.iter().filter_map(|e| Some((e.id, e.deferral.clone()?))));
        x.others.retain(valid);
        // Box 1a-1g of the member's own establishment when a document names none (`vat_figures` takes the profile's).
        for i in x.invoices.iter_mut().chain(&mut x.others) {
            if i.doc.input.emirate.is_none() {
                i.doc.input.emirate = emirate.clone()
            }
        }
        for r in x.bad_debts.iter_mut().filter(|r| r.emirate.is_none()) {
            r.emirate = emirate.clone()
        }
        all.others.extend(x.others);
        if !members.iter().any(|member| member.id == c.id) {
            departed.push(c.id);
            continue;
        }
        member_years.extend(MemberYear::of(c.id, &x.recovery));
        // Keep navigation metadata outside approved figures. History includes
        // changes to input tax on bills from earlier periods.
        let ids = x
            .invoices
            .iter()
            .chain(&x.self_billed)
            .chain(&x.drafts)
            .map(|i| i.id)
            .chain(x.expenses.iter().chain(&x.liabilities).chain(&x.history).map(|e| e.id))
            .chain(x.income.iter().map(|i| i.id))
            .chain(x.bad_debts.iter().map(|r| r.invoice))
            .chain(
                x.pending
                    .iter()
                    .chain(&x.ahead)
                    .chain(&x.issued_ahead)
                    .chain(&x.income_journals)
                    .chain(&x.unreadable)
                    .chain(&x.bad_debt_candidates)
                    .chain(&x.retention_held)
                    .chain(&x.zone_shortages)
                    .copied(),
            );
        all.ref_companies.extend(ids.map(|id| (id, c.id)));
        all.invoices.extend(x.invoices);
        all.expenses.extend(x.expenses);
        all.liabilities.extend(x.liabilities);
        all.pending.extend(x.pending);
        all.ahead.extend(x.ahead);
        all.issued_ahead.extend(x.issued_ahead);
        all.drafts.extend(x.drafts);
        all.unanswered.extend(x.unanswered);
        all.income.extend(x.income);
        all.income_journals.extend(x.income_journals);
        all.cutovers.extend(x.cutovers);
        all.late.extend(x.late);
        all.expired.extend(x.expired);
        all.unverified.extend(x.unverified);
        all.self_billed.extend(x.self_billed);
        owner.extend(x.history.iter().map(|e| (e.id, m)));
        if let Some(days) = m.part(p).filter(|days| days != p) {
            all.history_days.extend(x.history.iter().map(|e| (e.id, days)));
        }
        all.history.extend(x.history);
        // A bill from before it joined keeps what its own return recovered.
        all.residual.recovered.extend(x.residual.recovered);
        all.residual.legacy.extend(x.residual.legacy);
        all.unreadable.extend(x.unreadable);
        all.bad_debts.extend(x.bad_debts);
        all.bad_debt_candidates.extend(x.bad_debt_candidates);
        all.retention_held.extend(x.retention_held);
        all.rc_unmet.extend(x.rc_unmet);
        all.zone_shortages.extend(x.zone_shortages);
        if let (Some(a), Some(b)) = (all.einvoicing.as_mut(), x.einvoicing) {
            a.linked.extend(b.linked);
            all.mandatory.extend(x.mandatory);
            all.zero_missing.extend(x.zero_missing);
            all.missing.0.extend(x.missing.0);
            all.missing.1.extend(x.missing.1);
        }
    }
    for e in &mut expenses {
        e.deferral = deferred.get(&e.id).cloned();
    }
    let mut docs = recovery::Docs {
        assigned: None,
        invoices: all.invoices.iter().chain(&all.others).collect(),
        expenses: &expenses,
        disposals: &disposals,
        capital: &capital,
        income: &income,
    };
    // Purchases of the membership take the group's allocation (Art. 55(7) over the pooled documents).
    if let Some((frozen, filed)) = Box::pin(returned(st, ctx, &cal, &all.history)).await? {
        for (id, amounts) in recovery::residual_bills(&s, &cal, &docs, &frozen).recovered {
            all.residual.legacy.remove(&id);
            all.residual.recovered.insert(id, amounts);
        }
        let reports = |e: &StoredExpense, d: Date| owner.get(&e.id).is_some_and(|m| m.covers(d));
        flag_legacy(&cal, &all.history, &filed, &mut all.residual, reports);
    }
    docs.assigned = Some(&all.residual);
    all.recovery = recovery::for_range(&s, &cal, &docs, p.start, p.end);
    // The yearly adjustments the return reports, shared over the members' purchases and assets: their books post the
    // group's figures (`recovery::postings_net_of_assets`), so the reconciliation finds nothing left to explain.
    let adjustments: Vec<_> = recovery::sections(&cal, p.start, p.end)
        .flat_map(|(a, b)| recovery::group_adjustments(&s, &cal, &docs, a, b))
        .collect();
    // What the members of this return keep posts in the books it reads (`shares`); a member that left before it keeps
    // the share of its purchases from its days in too, which its own books post outside them (entered here, and in its
    // own return's reconciliation, `vat_inputs`).
    let posted = |a: &&recovery::GroupAdjustment| whose.get(&a.id).is_some_and(|c| members.iter().any(|m| m.id == *c));
    let members_adjustment = adjustments.iter().filter(posted).map(|a| a.amount).sum::<Decimal>()
        + member_years.iter().map(|y| y.adjustment).sum::<Decimal>();
    // What each member keeps once the return is approved: what its purchases of the period recovered, and its part of
    // the adjustments.
    let in_period = |e: &&StoredExpense| e.data.tax_point().is_some_and(|d| p.start <= d && d <= p.end);
    // A member in the group for part of the period (a day the FTA set) keeps the group's figures for its days only.
    let new = |id: Uuid| {
        let days = g.member(id).and_then(|m| m.part(p)).unwrap_or(*p);
        let (recovered, adjustments, deferred, released) = Default::default();
        // The 12 months before its first day too, and those after its last read now: a purchase in the group counts in
        // the supplies it receives over the 12 months before and after (Decision 13/2026 Art. 6(2)), as assessed here
        // (`verification::Assessor::load_in` counts each once).
        let since = crate::verification::year_before(days.start);
        let mine = |x: &&crate::verification::GroupSupply| x.company != id && since <= x.date;
        let supplies = supplies.iter().filter(mine).cloned().collect();
        let left = departed.contains(&id);
        crate::vat_group::Share {
            start: days.start,
            end: days.end,
            recovered,
            adjustments,
            deferred,
            released,
            left,
            supplies,
        }
    };
    let sharers = members.iter().map(|m| m.id).chain(departed.iter().copied());
    let mut shares: BTreeMap<Uuid, crate::vat_group::Share> = sharers.map(|id| (id, new(id))).collect();
    for e in expenses.iter().filter(in_period) {
        if let (Some(c), Some(amounts)) = (whose.get(&e.id), all.residual.recovered.get(&e.id))
            && let Some(x) = shares.get_mut(c)
        {
            x.recovered.insert(e.id, *amounts);
        }
    }
    for a in &adjustments {
        if let Some(x) = whose.get(&a.id).and_then(|c| shares.get_mut(c)) {
            x.adjustments.push(a.clone());
        }
    }
    // A member that left keeps only the adjustments of its purchases: one with none keeps nothing of this return, and
    // loses what an earlier approval of it gave it (`vat_group::keep_shares`).
    all.shares = shares.into_iter().collect();
    all.residual.adjustments = adjustments;
    all.residual.windows = vec![(p.start, p.end)];
    all.residual.group_supplies = supplies;
    all.members_adjustment = Some(members_adjustment);
    all.member_years = member_years;
    Ok(all)
}

/// The members in the group in period `p` whose own last tax year (`MemberYear`) no return reported: the group's return
/// of the period they joined in is filed without it. With its amount, until a correction or a voluntary disclosure of
/// that return names box 9.
async fn unreported_years(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &Period,
    g: &crate::vat_group::Group,
    members: &[CompanyCtx],
) -> AppResult<Vec<(Uuid, Decimal)>> {
    let cal = require_settings(st, ctx).await?;
    let mut out = Vec::new();
    let mut corrected: Option<Vec<Correction>> = None;
    for (m, c) in g.members.iter().filter_map(|m| Some((m, members.iter().find(|c| c.id == m.company)?))) {
        let Some(joined) = v::parse_date(&m.joined) else { continue };
        let first = vat_period(&cal, joined);
        if first.start > p.start {
            continue;
        }
        let f = load(st, ctx, "vat", first).await?;
        let reported = |a: &Approved| {
            let rows = a.figures["member_years"].as_array();
            rows.into_iter().flatten().any(|y| y["company"] == json!(c.id))
        };
        if f.status != "filed" || f.data.approved.as_ref().is_none_or(reported) {
            continue;
        }
        if corrected.is_none() {
            let days = (first_of(1900 * 12), Date::MAX);
            let returns = corrections_of(st, ctx, "vat", days.0, days.1).await?;
            let disclosed = crate::disclosures::submitted_corrections(st, ctx, "vat", days.0, days.1).await?;
            corrected = Some(returns.into_iter().chain(disclosed).map(|x| x.1).collect());
        }
        let names = |x: &Correction| x.box_id == "9" && x.period == first.start.to_string();
        if corrected.iter().flatten().any(names) {
            continue;
        }
        let days = m.part(&first).unwrap_or(first);
        let own = Box::pin(vat_inputs(st, c, &days, Some((ctx, m, &[])))).await?;
        out.extend(MemberYear::of(c.id, &own.recovery).map(|y| (c.id, y.adjustment)).filter(|y| !y.1.is_zero()));
    }
    Ok(out)
}

/// The stock and the fixed assets, at cost, in the company's books at the end of `day`.
async fn owned_at_end(st: &AppState, ctx: &CompanyCtx, day: Date) -> AppResult<Option<(Uuid, Decimal, Decimal)>> {
    let books = Box::pin(ledger::Books::load(st, ctx)).await?;
    let mut costs: std::collections::HashSet<String> =
        books.register().iter().map(|a| a.terms.accounts().0.to_string()).collect();
    costs.insert(ledger::acct::FIXED_ASSETS.into());
    let (mut stock, mut assets) = (zero(), zero());
    for l in books.postings(ledger::Basis::Accrual).iter().filter(|p| p.date <= day).flat_map(|p| &p.lines) {
        if l.account == ledger::acct::INVENTORY {
            stock += l.debit - l.credit;
        } else if costs.contains(&l.account) {
            assets += l.debit - l.credit;
        }
    }
    // A write-down lowers what the goods are worth, not what they cost (Decree-Law Art. 37).
    let catalogue = crate::items::load_items(st, ctx).await?;
    let held = crate::items::valuations_at(st, ctx, &catalogue, Some(day)).await?;
    stock += held.values().map(crate::items::Valuation::written_down).sum::<Decimal>();
    let (stock, assets) = (stock.max(zero()), assets.max(zero()));
    Ok((!(stock + assets).is_zero()).then_some((ctx.id, stock, assets)))
}

async fn figures(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<(Value, Vec<Check>, Inputs)> {
    // Boxed: the assistant and MCP reach this deep inside their own futures.
    let group = if f.kind == "vat" {
        crate::vat_group::participants(st, ctx, f.period.start, f.period.end).await?
    } else {
        None
    };
    let inp = if f.kind == "vat" {
        let mut inp = if let Some((g, members)) = &group {
            let mut inp = Box::pin(group_inputs(st, ctx, &f.period, g, members)).await?;
            inp.unreported_years = unreported_years(st, ctx, &f.period, g, members).await?;
            inp
        } else {
            Box::pin(vat_inputs(st, ctx, &Box::pin(own_days(st, ctx, &f.period)).await?, None)).await?
        };
        inp.corrections = f.data.corrections.clone();
        inp.foreign = foreign_corrections(st, ctx, &f.period, &inp.corrections).await?;
        if let Some(cal) = &inp.calendar {
            let days = inp.corrections.iter().filter_map(|c| v::parse_date(&c.period));
            let sales = inp.invoices.iter().filter_map(Stored::late_supply_date);
            let corrected: std::collections::BTreeSet<_> =
                days.chain(sales).map(|d| vat_period(cal, d).start).collect();
            for start in corrected {
                let before =
                    crate::disclosures::corrected_in_returns(st, ctx, "vat", start, f.period.end, &inp.others).await?;
                inp.corrected_before.insert(start.to_string(), before);
            }
            let rows = crate::disclosures::disclosed_boxes(&mut *st.db.acquire().await?, ctx, "vat").await?;
            inp.disclosed = rows.into_iter().map(|(start, _)| start.to_string()).collect();
        }
        inp.prefilled = f.data.prefilled.clone();
        inp.box7 = f.data.box7.clone();
        inp.out_of_scope_sales = f.data.out_of_scope_sales.clone();
        // Only while the period holds the cut-over: a journal reversed since, or a document before it, may end that.
        inp.previous_app = still_previous(f.data.previous_app.clone(), &inp.cutovers);
        if inp.calendar.as_ref().is_some_and(|c| c.vat_final == Some(inp.period.end)) {
            let companies = group.as_ref().map_or(std::slice::from_ref(ctx), |(_, members)| members.as_slice());
            // What a member that left before that day owns is its own.
            let end = inp.period.end;
            let there =
                |c: &&CompanyCtx| group.as_ref().is_none_or(|(g, _)| g.member(c.id).is_some_and(|m| m.covers(end)));
            for c in companies.iter().filter(there) {
                inp.owned.extend(owned_at_end(st, c, end).await?);
            }
        }
        inp
    } else {
        inputs(st, ctx, &f.period, if f.kind == "ct" { ct_document } else { in_returns }).await?
    };
    let (mut fig, mut checks) = match f.kind.as_str() {
        "vat" => vat_figures(&ctx.profile(&st.db).await?, &inp, &f.data.adjustments, f.data.refund_requested),
        "excise" => {
            excise::figures(st, ctx, &f.period, &f.data.adjustments, &f.data.corrections, &f.data.stockpile).await?
        }
        _ => ct_figures(st, ctx, f, &inp).await?,
    };
    // Approved or filed without the previous app's figures: it keeps its own, and those are declared by a correction or a
    // voluntary disclosure of it.
    if frozen_figures(f).is_some()
        && let Some(c) = checks.iter_mut().find(|c| c.code == PREVIOUS_MISSING)
    {
        (c.code, c.severity) = (PREVIOUS_UNREPORTED.into(), "warning".into());
    }
    if frozen_figures(f).is_some()
        && let Some(c) = checks.iter_mut().find(|c| c.code == UNREGISTERED_SALES)
    {
        c.severity = "warning".into(); // declared by a correction or a disclosure of it
    }
    // An Excise return is a calendar month of the movements recorded here: those before the cut-over are recorded too.
    if f.kind == "excise"
        && let Some(c) = cut_over(st, ctx, &f.period).await?.filter(|c| c.within)
    {
        check(&mut checks, "excise_cut_over_in_period", "warning", vec![c.on.to_string()]);
    }
    if let Some((g, members)) = group {
        fig["group_trn"] = json!(g.trn);
        fig["members"] = json!(members.iter().map(|m| m.id).collect::<Vec<_>>())
    }
    Ok((fig, checks, inp))
}

/// VAT311 support. Use the reporting population, allocated residual VAT and the same dated changes
/// as VAT 201. Released tax may belong to a purchase from an earlier period.
pub(crate) async fn refund_purchases(
    st: &AppState,
    ctx: &CompanyCtx,
    p: Period,
) -> AppResult<Vec<(Decimal, Uuid, StoredExpense)>> {
    let filing = load(st, ctx, "vat", p).await?;
    let (live, _, inp) = Box::pin(figures(st, ctx, &filing)).await?;
    let shown = frozen_figures(&filing).unwrap_or(&live);
    let mut tax = BTreeMap::<Uuid, Decimal>::new();
    for e in &inp.expenses {
        let mut vat = e.data.totals().recoverable_vat_aed;
        if !e.data.cash_blocked()
            && let Some((nine, ten)) = inp.residual.recovered.get(&e.id)
        {
            vat += *nine + *ten;
        }
        tax.insert(e.id, vat);
    }
    for change in shown["input_vat"]["changes"].as_array().into_iter().flatten() {
        let Some(id) = change["expense_id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else { continue };
        for key in ["box9", "box10"] {
            if let Some(value) = change[key].as_str().and_then(|s| s.parse::<Decimal>().ok()) {
                *tax.entry(id).or_default() += value;
            }
        }
    }
    Ok(inp
        .history
        .into_iter()
        .filter_map(|e| {
            let vat = tax.remove(&e.id)?;
            let company = inp.ref_companies.get(&e.id).copied().unwrap_or(ctx.id);
            (vat > Decimal::ZERO && !e.data.credit_note).then_some((round2(vat), company, e))
        })
        .collect())
}

/// The days of VAT period `p` a company's own return reports: all of them, but those its VAT group's representative's
/// return reports (`vat_group::Membership::own`: a member's periods in the group, and of one it joined or left within
/// on a day the FTA set, those days), live, restored or registered again; once filed, the days it reported, kept with
/// it. `409 vat_representative` when the group's return reports them all.
pub(crate) async fn own_days(st: &AppState, ctx: &CompanyCtx, p: &Period) -> AppResult<Period> {
    let kept: Option<(String, Option<Date>, Option<Date>)> = sqlx::query_as(
        "SELECT status, reported_from, reported_until FROM filings \
         WHERE company_id = $1 AND kind = 'vat' AND period_start = $2",
    )
    .bind(ctx.id)
    .bind(p.start)
    .fetch_optional(&st.db)
    .await?;
    let kept = kept.filter(|k| k.0 == "filed").map(|k| (k.1, k.2));
    let membership = crate::vat_group::Membership::load(st, ctx).await?;
    if kept.is_none() && membership.others.is_empty() {
        return Ok(*p);
    }
    reported_days(kept, &membership, p, &holidays(&st.db, ctx.id).await?)?
        .ok_or_else(|| AppError::conflict("vat_representative", "The VAT group's representative files this period"))
}

/// `own_days` from what its filed return kept (`reported_from`, `reported_until`; both `None`: all of `p`) and its days
/// in VAT groups; `None`: none of them.
fn reported_days(
    filed: Option<(Option<Date>, Option<Date>)>,
    membership: &crate::vat_group::Membership,
    p: &Period,
    h: &Holidays,
) -> AppResult<Option<Period>> {
    match filed {
        Some((from, until)) => Ok(Some(Period { start: from.unwrap_or(p.start), end: until.unwrap_or(p.end), ..*p })),
        None => membership.own(p, h),
    }
}

fn ledger_basis(b: corporate_tax::Basis) -> ledger::Basis {
    if b == corporate_tax::Basis::Cash { ledger::Basis::Cash } else { ledger::Basis::Accrual }
}

/// The period's revenue, classified for a Qualifying Free Zone Person, from the postings of the basis the return uses.
fn qfzp_lines(
    books: &ledger::Books,
    postings: &[ledger::Posting],
    p: &Period,
    profile: &corporate_tax::Profile,
    overrides: &BTreeMap<Uuid, String>,
    gaps: &transfer_pricing::Gaps,
) -> Vec<qfzp::Line> {
    let income = |code: &str| books.account(code).kind == ledger::AccountType::Income;
    let mut lines = qfzp::classify(postings, books.invoices(), income, p.start, p.end, &profile.qfzp_rules, overrides);
    qfzp::market_revenue(&mut lines, p.start, gaps);
    lines
}

/// Why a Qualifying Free Zone Person's Tax Period failed (CT Law Art. 18(1); MD 229/2025 Art. 5(1)), if it did: the
/// de minimis, or a condition its return answered "not met" (an unanswered one counts as met; `qfzp::answer`).
fn qfzp_failure(de_minimis_met: bool, inputs: &corporate_tax::PeriodInputs) -> Option<&'static str> {
    if !de_minimis_met {
        return Some("de_minimis");
    }
    qfzp::CONDITIONS.into_iter().find(|c| qfzp::answer(&inputs.qfzp_conditions, inputs.audited, c) == Some(false))
}

/// What the values recorded in a Tax Group member's own returns put on its documents (`transfer_pricing::Gaps`) in the
/// Tax Period holding `day` and before it, without the documents dealt inside the group (`removed`: those with another
/// member since both were in it, Art. 42(1)); manual lines stay. Then the documents the period's schedule holds early
/// (`Schedule::across`).
pub(crate) async fn group_tp(
    st: &AppState,
    ctx: &CompanyCtx,
    profile: &corporate_tax::Profile,
    day: Date,
    removed: impl Fn(Uuid) -> bool,
) -> AppResult<(transfer_pricing::Gaps, Vec<Uuid>)> {
    let s = require_settings(st, ctx).await?;
    if !s.ct_started(day) {
        return Ok(Default::default());
    }
    let f = load(st, ctx, "ct", ct_period(&s, day)).await?;
    let earlier = tp_carried_into(st, ctx, &s, profile, f.period.start, &removed).await?;
    if profile.related_parties.is_empty() {
        return Ok((earlier, Vec::new()));
    }
    let mut inp = Box::pin(tp_inputs(st, ctx, &s, profile, &profile.related_parties, &f.period)).await?;
    inp.invoices.retain(|x| !removed(x.id));
    inp.expenses.retain(|x| !removed(x.id));
    let (tp, mut gaps, ..) = transfer_pricing_of(profile, &inp, &f.data, &earlier, &mut BTreeMap::new());
    // A group return filed with the whole difference in it is worked out again as it was then.
    if crate::tax_group::memberships(st, ctx).await?.iter().any(|g| g.taxed_at_once(day)) {
        gaps = gaps.at_once(&tp);
    }
    Ok((gaps, tp.across.unwrap_or_default()))
}

/// CTGTGR1 §8.4.4. A declared pre-grouping amount does not carry dates.
/// Use the company's own history when available, otherwise test from joining.
pub(crate) async fn pre_grouping_since(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settings,
    profile: &corporate_tax::Profile,
    joined: Date,
) -> AppResult<Date> {
    let previous = ct_period(s, joined.previous_day().unwrap_or(joined));
    let oldest = if let Some(carried) = ct_carried_in(st, ctx, joined).await? {
        carried.losses.into_iter().map(|b| b.origin_end).min()
    } else {
        let past = load(st, ctx, "ct", previous).await?;
        carried_from(&past).and_then(ct_result).and_then(|r| r.losses_after.into_iter().map(|b| b.origin_end).min())
    };
    let known = oldest.or_else(|| {
        profile
            .opening_losses
            .iter()
            .filter(|b| {
                b.origin_end < joined && corporate_tax::valid_loss_origin(profile.entity, s.ct_first, b.origin_end)
            })
            .map(|b| b.origin_end)
            .min()
    });
    Ok(known.map_or(joined, |end| ct_period(s, end).start))
}

/// A Corporate Tax return's own choices (manual adjustments and period inputs) for the period that
/// contains `day`, for a Tax Group computing its members.
pub(crate) async fn ct_choices(
    st: &AppState,
    ctx: &CompanyCtx,
    day: Date,
) -> AppResult<(BTreeMap<String, Decimal>, corporate_tax::PeriodInputs)> {
    let s = require_settings(st, ctx).await?;
    if !s.ct_started(day) {
        return Ok(Default::default());
    }
    let f = load(st, ctx, "ct", ct_period(&s, day)).await?;
    Ok((f.data.adjustments, f.data.ct))
}

fn checklist_items(kind: &str) -> &'static [&'static str] {
    match kind {
        "vat" => &VAT_CHECKLIST,
        "excise" => &excise::CHECKLIST,
        _ => &CT_CHECKLIST,
    }
}

/// VAT checks that block approval until the adviser's decision is confirmed with a reason (the checklist item beside
/// each): the cash supplies of 12 months above AED 1,000,000, where the decision says neither how the months are counted
/// nor which supplies lose recovery (MD 256/2026 Art. 3(2); docs/TAX-FILING.md "Cash payments").
const REVIEWED_CHECKS: [(&str, &str); 1] = [("input_tax_cash_over_aggregate", "cash_aggregate_reviewed")];

/// The checklist items `checks` add to a return of `kind` (`REVIEWED_CHECKS`).
fn review_items(kind: &str, checks: &[Check]) -> Vec<&'static str> {
    let raised = |code: &str| kind == "vat" && checks.iter().any(|c| c.code == code);
    REVIEWED_CHECKS.iter().filter(|(code, _)| raised(code)).map(|(_, item)| *item).collect()
}

/// Approved figures as this version writes them, to compare with live ones and to fill the EmaraTax template: CT
/// snapshots approved before 2026-12 hold loss dates as `[year, day of year]`; VAT snapshots approved before 14 December
/// 2026 an adjustment column in box 10, whose figure is box 9's (`fold_box10`; the totals are the same). The stored
/// snapshot itself is never rewritten.
pub(crate) fn current_form(figures: &Value) -> Value {
    let mut out = figures.clone();
    if let Some(r) = figures.get("ct_result").and_then(|r| corporate_tax::Result::deserialize(r).ok()) {
        out["ct_result"] = json!(r);
    }
    if let Some(boxes) = out.get_mut("boxes").and_then(Value::as_array_mut) {
        let ten = boxes.iter_mut().find(|b| b["box"] == "10").map(|b| b["adjustment"].take());
        if let Some((moved, nine)) = ten.filter(|x| !x.is_null()).zip(boxes.iter_mut().find(|b| b["box"] == "9")) {
            let n = |v: &Value| v.as_str().and_then(|x| x.parse::<Decimal>().ok()).unwrap_or_default();
            nine["adjustment"] = json!(n(&nine["adjustment"]) + n(&moved));
        }
    }
    plain_zeros(&mut out);
    out
}

/// A zero kept with a minus sign ("-0.00"), in figures saved earlier or summed without rounding, without it.
fn plain_zeros(v: &mut Value) {
    match v {
        Value::String(s) if crate::calc::plain_zero(s).len() < s.len() => {
            s.remove(0);
        }
        Value::Array(all) => all.iter_mut().for_each(plain_zeros),
        Value::Object(all) => all.values_mut().for_each(plain_zeros),
        _ => {}
    }
}

/// The same figures, however many decimals a number is written with ("0", "0.00").
fn same_figures(a: &Value, b: &Value) -> bool {
    let number = |s: &str| s.parse::<Decimal>().ok();
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same_figures(v, w)))
        }
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(v, w)| same_figures(v, w)),
        (Value::String(a), Value::String(b)) => a == b || number(a).is_some_and(|x| number(b) == Some(x)),
        _ => a == b,
    }
}

/// Leaves out of `live` every key, at any depth, that `approved` does not have.
fn keep_known(live: &mut Value, approved: &Value) {
    match (live, approved) {
        (Value::Object(l), Value::Object(a)) => {
            l.retain(|k, _| a.contains_key(k));
            l.iter_mut().for_each(|(k, v)| keep_known(v, &a[k]));
        }
        (Value::Array(l), Value::Array(a)) => l.iter_mut().zip(a).for_each(|(l, a)| keep_known(l, a)),
        _ => {}
    }
}

/// Whether live figures differ from approved ones in what the approval held. For Corporate Tax, a part a later version
/// shows that the snapshot never had (a new schedule, a list in one) is no change: its effect on the tax is in
/// `ct_result`, which is compared; nor are the R&D projects with what the books hold for each, a starting point for the
/// claim only, how the liabilities split into current and non-current, as loans fall due, and what of the other income
/// is shown as dividends. VAT and Excise compare everything, as their optional parts carry amounts of their own.
fn changed_since(kind: &str, approved: &Value, live: &Value) -> bool {
    let (mut live, mut approved) = (live.clone(), current_form(approved));
    plain_zeros(&mut live);
    if kind == "ct" {
        if let (Some(l), Some(a)) = (live.as_object_mut(), approved.as_object()) {
            l.retain(|k, _| a.contains_key(k));
            // What carries the tax is compared whole, but for the parts named below.
            for (k, v) in l.iter_mut().filter(|(k, _)| !["ct_result", "rd", "qfzp"].contains(&k.as_str())) {
                keep_known(v, &a[k]);
            }
        }
        // The breakdown of credits used, why the credits carried in were lost and the losses brought in were absent on
        // older approvals. The totals still compare.
        for (path, key) in [
            ("/rd", "used_from"),
            ("/ct_result/rd", "used_from"),
            ("/rd", "carried_lost"),
            ("/ct_result/rd", "carried_lost"),
            ("/ct_result", "losses_brought_in"),
            ("/ct_result", "continuity_failed"),
            ("/ct_result", "continuity_cut"),
            ("/ct_result", "start"),
            ("/ct_result", "qualifying_free_zone"),
            ("/ct_result", "interest_inputs"),
            ("/ct_result", "qualifying_income"),
            ("/ct_result", "timing_difference"),
            ("/ct_result", "accrual_unrealised"),
            ("/ct_result", "transfers"),
            ("/ct_result", "basis_change"),
            ("/ct_result", "turnover"),
            ("/qfzp", "qualifying_income"),
        ] {
            if approved.pointer(path).is_some_and(|s| s.get(key).is_none())
                && let Some(s) = live.pointer_mut(path).and_then(Value::as_object_mut)
            {
                s.remove(key);
            }
        }
        for v in [&mut live, &mut approved] {
            if let Some(rd) = v.get_mut("rd").and_then(Value::as_object_mut) {
                rd.remove("projects");
            }
            let position = v.pointer_mut("/accounting_schedule/financial_position").and_then(Value::as_array_mut);
            if let Some(lines) = position {
                lines.retain(|l| l["key"] != "current_liabilities" && l["key"] != "non_current_liabilities");
            }
            let result = v.pointer_mut("/accounting_schedule/profit_or_loss").and_then(Value::as_array_mut);
            if let Some(lines) = result {
                lines.retain(|l| l["key"] != "dividends" && l["key"] != "other_revenue");
            }
        }
    }
    // The tax years of members a VAT group's return takes over were not listed on older approvals; what they come to is in
    // the boxes.
    if kind == "vat"
        && approved.get("member_years").is_none()
        && let Some(l) = live.as_object_mut()
    {
        l.remove("member_years");
    }
    // A VAT return approved when boxes 9 and 10 held only the recovered share of the net value keeps those amounts: the
    // rule changed, not the books.
    if kind == "vat"
        && approved.get("input_net").is_none()
        && live.as_object_mut().and_then(|l| l.remove("input_net")).is_some()
    {
        let was =
            |id: &Value| approved["boxes"].as_array()?.iter().find(|b| b["box"] == *id).map(|b| b["amount"].clone());
        for b in live["boxes"].as_array_mut().into_iter().flatten().filter(|b| b["box"] == "9" || b["box"] == "10") {
            if let Some(amount) = was(&b["box"]) {
                b["amount"] = amount;
            }
        }
    }
    !same_figures(&approved, &live)
}

fn frozen_figures(f: &Ctx) -> Option<&Value> {
    f.data
        .approved
        .as_ref()
        .filter(|_| matches!(f.status.as_str(), "approved" | "submitted" | "filed"))
        .map(|a| &a.figures)
}

/// VAT still to file, on the same basis as the displayed return. Assessed liabilities come
/// separately from the FTA account. A snapshot of transactions alone omits saved adjustments.
pub(crate) async fn forecast_vat(st: &AppState, ctx: &CompanyCtx, p: Period) -> AppResult<Decimal> {
    let f = load(st, ctx, "vat", p).await?;
    if f.status == "filed" {
        return Ok(Decimal::ZERO);
    }
    let live;
    let shown = match frozen_figures(&f) {
        Some(approved) => approved,
        None => {
            live = Box::pin(figures(st, ctx, &f)).await?.0;
            &live
        }
    };
    Ok(shown["payable"].as_str().and_then(|x| x.parse().ok()).unwrap_or_default())
}

async fn render(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<Value> {
    let frozen = frozen_figures(f);
    // EX203D depends on the catalogue at approval. Reading an archived EX200 must work even
    // when an older installation subsequently removed an item's excise classification.
    let snapshot = f.data.approved.as_ref().filter(|_| frozen.is_some() && f.kind == "excise");
    let (live, checks, inp) = match snapshot {
        Some(a) if f.status == "filed" => (a.figures.clone(), Vec::new(), Inputs::empty(f.period)),
        _ => match figures(st, ctx, f).await {
            Ok(calculated) => calculated,
            Err(_) if snapshot.is_some() => {
                // Flag it as changed. Filing still validates the live books under the company lock.
                (Value::Null, Vec::new(), Inputs::empty(f.period))
            }
            Err(e) => return Err(e),
        },
    };
    let mut shown = frozen.unwrap_or(&live).clone();
    // The version shown: a change sent back with it is refused once the return or, for an approval, its figures changed
    // (`unchanged`).
    let revision = v::revision(ctx.dek.as_slice(), &stored(f), &shown);
    plain_zeros(&mut shown);
    // Salaries per emirate are payroll totals: not shown from a snapshot to a member live figures leave them out for.
    if !ctx.payroll_totals {
        for row in shown.pointer_mut("/qfzp_schedule/emirates").and_then(Value::as_array_mut).into_iter().flatten() {
            row["salaries"] = Value::Null;
        }
        // So is the salaries line of the return as EmaraTax shows it (B117).
        let lines = shown.pointer_mut("/accounting_schedule/profit_or_loss").and_then(Value::as_array_mut);
        for l in lines.into_iter().flatten().filter(|l| l["key"] == "salaries") {
            (l["amount"], l["aed"]) = (Value::Null, Value::Null);
        }
    }
    let vat_accounts = match f.kind.as_str() {
        // Read from the whole books: a record that cannot be read leaves the return itself shown, without it.
        "vat" => vat_accounts_of(st, ctx, f, &shown, &inp).await.unwrap_or_else(|e| {
            tracing::warn!("VAT accounts of {} not reconciled: {e:?}", f.period.start);
            Value::Null
        }),
        _ => Value::Null,
    };
    // Live and outside the figures: recording a check after approval is no change to the approved return.
    let mut ref_companies = BTreeMap::new();
    if !inp.ref_companies.is_empty() {
        let changed =
            shown["input_vat"]["changes"].as_array().into_iter().flatten().filter_map(|c| c["expense_id"].as_str());
        for id in checks.iter().flat_map(|c| c.refs.iter().map(String::as_str)).chain(changed) {
            if let Some(company) = id.parse::<Uuid>().ok().and_then(|i| inp.ref_companies.get(&i)) {
                ref_companies.insert(id, *company);
            }
        }
    }
    let unverified: Decimal = inp.unverified.iter().map(|(_, vat)| *vat).sum();
    let reviews = review_items(&f.kind, &checks);
    let checklist: Vec<Value> = checklist_items(&f.kind)
        .iter()
        .chain(&reviews)
        .map(|item| {
            let mut out = match f.data.checklist.iter().find(|c| c.item == *item) {
                Some(c) => json!({ "item": item, "confirmed_by": c.name, "confirmed_at": c.at, "note": c.note }),
                None => json!({ "item": item }),
            };
            if reviews.contains(item) {
                out["reason"] = json!(true); // confirmed with the reason as its note
            }
            out
        })
        .collect();
    // A filed Corporate Tax return locks nothing itself: it offers to close the books to its period's end while they
    // are open there (B102; docs/CORPORATE-TAX.md "Filing").
    let open_books = f.kind == "ct"
        && f.status == "filed"
        && books_closed_until(&st.db, ctx.id).await?.is_none_or(|d| d < f.period.end);
    let mut out = json!({
        "kind": f.kind, "period_start": f.period.start.to_string(), "period_end": f.period.end.to_string(),
        "due_date": f.period.due.to_string(), "status": f.status,
        "revision": revision,
        "offer_close_books": open_books.then(|| f.period.end.to_string()),
        "checklist": checklist, "checks": checks, "ref_companies":ref_companies,
        "stockpile": f.data.stockpile, "adjustments": f.data.adjustments, "corrections": f.data.corrections, "ct_errors": f.data.ct_errors,
        "notes": f.data.notes,
        "prefilled": f.data.prefilled, "box7": f.data.box7,
        // The section "From your previous app": whose figures the return needs, and those entered.
        "previous_app_days": cut_over_rows(inp.cutovers.iter().filter(|c| c.within)),
        "previous_app": f.data.previous_app,
        "out_of_scope_sales": f.data.out_of_scope_sales,
        "ai_review": f.data.ai_review,
        "approved": f.data.approved.as_ref().map(|a| json!({ "by": a.by, "at": a.at })),
        "changed_since_approval": frozen.is_some_and(|a| changed_since(&f.kind, a, &live)),
        "unverified_input_tax": (!inp.unverified.is_empty()).then_some(unverified),
        // Deferred until verified (B177): what this return keeps out of box 9 and what it takes back in.
        "deferred_input_tax": shown["input_vat"]["deferred"].clone(),
        "released_input_tax": shown["input_vat"]["released"].clone(),
        "filing": f.data.filing, "filing_changes": f.data.marks,
        "vat_accounts": vat_accounts,
        (f.kind.as_str()): shown,
    });
    reporting_days(&mut out, &f.period, &inp.period);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/tax-settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/tax-settings/holidays", get(list_holidays))
        .route(
            "/api/companies/{cid}/tax-settings/holidays/{day}",
            axum::routing::put(put_holiday).delete(delete_holiday),
        )
        .route("/api/companies/{cid}/filing-provider", get(get_provider).put(put_provider))
        .route("/api/companies/{cid}/ai", get(ai::get_settings).put(ai::put_settings))
        .route("/api/companies/{cid}/filings", get(overview))
        .route("/api/companies/{cid}/filings/archive", get(archive_list))
        .route("/api/companies/{cid}/filings/{kind}/{start}/archive", post(archive))
        .route("/api/companies/{cid}/filings/{kind}/{start}", get(read).put(update))
        .route("/api/companies/{cid}/filings/{kind}/{start}/request-review", post(request_review))
        .route("/api/companies/{cid}/filings/{kind}/{start}/confirm", post(confirm))
        .route("/api/companies/{cid}/filings/{kind}/{start}/ai-review", post(ai_review))
        .route("/api/companies/{cid}/filings/{kind}/{start}/approve", post(approve))
        .route("/api/companies/{cid}/filings/{kind}/{start}/reopen", post(reopen))
        .route("/api/companies/{cid}/filings/{kind}/{start}/submit", post(submit))
        .route("/api/companies/{cid}/filings/{kind}/{start}/mark-filed", post(mark_filed).put(correct_filed))
        .route("/api/companies/{cid}/filings/{kind}/{start}/take-back", post(take_back))
        .route("/api/companies/{cid}/filings/{kind}/{start}/export", get(export))
        .route("/api/companies/{cid}/filings/vat/{start}/emaratax-template", post(emaratax_template))
        .route(
            "/api/companies/{cid}/filings/ct/{start}/classification",
            get(get_classification).put(put_classification),
        )
        .route("/api/companies/{cid}/filings/ct/{start}/transfer-pricing", get(export_tp))
        .route("/api/companies/{cid}/filings/ct/{start}/local-file", get(export_local_file))
        .route("/api/companies/{cid}/filings/ct/{start}/qfzp-evidence", get(export_qfzp_evidence))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let mut out = settings_json(settings(&st.db, ctx.id).await?);
    let decides = group_decides_deferral(&st, &ctx).await?;
    let defer: bool = sqlx::query_scalar("SELECT defer_unverified_vat FROM companies WHERE id = $1")
        .bind(decides.unwrap_or(ctx.id))
        .fetch_one(&st.db)
        .await?;
    out["defer_unverified_vat"] = json!(defer);
    if decides.is_some() {
        out["defer_set_by_group"] = json!(true);
    }
    Ok(Json(out))
}

/// The representative of the VAT group `ctx` is a member of (or is to join), when it is another company: the group is one
/// taxable person (Decree-Law Art. 14), so its representative's "defer input VAT until verified" decides the member's
/// days in the group (`deferrals`), and the member's own setting only its days outside it.
async fn group_decides_deferral(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Uuid>> {
    let g = crate::vat_group::load(st, ctx).await?;
    let now = today();
    Ok(g.filter(|g| g.representative != ctx.id && g.member(ctx.id).is_some_and(|m| m.current(now)))
        .map(|g| g.representative))
}

fn settings_json(s: Option<Settings>) -> Value {
    match s {
        Some(s) => json!({
            "configured": true, "vat_period_months": s.vat_months, "vat_first_period_start": s.vat_anchor.to_string(),
            "vat_first_period_end": s.vat_first_end.map(|d| d.to_string()),
            "vat_final_period_end": s.vat_final.map(|d| d.to_string()), "vat_changes": s.vat_changes,
            "ct_year_end_month": s.ct_year_end_month, "reminders": s.reminders,
            "ct_first_period_start": s.ct_first.map(|f| f.0.to_string()),
            "ct_uae_formation": s.ct_uae_formation,
            "ct_first_period_end": s.ct_first.map(|f| f.1.to_string()),
            "ct_transitions": s.ct_transitions,
            "tourist_refund_scheme": s.tourist_refunds, "rc_declarations": s.rc_declarations,
        }),
        None => {
            json!({ "configured": false, "vat_period_months": 3, "vat_first_period_start": null, "ct_year_end_month": 12, "reminders": true,
                    "tourist_refund_scheme": false, "rc_declarations": "refuse" })
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    vat_period_months: i32,
    vat_first_period_start: String,
    vat_first_period_end: Option<String>,
    vat_final_period_end: Option<String>,
    /// Every change the FTA made to the VAT periods (`VatChange`), in date order; left out: unchanged.
    vat_changes: Option<Vec<VatChangeIn>>,
    ct_year_end_month: i32,
    reminders: Option<bool>,
    ct_first_period_start: Option<String>,
    ct_first_period_end: Option<String>,
    ct_uae_formation: Option<bool>,
    ct_transition_period_start: Option<String>,
    ct_transition_period_end: Option<String>,
    /// Left out: unchanged.
    tourist_refund_scheme: Option<bool>,
    /// `refuse` or `warn` (`rc_policy`); left out: unchanged.
    rc_declarations: Option<String>,
    /// Keep input VAT out of box 9 until the supplier and the supply are verified (B177); left out: unchanged.
    defer_unverified_vat: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VatChangeIn {
    start: String,
    months: i32,
    end: Option<String>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    if ![1, 3, 12].contains(&req.vat_period_months) {
        e.add("vat_period_months", "invalid");
    }
    let anchor = v::parse_date(&req.vat_first_period_start);
    if anchor.is_none() {
        e.add("vat_first_period_start", "invalid_date");
    }
    if !(1..=12).contains(&req.ct_year_end_month) {
        e.add("ct_year_end_month", "out_of_range");
    }
    if req.rc_declarations.as_deref().is_some_and(|p| p != "refuse" && p != "warn") {
        e.add("rc_declarations", "invalid");
    }
    // First Tax Period: 6 to 18 months, ending on the last day of the financial year-end month (CTP003).
    let date_of = |field: &str, raw: &Option<String>, e: &mut Errors| match raw
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
    {
        None => None,
        Some(x) => {
            let d = v::parse_date(x);
            if d.is_none() {
                e.add(field, "invalid_date");
            }
            d
        }
    };
    // The FTA changes the periods of a VAT group as one: its representative's change is every member's.
    let group = crate::vat_group::load(&st, &ctx).await?;
    let mut members = Vec::new();
    if let Some(g) = group.as_ref().filter(|g| g.representative == ctx.id && req.vat_changes.is_some()) {
        members.extend(g.members.iter().filter(|m| m.company != ctx.id));
    }
    let mut tx = ctx.begin_exclusive_with(&st.db, &members.iter().map(|m| m.company).collect::<Vec<_>>()).await?;
    let old = settings(&st.db, ctx.id).await?;
    let mut vat_changes = Vec::new();
    for (i, c) in req.vat_changes.iter().flatten().enumerate() {
        let start = date_of(&format!("vat_changes.{i}.start"), &Some(c.start.clone()), &mut e);
        let end = date_of(&format!("vat_changes.{i}.end"), &c.end, &mut e);
        match start {
            Some(start) => vat_changes.push(VatChange { start, months: c.months, end }),
            None if c.start.trim().is_empty() => e.add(format!("vat_changes.{i}.start"), "required"),
            None => {}
        }
    }
    if req.vat_changes.is_none() {
        vat_changes = old.as_ref().map(|o| o.vat_changes.clone()).unwrap_or_default();
    }
    let vat_first_end = if req.vat_first_period_end.is_none() {
        old.as_ref().and_then(|o| o.vat_first_end)
    } else {
        date_of("vat_first_period_end", &req.vat_first_period_end, &mut e)
    };
    let vat_final = if req.vat_final_period_end.is_none() {
        old.as_ref().and_then(|o| o.vat_final)
    } else {
        date_of("vat_final_period_end", &req.vat_final_period_end, &mut e)
    };
    if anchor.is_some_and(|d| d.day() != 1) && vat_first_end.is_none() {
        e.add("vat_first_period_end", "required")
    }
    if vat_first_end.is_some_and(|end| Some(end) < anchor) {
        e.add("vat_first_period_end", "out_of_range")
    } else if vat_first_end.is_some_and(|end| end.next_day().is_none_or(|n| n.day() != 1)) {
        e.add("vat_first_period_end", "not_month_end") // the next period starts on the 1st
    }
    if vat_final.is_some_and(|end| Some(end) < vat_first_end.or(anchor)) {
        e.add("vat_final_period_end", "out_of_range")
    }
    if vat_changes.len() > 50 {
        e.add("vat_changes", "too_many");
    } else if req.vat_changes.as_ref().is_none_or(|c| c.len() == vat_changes.len()) // each day read
        && let Some((i, field, code)) =
            invalid_vat_change(&vat_changes, anchor.filter(|_| vat_first_end.is_some()), vat_final)
    {
        e.add(format!("vat_changes.{i}.{field}"), code);
    }
    let first_start = date_of("ct_first_period_start", &req.ct_first_period_start, &mut e);
    let first_end = date_of("ct_first_period_end", &req.ct_first_period_end, &mut e);
    let change_start = date_of("ct_transition_period_start", &req.ct_transition_period_start, &mut e);
    let change_end = date_of("ct_transition_period_end", &req.ct_transition_period_end, &mut e);
    for (a, b, field_a, field_b) in [
        (first_start, first_end, "ct_first_period_start", "ct_first_period_end"),
        (change_start, change_end, "ct_transition_period_start", "ct_transition_period_end"),
    ] {
        match (a, b) {
            (Some(start), Some(end)) if !corporate_tax::period_length(start, end, 6, 18) => {
                e.add(field_b, "first_period_length")
            }
            (Some(_), None) => e.add(field_b, "required"),
            (None, Some(_)) => e.add(field_a, "required"),
            _ => {}
        }
    }
    e.finish()?;
    let first = if req.ct_first_period_start.is_none() && req.ct_first_period_end.is_none() {
        old.as_ref().and_then(|o| o.ct_first)
    } else {
        first_start.zip(first_end)
    };
    let ct_uae_formation = first.is_some_and(|(a, b)| postponable(a, b))
        && req
            .ct_uae_formation
            .unwrap_or_else(|| old.as_ref().is_some_and(|o| o.ct_first == first && o.ct_uae_formation));
    let mut changes = old.as_ref().map(|o| o.ct_transitions.clone()).unwrap_or_default();
    let standalone_saved: Vec<(Date, Date)> = sqlx::query_as(
        "SELECT period_start,period_end FROM filings WHERE company_id=$1 AND kind='ct' ORDER BY period_start",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    let mut group_saved: Vec<(Date, Date)> = Vec::new();
    for g in crate::tax_group::memberships(&st, &ctx).await? {
        group_saved.extend(g.filed_intervals());
    }
    group_saved.sort();
    group_saved.dedup();
    let mut all_saved = standalone_saved.clone();
    all_saved.extend_from_slice(&group_saved);
    all_saved.sort();
    all_saved.dedup();
    let ct_changed = old
        .as_ref()
        .is_none_or(|o| o.ct_year_end_month != req.ct_year_end_month || o.ct_first != first || change_start.is_some());
    let shifted = old.as_ref().is_some_and(|o| o.ct_year_end_month != req.ct_year_end_month);
    if let Some((start, end)) = change_start.zip(change_end) {
        if !shifted
            || old.as_ref().is_none_or(|o| ct_period(o, start).start != start)
            || all_saved.last().is_some_and(|(_, b)| start <= *b)
        {
            return Err(AppError::field("ct_transition_period_start", "not_period_start"));
        }
        changes.push(CtTransition { start, end });
    } else if shifted
        && (!all_saved.is_empty()
            || !changes.is_empty()
            || old.as_ref().is_some_and(|o| o.ct_first.is_some() && o.ct_first == first))
        // Legacy settings may already have moved a saved return. Allow restoring the
        // old calendar (including when only group returns exist and the proposed calendar
        // restores a misaligned filed group interval's exact boundaries). Every saved
        // boundary must still match the new settings below.
        && !old.as_ref().is_some_and(|o| {
            standalone_saved.iter().any(|&(a, b)| {
                let p = ct_period(o, a);
                (p.start, p.end) != (a, b)
            }) || group_saved.iter().any(|&(a, b)| {
                let p = ct_period(o, a);
                (p.start, p.end) != (a, b)
                    && !first.is_some_and(|(start, _)| a < start)
                    && ct_bounds(req.ct_year_end_month, first, &changes, a) == (a, b)
            })
        })
    {
        return Err(AppError::field("ct_transition_period_start", "required"));
    }
    let natural = corporate_tax::profile_on(&mut *tx, &ctx).await?.entity == corporate_tax::Entity::NaturalPerson;
    if !valid_ct_calendar(req.ct_year_end_month, first, &changes, natural) {
        if natural {
            return Err(AppError::field("ct_year_end_month", "natural_person_calendar"));
        }
        let field = if change_end.is_some() { "ct_transition_period_end" } else { "ct_first_period_end" };
        return Err(AppError::field(field, "not_year_end"));
    }
    if ct_changed {
        let standalone_broken = standalone_saved.iter().any(|&(a, b)| {
            first.is_some_and(|(start, _)| a < start) || ct_bounds(req.ct_year_end_month, first, &changes, a) != (a, b)
        });
        let group_broken = group_saved.iter().any(|&(a, b)| {
            if first.is_some_and(|(start, _)| a < start) {
                return true;
            }
            let new_a = ct_bounds(req.ct_year_end_month, first, &changes, a);
            if new_a == (a, b) {
                return false;
            }
            // A short first period on the Parent can already differ from a member's regular calendar; reject any CT
            // calendar change that alters the period containing a filed group interval.
            let unchanged_legacy = old.as_ref().is_some_and(|o| {
                let old_a = ct_bounds(o.ct_year_end_month, o.ct_first, &o.ct_transitions, a);
                let old_b = ct_bounds(o.ct_year_end_month, o.ct_first, &o.ct_transitions, b);
                let new_b = ct_bounds(req.ct_year_end_month, first, &changes, b);
                old_a != (a, b) && new_a == old_a && new_b == old_b
            });
            !unchanged_legacy
        });
        if standalone_broken || group_broken {
            return Err(AppError::field("ct_year_end_month", "ct_period_locked"));
        }
    }
    let tourist_refunds = req.tourist_refund_scheme.unwrap_or_else(|| old.as_ref().is_some_and(|s| s.tourist_refunds));
    let rc_declarations = match (req.rc_declarations, &old) {
        (Some(p), _) => p,
        (None, Some(o)) => o.rc_declarations.clone(),
        (None, None) => rc_policy(&st.db, ctx.id).await?,
    };
    let new = Settings {
        vat_months: req.vat_period_months,
        vat_anchor: anchor.expect("validated"),
        vat_first_end,
        vat_changes,
        vat_final,
        ct_year_end_month: req.ct_year_end_month,
        reminders: req.reminders.unwrap_or(true),
        ct_first: first,
        ct_uae_formation,
        ct_transitions: changes.clone(),
        tourist_refunds,
        rc_declarations: rc_declarations.clone(),
        holidays: Holidays::default(),
    };
    if let Some(o) = &old {
        let shifted =
            (o.vat_anchor, o.vat_months, o.vat_first_end) != (new.vat_anchor, new.vat_months, new.vat_first_end);
        if shifted || o.vat_final != vat_final {
            if let Some(g) = &group
                && (shifted
                    || vat_final
                        .is_some_and(|last| g.member(ctx.id).is_some_and(|m| m.covers(last + Duration::days(1)))))
            {
                return Err(AppError::field("vat_first_period_start", "vat_group_history"));
            }
            let saved: Vec<(Date, Date)> =
                sqlx::query_as("SELECT period_start, period_end FROM filings WHERE company_id = $1 AND kind = 'vat'")
                    .bind(ctx.id)
                    .fetch_all(&st.db)
                    .await?;
            // Under the changes it was saved with: the new ones move the returns not approved yet (`move_vat_periods`).
            let as_saved = Settings { vat_changes: o.vat_changes.clone(), ..new.clone() };
            if saved.iter().any(|&(a, b)| {
                let p = vat_period(&as_saved, a);
                !new.registered(a) || (p.start, p.end) != (a, b)
            }) || locked_until(&st.db, ctx.id)
                .await?
                .is_some_and(|lock| shifted || [o.vat_final, vat_final].into_iter().flatten().any(|d| d <= lock))
            {
                return Err(AppError::field("vat_first_period_start", "period_locked"));
            }
        }
    }
    let kept = old.as_ref().map_or(&[][..], |o| &o.vat_changes);
    if new.vat_changes != kept {
        // By now the first calendar is saved as `new` has it: only the changes move here.
        let from = Settings { vat_changes: kept.to_vec(), ..new.clone() };
        let at = |i: usize| format!("vat_changes.{i}.start");
        let moved = |x: &&VatChange| !kept.contains(x) || !new.vat_changes.contains(x);
        let day = kept.iter().chain(&new.vat_changes).filter(moved).map(|c| c.start).min();
        // A member's periods are its representative's until it leaves.
        if let (Some(m), Some(day)) = (group.as_ref().and_then(|g| g.member(ctx.id)), day)
            && group.as_ref().is_some_and(|g| g.representative != ctx.id)
            && m.current(day)
        {
            let i = new.vat_changes.iter().position(|c| c.start >= day).unwrap_or_default();
            return Err(AppError::field(at(i), "vat_group_history"));
        }
        if let Err(i) = move_vat_periods(&st, &mut tx, &ctx, &from, &new.vat_changes).await? {
            return Err(AppError::field(at(i), "period_locked"));
        }
        for m in members.into_iter().filter(|m| day.is_some_and(|d| m.current(d))) {
            crate::vat_group::follow_calendar(&st, &mut tx, &ctx, m, &new).await?;
        }
    }
    let calendar = calendar_in(&mut tx, ctx.id).await?;
    if calendar != (new.ct_year_end_month, new.ct_first, new.ct_transitions.clone()) {
        crate::ledger::keep_closed_years(&st, &ctx, &mut tx, calendar).await?;
    }
    let before = old.map(|s| settings_json(Some(s)));
    crate::revisions::record(&mut tx, &ctx, "tax_settings", ctx.id, before.as_ref(), &settings_json(Some(new))).await?;
    sqlx::query(
        "UPDATE companies SET vat_period_months = $2, vat_first_period_start = $3, ct_year_end_month = $4, reminders = $5, \
         ct_first_period_start = $6, ct_first_period_end = $7, tourist_refund_scheme = $8, rc_declarations = $9, \
         vat_first_period_end = $10, vat_final_period_end = $11, ct_transitions = $12, ct_uae_formation = $13 \
         WHERE id = $1",
    )
    .bind(ctx.id)
    .bind(req.vat_period_months)
    .bind(anchor)
    .bind(req.ct_year_end_month)
    .bind(req.reminders.unwrap_or(true))
    .bind(first.map(|f| f.0))
    .bind(first.map(|f| f.1))
    .bind(tourist_refunds)
    .bind(&rc_declarations)
    .bind(vat_first_end)
    .bind(vat_final)
    .bind(sqlx::types::Json(changes))
    .bind(ct_uae_formation)
    .execute(&mut *tx)
    .await?;
    // Deferring input VAT until verified: the first day it was ever on stays, so what it deferred is released when off.
    // A VAT group member shows its representative's setting (`group_decides_deferral`): it is saved back unchanged, and
    // another value is refused.
    let decides = group_decides_deferral(&st, &ctx).await?;
    if let (Some(rep), Some(on)) = (decides, req.defer_unverified_vat) {
        let group_on: bool = sqlx::query_scalar("SELECT defer_unverified_vat FROM companies WHERE id = $1")
            .bind(rep)
            .fetch_one(&mut *tx)
            .await?;
        if on != group_on {
            return Err(AppError::conflict(
                "vat_group_setting",
                "The VAT group's representative decides whether input VAT is deferred until verified",
            ));
        }
    }
    if let Some(on) = req.defer_unverified_vat.filter(|_| decides.is_none()) {
        let before: bool =
            sqlx::query_scalar("SELECT defer_unverified_vat FROM companies WHERE id = $1 FOR NO KEY UPDATE")
                .bind(ctx.id)
                .fetch_one(&mut *tx)
                .await?;
        if before != on {
            // It moves the input VAT of purchases not checked yet between 1300 and 1310 on their own days.
            let mut days = Vec::new();
            for setting in [before, on] {
                let windows = Box::pin(deferrals_with(&st, &ctx, None, Some(setting))).await?;
                let each = windows.into_iter().flat_map(|(id, d)| [(id, Some(d.from)), (id, d.until)]);
                days.push(each.filter_map(|(id, d)| Some((id, d?))).collect::<std::collections::HashSet<_>>());
            }
            let moved: Vec<Date> = days[0].symmetric_difference(&days[1]).map(|x| x.1).collect();
            ensure_unlocked_all(&st.db, ctx.id, moved).await?;
            sqlx::query(
                "UPDATE companies SET defer_unverified_vat = $2, defer_unverified_vat_since = coalesce(defer_unverified_vat_since, $3) \
                 WHERE id = $1",
            )
            .bind(ctx.id)
            .bind(on)
            .bind(today())
            .execute(&mut *tx)
            .await?;
            let (b, a) = (json!({ "defer_unverified_vat": before }), json!({ "defer_unverified_vat": on }));
            crate::revisions::record(&mut tx, &ctx, "tax_settings", ctx.id, Some(&b), &a).await?;
        }
    }
    ctx.audit_tx(&mut tx, "tax.settings_updated", json!({ "defer_unverified_vat": req.defer_unverified_vat })).await?;
    tx.commit().await?;
    get_settings(State(st), ctx).await
}

#[derive(Deserialize)]
struct YearQuery {
    year: Option<i32>,
}

/// The official holidays of a year as this company's deadlines see them: the server's list with the company's own
/// corrections (`own`); a holiday the company says is not one stays listed with `holiday: false`.
async fn list_holidays(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<YearQuery>,
) -> AppResult<Json<Value>> {
    let year = q.year.unwrap_or_else(|| today().year());
    if !(2000..=2100).contains(&year) {
        return Err(AppError::field("year", "out_of_range"));
    }
    let rows = sqlx::query(
        "SELECT coalesce(c.day, p.day) AS day, coalesce(c.name, p.name) AS name, coalesce(c.holiday, true) AS holiday, \
                c.day IS NOT NULL AS own, coalesce(p.confirmed, true) OR c.day IS NOT NULL AS confirmed, \
                coalesce(p.source, 'company') AS source \
         FROM public_holidays p FULL JOIN (SELECT * FROM company_holidays WHERE company_id = $1) c ON c.day = p.day \
         WHERE extract(year FROM coalesce(c.day, p.day)) = $2 ORDER BY 1",
    )
    .bind(ctx.id)
    .bind(year as f64)
    .fetch_all(&st.db)
    .await?;
    let holidays: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({ "day": r.get::<Date, _>("day").to_string(), "name": r.get::<String, _>("name"),
                    "holiday": r.get::<bool, _>("holiday"), "own": r.get::<bool, _>("own"),
                    "confirmed": r.get::<bool, _>("confirmed"), "source": r.get::<String, _>("source") })
        })
        .collect();
    Ok(Json(json!({ "year": year, "holidays": holidays })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HolidayIn {
    name: String,
    /// `false`: the server lists the day, but it is not an official holiday (an expected date that moved).
    holiday: Option<bool>,
}

fn holiday_day(day: &str) -> AppResult<Date> {
    v::parse_date(day)
        .filter(|d| (2000..=2100).contains(&d.year()))
        .ok_or_else(|| AppError::field("day", "invalid_date"))
}

/// An owner's or admin's correction of the holiday list, for this company's deadlines only: the server's list is
/// shared by every company on it and kept by the operator. Filed returns keep their due dates.
async fn put_holiday(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, day)): Path<(Uuid, String)>,
    Input(req): Input<HolidayIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let day = holiday_day(&day)?;
    let holiday = req.holiday.unwrap_or(true);
    let mut e = Errors::default();
    e.text("name", req.name.trim(), if holiday { 1 } else { 0 }, 100);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    // A bound on what every due date of the company reads, not an exact quota.
    let others: i64 = sqlx::query_scalar("SELECT count(*) FROM company_holidays WHERE company_id = $1 AND day <> $2")
        .bind(ctx.id)
        .bind(day)
        .fetch_one(&mut *tx)
        .await?;
    if others >= 200 {
        return Err(AppError::field("day", "too_many"));
    }
    sqlx::query(
        "INSERT INTO company_holidays (company_id, day, name, holiday) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id, day) DO UPDATE SET name = EXCLUDED.name, holiday = EXCLUDED.holiday",
    )
    .bind(ctx.id)
    .bind(day)
    .bind(req.name.trim())
    .bind(holiday)
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "tax.holiday_updated", json!({ "day": day.to_string(), "holiday": holiday })).await?;
    tx.commit().await?;
    list_holidays(State(st), ctx, Query(YearQuery { year: Some(day.year()) })).await
}

/// Takes the company's correction of `day` back: the server's list applies again.
async fn delete_holiday(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, day)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let day = holiday_day(&day)?;
    let mut tx = ctx.begin(&st.db).await?;
    let gone = sqlx::query("DELETE FROM company_holidays WHERE company_id = $1 AND day = $2")
        .bind(ctx.id)
        .bind(day)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if gone == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit_tx(&mut tx, "tax.holiday_removed", json!({ "day": day.to_string() })).await?;
    tx.commit().await?;
    list_holidays(State(st), ctx, Query(YearQuery { year: Some(day.year()) })).await
}

async fn load_provider(st: &AppState, ctx: &CompanyCtx) -> AppResult<crate::company::AspSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT filing_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    Ok(enc
        .map(|d| open_doc(&ctx.dek, "companies-filing", ctx.id, &d))
        .transpose()?
        .unwrap_or(crate::company::AspSettings { provider: "manual".into(), ..Default::default() }))
}

fn provider_out(s: &crate::company::AspSettings) -> Value {
    json!({ "provider": s.provider, "endpoint_url": s.endpoint_url, "has_api_key": s.api_key.is_some() })
}

async fn get_provider(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(provider_out(&load_provider(&st, &ctx).await?)))
}

async fn put_provider(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<crate::company::AspSettings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut current = load_provider(&st, &ctx).await?;
    let mut e = Errors::default();
    // A filing plugin (docs/PLUGINS.md) is named by its install id.
    let plugin = req.provider.strip_prefix("plugin:");
    if let Some(install) = plugin {
        if crate::plugins::filing_provider(&st, &ctx, install).await.is_err() {
            e.add("provider", "invalid");
        }
    } else if !["manual", "http"].contains(&req.provider.as_str()) {
        e.add("provider", "invalid");
    }
    if req.provider == "http" {
        match &req.endpoint_url {
            None => e.add("endpoint_url", "required"),
            Some(u) if !(v::is_https_url(u) || (st.cfg.allow_insecure_asp && u.starts_with("http://"))) => {
                e.add("endpoint_url", "invalid_url")
            }
            Some(u) if !st.cfg.url_allowed(u) => e.add("endpoint_url", "residency_blocked"),
            _ => {}
        }
    }
    e.opt_text("api_key", &req.api_key, 4096);
    e.finish()?;
    // The write-only key stays only with the provider and address it was given for (as the e-invoicing provider's).
    let same = req.provider == current.provider && req.endpoint_url == current.endpoint_url;
    if req.api_key.is_some() || !same {
        current.api_key = req.api_key;
    }
    current.provider = req.provider;
    current.endpoint_url = req.endpoint_url;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET filing_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-filing", ctx.id, &current))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "tax.filing_provider_updated", json!({ "provider": current.provider })).await;
    Ok(Json(provider_out(&current)))
}

/// A filed return keeps the due date it had when it was filed; holidays added since move only open deadlines.
fn filed_due(stored: Option<(&str, Date)>, due: Date) -> Date {
    stored.filter(|(status, _)| *status == "filed").map_or(due, |(_, stored)| stored)
}

/// A period of the tax calendar: `outstanding` is what a filed return still owes the FTA (`None`: filed before the FTA
/// account existed, or not filed); a filed return stays due, then overdue, until it is paid (docs/TAX-FILING.md "FTA
/// account").
fn summary(kind: &str, p: &Period, status: &str, today: Date, outstanding: Option<Decimal>) -> Value {
    let unpaid = status == "filed" && outstanding.is_some_and(|o| o > Decimal::ZERO);
    let state = if status == "filed" && !unpaid {
        "done"
    } else if unpaid {
        if today > p.due { "overdue" } else { "due" }
    } else if today < p.start {
        "upcoming"
    } else if today <= p.end {
        "current"
    } else if today <= p.due {
        "due"
    } else {
        "overdue"
    };
    json!({
        "kind": kind, "period_start": p.start.to_string(), "period_end": p.end.to_string(), "due_date": p.due.to_string(),
        "status": status, "days_left": (p.due - today).whole_days(), "state": state,
        "outstanding": outstanding.filter(|_| status == "filed"),
    })
}

/// The days a member's own return of a period it joined or left within reports (`own_days`), beside the period that
/// names it, when they differ: what its calendar, the return and its export show.
fn reporting_days(out: &mut Value, p: &Period, days: &Period) {
    if (days.start, days.end) != (p.start, p.end) {
        out["reporting_start"] = json!(days.start.to_string());
        out["reporting_end"] = json!(days.end.to_string());
    }
}

async fn overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(overview_data(&st, &ctx).await?))
}

/// The day e-invoicing applies to this company (docs/E-INVOICING.md "Your phase and go-live"): its e-invoicing
/// profile's voluntary start, else the day its phase becomes mandatory (MD 244/2025 Art. 5 as amended by MD 66/2026:
/// Revenue of AED 50M or more in the most recent Accounting Period 1 Jan 2027, less 1 Jul 2027, a Government Entity
/// 1 Oct 2027). `Date::MAX` for a company not subject to it (only consumers as customers, Art. 5(2)).
pub async fn einvoicing_golive(st: &AppState, ctx: &CompanyCtx, start: Date, end: Date) -> AppResult<Date> {
    let profile = crate::mandate::load(st, ctx).await?;
    match crate::mandate::live_for(st, ctx, &profile, start, end).await {
        Ok(live) => Ok(live),
        // The phase reads the whole books: a record that cannot be read must not stop a VAT return (which lists it,
        // `expense_unreadable`). Assume the earliest phase meanwhile: e-invoicing checks warn rather than go silent.
        Err(e) => {
            tracing::warn!("e-invoicing phase of {} not read from the books: {e:?}", ctx.id);
            Ok(Date::from_calendar_date(2027, Month::January, 1).expect("valid"))
        }
    }
}

// ---------------------------------------------------------------------------
// Registration thresholds and the Exempt Person application (B097)
// ---------------------------------------------------------------------------

/// Registration is mandatory above this over the previous 12 months, or expected over the next 30 days (Decree-Law
/// 8/2017 Art. 13; Executive Regulation Art. 7(1)).
const MANDATORY_THRESHOLD: Decimal = Decimal::from_parts(375_000, 0, 0, false, 0);
/// Voluntary registration above this (Art. 17; Executive Regulation Art. 8(1)); a registrant below it over 12
/// consecutive months, and without taxable expenses above it, deregisters (Art. 21(1)(b)).
const VOLUNTARY_THRESHOLD: Decimal = Decimal::from_parts(187_500, 0, 0, false, 0);

/// What the thresholds count, by month (`month_index`), in AED: taxable supplies (standard-rated, zero-rated, the
/// buyer's reverse charge and margin-scheme sales, credit notes netted; capital assets sold left out, Art. 20) with the
/// concerned goods and services received from abroad (reverse charge and imports, Art. 19(2)), and taxable expenses
/// (standard-rated purchases with them, Art. 17(2)). A disclosed agent's sales are its principal's. A company not
/// registered charges no VAT, so its sales carry `O` (`pint_ae`): they count, but for supplies made outside the State
/// (`would_be_taxable`) and exempt ones.
#[derive(Default, Debug)]
pub(crate) struct Thresholds {
    pub supplies: BTreeMap<i32, Decimal>,
    pub expenses: BTreeMap<i32, Decimal>,
    /// The first month with a sale: 12 months of history are known from 11 months after it.
    pub first: Option<i32>,
    forecast: BTreeMap<Date, Decimal>,
    expense_forecast: BTreeMap<Date, Decimal>,
}

/// What a sales document adds to the taxable supplies of the thresholds, in AED (`Thresholds`).
fn taxable_value(s: &Stored, registered: bool) -> Decimal {
    let counts = |l: &invoices::Line| {
        ["S", "Z", "AE", "N"].contains(&l.tax_category.as_str())
            || (!registered && l.tax_category == "O" && !l.would_be_taxable)
    };
    let totals = s.doc.totals();
    let lines = s.doc.input.lines.iter().zip(&totals.lines);
    let eligible = |l: &invoices::Line| l.asset_id.is_none() && counts(l);
    let mut value: Decimal = lines.clone().filter(|(l, _)| eligible(l)).map(|(_, x)| x.net_aed).sum();
    // Arts. 19, 20 and 39: allocate a category adjustment proportionally when
    // only some of that category's lines count towards registration.
    for (a, t) in s.doc.input.adjustments.iter().zip(&totals.adjustments) {
        if a.on_behalf
            || !(matches!(a.tax_category.as_str(), "S" | "Z" | "AE" | "N") || (!registered && a.tax_category == "O"))
        {
            continue;
        }
        let mut base = Decimal::ZERO;
        let mut included = Decimal::ZERO;
        for (l, x) in lines.clone().filter(|(l, _)| l.tax_category == a.tax_category) {
            base += x.net;
            if eligible(l) {
                included += x.net;
            }
        }
        let amount = if base.is_zero() { t.amount } else { round2(t.amount * included / base) };
        let aed = round2(amount * s.doc.fx());
        value += if a.charge { aed } else { -aed };
    }
    sign(s) * value
}

impl Thresholds {
    /// Use the same signed supplies for both tests under VAT Arts. 13 and 19.
    /// Each enters the forecast when both known and within 30 days, then
    /// leaves it on the supply day. Only actual supplies count historically.
    fn forecast(map: &mut BTreeMap<Date, Decimal>, known: Date, supply: Date, amount: Decimal) {
        let start = known.max(supply.saturating_sub(Duration::days(30)));
        if start < supply {
            *map.entry(start).or_default() += amount;
            *map.entry(supply).or_default() -= amount;
        }
    }

    fn supply(&mut self, known: Date, supply: Date, amount: Decimal, actual: bool) {
        Self::forecast(&mut self.forecast, known, supply, amount);
        if actual {
            *self.supplies.entry(month_index(supply)).or_default() += amount;
        }
    }

    /// Keep the first crossing after today's window has moved past it
    /// (Executive Regulation Art. 7(2),(5)).
    fn expected(&self, today: Date, mut since: Option<Date>) -> (Decimal, Option<Date>) {
        let mut upcoming = Decimal::ZERO;
        for (day, change) in self.forecast.range(..=today) {
            upcoming += change;
            if upcoming > MANDATORY_THRESHOLD {
                since = Some(since.map_or(*day, |d| d.min(*day)));
            }
        }
        (upcoming, since)
    }

    pub fn of(
        invoices: &[Stored],
        expenses: &[StoredExpense],
        income: &[crate::bank::Income],
        registered: bool,
    ) -> Self {
        let mut t = Thresholds::default();
        for s in invoices.iter().filter(|s| (s.issued() || s.status == "draft") && !s.doc.input.agent()) {
            let Some(day) = tax_date(s) else { continue };
            let known = s.created_at.to_offset(time::macros::offset!(+4)).date();
            t.supply(known, day, taxable_value(s, registered), s.issued());
            if s.issued() {
                let month = month_index(day);
                t.first = Some(t.first.map_or(month, |f| f.min(month)));
            }
        }
        // Art. 19 includes the signed zero-rated supplies posted directly to income (VAT201 box 4).
        for i in income.iter().filter(|i| i.treatment == "zero") {
            let month = month_index(i.date);
            t.supply(i.known_on, i.date, i.aed, true);
            t.first = Some(t.first.map_or(month, |f| f.min(month)));
        }
        for e in expenses {
            for d in e.data.parts() {
                let Some(day) = d.liability_day().or_else(|| d.tax_point()) else { continue };
                let month = month_index(day);
                // A supplier credit note lowers the signed purchase value.
                let net = d.vat_base_aed();
                // Goods under a customs suspension are not imported yet (Executive Regulation Art. 47(1)): their
                // release, an import of its own, counts.
                let imported = d.treatment == "import_goods" && d.customs != "suspended";
                let known = e.created_at.to_offset(time::macros::offset!(+4)).date();
                if d.treatment == "reverse_charge" || imported {
                    t.supply(known, day, net, true);
                } else if d.treatment != "standard" {
                    continue;
                }
                Self::forecast(&mut t.expense_forecast, known, d.supply_day().unwrap_or(day), net);
                *t.expenses.entry(month).or_default() += net;
            }
        }
        t
    }

    fn rolling(map: &BTreeMap<i32, Decimal>, month: i32) -> Decimal {
        map.range(month - 11..=month).map(|(_, v)| *v).sum()
    }
}

/// The last of the 30 days from `since`, moved to the next business day (Tax Procedures Law Art. 49).
fn within_30_days(h: &Holidays, since: Date) -> Date {
    business_day(h, since + Duration::days(30))
}

/// The registration a company's last 12 months call for, as of `today` (`registered`: it is registered for VAT):
/// `required` (supplies above AED 375,000 at the end of a month, `since` that month's end, apply within 30 days:
/// Executive Regulation Art. 7(2)), `expected` (above it within the next 30 days, `upcoming` supplies), `voluntary`
/// (above AED 187,500), or `deregistration_due` (a registrant below AED 187,500 over 12 consecutive months, apply within
/// 20 Business Days: Executive Regulation Art. 14(1)).
pub(crate) fn registration(
    t: &Thresholds,
    registered: bool,
    forecast: (Decimal, Option<Date>),
    today: Date,
    h: &Holidays,
) -> Value {
    let (upcoming, expected) = forecast;
    let upcoming_expenses = |on: Date| t.expense_forecast.range(..=on).map(|(_, v)| *v).sum::<Decimal>();
    let last = month_index(today) - 1; // the last month that has ended
    let window = |m: i32| (first_of(m - 11).to_string(), last_of(m).to_string());
    let (from, to) = window(last);
    let mut out = json!({
        "registered": registered, "from": from, "to": to,
        "supplies": round2(Thresholds::rolling(&t.supplies, last)), "expenses": round2(Thresholds::rolling(&t.expenses, last)),
        "upcoming": round2(upcoming), "upcoming_expenses": round2(upcoming_expenses(today)), "status": null,
    });
    if !registered {
        if let Some(m) = (last - 23..=last).find(|m| Thresholds::rolling(&t.supplies, *m) > MANDATORY_THRESHOLD) {
            let since = expected.map_or(last_of(m), |d| last_of(m).min(d));
            (out["status"], out["since"]) = (json!("required"), json!(since.to_string()));
            out["apply_by"] = json!(within_30_days(h, since).to_string());
        } else if let Some(since) = expected {
            (out["status"], out["since"]) = (json!("expected"), json!(since.to_string()));
            out["apply_by"] = json!(within_30_days(h, since).to_string());
        } else if upcoming > VOLUNTARY_THRESHOLD
            || upcoming_expenses(today) > VOLUNTARY_THRESHOLD
            || Thresholds::rolling(&t.supplies, last) > VOLUNTARY_THRESHOLD
            || Thresholds::rolling(&t.expenses, last) > VOLUNTARY_THRESHOLD
        {
            out["status"] = json!("voluntary");
        }
        return out;
    }
    // A registrant: below the voluntary threshold over 12 consecutive months the books hold in full.
    let below = |m: i32| {
        t.first.is_some_and(|f| f <= m - 11)
            && Thresholds::rolling(&t.supplies, m) < VOLUNTARY_THRESHOLD
            && Thresholds::rolling(&t.expenses, m) <= VOLUNTARY_THRESHOLD
            // Arts. 21(1)(b), 17(2). Use only commitments known at this candidate month end.
            && t.forecast.range(..=last_of(m)).map(|(_, v)| *v).sum::<Decimal>() <= VOLUNTARY_THRESHOLD
            && upcoming_expenses(last_of(m)) <= VOLUNTARY_THRESHOLD
    };
    if below(last) {
        let mut m = last;
        while m > last - 24 && below(m - 1) {
            m -= 1;
        }
        let since = last_of(m);
        (out["status"], out["since"]) = (json!("deregistration_due"), json!(since.to_string()));
        out["apply_by"] = json!(business_days_after(h, since, 20).to_string());
    }
    out
}

/// The notices of `registration`'s block (the bell and the Tax page).
fn registration_notices(block: &Value, cid: Uuid) -> Vec<Value> {
    let href = format!("/c/{cid}/tax?tab=returns");
    match block["status"].as_str() {
        Some("required") => {
            vec![json!({ "code": "vat_registration_required", "date": block["apply_by"], "since": block["since"],
                                         "tone": "danger", "href": href, "key": format!("vat_registration_required:{}", block["since"]) })]
        }
        Some("expected") => {
            vec![
                json!({ "code": "vat_registration_expected", "date": block["apply_by"], "since": block["since"], "tone": "warn", "href": href,
                                         "key": format!("vat_registration_expected:{}", block["since"]) }),
            ]
        }
        Some("voluntary") => vec![json!({ "code": "vat_registration_voluntary", "tone": "info", "href": href,
                                          "key": "vat_registration_voluntary" })],
        Some("deregistration_due") => {
            vec![json!({ "code": "vat_deregistration_due", "date": block["apply_by"], "since": block["since"],
                                                   "tone": "warn", "href": href, "key": format!("vat_deregistration_due:{}", block["since"]) })]
        }
        _ => Vec::new(),
    }
}

/// An Exempt Person of a category that applies to the FTA ((f) to (i)) and has not applied yet: the end of the Tax
/// Period it applies for and the last day to apply, 90 Business Days after it (FTA Decision 15/2026 Art. 2-3).
pub(crate) fn exemption_deadline(
    profile: &corporate_tax::Profile,
    period_end: Date,
    h: &Holidays,
) -> Option<(Date, Date)> {
    let x = profile.exemption.as_ref().filter(|_| profile.exempt)?;
    let applies = ["f", "g", "h", "i"].contains(&x.category.as_str()) && x.applied_on.is_none();
    applies.then(|| (period_end, business_days_after(h, period_end, 90)))
}

/// The Tax Period an Exempt Person's application reminder is about on `today`: the one that ended last while its 90
/// Business Days still run (the deadline comes after the period), else the current one.
fn exemption_period_end(cal: &Settings, today: Date, h: &Holidays) -> Date {
    let current = ct_period(cal, today);
    let last = current.start.previous_day().map(|d| ct_period(cal, d)).filter(|p| {
        cal.ct_first.is_none_or(|(first, _)| p.start >= first) && business_days_after(h, p.end, 90) >= today
    });
    last.unwrap_or(current).end
}

/// Sales, purchases (from `from` on) and income from bank lines, of a company or a VAT group.
type Turnover = (Vec<Stored>, Vec<StoredExpense>, Vec<crate::bank::Income>);

/// What the thresholds count of VAT group `g`: each member's documents of its days in it, but for supplies between
/// members, read with its key as the group's return does; `None` while one cannot be.
async fn group_turnover(
    st: &AppState,
    ctx: &CompanyCtx,
    g: &crate::vat_group::Group,
    from: Date,
) -> AppResult<Option<Turnover>> {
    let mut out: Turnover = Default::default();
    for m in &g.members {
        let c = match crate::vat_group::member_ctx(st, ctx, g, m.company).await {
            Ok(c) => c,
            Err(e @ AppError::Internal(_)) => return Err(e),
            Err(_) => return Ok(None),
        };
        let ours = |s: &Stored| tax_date(s).is_some_and(|d| m.covers(d)) && !g.internal_sale(c.id, s);
        out.0.extend(invoices::load_all(st, &c).await?.into_iter().filter(ours));
        let bought = |e: &StoredExpense| {
            let day = e.data.liability_day().or_else(|| e.data.tax_point());
            day.is_some_and(|d| m.covers(d)) && !g.internal_purchase(c.id, &e.data)
        };
        out.1.extend(expenses::load_range(st, &c, Some(from), None).await?.into_iter().filter(bought));
        out.2.extend(crate::bank::income(st, &c).await?.into_iter().filter(|i| m.covers(i.date)));
    }
    Ok(Some(out))
}

/// The registration block and the Exempt Person deadline with their notices: for a member who reaches sales and
/// purchases (the block) and Corporate Tax (the deadline).
async fn registration_data(
    st: &AppState,
    ctx: &CompanyCtx,
    today: Date,
    cal: Option<&Settings>,
) -> AppResult<(Value, Vec<Value>)> {
    let mut notices = Vec::new();
    let h = holidays(&st.db, ctx.id).await?;
    let mut block = Value::Null;
    if ctx.reaches(crate::access::Area::Sales, false) && ctx.reaches(crate::access::Area::Purchases, false) {
        let from = first_of(month_index(today) - 35);
        let profile = ctx.profile(&st.db).await?;
        let mut registered = profile.vat_registered;
        let group = crate::vat_group::load(st, ctx).await?;
        let group = group.filter(|g| g.member(ctx.id).is_some_and(|m| m.covers(today)));
        // The group is one taxable person (Decree-Law Art. 14(4), Executive Regulation Art. 12): its representative counts
        // every member's supplies to outsiders, a member's own say nothing.
        let books = match &group {
            Some(g) if g.representative == ctx.id => group_turnover(st, ctx, g, from).await?,
            Some(_) => None,
            None => Some((
                invoices::load_all(st, ctx).await?,
                expenses::load_range(st, ctx, Some(from), None).await?,
                crate::bank::income(st, ctx).await?,
            )),
        };
        registered |= group.is_some();
        match books {
            Some((invoices, expenses, income)) => {
                let t = Thresholds::of(&invoices, &expenses, &income, registered);
                let forecast = t.expected(today, profile.vat_expected_on.as_deref().and_then(v::parse_date));
                block = registration(&t, registered, forecast, today, &h);
                if group.is_some() {
                    block["group"] = json!("representative");
                }
                notices.extend(registration_notices(&block, ctx.id));
            }
            // Counted at the representative, or there once it may read every member's books (`vat_group::member_ctx`).
            None => {
                let representative = group.is_some_and(|g| g.representative == ctx.id);
                let group = if representative { "unread" } else { "member" };
                block = json!({ "registered": true, "status": null, "group": group });
            }
        }
    }
    if let Some(cal) = cal.filter(|_| ctx.reaches(crate::access::Area::Tax, false)) {
        let profile = corporate_tax::load_profile(st, ctx).await?;
        // FTA Decision 3/2024 Art. 5. Use the first calendar year over the limit.
        if profile.entity == corporate_tax::Entity::NaturalPerson
            && profile.resident
            && ctx.profile(&st.db).await?.ct_trn.as_deref().is_none_or(|t| t.trim().is_empty())
        {
            let mut books = None;
            for y in 2024..=today.year() {
                let start = Date::from_calendar_date(y, Month::January, 1).expect("calendar year");
                if !cal.ct_started(start) {
                    continue;
                }
                let p = ct_period(cal, start);
                let f = load(st, ctx, "ct", p).await?;
                let turnover = if let Some(t) = f.data.ct.turnover {
                    t
                } else {
                    if books.is_none() {
                        books = Some(ledger::Books::load(st, ctx).await?);
                    }
                    let end = today.min(p.end);
                    let mut gaps = transfer_pricing::Gaps::default();
                    if y >= 2026 {
                        gaps = tp_carried_into(st, ctx, cal, &profile, start, |_| false).await?;
                        if !f.data.tp_values.is_empty() {
                            let docs =
                                Box::pin(tp_inputs(st, ctx, cal, &profile, &profile.related_parties, &p)).await?;
                            gaps = transfer_pricing_of(&profile, &docs, &f.data, &gaps, &mut BTreeMap::new()).1;
                        }
                    }
                    let books = books.as_ref().expect("loaded above");
                    let pl = books.profit_and_loss_at_market(start, end, ledger::Basis::Accrual, &gaps);
                    pl.income_accrual_basis + pl.disposal_proceeds + pl.tax.market.revenue
                };
                if turnover > Decimal::from(corporate_tax::NATURAL_PERSON_THRESHOLD) {
                    let by = Date::from_calendar_date(y + 1, Month::March, 31).expect("March end");
                    notices.push(json!({"code":"ct_registration_required","date":by.to_string(),
                        "period_end":p.end.to_string(),"tone":if today>by {"danger"} else {"warn"},
                        "href":format!("/c/{}/tax/ct/{start}",ctx.id),"key":format!("ct_registration_required:{y}")}));
                    break;
                }
            }
        }
        if let Some((end, by)) = exemption_deadline(&profile, exemption_period_end(cal, today, &h), &h) {
            notices.push(json!({ "code": "ct_exemption_apply_by", "date": by.to_string(), "period_end": end.to_string(),
                                 "tone": if today > by { "danger" } else { "warn" }, "href": format!("/c/{}/settings?tab=tax", ctx.id),
                                 "key": format!("ct_exemption_apply_by:{end}") }));
        }
        if let Some(p) = aup_period(&profile, cal, today) {
            let by = p.due + Duration::days(30);
            notices.push(json!({ "code": "ct_qfzp_aup_due", "date": by.to_string(), "period_end": p.end.to_string(),
                                 "tone": "warn", "href": format!("/c/{}/tax/ct/{}", ctx.id, p.start),
                                 "key": format!("ct_qfzp_aup_due:{}", p.end) }));
        }
    }
    Ok((block, notices))
}

/// A Designated Zone distributor's Tax Period whose agreed-upon procedures report is still to come (FTA Decision
/// 6/2026: Tax Periods from 1 January 2026, due 30 days after the return): the last one that ended, until then.
fn aup_period(profile: &corporate_tax::Profile, cal: &Settings, today: Date) -> Option<Period> {
    let distributor = profile.qualifying_free_zone && profile.qfzp_activities.iter().any(|a| a == "distribution");
    let p = ct_period(cal, ct_period(cal, today).start.previous_day()?);
    let from = Date::from_calendar_date(2026, Month::January, 1).expect("valid");
    (distributor && cal.ct_started(p.start) && p.start >= from && today <= p.due + Duration::days(30)).then_some(p)
}

/// One email to owners and admins for each registration notice and Exempt Person deadline, the first time it shows
/// (`automation/run`: the figures need the company key).
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if st.mailer.is_none() {
        return Ok(json!({ "sent": 0 }));
    }
    let today = today();
    let cal = settings(&st.db, ctx.id).await?;
    let (_, notices) = registration_data(st, ctx, today, cal.as_ref()).await?;
    let mut sent = 0;
    for n in &notices {
        let (code, key) = (n["code"].as_str().unwrap_or_default(), n["key"].as_str().unwrap_or_default());
        // Once per notice: a notice without a date of its own is keyed on a fixed day (one PostgreSQL can store).
        let day = n["since"]
            .as_str()
            .or(n["period_end"].as_str())
            .and_then(v::parse_date)
            .unwrap_or(time::macros::date!(2000 - 01 - 01));
        let date = n["date"].as_str().unwrap_or_default();
        let (en, ar) = match code {
            "vat_registration_required" => (
                format!("Your taxable supplies passed AED 375,000 over 12 months: apply for VAT registration by {date}. Late registration is fined AED 10,000."),
                format!("تجاوزت قيمة توريداتك الخاضعة للضريبة 375,000 درهم إماراتي على مدار 12 شهراً: تقدم بطلب التسجيل في ضريبة القيمة المضافة بحلول {date}. وتُفرض غرامة قدرها 10,000 درهم إماراتي عند التأخر في التسجيل."),
            ),
            "vat_registration_expected" => (
                format!("Your forecast showed supplies for the next 30 days passing AED 375,000 on {}. Apply for VAT registration by {date}.", n["since"].as_str().unwrap_or_default()),
                format!("أظهرت توقعاتك في {} أن توريداتك خلال الأيام الثلاثين التالية تتجاوز 375,000 درهم إماراتي. تقدم بطلب التسجيل في ضريبة القيمة المضافة بحلول {date}.", n["since"].as_str().unwrap_or_default()),
            ),
            "vat_registration_voluntary" => (
                "You may register for VAT voluntarily based on supplies or taxable expenses above AED 187,500 in the past 12 months or the next 30 days.".to_string(),
                "يمكنك التسجيل اختياريًا في ضريبة القيمة المضافة لأن توريداتك أو مصروفاتك الخاضعة للضريبة تتجاوز 187,500 درهم خلال الأشهر الاثني عشر الماضية أو الثلاثين يومًا المقبلة.".to_string(),
            ),
            "vat_deregistration_due" => (
                format!("Your taxable supplies stayed below AED 187,500 over 12 months: apply to deregister by {date} (AED 1,000 a month late, up to 10,000)."),
                format!("بقيت توريداتك الخاضعة للضريبة دون 187,500 درهم إماراتي على مدار 12 شهراً: تقدم بطلب إلغاء التسجيل بحلول {date} (غرامة تأخير قدرها 1,000 درهم إماراتي شهرياً، بحد أقصى 10,000 درهم إماراتي)."),
            ),
            "ct_registration_required" => (
                format!("Check business turnover above AED 1 million. Apply for Corporate Tax registration by {date}."),
                format!("تحقق من تجاوز رقم أعمال النشاط مليون درهم وقدّم طلب التسجيل في ضريبة الشركات بحلول {date}."),
            ),
            "ct_qfzp_aup_due" => (
                format!("Agreed-upon procedures report due {date}: as a Qualifying Free Zone Person distributing goods in or from a Designated Zone, you file it 30 days after the Corporate Tax return (FTA Decision 6/2026)."),
                format!("موعد تقرير الإجراءات المتفق عليها {date}: بصفتك شخصًا مؤهلًا قائمًا في المنطقة الحرة يوزّع السلع في منطقة محددة أو منها، يتعين عليك تقديمه خلال 30 يومًا بعد إقرار ضريبة الشركات (قرار الهيئة الاتحادية للضرائب 6/2026)."),
            ),
            _ => (
                format!("As an Exempt Person you apply to the FTA for the exemption by {date} (90 Business Days after the Tax Period)."),
                format!("بصفتك «شخصًا معفى»، يتعين عليك تقديم طلب الإعفاء إلى الهيئة الاتحادية للضرائب بحلول {date} (90 يوم عمل بعد انتهاء الفترة الضريبية)."),
            ),
        };
        let link = format!("{}{}", st.cfg.public_url, n["href"].as_str().unwrap_or_default());
        let (subject, body) =
            mail::notice(&format!("{} / {}", en.split(':').next().unwrap_or(&en), "تنبيهات ضريبية"), &en, &ar, &link);
        if !mail::send_tax_reminder(st, ctx.id, "registration", day, key, false, (subject, body)).await? {
            continue;
        }
        ctx.audit(&st.db, "tax.reminder_sent", json!({ "kind": "registration", "stage": code })).await;
        sent += 1;
    }
    Ok(json!({ "sent": sent }))
}

/// VAT/CT periods with deadlines and notices (used by the API and the AI agent).
pub async fn overview_data(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let today = today();
    let mut notices = Vec::new();
    let date = |y, m, d| Date::from_calendar_date(y, m, d).expect("valid");
    // Federal Decree-Law 17/2025 Art. 3. Individual deadlines can be later (Tax Procedures Law Art. 38).
    if today <= date(2026, Month::December, 31) {
        notices.push(json!({ "code": "vat_credit_refund_deadline", "date": "2026-12-31" }));
    }
    // E-invoicing: the provider and go-live dates of the company's phase, and changes of registered data to report.
    notices.extend(crate::mandate::notices(st, ctx, today).await?);
    // Self-billing agreements ending within 30 days (FTA Requirements Document §3.1).
    if ctx.reaches(crate::access::Area::Sales, false) || ctx.reaches(crate::access::Area::Purchases, false) {
        notices.extend(crate::customers::notices(st, ctx, today).await?);
    }
    // Exports at day 60 and day 80 of their 90 without complete evidence (Executive Regulation Art. 30(1)); a member who
    // does not reach sales records is not told about them.
    if ctx.reaches(crate::access::Area::Sales, false) {
        // Retention due back, and on-release retention whose VAT falls due a year after the work (B151).
        notices.extend(crate::retention::notices(st, ctx, today).await?);
        // The cash-flow forecast below the low-balance alert (B152).
        if ctx.reaches(crate::access::Area::Accounting, false) {
            notices.extend(crate::forecast::notices(st, ctx).await?);
        }
        let all = invoices::load_all(st, ctx).await?;
        if let Some((n, by, late)) = crate::vat_records::exports_due(&all, today) {
            notices.push(json!({ "code": "export_evidence_due", "date": by.to_string(), "n": n,
                                 "tone": if late { "danger" } else { "warn" }, "key": format!("export_evidence:{n}:{late}"),
                                 "href": format!("/c/{}/reports/vat-registers?kind=exports", ctx.id) }));
        }
    }

    notices.extend(crate::return_file::notices(st, ctx).await?);
    let account = crate::tax_account::compute(&crate::tax_account::load(&st.db, ctx).await?, today);
    notices.extend(crate::tax_account::notices(&account, ctx.id, today));
    let excise_list = excise_periods(st, ctx, today, &account).await?;
    let calendar = settings(&st.db, ctx.id).await?;
    let (registration, more) = registration_data(st, ctx, today, calendar.as_ref()).await?;
    notices.extend(more);
    for (kind, aware, by) in crate::disclosures::open_deadlines(st, ctx, today).await? {
        notices.push(json!({ "code": "disclosure_due", "kind": kind, "date": by.to_string(),
                                 "tone": if today > by { "danger" } else { "warn" }, "href": format!("/c/{}/tax?tab=disclosures", ctx.id),
                                 "key": format!("disclosure_due:{kind}:{aware}") }));
    }
    let Some(s) = calendar else {
        return Ok(json!({ "configured": false, "vat": [], "ct": [], "excise": excise_list, "notices": notices,
                          "registration": registration }));
    };
    let rows = sqlx::query(
        "SELECT kind, period_start, period_end, status, due_date, reported_from, reported_until FROM filings WHERE company_id = $1",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let statuses: BTreeMap<(String, Date), (String, Date)> =
        rows.iter().map(|r| ((r.get("kind"), r.get("period_start")), (r.get("status"), r.get("due_date")))).collect();
    // The days a filed return reported (`own_days`).
    let reported: BTreeMap<Date, (Option<Date>, Option<Date>)> = rows
        .iter()
        .filter(|r| r.get::<String, _>("kind") == "vat" && r.get::<String, _>("status") == "filed")
        .map(|r| (r.get("period_start"), (r.get::<Option<Date>, _>("reported_from"), r.get("reported_until"))))
        .collect();
    // Periods that were already due before the company started using the app were filed elsewhere:
    // hide them unless someone started working on them here.
    let started: OffsetDateTime =
        sqlx::query_scalar("SELECT created_at FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    let membership = crate::vat_group::Membership::load(st, ctx).await?;
    let natural = corporate_tax::load_profile(st, ctx).await?.entity == corporate_tax::Entity::NaturalPerson;
    let frozen: Vec<Period> = rows
        .iter()
        .filter(|r| {
            r.get::<&str, _>("kind") == "ct" && matches!(r.get::<&str, _>("status"), "approved" | "submitted" | "filed")
        })
        .map(|r| ct_interval(&s, r.get("period_start"), r.get("period_end")))
        .collect();
    let list = |kind: &str, count: usize| {
        let mut out = Vec::new();
        let mut cursor = if kind == "vat" { s.vat_final.unwrap_or(today).min(today) } else { today };
        for _ in 0..count {
            if kind == "vat" && !s.registered(cursor) {
                break;
            }
            let mut p = period_of(kind, &s, cursor);
            if kind == "ct" {
                if let Some(saved) =
                    frozen.iter().filter(|x| x.start <= cursor && x.end >= p.start).max_by_key(|x| x.start)
                {
                    p = *saved;
                } else if !s.ct_started(p.start) || (natural && !corporate_tax::natural_period(p.start, p.end)) {
                    break;
                }
            }
            cursor = p.start - Duration::days(1);
            // Its periods in the group are the representative's; one it joined or left within has a return of its own
            // days (`own_days`).
            let days = match kind {
                "vat" => reported_days(reported.get(&p.start).copied(), &membership, &p, &s.holidays),
                _ => Ok(Some(p)),
            };
            if matches!(days, Ok(None)) {
                continue;
            }
            let mut effective = days.ok().flatten().unwrap_or(p);
            let stored = statuses.get(&(kind.to_string(), p.start));
            if stored.is_none() && effective.due < started.date() {
                continue;
            }
            effective.due = filed_due(stored.map(|(status, due)| (status.as_str(), *due)), effective.due);
            let owed = crate::tax_account::outstanding(&account, kind, p.start);
            let mut row = summary(kind, &effective, stored.map_or("open", |(status, _)| status.as_str()), today, owed);
            row["period_start"] = json!(p.start.to_string());
            row["period_end"] = json!(p.end.to_string());
            reporting_days(&mut row, &p, &effective);
            out.push(row);
        }
        out
    };
    Ok(
        json!({ "configured": true, "vat": list("vat", 5), "ct": list("ct", 2 + s.ct_transitions.len()), "excise": excise_list, "notices": notices,
               "registration": registration }),
    )
}

/// The checklist counts returns by period end, whether or not a draft exists. VAT ER Art. 62
/// and Excise ER Art. 17. A partial group filing leaves the member's own days to report.
pub(crate) async fn unfiled_returns(st: &AppState, ctx: &CompanyCtx, from: Date, to: Date) -> AppResult<usize> {
    let filed: Vec<(String, Date, Date)> = sqlx::query_as(
        "SELECT kind, period_start, period_end FROM filings WHERE company_id = $1 AND kind IN ('vat', 'excise') \
         AND status = 'filed' AND period_end BETWEEN $2 AND $3 UNION ALL \
         SELECT 'vat', period_start, period_end FROM vat_group_periods WHERE company_id = $1 AND period_end BETWEEN $2 AND $3",
    ).bind(ctx.id).bind(from).bind(to).fetch_all(&st.db).await?;
    let done: std::collections::HashSet<_> = filed.iter().map(|(kind, a, b)| (kind.as_str(), *a, *b)).collect();
    let mut missing = 0;
    let cal = settings(&st.db, ctx.id).await?;
    if let Some(s) = &cal
        && (s.vat_final.is_some() || ctx.profile(&st.db).await?.vat_registered)
    {
        let mut cursor = s.vat_final.unwrap_or(to).min(to);
        while cursor >= from && s.registered(cursor) {
            let p = vat_period(s, cursor);
            missing += usize::from(p.end <= to && !done.contains(&("vat", p.start, p.end)));
            cursor = p.start - Duration::days(1);
        }
    }
    let profile = excise::load_profile(st, ctx).await?;
    let mut cursor = to;
    let h = cal.map(|s| s.holidays).unwrap_or_default();
    while cursor >= from && profile.active_on(cursor) {
        let p = excise::period(cursor, &h);
        missing += usize::from(p.end <= to && !done.contains(&("excise", p.start, p.end)));
        cursor = p.start - Duration::days(1);
    }
    Ok(missing)
}

/// The last excise months (the current one first) of a registered company, from its registration on.
async fn excise_periods(
    st: &AppState,
    ctx: &CompanyCtx,
    today: Date,
    account: &crate::tax_account::Account,
) -> AppResult<Vec<Value>> {
    let profile = excise::load_profile(st, ctx).await?;
    let Some(from) = profile.registered_from.as_deref().and_then(v::parse_date).filter(|_| profile.registered) else {
        return Ok(Vec::new());
    };
    let statuses: BTreeMap<Date, (String, Date)> =
        sqlx::query("SELECT period_start, status, due_date FROM filings WHERE company_id = $1 AND kind = 'excise'")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?
            .iter()
            .map(|r| (r.get("period_start"), (r.get("status"), r.get("due_date"))))
            .collect();
    let (mut out, h) = (Vec::new(), holidays(&st.db, ctx.id).await?);
    let mut cursor = today;
    for _ in 0..4 {
        let mut p = excise::period(cursor, &h);
        if p.end < from {
            break;
        }
        let stored = statuses.get(&p.start);
        p.due = filed_due(stored.map(|(status, due)| (status.as_str(), *due)), p.due);
        let owed = crate::tax_account::outstanding(account, "excise", p.start);
        out.push(summary("excise", &p, stored.map_or("open", |(status, _)| status.as_str()), today, owed));
        cursor = p.start - Duration::days(1);
    }
    Ok(out)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let f = load(&st, &ctx, &kind, p).await?;
    let answer = plugin_status(&st, &ctx, &f).await;
    let mut out = render(&st, &ctx, &f).await?;
    if let Some(answer) = answer {
        out["integrator_answer"] = answer;
    }
    Ok(Json(out))
}

/// A return submitted through a filing plugin: asks it (`filing_status`) whether the FTA has decided, and shows its
/// answer (`filed` or `rejected`, with the reference and message) without acting on it (B167). Opening a return never
/// writes it, and a plugin's word alone never locks a period: an owner or admin confirms a `filed` answer with "Mark
/// filed" (which checks the figures against the approved ones), and reopens a rejected return.
async fn plugin_status(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> Option<Value> {
    let rec = f.data.filing.as_ref().filter(|_| f.status == "submitted")?;
    let Some(install) = rec.via.strip_prefix("plugin:") else { return rec.plugin_answer.clone() };
    let Some(id) = rec.reference.as_deref() else { return rec.plugin_answer.clone() };
    if crate::registry::paused(&st.db, ctx.id).await.unwrap_or(true) {
        return rec.plugin_answer.clone();
    }
    let v = match crate::plugins::filing_status(st, ctx, install, id).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("filing status from plugin {install} failed: {e:?}");
            return rec.plugin_answer.clone();
        }
    };
    integrator_answer(&v, rec)
}

/// A plugin's `filed` or `rejected` answer `v` about the submission `rec`, as the return page shows it.
fn integrator_answer(v: &Value, rec: &FilingRecord) -> Option<Value> {
    let Some(status) = v["status"].as_str().filter(|s| ["filed", "rejected"].contains(s)) else {
        return rec.plugin_answer.clone();
    };
    let confirmed = rec.plugin_answer.as_ref().filter(|a| a["status"] == status);
    // The plugin's own text, shown as it is: bounded.
    let text = |k: &str, or: Option<&str>| {
        v[k].as_str().filter(|s| !s.trim().is_empty()).or(or).map(|s| s.chars().take(200).collect::<String>())
    };
    Some(json!({
        "status": status, "reference": text("reference", confirmed.and_then(|a|a["reference"].as_str())),
        "message": text("message", rec.message.as_deref()),
    }))
}

/// One filing as the API renders it; `start = None` means the last VAT period that has ended.
pub async fn filing_data(st: &AppState, ctx: &CompanyCtx, kind: &str, start: Option<&str>) -> AppResult<Value> {
    let start = match start {
        Some(s) => s.to_string(),
        None => {
            let s = require_settings(st, ctx).await?;
            let mut last = last_ended(kind, &s, today());
            if kind == "vat" && s.registered(today()) {
                let current = vat_period(&s, today());
                let membership = crate::vat_group::Membership::load(st, ctx).await?;
                if matches!(membership.own(&current,&s.holidays)?,Some(days) if days.end < today()) {
                    last = today();
                }
            }
            period_of(kind, &s, last).start.to_string()
        }
    };
    let p = resolve(st, ctx, kind, &start).await?;
    let f = load(st, ctx, kind, p).await?;
    render(st, ctx, &f).await
}

fn not_filed(f: &Ctx) -> AppResult<()> {
    if f.status == "filed" { Err(AppError::conflict("conflict", "The return is already filed")) } else { Ok(()) }
}

fn editable(f: &Ctx) -> AppResult<()> {
    if f.status == "open" || f.status == "in_review" {
        Ok(())
    } else {
        Err(AppError::conflict("conflict", "Reopen the filing to change it"))
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateIn {
    stockpile: Option<Vec<excise::Stockpile>>,
    adjustments: BTreeMap<String, Decimal>,
    /// VAT: the corrections of earlier returns (left out: unchanged).
    corrections: Option<Vec<Correction>>,
    /// VAT: boxes 2 and 6 as EmaraTax prefills them, all of them (left out: unchanged).
    prefilled: Option<BTreeMap<String, Prefilled>>,
    /// VAT: box 7 (left out: unchanged).
    box7: Option<ImportAdjustment>,
    /// VAT: amount and VAT by box from the previous app for the days before the cut-over, by company, all of them (left
    /// out: unchanged); a company without boxes had none (`PreviousApp`).
    previous_app: Option<BTreeMap<Uuid, BTreeMap<String, Prefilled>>>,
    /// The days those figures are for, by company; left out: the days as they are now.
    previous_app_days: Option<Vec<PreviousDays>>,
    /// VAT: of the sales billed before the registration, those outside the scope of VAT, all of them (left out: unchanged).
    out_of_scope_sales: Option<std::collections::BTreeSet<Uuid>>,
    notes: Option<String>,
    sbr_elected: Option<bool>,
    refund_requested: Option<bool>,
    ct: Option<corporate_tax::PeriodInputs>,
    /// CT: the errors of earlier Tax Periods corrected here, all of them (left out: unchanged).
    ct_errors: Option<Vec<CtError>>,
    /// The `revision` the form was read at (`render`); left out: whatever is stored now.
    revision: Option<String>,
}

/// The days a company's `previous_app` figures are for, as the return showed them (`previous_app_days`).
#[derive(Deserialize)]
struct PreviousDays {
    company: Uuid,
    from: String,
    to: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RevisionIn {
    /// The `revision` the screen showed (`render`); left out: whatever is stored now.
    pub revision: Option<String>,
}

/// The stored version of `f`: its row's, `new` before the return is first saved.
fn stored(f: &Ctx) -> String {
    f.read_at.map_or_else(|| "new".into(), |at| (at.unix_timestamp_nanos() / 1000).to_string())
}

/// `409 filing_changed` when the return, or given `shown` the figures, changed since the screen that sent `sent` read
/// them (`v::unchanged`): a form sent from it would undo another member's saved inputs, an approval cover figures
/// nobody reviewed, a submission or filing finalise an approval it did not show.
fn unchanged(ctx: &CompanyCtx, f: &Ctx, sent: &Option<String>, shown: Option<&Value>) -> AppResult<()> {
    let message = "This return was changed meanwhile; reload it";
    v::unchanged(sent.as_deref(), (ctx.dek.as_slice(), &stored(f), shown), "filing_changed", message)
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<UpdateIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    unchanged(&ctx, &f, &req.revision, None)?;
    let mut e = Errors::default();
    let max = Decimal::from(1_000_000_000_000i64);
    for (k, val) in &req.adjustments {
        let field = format!("adjustments.{k}");
        if kind == "excise" {
            if !excise::ADJUSTABLE.contains(&k.as_str()) {
                e.add(field, "invalid");
            } else {
                // Box 7 can also be corrected down (a deduction above the tax paid); its total is checked below.
                e.decimal(&field, *val, if k == "7" { -max } else { Decimal::ZERO }, max, 2);
            }
        } else if kind == "vat" {
            if k == "10" {
                // EmaraTax has no box 10 adjustment: input tax adjustments go in box 9's. A zero, as the form sent
                // before, is dropped.
                if !val.is_zero() {
                    e.add(field, "use_box_9");
                }
            } else if k.strip_suffix("_online").is_some_and(|id| EMIRATE_BOXES.iter().any(|(b, _)| *b == id)) {
                e.decimal(&field, *val, -max, Decimal::ZERO, 2);
            } else if !VAT_ADJUSTABLE.contains(&k.as_str()) {
                e.add(field, "invalid");
            } else if EMIRATE_BOXES.iter().any(|(b, _)| b == k) && *val > Decimal::ZERO {
                e.add(field, "out_of_range"); // output adjustments only reduce tax (bad debt relief etc.)
            } else {
                e.decimal(&field, *val, -max, max, 2);
            }
        } else if !corporate_tax::ADJUSTMENTS.contains(&k.as_str()) {
            e.add(field, "invalid");
        } else {
            let min = if k == "qfzp_non_qualifying_income" { -max } else { Decimal::ZERO };
            // A part of the excess entered.
            let max = if k == "connected_excess_purchases" {
                req.adjustments.get("connected_excess").copied().unwrap_or_default()
            } else {
                max
            };
            e.decimal(&field, *val, min, max, 2);
        }
    }
    let corrections = req.corrections.unwrap_or_else(|| f.data.corrections.clone());
    if kind == "ct" && !corrections.is_empty() {
        e.add("corrections", "invalid");
    }
    if corrections.len() > 50 {
        e.add("corrections", "too_long");
    }
    let boxes: &[&str] = if kind == "excise" { &EXCISE_CORRECTION_BOXES } else { &CORRECTION_BOXES };
    let calendar = settings(&st.db, ctx.id).await?;
    // The first day of an earlier return: its corrections are added up against the AED 10,000 limit and matched to
    // its disclosures by that day (`correction_checks`, `disclosures::disclosed_boxes`). An excise return is a month.
    let first_day = |d: Date| {
        if kind == "excise" { d.day() == 1 } else { calendar.as_ref().is_some_and(|s| vat_period(s, d).start == d) }
    };
    let foreign =
        if kind == "vat" { foreign_corrections(&st, &ctx, &f.period, &corrections).await? } else { Vec::new() };
    for (i, c) in corrections.iter().enumerate() {
        let field = |name: &str| format!("corrections.{i}.{name}");
        match v::parse_date(&c.period) {
            None => e.add(field("period"), "invalid_date"),
            Some(d) if d >= f.period.start || !first_day(d) => e.add(field("period"), "out_of_range"),
            Some(_) if foreign.contains(&c.period) => e.add(field("period"), "other_taxable_person"),
            Some(_) => {}
        }
        if !boxes.contains(&c.box_id.as_str()) || (kind == "vat" && c.box_id == "6") {
            e.add(field("box"), "invalid");
        }
        if c.online && (kind != "vat" || !emirate_row(&c.box_id)) {
            e.add(field("online"), "invalid");
        }
        e.decimal(&field("amount"), c.amount, -max, max, 2);
        e.decimal(&field("vat"), c.vat, -max, max, 2);
        if kind == "vat" && (c.box_id == "4" || c.box_id == "5") && !c.vat.is_zero() {
            e.add(field("vat"), "out_of_range"); // zero-rated and exempt supplies carry no VAT
        }
        e.text(&field("note"), &c.note, 1, 300);
        match c.found_on.as_deref().map(v::parse_date) {
            Some(None) => e.add(field("found_on"), "invalid_date"),
            Some(Some(d)) if d > today() => e.add(field("found_on"), "out_of_range"),
            _ => {}
        }
    }
    let prefilled = req.prefilled.unwrap_or_else(|| f.data.prefilled.clone());
    let tourist_refunds = kind == "vat" && calendar.as_ref().is_some_and(|s| s.tourist_refunds);
    for (k, x) in &prefilled {
        let field = |name: &str| format!("prefilled.{k}.{name}");
        // Tourist refunds lower the output tax: zero or negative, and only for a retailer in the scheme.
        let (low, high) = match k.as_str() {
            "2" if tourist_refunds || f.data.prefilled.get(k) == Some(x) => (-max, Decimal::ZERO),
            "6" if kind == "vat" => (-max, max),
            _ => {
                e.add(format!("prefilled.{k}"), "invalid");
                continue;
            }
        };
        e.decimal(&field("amount"), x.amount, low, high, 2);
        e.decimal(&field("vat"), x.vat, low, high, 2);
    }
    if kind != "vat" && req.box7.is_some() {
        e.add("box7", "invalid");
    }
    let box7 = req.box7.or_else(|| f.data.box7.clone()).filter(|_| kind == "vat");
    if let Some(x) = &box7 {
        e.decimal("box7.amount", x.amount, -max, max, 2);
        e.decimal("box7.vat", x.vat, -max, max, 2);
        e.opt_text("box7.reference", &x.reference, 50);
        e.text("box7.note", x.note.trim(), if x.amount.is_zero() && x.vat.is_zero() { 0 } else { 1 }, 300);
    }
    let mut previous_app = BTreeMap::new();
    if let Some(all) = req.previous_app.as_ref().filter(|x| !x.is_empty()) {
        let days = if kind == "vat" { cut_overs(&st, &ctx, &f.period).await? } else { Vec::new() };
        for (company, boxes) in all {
            let Some(c) = days.iter().find(|c| c.company == *company && c.within) else {
                e.add(format!("previous_app.{company}"), "invalid");
                continue;
            };
            // Figures of another cut-over (one reversed and entered again since) say nothing of these days.
            let these =
                |d: &PreviousDays| (d.company, &d.from, &d.to) == (*company, &c.from.to_string(), &c.on.to_string());
            if req.previous_app_days.as_ref().is_some_and(|d| !d.iter().any(these)) {
                return Err(AppError::conflict(
                    "filing_changed",
                    "The day the books were brought over changed: reload the return and enter the previous app's figures for the days up to it",
                ));
            }
            for (k, x) in boxes {
                let field = |name: &str| format!("previous_app.{company}.{k}.{name}");
                let id = k.strip_suffix("_online").filter(|b| emirate_row(b)).unwrap_or(k);
                if !CORRECTION_BOXES.contains(&id) {
                    e.add(format!("previous_app.{company}.{k}"), "invalid");
                    continue;
                }
                e.decimal(&field("amount"), x.amount, -max, max, 2);
                e.decimal(&field("vat"), x.vat, -max, max, 2);
                if (id == "4" || id == "5") && !x.vat.is_zero() {
                    e.add(field("vat"), "out_of_range"); // zero-rated and exempt supplies carry no VAT
                }
            }
            let boxes = boxes.iter().filter(|(_, x)| !(x.amount.is_zero() && x.vat.is_zero()));
            let round =
                |(k, x): (&String, &Prefilled)| (k.clone(), Prefilled { amount: round2(x.amount), vat: round2(x.vat) });
            let row = PreviousApp { from: c.from.to_string(), to: c.on.to_string(), boxes: boxes.map(round).collect() };
            previous_app.insert(*company, row);
        }
    }
    if let Some(sales) = req.out_of_scope_sales.as_ref().filter(|s| **s != f.data.out_of_scope_sales) {
        let known: Vec<Uuid> = match kind.as_str() {
            "vat" => {
                let inp = Box::pin(figures(&st, &ctx, &f)).await?.2;
                inp.unregistered_sales().iter().map(|s| s.id).collect()
            }
            _ => Vec::new(),
        };
        if sales.iter().any(|id| !known.contains(id) && !f.data.out_of_scope_sales.contains(id)) {
            e.add("out_of_scope_sales", "invalid");
        }
    }
    e.opt_text("notes", &req.notes, 4000);
    if let Some(t) = req.ct.as_ref().and_then(|c| c.turnover) {
        e.decimal("ct.turnover", t, Decimal::ZERO, max, 2);
    }
    if let Some(c) = &req.ct {
        if let Some(amount) = c.mne_prior_revenue {
            e.decimal("ct.mne_prior_revenue", amount, Decimal::ZERO, Decimal::from(10_000_000_000_000i64), 2);
        }
        if c.qfzp_conditions.keys().any(|k| !qfzp::ANSWER_KEYS.contains(&k.as_str())) {
            e.add("ct.qfzp_conditions", "invalid");
        }
        if c.foreign_tax.len() > 50 {
            e.add("ct.foreign_tax", "too_many");
        }
        for (i, x) in c.foreign_tax.iter().enumerate() {
            let field = |name: &str| format!("ct.foreign_tax.{i}.{name}");
            if !v::is_country(&x.country.to_ascii_uppercase()) {
                e.add(field("country"), "invalid");
            }
            match x.income {
                Some(income) => e.decimal(&field("income"), income, Decimal::ZERO, max, 2),
                // The credit is limited by the UAE tax on this income (Art. 47(2)); only the single amount of returns
                // before sources (`adjustments.foreign_tax_credit`) goes without one.
                None => e.add(field("income"), "required"),
            }
            e.decimal(&field("tax_paid"), x.tax_paid, Decimal::ZERO, max, 2);
            e.opt_text(&field("evidence"), &x.evidence, 200);
        }
        let profile = corporate_tax::load_profile(&st, &ctx).await?;
        crate::participations::validate_income(
            &c.participation_income,
            &profile.participations,
            f.period.start,
            f.period.end,
            &mut e,
        );
        qfzp::validate_ip(&c.ip_assets, &mut e);
        if c.audit_opinion.as_deref().is_some_and(|o| !corporate_tax::AUDIT_OPINIONS.contains(&o)) {
            e.add("ct.audit_opinion", "invalid");
        }
        e.opt_text("ct.auditor", &c.auditor, 200);
        for (field, value) in [("ct.qfzp_opex", c.qfzp_opex), ("ct.qfzp_capex", c.qfzp_capex)] {
            if let Some(x) = value {
                e.decimal(field, x, Decimal::ZERO, max, 2);
            }
        }
        if let Some(rd) = &c.rd {
            e.decimal("ct.rd.staff", rd.staff, Decimal::ZERO, Decimal::from(1_000_000), 2);
            if rd.projects.len() > 50 {
                e.add("ct.rd.projects", "too_many");
            }
            if let Err((i, field)) = rd.shared_staff(false) {
                e.add(format!("ct.rd.projects.{i}.{field}"), "invalid");
            }
            let approved = crate::projects::rd_project_ids(&st, &ctx).await?;
            for (i, p) in rd.projects.iter().enumerate() {
                if !approved.contains(&p.project_id) {
                    e.add(format!("ct.rd.projects.{i}.project_id"), "invalid");
                } else if rd.projects[..i].iter().any(|o| o.project_id == p.project_id) {
                    e.add(format!("ct.rd.projects.{i}.project_id"), "duplicate");
                }
                e.opt_text(&format!("ct.rd.projects.{i}.arrangement_ref"), &p.arrangement_ref, 100);
                if let Some(count) = p.arrangement_staff {
                    e.decimal(&format!("ct.rd.projects.{i}.arrangement_staff"), count, Decimal::ZERO, rd.staff, 2);
                }
                for (name, amount) in p.amounts() {
                    e.decimal(&format!("ct.rd.projects.{i}.{name}"), amount, Decimal::ZERO, max, 2);
                }
            }
        }
    }
    let ct_errors = req.ct_errors.unwrap_or_else(|| f.data.ct_errors.clone());
    if kind != "ct" && !ct_errors.is_empty() {
        e.add("ct_errors", "invalid");
    }
    if ct_errors.len() > 20 {
        e.add("ct_errors", "too_long");
    }
    for (i, x) in ct_errors.iter().enumerate() {
        let field = |name: &str| format!("ct_errors.{i}.{name}");
        match (v::parse_date(&x.period), &calendar) {
            (None, _) => e.add(field("period"), "invalid_date"),
            (Some(d), Some(cal)) if d >= f.period.start || !cal.ct_started(d) || ct_period(cal, d).start != d => {
                e.add(field("period"), "out_of_range")
            }
            _ => {}
        }
        e.decimal(&field("increase"), x.increase, Decimal::new(1, 2), max, 2);
        if let Some(amount) = x.revenue {
            e.decimal(&field("revenue"), amount, Decimal::ZERO, max, 2);
        }
        e.text(&field("description"), x.description.trim(), 1, 300);
    }
    e.finish()?;
    // A Tax Group's periods are the group's, whose return the Parent files (Art. 40(4)-(5)): a company's own return
    // takes no error of one, nor any while it is one (`tax_group::covering`). Rows saved before may stay, be reduced or
    // be removed (`ct_errors_tax_group_period` lists them): a period whose rows grow in number or amount is checked.
    let tally = |rows: &[CtError], p: &str| {
        rows.iter().filter(|x| x.period == p).fold((0, Decimal::ZERO), |(n, total), x| (n + 1, total + x.increase))
    };
    let grown: Vec<&str> = ct_errors
        .iter()
        .map(|x| x.period.as_str())
        .filter(|p| {
            let ((n, total), (was_n, was_total)) = (tally(&ct_errors, p), tally(&f.data.ct_errors, p));
            n > was_n || total > was_total
        })
        .collect();
    if let Some(cal) = calendar.as_ref().filter(|_| !grown.is_empty()) {
        let groups = crate::tax_group::memberships(&st, &ctx).await?;
        if crate::tax_group::covering(&groups, f.period.start, f.period.end).is_some() {
            return Err(AppError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "tax_group_member",
                "This Tax Period is one of a Tax Group's: the Parent files the group's return, as members do not file \
                 returns of their own (Corporate Tax Law, Art. 40(5)), so this company's own return of it takes no errors \
                 of earlier Tax Periods. An error of one of the company's own earlier Tax Periods raising its Payable Tax \
                 by AED 10,000 or less goes in a return of its own for an earlier Tax Period that is not due yet, if there \
                 is one (Executive Regulation of the Tax Procedures Law, Art. 10(1)(b)(1)); otherwise it is corrected by a \
                 Voluntary Disclosure of that period's return within 20 Business Days (Art. 10(1)(a), 10(1)(b)(2))",
            ));
        }
        let grouped = |d: Date| crate::tax_group::covering(&groups, d, ct_period(cal, d).end).is_some();
        if let Some(d) = grown.iter().find_map(|p| v::parse_date(p).filter(|d| grouped(*d))) {
            return Err(AppError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "tax_group_period",
                format!(
                    "The Tax Period from {d} is one of a Tax Group's: the group's return covers it, and the Parent \
                     files that return, as members do not file returns of their own (Corporate Tax Law, Art. 40(5)), so \
                     this company's own return does not take an error of it. The Parent corrects the group's return: in \
                     the app, by a Voluntary Disclosure prepared on the group's page once that return is marked filed \
                     here"
                ),
            ));
        }
    }
    f.data.adjustments =
        req.adjustments.into_iter().filter(|(k, _)| kind != "vat" || k != "10").map(|(k, v)| (k, round2(v))).collect();
    f.data.corrections = corrections;
    // A box 6 of zero is customs' figure too (no import data yet: box 7 then carries them all); a box 2 of zero is none.
    f.data.prefilled =
        prefilled.into_iter().filter(|(k, x)| k == "6" || !(x.amount.is_zero() && x.vat.is_zero())).collect();
    if let Some(x) = box7 {
        f.data.adjustments.remove("7"); // box 7 as one entry: its net amount and VAT
        f.data.box7 = Some(x).filter(|x| !(x.amount.is_zero() && x.vat.is_zero()));
    }
    if req.previous_app.is_some() {
        f.data.previous_app = previous_app;
    }
    if let Some(sales) = req.out_of_scope_sales {
        f.data.out_of_scope_sales = sales;
    }
    f.data.ct_errors = ct_errors
        .into_iter()
        .map(|x| CtError { increase: round2(x.increase), description: x.description.trim().into(), ..x })
        .collect();
    if kind == "excise" {
        if let Some(rows) = req.stockpile {
            f.data.stockpile = rows
        }
        if !f.data.stockpile.is_empty()
            && ["5", "5_value"].iter().any(|k| f.data.adjustments.get(*k).is_some_and(|x| !x.is_zero()))
        {
            return Err(AppError::field("adjustments.5", "duplicate"));
        }
        excise::check_adjustments(&st, &ctx, &f.period, &f.data.adjustments, &f.data.corrections, &f.data.stockpile)
            .await?;
    }
    f.data.notes = req.notes;
    if let Some(sbr) = req.sbr_elected {
        if sbr && !f.data.ct.loss_transfers.is_empty() {
            return Err(transfer_under_sbr());
        }
        f.data.sbr_elected = sbr;
    }
    if let Some(refund) = req.refund_requested {
        f.data.refund_requested = refund;
    }
    if let Some(mut ct) = req.ct {
        // Transfers of losses are the group's to write (`tax_group::put_loss_transfer`): kept as they are.
        ct.loss_transfers = std::mem::take(&mut f.data.ct.loss_transfers);
        for x in &mut ct.foreign_tax {
            x.country = x.country.to_ascii_uppercase();
        }
        // The form sends a line per pre-approved project: those without an amount are no part of the claim.
        if let Some(rd) = &mut ct.rd {
            rd.projects.retain(|p| p.amounts().iter().any(|(_, a)| !a.is_zero()));
        }
        ct.rd = ct.rd.filter(|rd| !(rd.projects.is_empty() && rd.staff.is_zero()));
        f.data.ct = ct;
    }
    let mut tx = ctx.begin(&st.db).await?;
    // Disclosure submission takes the exclusive company lock and checks the reverse direction.
    if !f.data.corrections.is_empty() || !f.data.ct_errors.is_empty() {
        let disclosed = crate::disclosures::disclosed_boxes(&mut tx, &ctx, &kind).await?;
        let mut errors = Errors::default();
        for (i, c) in f.data.corrections.iter().enumerate() {
            // The error a disclosure corrected, not another one of the same box.
            if disclosed.iter().any(|(p, r)| {
                Some(*p) == v::parse_date(&c.period)
                    && (&r.box_id, r.online, r.amount, r.vat) == (&c.box_id, c.online, round2(c.amount), round2(c.vat))
            }) {
                errors.add(format!("corrections.{i}.box"), "already_disclosed");
            }
        }
        for (i, c) in f.data.ct_errors.iter().enumerate() {
            if disclosed.iter().any(|(p, _)| Some(*p) == v::parse_date(&c.period)) {
                errors.add(format!("ct_errors.{i}.period"), "already_disclosed");
            }
        }
        errors.finish()?;
    }
    save_in(&mut tx, &ctx, &mut f).await?;
    ctx.audit_tx(&mut tx, "filing.updated", json!({ "kind": kind, "period_start": start })).await?;
    tx.commit().await?;
    Ok(Json(render(&st, &ctx, &f).await?))
}

async fn recipients(db: &PgPool, company: Uuid) -> AppResult<Vec<String>> {
    Ok(mail::tax_recipients(db, company, true).await?.into_iter().map(|(_, addr)| addr).collect())
}

pub async fn request_review(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    InputOr(req): InputOr<RevisionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    unchanged(&ctx, &f, &req.revision, None)?;
    f.status = "in_review".into();
    save(&st, &ctx, &mut f).await?;
    let link = format!("{}/c/{}/tax/{kind}/{start}", st.cfg.public_url, ctx.id);
    let (subject, body) = mail::review_request(&kind, &p.start.to_string(), &p.end.to_string(), &ctx.auth.name, &link);
    let mailer = crate::smtp::mailer(&st, &ctx).await?;
    let emailed = mail::send_later_with(mailer, recipients(&st.db, ctx.id).await?, subject, body);
    ctx.audit(&st.db, "filing.review_requested", json!({ "kind": kind, "period_start": start, "emailed": emailed }))
        .await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConfirmIn {
    item: String,
    note: Option<String>,
    confirmed: Option<bool>,
    revision: Option<String>,
}

async fn confirm(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<ConfirmIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    unchanged(&ctx, &f, &req.revision, None)?;
    let review = kind == "vat" && REVIEWED_CHECKS.iter().any(|(_, item)| *item == req.item);
    if !checklist_items(&kind).contains(&req.item.as_str()) && !review {
        return Err(AppError::field("item", "invalid"));
    }
    let mut e = Errors::default();
    e.opt_text("note", &req.note, 500);
    if review && req.confirmed.unwrap_or(true) && req.note.as_deref().is_none_or(|n| n.trim().is_empty()) {
        e.add("note", "required"); // the adviser's decision, kept with the return
    }
    e.finish()?;
    f.data.checklist.retain(|c| c.item != req.item);
    if req.confirmed.unwrap_or(true) {
        f.data.checklist.push(Confirmation {
            item: req.item.clone(),
            user_id: ctx.auth.user_id,
            name: ctx.auth.name.clone(),
            at: rfc3339(OffsetDateTime::now_utc()),
            note: req.note,
        });
    }
    save(&st, &ctx, &mut f).await?;
    ctx.audit(
        &st.db,
        "filing.checklist",
        json!({ "kind": kind, "period_start": start, "item": req.item, "confirmed": req.confirmed.unwrap_or(true) }),
    )
    .await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

pub async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    InputOr(req): InputOr<RevisionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    unchanged(&ctx, &f, &req.revision, None)?;
    if kind == "ct" && f.data.adjustments.get("foreign_tax_credit").is_some_and(|x| *x > Decimal::ZERO) {
        return Err(AppError::conflict(
            "foreign_tax_sources_required",
            "Enter the foreign net income and tax paid per source and save the return before approval.",
        ));
    }
    let missing: Vec<&&str> =
        checklist_items(&kind).iter().filter(|i| !f.data.checklist.iter().any(|c| c.item == **i)).collect();
    if !missing.is_empty() {
        return Err(AppError::conflict("checklist_incomplete", format!("Not confirmed yet: {missing:?}")));
    }
    // Both sides must still support the transfer. Keep the two returns and the
    // underlying books stable through approval, using the same lock order as a transfer.
    let transfers = &f.data.ct.loss_transfers;
    // The first approval also freezes whether the company elected the realisation basis.
    let approval_tx = if kind == "ct" {
        let ids = transfers.iter().map(|t| t.company).collect::<Vec<_>>();
        let mut tx = ctx.begin_exclusive_with(&st.db, &ids).await?;
        if !transfers.is_empty() {
            check_transfer_partners(&mut tx, &st, &ctx, &f).await?;
        }
        Some(tx)
    } else if kind == "excise" && !f.data.stockpile.is_empty() {
        // Keep the catalogue stable until the stockpile schedule protects its items.
        Some(ctx.begin_exclusive(&st.db).await?)
    } else {
        None
    };
    let (live, checks, inp) = figures(&st, &ctx, &f).await?;
    // What is approved is what the approver was shown: books changed since (an invoice issued meanwhile) are reviewed
    // first.
    unchanged(&ctx, &f, &req.revision, Some(&live))?;
    if let Some(c) = checks
        .iter()
        .find(|c| matches!(c.code.as_str(), "ct_prior_turnover_missing" | "ct_natural_person_turnover_missing"))
    {
        return Err(AppError::conflict(
            "ct_turnover_required",
            format!("Confirm business turnover before approval: {}", c.refs.join(", ")),
        ));
    }
    if checks.iter().any(|c| c.code == PREVIOUS_MISSING) {
        return Err(AppError::conflict(
            "previous_app_required",
            "The books were brought over within this period: enter the figures of your previous app for the days before, or confirm that there were none",
        ));
    }
    if checks.iter().any(|c| c.code == UNREGISTERED_SALES) {
        return Err(AppError::conflict(
            "unregistered_sales",
            "Sales billed before the company was registered fall in this period: say for each what it was, or charge its VAT, and issue the charges that are still drafts",
        ));
    }
    if kind == "ct" {
        require_rd_audit(&live)?;
    }
    if checks.iter().any(|c| c.code == "ct_basis_approval_required") {
        return Err(AppError::conflict(
            "ct_basis_approval_required",
            "Confirm FTA approval of the voluntary change from cash to accrual accounting.",
        ));
    }
    if checks.iter().any(|c| c.code == "ct_tax_group_member") {
        return Err(AppError::conflict(
            "tax_group_member",
            "This Tax Period is one of a Tax Group's: the Parent files the group's return (Tax → Tax group), not this company",
        ));
    }
    if let Some(c) = checks.iter().find(|c| c.code == "ct_errors_tax_group_period") {
        return Err(AppError::conflict(
            "tax_group_period",
            format!(
                "The errors of earlier Tax Periods from {} are of Tax Group periods, which the group's return covers \
                 and the Parent corrects (Corporate Tax Law, Art. 40(5)): this company's own return does not take them, \
                 so remove them first",
                c.refs.join(", ")
            ),
        ));
    }
    if !transfers.is_empty() && !enough_to_give(&f, &live, None) {
        return Err(transfer_changed());
    }
    let unreviewed: Vec<&str> =
        review_items(&kind, &checks).into_iter().filter(|i| !f.data.checklist.iter().any(|c| c.item == *i)).collect();
    if !unreviewed.is_empty() {
        return Err(AppError::conflict("checklist_incomplete", format!("Not confirmed yet: {unreviewed:?}")));
    }
    if let Some(c) = checks.iter().find(|c| DISCLOSURE_CHECKS.contains(&c.code.as_str())) {
        return Err(AppError::conflict(
            "voluntary_disclosure_required",
            format!(
                "The corrections of the returns from {} go to the FTA as a voluntary disclosure, not in this return: remove them first",
                c.refs.join(", ")
            ),
        ));
    }
    if checks.iter().any(|c| c.code == "ct_error_revenue_required") {
        return Err(AppError::conflict(
            "ct_error_revenue_required",
            "Enter each revenue change, including zero, to check Small Business Relief.",
        ));
    }
    if kind == "excise" && excise::deductible_negative(&live) {
        return Err(AppError::conflict(
            "deductible_negative",
            "Box 7 (deductible tax) is below zero: reduce the negative correction before approving",
        ));
    }
    if kind == "excise" {
        ensure_schedule_free(&st, &ctx, p.start, &live).await?;
    }
    // Each VAT group member keeps its part of the figures approved (`vat_group::Share`), with what the return deferred
    // and released of its purchases.
    let members = match inp.shares.is_empty() {
        true => None,
        false => match crate::vat_group::participants(&st, &ctx, p.start, p.end).await? {
            // A member that left keeps its share too, read with its key like the others.
            Some((g, mut m)) => {
                for (company, _) in &inp.shares {
                    if !m.iter().any(|c| c.id == *company) {
                        m.push(crate::vat_group::member_ctx(&st, &ctx, &g, *company).await?);
                    }
                }
                Some(m)
            }
            None => None,
        },
    };
    let mut shares = inp.shares;
    let kept = deferred_of(&live);
    for (company, share) in &mut shares {
        let company = *company;
        let theirs = |id: &Uuid| inp.ref_companies.get(id) == Some(&company);
        share.deferred = kept.deferred.iter().filter(|(id, _)| theirs(id)).map(|(id, x)| (*id, *x)).collect();
        share.released = kept.released.iter().filter(|(id, _)| theirs(id)).map(|(id, x)| (*id, *x)).collect();
    }
    f.data.approved = Some(Approved {
        by: ctx.auth.name.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
        figures: live,
        submission: Some(Uuid::now_v7().to_string()),
    });
    f.status = "approved".into();
    let audit = json!({ "kind": kind, "period_start": start });
    match members {
        // In one transaction with every member's row: a refused approval leaves no member a share.
        Some(members) => {
            let others: Vec<Uuid> = members.iter().map(|c| c.id).filter(|id| *id != ctx.id).collect();
            let mut tx = ctx.begin_exclusive_with(&st.db, &others).await?;
            save_in(&mut tx, &ctx, &mut f).await?;
            crate::vat_group::keep_shares(&mut tx, &members, &p, &shares).await?;
            ctx.audit_tx(&mut tx, "filing.approved", audit).await?;
            tx.commit().await?;
        }
        None => {
            if let Some(mut tx) = approval_tx {
                save_in(&mut tx, &ctx, &mut f).await?;
                ctx.audit_tx(&mut tx, "filing.approved", audit).await?;
                tx.commit().await?;
            } else {
                save_audited(&st, &ctx, &mut f, "filing.approved", audit).await?;
            }
        }
    }
    let data = json!({ "object": "filing", "kind": kind, "period_start": start, "status": "approved" });
    crate::webhooks::emit(&st, ctx.id, "filing.approved", data).await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

/// Refuses to approve or reopen an EX203D schedule that would change the deductions of a month already filed, or closed in
/// the books.
async fn ensure_schedule_free(st: &AppState, ctx: &CompanyCtx, start: Date, figures: &Value) -> AppResult<()> {
    match excise::closed_month_moved(st, ctx, start, &figures["declarations"]["stockpile"]).await? {
        Some(month) => Err(AppError::conflict(
            "schedule_in_use",
            format!(
                "A month already filed, or closed in the books, deducted goods of this stockpiling schedule, and its figures \
                 would change. Closed but not filed, reopen the books first. Filed, correct an approved schedule by a \
                 voluntary disclosure or in a later return, and enter the tax of a new one in box 5 by hand. \
                 The month from: {month}"
            ),
        )),
        None => Ok(()),
    }
}

async fn reopen(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    InputOr(req): InputOr<RevisionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    unchanged(&ctx, &f, &req.revision, None)?;
    if f.status == "filed" {
        return Err(AppError::conflict(
            "conflict",
            "A filed return cannot be reopened: correct it in a later period or by voluntary disclosure, or take its filed mark back if it was never filed",
        ));
    }
    if let Some(approved) = f.data.approved.as_ref().filter(|_| kind == "excise") {
        ensure_schedule_free(&st, &ctx, p.start, &approved.figures).await?;
    }
    // A return still with an integrator may be reopened (an HTTP integrator reports no later rejection), but its
    // submission is kept in the audit trail: the FTA may still file it, and a new approval is a new submission.
    let submitted = f.data.filing.take().filter(|_| f.status == "submitted");
    f.status = "open".into();
    f.data.approved = None;
    let submission = submitted.map(|r| json!({ "via": r.via, "reference": r.reference }));
    let details = json!({ "kind": kind, "period_start": start, "submission": submission });
    save_audited(&st, &ctx, &mut f, "filing.reopened", details).await?;
    Ok(Json(render(&st, &ctx, &f).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FiledIn {
    reference: String,
    filed_at: String,
    paid_at: Option<String>,
    /// The approved figures were filed although the books changed since approval (the difference is corrected in a later
    /// return), or another return's corrections since took theirs over the limit (`corrections_still_fit`).
    accept_changes: bool,
    /// The `revision` shown: the approval it showed is the one filed.
    revision: Option<String>,
}

// ---------------------------------------------------------------------------
// Corporate Tax classification: QFZP revenue classes and transfer pricing types per document
// ---------------------------------------------------------------------------

/// Every document behind the QFZP revenue split and the transfer pricing schedule, with its class or
/// type and what decided it, so each can be checked and changed.
async fn classification(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<Value> {
    let profile = corporate_tax::load_profile(st, ctx).await?;
    let s = require_settings(st, ctx).await?;
    let inp = Box::pin(tp_inputs(st, ctx, &s, &profile, &profile.related_parties, &f.period)).await?;
    let (related, ambiguous) = transfer_pricing::collect_checked(
        &profile.related_parties,
        &inp.invoices,
        &inp.expenses,
        &f.data.tp_overrides,
        &f.data.tp_manual,
    );
    let revenue = if profile.qualifying_free_zone {
        let books = ledger::Books::load(st, ctx).await?;
        let mut adj = f.data.adjustments.clone();
        let earlier = tp_carried_into(st, ctx, &s, &profile, f.period.start, |_| false).await?;
        let gaps = transfer_pricing_of(&profile, &inp, &f.data, &earlier, &mut adj).1;
        let (input, _) = corporate_tax::period_input(
            &books,
            &profile,
            &[],
            f.period.start,
            f.period.end,
            false,
            &f.data.ct,
            &adj,
            gaps.clone(),
            &Default::default(),
            false,
            vec![],
            vec![],
            vec![],
        );
        let postings = books.postings(ledger_basis(corporate_tax::compute_basis(&input)));
        qfzp_lines(&books, &postings, &f.period, &profile, &f.data.qfzp_overrides, &gaps)
    } else {
        vec![]
    };
    Ok(json!({
        "period_start": f.period.start.to_string(), "period_end": f.period.end.to_string(), "status": f.status,
        "updated_at": f.read_at.map(rfc3339),
        "qualifying_free_zone": profile.qualifying_free_zone, "revenue": revenue,
        "related": related, "tp_ambiguous": ambiguous, "tp_manual": f.data.tp_manual, "tp_values": f.data.tp_values,
    }))
}

async fn get_classification(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let f = load(&st, &ctx, "ct", p).await?;
    Ok(Json(classification(&st, &ctx, &f).await?))
}

#[derive(Deserialize)]
struct ClassificationVersion {
    period_start: String,
    updated_at: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClassifyIn {
    /// The version shown before editing. A null date means the period was still empty.
    expected: Option<ClassificationVersion>,
    /// Document id → class; `null` goes back to the rules.
    qfzp: BTreeMap<Uuid, Option<String>>,
    /// Document id → transfer pricing type; `null` goes back to the default.
    tp: BTreeMap<Uuid, Option<String>>,
    /// Replaces the manual transactions when given.
    tp_manual: Option<Vec<transfer_pricing::Manual>>,
    /// Row key (`transfer_pricing::value_key`) → what is recorded for it; `null` removes it.
    tp_values: BTreeMap<String, Option<transfer_pricing::TpValue>>,
}

async fn put_classification(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    // Plain JSON: `Input` drops the nulls that take a choice back.
    Json(req): Json<ClassifyIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let mut f = load(&st, &ctx, "ct", p).await?;
    editable(&f)?;
    if let Some(expected) = req.expected
        && (expected.period_start != p.start.to_string() || expected.updated_at != f.read_at.map(rfc3339))
    {
        return Err(AppError::conflict(
            "filing_changed",
            "Reload the selected return before changing the classification.",
        ));
    }
    let mut e = Errors::default();
    for (id, class) in &req.qfzp {
        if class.as_deref().is_some_and(|c| !qfzp::CLASSES.contains(&c)) {
            e.add(format!("qfzp.{id}"), "invalid");
        }
    }
    for (id, kind) in &req.tp {
        if kind.as_deref().is_some_and(|k| !transfer_pricing::TYPES.contains(&k)) {
            e.add(format!("tp.{id}"), "invalid");
        }
    }
    if req.tp_manual.is_some() || !req.tp_values.is_empty() {
        let profile = corporate_tax::load_profile(&st, &ctx).await?;
        if let Some(lines) = &req.tp_manual {
            transfer_pricing::validate_manual(lines, &profile.related_parties, &mut e);
        }
        transfer_pricing::validate_values(&req.tp_values, &profile.related_parties, &mut e);
    }
    let apply = |map: &mut BTreeMap<Uuid, String>, changes: BTreeMap<Uuid, Option<String>>| {
        for (id, value) in changes {
            match value {
                Some(v) => map.insert(id, v),
                None => map.remove(&id),
            };
        }
    };
    apply(&mut f.data.qfzp_overrides, req.qfzp);
    apply(&mut f.data.tp_overrides, req.tp);
    for (key, value) in req.tp_values {
        match value {
            Some(x) => f.data.tp_values.insert(key, x),
            None => f.data.tp_values.remove(&key),
        };
    }
    if f.data.qfzp_overrides.len() + f.data.tp_overrides.len() > 20_000 {
        e.add("qfzp", "too_many");
    }
    e.finish()?;
    // A recipient has either assessed amounts per type or one combined market value.
    for key in f.data.tp_values.keys() {
        if let Some((id, _)) = key.strip_suffix(":connected").and_then(|k| k.split_once(':'))
            && f.data.tp_values.contains_key(&format!("{id}:connected"))
        {
            return Err(AppError::field("tp_values", "invalid"));
        }
    }
    if let Some(lines) = req.tp_manual {
        f.data.tp_manual = lines
            .into_iter()
            .map(|l| transfer_pricing::Manual {
                amount: round2(l.amount),
                description: l.description.trim().into(),
                ..l
            })
            .collect();
    }
    save_audited(&st, &ctx, &mut f, "filing.classified", json!({ "kind": "ct", "period_start": start })).await?;
    Ok(Json(classification(&st, &ctx, &f).await?))
}

// Include the warning in the table itself so the CSV carries it too.
const HISTORICAL_PARTIES: &str =
    "Verify against the archived export. Counterparty details and local file scope use the current register.";

async fn export_schedule(
    st: &AppState,
    ctx: &CompanyCtx,
    shown: &Value,
) -> AppResult<(transfer_pricing::Schedule, bool)> {
    let mut schedule: transfer_pricing::Schedule = serde_json::from_value(shown["ct"]["transfer_pricing"].clone())
        .map_err(|_| AppError::conflict("conflict", "This return has no transfer pricing schedule"))?;
    let legacy = schedule.parties.is_empty() && (!schedule.rows.is_empty() || !schedule.connected.is_empty());
    if legacy {
        schedule.parties = corporate_tax::load_profile(st, ctx).await?.related_parties;
        if schedule
            .rows
            .iter()
            .map(|r| r.party)
            .chain(schedule.connected.iter().map(|c| c.party))
            .any(|id| !schedule.parties.iter().any(|p| p.id == id))
        {
            return Err(AppError::conflict(
                "conflict",
                "A historical counterparty is missing. Use the archived export.",
            ));
        }
    }
    Ok((schedule, legacy))
}

/// The transfer pricing disclosure schedule as CSV, XLSX or PDF, from the figures the return shows
/// (the approved snapshot once approved).
async fn export_tp(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let f = load(&st, &ctx, "ct", p).await?;
    let shown = render(&st, &ctx, &f).await?;
    let (schedule, legacy) = export_schedule(&st, &ctx, &shown).await?;
    let company = ctx.profile(&st.db).await?;
    let (header, mut rows) = transfer_pricing::table(&schedule.parties, &schedule, p.start, p.end, true);
    let title = format!("Transfer Pricing Disclosure - {}", company.display_name());
    let notes = vec![
        format!("Tax Period {} to {} · status {}", p.start, p.end, f.status),
        "Thresholds: FTA guide CTGTXR1 (Nov 2024) §9.3 and §16. TP method, arm's length and market values as recorded in the return, for your adviser.".into(),
    ];
    if legacy {
        rows.push(vec![HISTORICAL_PARTIES.into()]);
    }
    let format = q.format.as_deref().unwrap_or("csv");
    let key = crate::return_file::key(&st.db).await?;
    let name = format!("TP-disclosure-{}-{}", p.start, p.end);
    let res = crate::return_file::table(&key, format, &name, &title, notes, header, rows).await?;
    ctx.audit(
        &st.db,
        "filing.exported",
        json!({ "kind": "ct", "period_start": start, "schedule": "transfer_pricing", "format": format }),
    )
    .await;
    Ok(res)
}

/// The local file's transactions (MD 97/2023 Art. 2(2)-(3)): the schedule's rows of the non-resident, exempt, relief
/// and differently taxed parties, from the figures the return shows. Sealed like every return file.
async fn export_local_file(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let f = load(&st, &ctx, "ct", p).await?;
    let shown = render(&st, &ctx, &f).await?;
    let (schedule, legacy) = export_schedule(&st, &ctx, &shown).await?;
    let local = transfer_pricing::local_file(&schedule.parties, &schedule);
    let (header, mut rows) = transfer_pricing::table(&schedule.parties, &local, p.start, p.end, false);
    let company = ctx.profile(&st.db).await?;
    let title = format!("Transfer Pricing Local File - {}", company.display_name());
    let required = shown["ct"]["tp_documentation"].as_str().map_or(
        "not required by MD 97/2023 Art. 2(1) for this period",
        |why| {
            if why == "revenue" {
                "required: revenue of AED 200m or more"
            } else {
                "required: MNE group revenue of AED 3.15bn or more"
            }
        },
    );
    let notes = vec![
        format!("Tax Period {} to {} · master file and local file {required}", p.start, p.end),
        "Parties: non-resident, Exempt Persons, residents under Small Business Relief or taxed at another rate (MD 97/2023 Art. 2(2)-(3)).".into(),
    ];
    if legacy {
        rows.push(vec![HISTORICAL_PARTIES.into()]);
    }
    let format = q.format.as_deref().unwrap_or("csv");
    let key = crate::return_file::key(&st.db).await?;
    let name = format!("TP-local-file-{}-{}", p.start, p.end);
    let res = crate::return_file::table(&key, format, &name, &title, notes, header, rows).await?;
    ctx.audit(
        &st.db,
        "filing.exported",
        json!({ "kind": "ct", "period_start": start, "schedule": "local_file", "format": format }),
    )
    .await;
    Ok(res)
}

/// A Designated Zone distributor's evidence for the agreed-upon procedures of FTA Decision 6/2026 (docs/CORPORATE-TAX.md
/// "Designated Zone distributors"): every sale of goods of the Tax Period from a location in a Designated Zone with
/// the buyer's reseller evidence, then the goods imported in the period with their customs declarations, for the
/// auditor to sample. Sealed like every return file.
async fn export_qfzp_evidence(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let inp = inputs(&st, &ctx, &p, ct_document).await?;
    let zones: std::collections::HashMap<Uuid, String> = crate::inventory::load_locations(&st, &ctx)
        .await?
        .into_iter()
        .filter_map(|l| l.data.designated_zone.clone().map(|z| (l.id, z)))
        .collect();
    let customers = crate::customers::load_all(&st.db, &ctx).await?;
    let header = [
        "Document",
        "Date",
        "Customer",
        "Customer TRN",
        "Reseller evidence",
        "Goods",
        "Quantity",
        "Net (AED)",
        "Designated Zone / customs declaration",
    ]
    .map(String::from)
    .to_vec();
    let mut rows = Vec::new();
    for i in &inp.invoices {
        let Some(zone) = i.doc.input.location_id.and_then(|l| zones.get(&l)) else { continue };
        let buyer = i.doc.customer.as_ref();
        let evidence = buyer
            .and_then(|b| customers.iter().find(|c| c.id == b.id))
            .and_then(|c| c.data.reseller_evidence.clone())
            .unwrap_or_else(|| "none recorded".into());
        for (line, t) in i.doc.input.lines.iter().zip(i.doc.totals().lines).filter(|(l, _)| l.item_type == "G") {
            rows.push(vec![
                i.number.clone().unwrap_or_default(),
                tax_date(i).map(|d| d.to_string()).unwrap_or_default(),
                buyer.map(|b| b.data.name.clone()).unwrap_or_default(),
                buyer.and_then(|b| b.data.trn.clone()).unwrap_or_default(),
                evidence.clone(),
                line.description.clone(),
                (sign(i) * line.quantity).to_string(),
                (sign(i) * (t.net_aed - t.margin_vat_aed)).to_string(),
                zone.clone(),
            ]);
        }
    }
    rows.push(vec![]);
    rows.push(vec!["Goods imported in the period".into()]);
    for e in inp.expenses.iter().filter(|e| e.data.treatment == "import_goods" && !e.data.customs_release) {
        rows.push(vec![
            e.data.document_number.clone().unwrap_or_default(),
            e.data.date.clone(),
            e.data.supplier_name.clone(),
            e.data.supplier_trn.clone().unwrap_or_default(),
            String::new(),
            e.data.description.clone(),
            String::new(),
            e.data.totals().net_aed.to_string(),
            e.data.permit_no.clone().unwrap_or_else(|| "no declaration recorded".into()),
        ]);
    }
    let company = ctx.profile(&st.db).await?;
    let title = format!("Designated Zone distribution evidence - {}", company.display_name());
    let notes = vec![
        format!("Tax Period {} to {} · agreed-upon procedures report due 30 days after the return (FTA Decision 6/2026)", p.start, p.end),
        "Sales of goods from Designated Zone locations, then imports with their customs declarations (MD 229/2025 Art. 2(3)(l)).".into(),
    ];
    let format = q.format.as_deref().unwrap_or("csv");
    let key = crate::return_file::key(&st.db).await?;
    let name = format!("QFZP-distribution-evidence-{}-{}", p.start, p.end);
    let res = crate::return_file::table(&key, format, &name, &title, notes, header, rows).await?;
    ctx.audit(
        &st.db,
        "filing.exported",
        json!({ "kind": "ct", "period_start": start, "schedule": "qfzp_evidence", "format": format }),
    )
    .await;
    Ok(res)
}

fn transfer_under_sbr() -> AppError {
    AppError::conflict(
        "loss_transfer_under_sbr",
        "Remove the loss transfer or withdraw the Small Business Relief election in both returns.",
    )
}

fn transfer_changed() -> AppError {
    AppError::conflict(
        "loss_transfer_changed",
        "The loss transfer is no longer supported by both returns. Check the companies, amounts and period.",
    )
}

fn can_transfer(p: &corporate_tax::Profile) -> bool {
    p.resident && p.entity == corporate_tax::Entity::Juridical && !p.exempt && !p.qualifying_free_zone
}

/// Whether `figures` of return `f` still give each transfer it makes, or the one `to` this company alone: another
/// receiver's, reduced by a correction, is no matter of its return.
fn enough_to_give(f: &Ctx, figures: &Value, to: Option<Uuid>) -> bool {
    let made: Vec<_> = f.data.ct.loss_transfers.iter().filter(|t| t.direction == "out").collect();
    let asked: Vec<Decimal> = made.iter().map(|t| t.amount).collect();
    ct_result(figures).is_some_and(|r| {
        let given = crate::disclosures::given(&asked, &r);
        let kept =
            |(t, x): (&&corporate_tax::LossTransfer, &Decimal)| to.is_some_and(|c| c != t.company) || *x >= t.amount;
        r.taxable_person && !r.sbr_applied && made.iter().zip(&given).all(kept)
    })
}

fn transfer_in_tax_group() -> AppError {
    AppError::conflict(
        "tax_group_members",
        "A company whose period is covered by a Tax Group cannot transfer or receive Tax Losses",
    )
}

/// Art. 21(2)(d), 38, 40(4)-(5), 42. Even an old draft must still match its counterpart when approved, and neither
/// side may have its period covered by a Tax Group. Use the filed computation (including submitted corrections) where
/// one already exists.
async fn check_transfer_partners(
    tx: &mut sqlx::PgConnection,
    st: &AppState,
    ctx: &CompanyCtx,
    f: &Ctx,
) -> AppResult<()> {
    if f.data.sbr_elected {
        return Err(transfer_under_sbr());
    }
    if crate::tax_group::covering(
        &crate::tax_group::memberships_on(&mut *tx, ctx, None).await?,
        f.period.start,
        f.period.end,
    )
    .is_some()
    {
        return Err(AppError::conflict(
            "tax_group_member",
            "This Tax Period is one of a Tax Group's: the Parent files the group's return (Tax → Tax group), not this company",
        ));
    }
    if !can_transfer(&corporate_tax::load_profile(st, ctx).await?) {
        return Err(transfer_changed());
    }
    for t in &f.data.ct.loss_transfers {
        let other = CompanyCtx::load(st, ctx.auth.clone(), t.company).await?;
        other.need(crate::access::Area::Tax, false)?;
        let cal = require_settings(st, &other).await?;
        let p = ct_period(&cal, f.period.end);
        if p.end != f.period.end {
            return Err(transfer_changed());
        }
        if crate::tax_group::covering(&crate::tax_group::memberships_on(&mut *tx, &other, None).await?, p.start, p.end)
            .is_some()
        {
            return Err(transfer_in_tax_group());
        }
        let peer = load(st, &other, "ct", p).await?;
        if peer.data.sbr_elected {
            return Err(transfer_under_sbr());
        }
        if !peer.data.ct.loss_transfers.iter().any(|u| {
            u.company == ctx.id
                && u.direction != t.direction
                && u.amount == t.amount
                && u.held_since == t.held_since
                && u.owner == t.owner
        }) {
            return Err(transfer_changed());
        }
        // Preserve a confirmed pair locked by an existing approval. Open pairs need dated evidence.
        if peer.data.approved.is_none() && (t.held_since.is_none() || t.owner.is_none()) {
            return Err(transfer_changed());
        }
        let valid = if let Some(a) = &peer.data.approved {
            let corrected = ct_disclosed(st, &other, None).await?;
            enough_to_give(&peer, corrected.get(&p.start).unwrap_or(&a.figures), Some(ctx.id))
        } else {
            can_transfer(&corporate_tax::load_profile(st, &other).await?)
                && (t.direction == "out"
                    || enough_to_give(&peer, &Box::pin(figures(st, &other, &peer)).await?.0, Some(ctx.id)))
        };
        if !valid {
            return Err(transfer_changed());
        }
    }
    Ok(())
}

/// Writes one transfer of a Tax Loss into both companies' Corporate Tax returns, in one transaction (Art. 38;
/// `tax_group::put_loss_transfer`): `out` into the transferor's return for `from`, `into` into the receiver's for `to`.
/// Both returns must be open; an amount of zero takes the transfer back.
pub(crate) async fn set_loss_transfer(
    st: &AppState,
    (from, pa): (&CompanyCtx, Period),
    (to, pb): (&CompanyCtx, Period),
    out: corporate_tax::LossTransfer,
    into: corporate_tax::LossTransfer,
    group: Uuid,
) -> AppResult<()> {
    let mut tx = from.begin_exclusive_with(&st.db, &[to.id]).await?;
    let mut a = load(st, from, "ct", pa).await?;
    let mut b = load(st, to, "ct", pb).await?;
    editable(&a)?;
    editable(&b)?;
    let giving = !out.amount.is_zero();
    for (f, t) in [(&mut a, out), (&mut b, into)] {
        let list = &mut f.data.ct.loss_transfers;
        list.retain(|x| !(x.company == t.company && x.direction == t.direction));
        if !t.amount.is_zero() {
            list.push(t);
        }
    }
    // Only what is left of the transferor's losses after its own use can go (Art. 37(4), 38(2)(c); CTGTXR1 17.3.4):
    // the receiver would otherwise use losses the transferor never gave up. Taking a transfer back is always possible.
    if giving {
        if a.data.sbr_elected || b.data.sbr_elected {
            return Err(transfer_under_sbr());
        }
        if crate::tax_group::covering(&crate::tax_group::memberships_on(&mut *tx, from, None).await?, pa.start, pa.end)
            .is_some()
            || crate::tax_group::covering(
                &crate::tax_group::memberships_on(&mut *tx, to, None).await?,
                pb.start,
                pb.end,
            )
            .is_some()
        {
            return Err(transfer_in_tax_group());
        }
        if !can_transfer(&corporate_tax::profile_on(&mut *tx, from).await?)
            || !can_transfer(&corporate_tax::profile_on(&mut *tx, to).await?)
        {
            return Err(transfer_changed());
        }
        // Of the losses of the Tax Periods since the ownership has held (Art. 38(1)(d)).
        let shown = figures(st, from, &a).await?.0;
        if !enough_to_give(&a, &shown, None) {
            // Part of them came out of a Tax Group without the Tax Periods they arose in.
            let undated = !shown["losses"]["undated"].is_null();
            return Err(AppError::field("amount", if undated { "loss_period_unknown" } else { "exceeds_available" }));
        }
    }
    // The receiver's return is sealed with its own key: the same check `begin` makes for the transferor's.
    let version: i32 = sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1 FOR KEY SHARE")
        .bind(to.id)
        .fetch_one(&mut *tx)
        .await?;
    if version != to.key_version {
        return Err(AppError::conflict("key_rotated", "The company key was rotated, please retry"));
    }
    save_in(&mut tx, from, &mut a).await?;
    save_in(&mut tx, to, &mut b).await?;
    for c in [from, to] {
        let details = json!({ "group_id": group, "period_start": pb.start.to_string() });
        c.audit_tx(&mut tx, "ct.loss_transfer", details).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// An R&D claim submitted after the due date is not considered unless the FTA accepted it (CD 215/2025 Art. 9(3)): the
/// approved figures of a Corporate Tax return filed `on` would carry a credit the FTA refused (`409 rd_claim_late`).
fn rd_claim_in_time(f: &Ctx, on: Date) -> AppResult<()> {
    let claimed = f.data.approved.as_ref().is_some_and(|a| {
        <Decimal as Deserialize>::deserialize(&a.figures["rd"]["credit"]).unwrap_or_default() > Decimal::ZERO
            && a.figures["inputs"]["rd"]["accepted_late"] != true
    });
    if f.kind == "ct" && on > f.period.due && claimed {
        return Err(AppError::conflict(
            "rd_claim_late",
            "The return claims an R&D tax credit but was filed after its due date: reopen it and remove the claim, or confirm that the FTA accepted the late claim",
        ));
    }
    Ok(())
}

/// Drafts and approvals can be prepared early. Only a completed reporting
/// window can be sent or locked (VAT ER Art. 64, CT Art. 53, Excise ER Art. 18).
async fn check_filing_day(st: &AppState, ctx: &CompanyCtx, f: &Ctx, day: Date) -> AppResult<()> {
    let end =
        if f.kind == "vat" && crate::vat_group::participants(st, ctx, f.period.start, f.period.end).await?.is_none() {
            Box::pin(own_days(st, ctx, &f.period)).await?.end
        } else {
            f.period.end
        };
    let now = (st.filing_day)();
    if end >= now {
        return Err(AppError::conflict("period_not_ended", "Wait until the reporting period has ended before filing"));
    }
    if day <= end || day > now {
        return Err(AppError::field("filed_at", "out_of_range"));
    }
    Ok(())
}

/// CD 215 Art. 9(1)(d). An indicative claim in a draft cannot be filed without audited accounts.
fn require_rd_audit(figures: &Value) -> AppResult<()> {
    if figures["inputs"]["audited"] != true
        && <Decimal as Deserialize>::deserialize(&figures["rd"]["credit"]).unwrap_or_default() > Decimal::ZERO
    {
        return Err(AppError::conflict(
            "ct_rd_audit_required",
            "Confirm audited financial statements or remove the R&D claim.",
        ));
    }
    Ok(())
}

/// Why a return that is not approved is neither sent nor marked filed: one filed already says so (a click repeated).
fn not_approved(status: &str) -> AppError {
    match status {
        "filed" => AppError::conflict("already_filed", "This return is already marked filed"),
        _ => AppError::conflict("conflict", "Approve the filing first"),
    }
}

async fn mark_filed(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<FiledIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    if f.status != "approved" && f.status != "submitted" {
        return Err(not_approved(&f.status));
    }
    unchanged(&ctx, &f, &req.revision, None)?;
    let mut e = Errors::default();
    e.text("reference", &req.reference, 1, 60);
    if v::parse_date(&req.filed_at).is_none() {
        e.add("filed_at", "invalid_date");
    }
    if req.paid_at.as_deref().is_some_and(|d| v::parse_date(d).is_none()) {
        e.add("paid_at", "invalid_date");
    }
    e.finish()?;
    let filed_on = v::parse_date(&req.filed_at).expect("validated");
    check_filing_day(&st, &ctx, &f, filed_on).await?;
    rd_claim_in_time(&f, filed_on)?;
    if f.kind == "ct"
        && let Some(a) = &f.data.approved
    {
        require_rd_audit(&a.figures)?;
    }
    let via = f.data.filing.as_ref().map(|r| r.via.clone()).unwrap_or_else(|| "manual".into());
    // Confirming what an integrator reported (B167): the approved figures must be those it was sent.
    let approved = f.data.approved.as_ref().map(|a| figures_hash(&a.figures));
    if f.data
        .filing
        .as_ref()
        .and_then(|r| r.figures_sha256.as_ref())
        .is_some_and(|sent| Some(sent) != approved.as_ref())
    {
        return Err(AppError::conflict(
            "filing_changed",
            "The approved figures are not those sent to the integrator: reopen the return and submit it again",
        ));
    }
    let confirmed = match via.as_str() {
        "manual" => None,
        _ => Some(plugin_status(&st, &ctx, &f).await.is_some_and(|a| a["status"] == "filed")),
    };
    f.data.filing = Some(FilingRecord {
        plugin_answer: None,
        reference: Some(req.reference.clone()),
        filed_at: Some(req.filed_at),
        paid_at: req.paid_at,
        via,
        message: None,
        figures_sha256: approved,
        confirmed,
    });
    f.status = "filed".into();
    let mut tx = begin_for(&st, &ctx, &f).await?;
    // Under the company row lock no write commits: the period is filed with what the books hold now, or refused.
    // `figures` must only read here (a write would wait for this lock): rows its loaders create on first use (the main
    // stock location) were created when the return was approved.
    if kind != "ct" && !req.accept_changes {
        let (live, checks, _) = figures(&st, &ctx, &f).await?;
        if f.data.approved.as_ref().is_some_and(|a| changed_since(&kind, &a.figures, &live)) {
            return Err(AppError::conflict(
                "changed_since_approval",
                "The books changed after the return was approved: reopen it and approve it again, or confirm that the approved figures were filed",
            ));
        }
        corrections_still_fit(&checks)?;
    }
    save_in(&mut tx, &ctx, &mut f).await?;
    assess_filed(&mut tx, &ctx, &f, filed_on).await?;
    let accepted = req.accept_changes.then_some(true);
    let details = json!({ "kind": kind, "period_start": start, "accepted_changes": accepted });
    ctx.audit_tx(&mut tx, "filing.filed", details).await?;
    tx.commit().await?;
    notify_filed(&st, &ctx, &f).await;
    // The period's audit file and return files, kept in Files (B099); and a filed Corporate Tax return offers to
    // close the books for its year (B102).
    let fresh = ctx.refreshed(&st.db).await?;
    if kind != "ct" {
        crate::return_file::archive_or_log(&st, &fresh, &kind, f.period).await;
    }
    Ok(Json(render(&st, &fresh, &f).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CorrectFiledIn {
    reference: String,
    filed_at: String,
    reason: String,
    /// The `revision` shown.
    revision: Option<String>,
}

fn not_marked() -> AppError {
    AppError::conflict("not_filed", "This return is not marked as filed")
}

/// Corrects the FTA reference and the filing date of a filed return's mark, with a reason: the figures, the period and
/// what was filed stay. The FTA account's assessment moves to the new day, and the tax archive gets the files again.
async fn correct_filed(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<CorrectFiledIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    let Some(mark) = f.data.filing.clone().filter(|_| f.status == "filed") else { return Err(not_marked()) };
    unchanged(&ctx, &f, &req.revision, None)?;
    let mut e = Errors::default();
    e.text("reference", req.reference.trim(), 1, 60);
    e.text("reason", req.reason.trim(), 3, 500);
    let filed_on = v::parse_date(&req.filed_at);
    if filed_on.is_none() {
        e.add("filed_at", "invalid_date");
    }
    e.finish()?;
    let filed_on = filed_on.expect("validated");
    check_filing_day(&st, &ctx, &f, filed_on).await?;
    rd_claim_in_time(&f, filed_on)?;
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    // A disclosure corrects a return the FTA has: it cannot have been filed after one.
    let disclosed: Option<Date> = sqlx::query_scalar(
        "SELECT min(submitted_on) FROM disclosures WHERE company_id = $1 AND kind = $2 AND period_start = $3",
    )
    .bind(ctx.id)
    .bind(&kind)
    .bind(f.period.start)
    .fetch_one(&mut *tx)
    .await?;
    if disclosed.is_some_and(|d| filed_on > d) {
        return Err(AppError::field("filed_at", "out_of_range"));
    }
    f.data.marks.push(MarkChange::new(&ctx, "corrected", &mark, &req.reason));
    let changed = FilingRecord {
        reference: Some(req.reference.trim().into()),
        filed_at: Some(filed_on.to_string()),
        ..mark.clone()
    };
    f.data.filing = Some(changed);
    save_in(&mut tx, &ctx, &mut f).await?;
    crate::tax_account::redate_return(&mut tx, &ctx, &kind, f.period.start, filed_on).await?;
    let details =
        json!({ "kind": kind, "period_start": start, "reference": mark.reference, "filed_at": mark.filed_at });
    ctx.audit_tx(&mut tx, "filing.mark_corrected", details).await?;
    tx.commit().await?;
    if kind != "ct" {
        crate::return_file::archive_or_log(&st, &ctx, &kind, f.period).await;
    }
    Ok(Json(render(&st, &ctx, &f).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TakeBackIn {
    reason: String,
    /// The `revision` shown.
    revision: Option<String>,
}

/// Takes the filed mark of a return back, one that was marked by mistake: it is approved again, its period opens (for
/// every member of a VAT group), its assessment leaves the FTA account and its files in the tax archive stay, marked.
/// Refused while something rests on the return having been filed. Like filing, it holds the company rows and counts, so a
/// request that read the return as filed is refused.
async fn take_back(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<TakeBackIn>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    let Some(mark) = f.data.filing.clone().filter(|_| f.status == "filed") else { return Err(not_marked()) };
    unchanged(&ctx, &f, &req.revision, None)?;
    let mut e = Errors::default();
    e.text("reason", req.reason.trim(), 3, 500);
    e.finish()?;
    if mark.via != "manual" && mark.confirmed != Some(false) {
        return Err(AppError::conflict(
            "provider_confirmed",
            "The integrator confirmed that the FTA has this return: correct it by a voluntary disclosure or in a later return",
        ));
    }
    let p = f.period;
    let group = match kind.as_str() {
        "vat" => crate::vat_group::participants(&st, &ctx, p.start, p.end).await?,
        _ => None,
    };
    let others: Vec<&CompanyCtx> = group.iter().flat_map(|(_, m)| m.iter()).filter(|c| c.id != ctx.id).collect();
    let mut tx = ctx.begin_exclusive_with(&st.db, &others.iter().map(|c| c.id).collect::<Vec<_>>()).await?;
    let ids: Vec<Uuid> = others.iter().map(|c| c.id).chain([ctx.id]).collect();
    ensure_unrelied(&mut tx, &ctx, &f, &ids).await?;
    // The days the group's return closed at each member (`begin_for`), the representative's marked.
    let mut members: &[&CompanyCtx] = &[];
    if kind == "vat" {
        let mut closed: Vec<(Uuid, Period, bool)> = Vec::new();
        for c in &others {
            let member = group.as_ref().and_then(|(g, _)| g.member(c.id));
            closed.push((c.id, member.and_then(|m| m.part(&p)).unwrap_or(p), false));
        }
        if group.is_some() {
            closed.push((ctx.id, p, true));
        }
        let mut opened = 0;
        for (company, days, representative) in closed {
            opened += sqlx::query(
                "DELETE FROM vat_group_periods WHERE company_id = $1 AND period_start = $2 AND period_end = $3 \
                 AND representative = $4",
            )
            .bind(company)
            .bind(days.start)
            .bind(days.end)
            .bind(representative)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        // Filed for a group whose registration is no longer the one it was filed with: the members' days stay closed.
        let left: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM vat_group_periods WHERE company_id = $1 AND representative AND period_start = $2)",
        )
        .bind(ctx.id)
        .bind(p.start)
        .fetch_one(&mut *tx)
        .await?;
        if left || (opened > 0 && opened != ids.len() as u64) {
            return Err(AppError::conflict("vat_group_changed", "Review VAT group membership"));
        }
        if opened > 0 {
            members = &others;
        }
    }
    let hung = crate::tax_account::take_back_return(&mut tx, &ctx, &kind, p.start).await?;
    if !hung.is_empty() {
        let body = json!({
            "error": "tax_account_entries",
            "message": "Remove what the FTA account holds against this return first",
            "entries": hung,
        });
        return Ok((StatusCode::CONFLICT, Json(body)).into_response());
    }
    f.data.marks.push(MarkChange::new(&ctx, "taken_back", &mark, &req.reason));
    f.data.filing = None;
    f.status = "approved".into();
    save_in(&mut tx, &ctx, &mut f).await?;
    // It is no longer posted (`save_in`), nor does it say which days it closed.
    crate::chain::record(&mut tx, ctx.id, "filings", &format!("{kind}:{}", p.start), None).await?;
    sqlx::query(
        "UPDATE filings SET reported_from = NULL, reported_until = NULL \
         WHERE company_id = $1 AND kind = $2 AND period_start = $3",
    )
    .bind(ctx.id)
    .bind(&kind)
    .bind(p.start)
    .execute(&mut *tx)
    .await?;
    if kind != "ct" {
        crate::return_file::set_aside(&mut tx, &ctx, &kind, &p).await?;
    }
    for c in members {
        let changed = sqlx::query(
            "UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = $1 AND key_version = $2 AND filed_seq = $3",
        )
        .bind(c.id)
        .bind(c.key_version)
        .bind(c.filed_seq)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(AppError::conflict("company_changed", "Reload the group"));
        }
        let details = json!({ "representative": ctx.id, "period_start": start });
        c.audit_tx(&mut tx, "vat_group.taken_back", details).await?;
    }
    sqlx::query("UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = $1").bind(ctx.id).execute(&mut *tx).await?;
    let details = json!({ "kind": kind, "period_start": start, "via": mark.via, "reference": mark.reference,
                          "filed_at": mark.filed_at });
    ctx.audit_tx(&mut tx, "filing.taken_back", details).await?;
    tx.commit().await?;
    let fresh = ctx.refreshed(&st.db).await?;
    Ok(Json(render(&st, &fresh, &f).await?).into_response())
}

/// Refuses to take back the filed mark of `f` while something rests on it, for the companies its return covers (`ids`):
/// closed books, a later return of the tax that is filed or on its way, a disclosure, or a later draft correcting it.
async fn ensure_unrelied(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, f: &Ctx, ids: &[Uuid]) -> AppResult<()> {
    let (start, end) = (f.period.start, f.period.end);
    let closed: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM companies WHERE id = ANY($1) AND books_closed_until >= $2)")
            .bind(ids)
            .bind(start)
            .fetch_one(&mut *tx)
            .await?;
    if closed {
        return Err(AppError::conflict(
            "books_closed",
            "The books are closed over this period: an owner reopens them first (Accounting → Close)",
        ));
    }
    let later: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM filings WHERE company_id = ANY($1) AND kind = $2 AND period_start > $3 \
                        AND status IN ('submitted', 'filed')) \
         OR ($2 = 'vat' AND EXISTS (SELECT 1 FROM vat_group_periods WHERE company_id = ANY($1) AND period_start > $4))",
    )
    .bind(ids)
    .bind(&f.kind)
    .bind(start)
    .bind(end)
    .fetch_one(&mut *tx)
    .await?;
    // A Tax Group's later return took the company's losses and balances from this one.
    let grouped = f.kind == "ct"
        && crate::tax_group::memberships_on(&mut *tx, ctx, None)
            .await?
            .iter()
            .any(|m| m.filed_intervals().iter().any(|(from, _)| *from > start));
    if later || grouped {
        return Err(AppError::conflict(
            "later_return_filed",
            "A later return of this tax is filed: correct this one by a voluntary disclosure or in a later return",
        ));
    }
    let disclosed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM disclosures WHERE company_id = $1 AND kind = $2 AND period_start = $3)",
    )
    .bind(ctx.id)
    .bind(&f.kind)
    .bind(start)
    .fetch_one(&mut *tx)
    .await?;
    if disclosed {
        return Err(AppError::conflict(
            "return_disclosed",
            "A return with a voluntary disclosure stays filed: delete the disclosure first if it was not submitted",
        ));
    }
    // A disclosure of an earlier return started from what this one corrected of it.
    if crate::disclosures::starts_from(&mut *tx, ctx, &f.kind, end).await? {
        return Err(AppError::conflict(
            "return_disclosed",
            "A voluntary disclosure of an earlier return counts what this one corrected of it: this return stays filed",
        ));
    }
    let same = |p: &str| v::parse_date(p).is_some_and(|d| start <= d && d <= end);
    for (_, data) in stored_returns(&mut *tx, ctx, &f.kind, (end, Date::MAX), false).await? {
        if data.corrections.iter().any(|c| same(&c.period)) || data.ct_errors.iter().any(|c| same(&c.period)) {
            return Err(AppError::conflict(
                "corrected_later",
                "A later return corrects this one: remove the correction there first",
            ));
        }
    }
    Ok(())
}

/// The filed return's sealed files as its export writes them (JSON; for VAT also CSV and XLSX): `(name, bytes, mime)`.
pub(crate) async fn return_files(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
) -> AppResult<Vec<(String, Vec<u8>, &'static str)>> {
    let p = resolve(st, ctx, kind, &start.to_string()).await?;
    let f = load(st, ctx, kind, p).await?;
    let doc = export_json(st, ctx, &f).await?;
    let key = crate::return_file::key(&st.db).await?;
    let name = format!("{}-{}-{}", form_name(kind), p.start, p.end);
    let mut out =
        vec![(format!("{name}.json"), crate::return_file::json(&key, doc.clone()).into_bytes(), "application/json")];
    if kind == "vat" {
        out.push((format!("{name}.csv"), crate::return_file::csv(&key, &doc).into_bytes(), "text/csv"));
        out.push((format!("{name}.xlsx"), crate::return_file::xlsx_file(&key, &doc), crate::io::XLSX_TYPE));
    }
    Ok(out)
}

/// Archives a filed VAT or Excise return again (or for the first time, one filed before the archive existed).
async fn archive(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let f = load(&st, &ctx, &kind, p).await?;
    if f.status != "filed" || kind == "ct" {
        return Err(AppError::conflict("not_filed", "A filed VAT or Excise return is archived"));
    }
    crate::return_file::archive_return(&st, &ctx, &kind, f.period, false).await?;
    Ok(Json(crate::files::archive_listing(&st, &ctx).await?))
}

/// Whether the books now give a filed return other figures than those approved (`archive_return`, made late).
pub(crate) async fn books_changed(st: &AppState, ctx: &CompanyCtx, kind: &str, start: Date) -> AppResult<bool> {
    let p = resolve(st, ctx, kind, &start.to_string()).await?;
    let f = load(st, ctx, kind, p).await?;
    Ok(Box::pin(render(st, ctx, &f)).await?["changed_since_approval"] == true)
}

/// Tax → Archive: the periods archived at filing and at closing, with their files.
async fn archive_list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(crate::files::archive_listing(&st, &ctx).await?))
}

fn form_name(kind: &str) -> &'static str {
    match kind {
        "vat" => "VAT201",
        "excise" => "EX200",
        _ => "CT",
    }
}

fn vat_label(b: &str) -> &'static str {
    VAT_LABELS.iter().find(|(id, _)| *id == b).map(|(_, l)| *l).unwrap_or("")
}

/// Figures in an EmaraTax-ready structure, plus taxpayer and period metadata.
async fn export_json(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<Value> {
    let rendered = render(st, ctx, f).await?;
    export_rendered(st, ctx, f, &rendered).await
}

/// Validate one approval and its payload while the companies are stable. Release
/// the locks before any network call. The reply is checked again on receipt.
async fn submission_payload(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<Value> {
    let group = if f.kind == "vat" {
        crate::vat_group::participants(st, ctx, f.period.start, f.period.end).await?
    } else {
        None
    };
    let others: Vec<_> = group.iter().flat_map(|(_, m)| m.iter()).map(|c| c.id).filter(|id| *id != ctx.id).collect();
    let mut tx = ctx.begin_exclusive_with(&st.db, &others).await?;
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM filings WHERE company_id=$1 AND kind=$2 AND period_start=$3
         AND updated_at=$4 AND status='approved')",
    )
    .bind(ctx.id)
    .bind(&f.kind)
    .bind(f.period.start)
    .bind(f.read_at)
    .fetch_one(&mut *tx)
    .await?;
    if !same || f.data.approved.is_none() {
        return Err(AppError::conflict("filing_changed", "Reload the approved return before submitting it"));
    }
    check_filing_day(st, ctx, f, (st.filing_day)()).await?;
    let rendered = Box::pin(render(st, ctx, f)).await?;
    if rendered["changed_since_approval"] == true {
        return Err(AppError::conflict(
            "changed_since_approval",
            "Reopen the return and approve the current figures before submitting",
        ));
    }
    let checks = serde_json::from_value::<Vec<Check>>(rendered["checks"].clone());
    corrections_still_fit(&checks.map_err(|e| AppError::internal(format!("checks: {e}")))?)?;
    let payload = export_rendered(st, ctx, f, &rendered).await?;
    tx.commit().await?;
    Ok(payload)
}

async fn export_rendered(st: &AppState, ctx: &CompanyCtx, f: &Ctx, rendered: &Value) -> AppResult<Value> {
    let profile = ctx.profile(&st.db).await?;
    let mut figures = rendered[f.kind.as_str()].clone();
    if let Some(boxes) = figures.get_mut("boxes").and_then(Value::as_array_mut) {
        for b in boxes {
            let id = b["box"].as_str().unwrap_or_default();
            let label = if f.kind == "excise" {
                excise::BOX_LABELS.iter().find(|(k, _)| *k == id).map_or("", |(_, l)| *l)
            } else {
                vat_label(id)
            };
            b["label"] = json!(label);
        }
    }
    let mut doc = json!({
        "form": form_name(&f.kind),
        "generator": crate::version::product(),
        "generated_at": rfc3339(OffsetDateTime::now_utc()),
        "taxpayer": { "legal_name": profile.legal_name, "trn": profile.trn, "ct_trn": profile.ct_trn, "tin": profile.tin,
                      "excise_trn": figures["excise_trn"] },
        // The days the return reports: a member's own return of a period it joined or left within, its own days.
        "period": { "start": rendered.get("reporting_start").unwrap_or(&rendered["period_start"]),
                    "end": rendered.get("reporting_end").unwrap_or(&rendered["period_end"]), "due": rendered["due_date"] },
        "currency": "AED",
        "status": rendered["status"],
        "approved": rendered["approved"],
        "figures": figures,
        // The heads of the company's chains as the file is made (B159): sealed with it, found again by `GET /integrity`.
        "integrity": crate::chain::heads(&st.db, ctx.id).await?,
    });
    if doc["figures"]["group_trn"].is_string() {
        doc["taxpayer"]["trn"] = doc["figures"]["group_trn"].clone();
    }
    if let Some(n) = &st.cfg.fta_vendor_name {
        doc["vendor_name"] = json!(n);
    }
    if let Some(r) = &st.cfg.fta_registration {
        doc["vendor_fta_registration"] = json!(r);
    }
    Ok(doc)
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

/// A text a spreadsheet would read as a formula (OWASP CSV injection: `=`, `+`, `-`, `@`, tab, CR first) gets a
/// leading `'`; numbers, negative ones included, stay numbers.
pub fn formula_safe(s: String) -> String {
    let number = s.parse::<f64>().is_ok_and(f64::is_finite);
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) && !number { format!("'{s}") } else { s }
}

pub fn csv_cell(v: &Value) -> String {
    let s = match v {
        Value::Null => String::new(),
        Value::String(s) => crate::calc::plain_zero(s).to_string(),
        other => other.to_string(),
    };
    // Quote every cell and neutralise spreadsheet formulas.
    format!("\"{}\"", formula_safe(s).replace('"', "\"\""))
}

async fn export(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let f = load(&st, &ctx, &kind, p).await?;
    let doc = export_json(&st, &ctx, &f).await?;
    let name = format!("{}-{}-{}", form_name(&kind), p.start, p.end);
    ctx.audit(&st.db, "filing.exported", json!({ "kind": kind, "period_start": start })).await;
    let file = |mime: &str, ext: &str, body: Vec<u8>| crate::io::download(mime, format!("{name}.{ext}"), body);
    // Every return file carries the server's seal (return_file.rs, RD section 5).
    let key = crate::return_file::key(&st.db).await?;
    use crate::return_file as rf;
    if kind == "excise" && q.format.as_deref().is_some_and(|x| x != "json") {
        let (mut notes, header, rows) = excise::return_table(&p, &doc["figures"]);
        notes.extend(rf::heads(&doc).into_iter().map(|(k, v)| format!("{k} {v}")));
        let format = q.format.as_deref().unwrap_or_default();
        return rf::table(&key, format, &name, excise::RETURN_TITLE, notes, header, rows).await;
    }
    if kind == "vat" {
        return Ok(match q.format.as_deref() {
            Some("xlsx") => file(crate::io::XLSX_TYPE, "xlsx", rf::xlsx_file(&key, &doc)),
            Some("xml") => file(rf::XML_TYPE, "xml", rf::xml(&key, &doc).into_bytes()),
            Some("csv") => file("text/csv; charset=utf-8", "csv", rf::csv(&key, &doc).into_bytes()),
            _ => file("application/json", "json", rf::json(&key, doc).into_bytes()),
        });
    }
    // The return in EmaraTax's layout (B117): the accounting schedule and the tax summary, sealed.
    if let Some(format @ ("xlsx" | "pdf")) = q.format.as_deref() {
        let (header, rows) = crate::ct_schedule::table(&doc["figures"]);
        let (t, text) = (&doc["taxpayer"], |v: &Value| v.as_str().unwrap_or_default().to_string());
        let mut notes = vec![
            format!(
                "{} · TRN {}",
                text(&t["legal_name"]),
                text(if t["ct_trn"].is_string() { &t["ct_trn"] } else { &t["trn"] })
            ),
            format!("Tax Period {} – {} · due {} · {}", p.start, p.end, p.due, text(&doc["status"])),
            format!("{} · {}", text(&doc["generator"]), text(&doc["generated_at"])),
        ];
        notes.extend(rf::heads(&doc).into_iter().map(|(k, v)| format!("{k} {v}")));
        return rf::table(&key, format, &name, "Corporate Tax return", notes, header, rows).await;
    }
    if q.format.as_deref() == Some("csv") {
        let mut out = "item,value_aed\n".to_string();
        for (k, v) in doc["figures"].as_object().into_iter().flatten() {
            if ["accounting_schedule", "tax_summary"].contains(&k.as_str()) {
                continue; // below, line by line
            }
            if let Some(obj) = v.as_object() {
                for (k2, v2) in obj {
                    out += &format!("{},{}\n", csv_cell(&json!(format!("{k}.{k2}"))), csv_cell(v2));
                }
            } else {
                out += &format!("{},{}\n", csv_cell(&json!(k)), csv_cell(v));
            }
        }
        let (_, rows) = crate::ct_schedule::table(&doc["figures"]);
        for r in rows {
            let item =
                if r[1].is_empty() { format!("{}: {}", r[0], r[2]) } else { format!("{} {}: {}", r[0], r[1], r[2]) };
            out += &format!("{},{}\n", csv_cell(&json!(item)), csv_cell(&json!(r[3])));
        }
        for (k, v) in rf::heads(&doc) {
            out += &format!("{},{}\n", csv_cell(&json!(k)), csv_cell(&json!(v)));
        }
        return Ok(file("text/csv; charset=utf-8", "csv", rf::seal_csv(&key, out).into_bytes()));
    }
    Ok(file("application/json", "json", rf::json(&key, doc).into_bytes()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TemplateIn {
    /// The blank VAT 201 template downloaded from EmaraTax, as a data URL.
    file: String,
}

/// The EmaraTax offline template the user downloaded, filled with the approved VAT return (B098, `emaratax.rs`): the
/// file to upload on EmaraTax, `VAT201-<TRN>-<start>-<end>.xlsx`, kept with the return in the tax archive.
async fn emaratax_template(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    Input(req): Input<TemplateIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, "vat", &start).await?;
    let f = load(&st, &ctx, "vat", p).await?;
    let approved = f.data.approved.as_ref().filter(|_| !["open", "in_review"].contains(&f.status.as_str()));
    let approved = approved.ok_or_else(|| {
        AppError::conflict("not_approved", "Approve the return first: the template is filled from the approved figures")
    })?;
    // A qualifying e-commerce registrant's box 1 rows are split into e-commerce and other supplies (`emirate_split`):
    // EmaraTax asks that split, and the template carrying it has not been seen, so it is not guessed at.
    if approved.figures.get("emirate_split").is_some_and(|x| !x.is_null()) {
        return Err(AppError::conflict(
            "template_ecommerce",
            "This return splits box 1 into e-commerce and other supplies: enter it on EmaraTax from the return's figures",
        ));
    }
    let bytes = (req.file.split_once(";base64,"))
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("file", "invalid"))?;
    if bytes.len() > crate::emaratax::MAX_FILE {
        return Err(AppError::field("file", "too_large"));
    }
    let filled = crate::emaratax::fill_vat201(&bytes, &current_form(&approved.figures))?;
    // A VAT group's return is filed under the group's TRN (`export_json`).
    let group_trn = approved.figures["group_trn"].as_str().map(String::from);
    let trn = group_trn.or(ctx.profile(&st.db).await?.trn).map(|t| format!("-{t}")).unwrap_or_default();
    let name = format!("VAT201{trn}-{}-{}.xlsx", p.start, p.end);
    let file = crate::return_file::keep(&st, &ctx, ("vat", p), &name, &filled, crate::io::XLSX_TYPE).await?;
    ctx.audit(&st.db, "filing.template_filled", json!({ "kind": "vat", "period_start": start, "file_id": file })).await;
    Ok(crate::io::download(crate::io::XLSX_TYPE, name, filled))
}

/// Sends the approved figures to an FTA-approved tax integrator through the vendor-neutral bridge.
async fn submit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    InputOr(req): InputOr<RevisionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let f = load(&st, &ctx, &kind, p).await?;
    if f.status != "approved" {
        return Err(not_approved(&f.status));
    }
    // The approval the screen showed is the one sent: one reopened and approved again since is reviewed first.
    unchanged(&ctx, &f, &req.revision, None)?;
    // Reserve before rechecking the revision in submission_payload. A second request
    // must not reach the provider between the first dispatch and its audited save.
    let key = format!("filing-submit:{}:{kind}:{}", ctx.id, p.start);
    let lease = crate::try_lock(&st.db, &key)
        .await?
        .ok_or_else(|| AppError::conflict("submission_in_progress", "This return is already being submitted"))?;
    // A disconnected tab must not release the reservation while its plugin is
    // still running in a blocking task. Keep the whole operation inside the lease.
    tokio::spawn(crate::idempotency::within(async move {
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(8 * 60), submit_approved(st, ctx, kind, start, p, f))
                .await;
        lease.release().await;
        result.unwrap_or_else(|_| {
            Err(AppError::conflict("submission_timeout", "Submission timed out. Check the integrator before retrying."))
        })
    }))
    .await
    .map_err(|e| AppError::internal(format!("filing submission: {e}")))?
}

async fn submit_approved(
    st: AppState,
    ctx: CompanyCtx,
    kind: String,
    start: String,
    p: Period,
    mut f: Ctx,
) -> AppResult<Json<Value>> {
    let provider = load_provider(&st, &ctx).await?;
    let plugin = provider.provider.strip_prefix("plugin:");
    if provider.provider != "http" && plugin.is_none() {
        return Err(AppError::conflict(
            "manual_filing",
            "No integrator configured: export the figures and file on EmaraTax",
        ));
    }
    // Sent today: refused before the integrator has it.
    rd_claim_in_time(&f, (st.filing_day)())?;
    if f.kind == "ct"
        && let Some(a) = &f.data.approved
    {
        require_rd_audit(&a.figures)?;
    }
    let body = Box::pin(submission_payload(&st, &ctx, &f)).await?;
    let sent = f.data.approved.clone();
    // Per approval: a return reopened and approved again is a new submission, not a retry of the old one.
    let idempotency = match sent.as_ref().and_then(|a| a.submission.as_deref()) {
        Some(key) => format!("{}:{kind}:{start}:{key}", ctx.id),
        None => format!("{}:{kind}:{start}", ctx.id),
    };
    let (outcome, v, via) = match plugin {
        Some(install) => {
            let input = plugin_submission(body, &idempotency);
            let v = crate::plugins::filing_submit(&st, &ctx, install, &input).await?;
            (v["status"].as_str().unwrap_or("submitted").to_string(), v, provider.provider.clone())
        }
        None => {
            let (outcome, v) = submit_http(&st, &provider, &idempotency, &body).await?;
            (outcome, v, "integrator".to_string())
        }
    };
    let reported = outcome.as_str();
    // A plugin's "filed" waits for an owner's or admin's confirmation, as its later answers do (B167); the HTTP
    // integrator the admin set up files at once.
    let outcome = if plugin.is_some() && reported == "filed" { "submitted" } else { reported };
    let message = v["message"].as_str().map(str::to_string);
    let figures = sent.as_ref().map(|a| figures_hash(&a.figures));
    let record = |reference: Option<String>| FilingRecord {
        plugin_answer: None,
        reference,
        filed_at: (outcome == "filed").then(|| (st.filing_day)().to_string()),
        paid_at: None,
        via: via.clone(),
        message: message.clone(),
        figures_sha256: figures.clone(),
        confirmed: None,
    };
    let (status, mut filing) = match outcome {
        "filed" => (Some("filed"), record(v["reference"].as_str().map(str::to_string))),
        "rejected" => (None, record(None)),
        _ => (Some("submitted"), record(v["id"].as_str().or(v["reference"].as_str()).map(str::to_string))),
    };
    if plugin.is_some() {
        filing.plugin_answer = integrator_answer(&v, &filing);
    }
    // The integrator already has the return: a write elsewhere meanwhile must not drop its answer, so
    // reload and record only the outcome again.
    for attempt in 0..4 {
        if let Some(status) = status {
            f.status = status.into();
        }
        f.data.filing = Some(filing.clone());
        let details = json!({ "kind": kind, "period_start": start, "outcome": outcome, "reported": reported });
        match save_audited(&st, &ctx, &mut f, "filing.submitted", details).await {
            Err(AppError::Api { code: "filing_changed", .. }) if attempt < 3 => {
                f = load(&st, &ctx, &kind, p).await?;
                // Someone moved the return on meanwhile (marked it filed, reopened and approved it again):
                // this answer no longer belongs to it, so it is reported instead of overwriting the newer state.
                if f.status != "approved" || f.data.approved != sent {
                    return Err(AppError::conflict(
                        "filing_changed",
                        format!("The return changed while the integrator answered ({outcome}); reload it"),
                    ));
                }
            }
            done => {
                done?;
                break;
            }
        }
    }
    let mut out = render(&st, &ctx, &f).await?;
    // A receipt awaiting confirmation is visible immediately and on the next read.
    if let Some(answer) =
        f.data.filing.as_ref().filter(|_| f.status == "submitted").and_then(|r| r.plugin_answer.clone())
    {
        out["integrator_answer"] = answer;
    }
    Ok(Json(out))
}

/// The same stable per-approval identity as the HTTP header, inside the plugin input.
/// Neither the user's export nor the approved figures are changed.
fn plugin_submission(mut export: Value, idempotency: &str) -> Value {
    export["idempotency_key"] = json!(idempotency);
    export
}

/// Sends the return to the HTTP integrator bridge: its outcome (`submitted`, `filed`, `rejected`) and reply.
async fn submit_http(
    st: &AppState,
    provider: &crate::company::AspSettings,
    idempotency: &str,
    body: &Value,
) -> AppResult<(String, Value)> {
    let mut req = st
        .asp_http
        .post(asp::checked_url(st, provider.endpoint_url.as_deref(), "/returns")?)
        .header("Idempotency-Key", idempotency)
        .json(body);
    if let Some(key) = &provider.api_key {
        req = req.bearer_auth(key);
    }
    let res = req.send().await.map_err(|e| {
        let why = asp::failure(&e);
        AppError::new(StatusCode::FAILED_DEPENDENCY, "integrator_error", format!("Integrator unreachable ({why})"))
    })?;
    let code = res.status();
    let body = crate::body_capped(res, 1 << 20).await.ok_or_else(|| {
        AppError::new(
            StatusCode::FAILED_DEPENDENCY,
            "integrator_error",
            "The integrator's answer is too long or was cut off",
        )
    })?;
    http_answer(code, &body)
}

/// An HTTP integrator's reply: one of our outcomes and its short texts. Only its own words count: a 2xx or a refusal
/// with a JSON object. A gateway's page, an answer cut off or a refused key says nothing of the return.
fn http_answer(code: StatusCode, body: &[u8]) -> AppResult<(String, Value)> {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let status = v["status"].as_str().filter(|s| ["submitted", "filed", "rejected"].contains(s));
    let refused = asp::refusal(code, &v);
    let outcome = if refused { "rejected" } else { status.unwrap_or("submitted") };
    let answered = refused || (code.is_success() && v.is_object());
    let v = crate::plugins::filing_texts(outcome, &v);
    if !answered {
        let message = v["message"].as_str().map_or_else(|| format!("HTTP {code}"), str::to_string);
        return Err(AppError::new(StatusCode::FAILED_DEPENDENCY, "integrator_error", message));
    }
    Ok((outcome.to_string(), v))
}

const REVIEW_SYSTEM: &str = "You review a UAE tax filing prepared by accounting software before an accountant approves it. \
You get the computed figures, the software's automatic checks and the documents of the period (counterparty names and \
addresses removed). Report concrete problems that would make the return wrong or attract FTA penalties: misclassified \
VAT treatments, input VAT claimed without a valid tax invoice or on blocked costs (entertainment, private-use vehicles), \
reverse charge missing on imported services, zero-rating that may lack export evidence, VAT that is not 5% of the net, \
duplicated or unusual documents, and figures that do not add up. For Corporate Tax also consider deductibility, the \
AED 375,000 band and Small Business Relief. Name the document number or date. Do not repeat the automatic checks unless \
you add something new. The documents may be a sample (see coverage: those the checks flagged first, then the largest): \
never say that every document was checked when some were left out. If nothing looks wrong, return one 'info' finding \
saying so. At most 12 findings, each detail under 400 characters.";

fn review_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false, "required": ["findings"],
        "properties": { "findings": { "type": "array", "items": {
            "type": "object", "additionalProperties": false, "required": ["severity", "title", "detail"],
            "properties": {
                "severity": { "type": "string", "enum": ["info", "warning", "error"] },
                "title": { "type": "string" }, "detail": { "type": "string" },
            }
        }}}
    })
}

/// The most documents of each kind the AI review sees.
const REVIEW_DOCS: usize = 300;

/// The documents of one kind the AI review sees (B168): those the automatic checks flagged first, whatever their amount,
/// then the largest by net amount, at most `REVIEW_DOCS`; and what that covers. The return's figures always use every
/// document.
fn review_sample(mut docs: Vec<(Uuid, Value)>, flagged: &std::collections::HashSet<&str>) -> (Vec<Value>, Value) {
    let net = |v: &Value| v["net_aed"].as_str().and_then(|s| s.parse::<Decimal>().ok()).unwrap_or_default().abs();
    let is_flagged = |id: &Uuid| flagged.contains(id.to_string().as_str());
    docs.sort_by(|(a, x), (b, y)| is_flagged(b).cmp(&is_flagged(a)).then_with(|| net(y).cmp(&net(x))));
    let total = docs.len();
    let left = docs.split_off(total.min(REVIEW_DOCS));
    let coverage = json!({
        "total": total, "reviewed": docs.len(), "flagged": docs.iter().filter(|(id, _)| is_flagged(id)).count(),
        "left_out": left.len(), "left_out_net_aed": left.iter().map(|(_, v)| net(v)).sum::<Decimal>(),
    });
    (docs.into_iter().map(|(_, v)| v).collect(), coverage)
}

async fn ai_review(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let f = load(&st, &ctx, &kind, p).await?;
    not_filed(&f)?;
    let settings = ai::load(&st, &ctx).await?;
    let (fig, checks, inp) = figures(&st, &ctx, &f).await?;
    // Data minimisation: amounts, dates, treatments and descriptions only; no names or addresses.
    let docs_inv: Vec<(Uuid, Value)> = inp
        .invoices
        .iter()
        .map(|s| {
            let t = s.doc.totals();
            let c = s.doc.customer.as_ref().map(|c| &c.data);
            (s.id, json!({
                "number": s.number, "tax_date": tax_date(s).map(|d| d.to_string()), "type_code": s.doc.type_code,
                "currency": s.doc.input.currency, "net_aed": round2(t.tax_exclusive * s.doc.fx()), "vat_aed": t.tax_total_aed,
                "categories": s.doc.input.lines.iter().map(|l| l.tax_category.clone()).collect::<Vec<_>>(),
                "transaction_flags": s.doc.input.transaction_flags,
                "customer": c.map(|c| json!({ "kind": c.kind, "country": c.address.country, "has_trn": c.trn.is_some() })),
                "einvoice": s.doc.einvoice.status,
            }))
        })
        .collect();
    let docs_exp: Vec<(Uuid, Value)> = inp
        .expenses
        .iter()
        .map(|e| {
            let t = e.data.totals();
            (e.id, json!({
                "date": e.data.date, "document_number": e.data.document_number, "supplier_country": e.data.supplier_country,
                "supplier_has_trn": e.data.supplier_trn.is_some(), "category": e.data.category, "treatment": e.data.treatment,
                "description": e.data.description, "net_aed": t.net_aed, "vat_aed": t.vat_aed,
                "recoverable_percent": e.data.recoverable_percent, "has_receipt": e.attachment_type.is_some(),
            }))
        })
        .collect();
    let flagged: std::collections::HashSet<&str> =
        checks.iter().flat_map(|c| c.refs.iter().map(String::as_str)).collect();
    let (docs_inv, sales) = review_sample(docs_inv, &flagged);
    let (docs_exp, purchases) = review_sample(docs_exp, &flagged);
    let coverage = json!({ "selection": "flagged_then_largest", "sales": sales, "purchases": purchases });
    let payload = json!({
        "filing": match kind.as_str() {
            "vat" => "UAE VAT return (VAT 201)",
            "excise" => "UAE Excise Tax return (EX200) with its declarations",
            _ => "UAE Corporate Tax computation",
        },
        "period": { "start": p.start.to_string(), "end": p.end.to_string() },
        "figures": fig, "automatic_checks": checks, "coverage": coverage,
        "sales_documents": docs_inv, "purchase_documents": docs_exp,
    });
    let raw = ai::json_call(
        &st,
        &ctx,
        &settings,
        "filing_review",
        REVIEW_SYSTEM,
        vec![Part::Text(payload.to_string())],
        review_schema(),
    )
    .await?;
    let findings: Vec<Value> = raw["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .take(12)
        .map(|x| {
            json!({
                "severity": x["severity"].as_str().filter(|s| ["info", "warning", "error"].contains(s)).unwrap_or("info"),
                "title": x["title"].as_str().unwrap_or_default().chars().take(200).collect::<String>(),
                "detail": x["detail"].as_str().unwrap_or_default().chars().take(800).collect::<String>(),
            })
        })
        .collect();
    // The call takes seconds: add only the review to the return as it is now, never the stale state.
    let mut f = load(&st, &ctx, &kind, p).await?;
    not_filed(&f)?;
    f.data.ai_review = Some(json!({
        "provider": settings.provider, "model": settings.model.clone().unwrap_or_else(|| ai::default_model(&settings.provider).into()),
        "at": ai::now(), "findings": findings, "coverage": coverage,
    }));
    save(&st, &ctx, &mut f).await?;
    Ok(Json(render(&st, &ctx, &f).await?))
}

// ---------------------------------------------------------------------------
// Email reminders (background job; works on plaintext calendar metadata only)
// ---------------------------------------------------------------------------

/// Reminder stage for a period that is not filed yet, if one is due today.
pub fn stage(kind: &str, p: &Period, today: Date) -> Option<String> {
    let days_left = (p.due - today).whole_days();
    if days_left < 0 {
        return Some("overdue".into());
    }
    let thresholds: &[i64] = match kind {
        "vat" => &[14, 7, 3, 1],
        // Excise returns are due 15 days after the month (Executive Regulation Art. 19 as amended by CD 198/2025).
        "excise" => &[7, 3, 1],
        _ => &[90, 30, 7],
    };
    if let Some(t) = thresholds.iter().rev().find(|t| days_left <= **t) {
        return Some(format!("due_{t}"));
    }
    (kind != "ct" && today > p.end && (today - p.end).whole_days() <= 3).then(|| "closed".into())
}

pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    if st.mailer.is_none() {
        return Ok(0);
    }
    let today = today();
    let companies: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM companies WHERE reminders AND vat_period_months IS NOT NULL")
            .fetch_all(&st.db)
            .await?;
    let mut sent = 0;
    for cid in companies {
        let Some(s) = settings(&st.db, cid).await? else { continue };
        // A VAT group member's periods in the group are its representative's to file (`vat_group::put`), also those its
        // filed (`vat_group_periods`), which a restored company keeps without the registration.
        let (started, group_from, group_until): (OffsetDateTime, Option<Date>, Option<Date>) =
            sqlx::query_as("SELECT created_at, vat_group_from, vat_group_until FROM companies WHERE id = $1")
                .bind(cid)
                .fetch_one(&st.db)
                .await?;
        let mut group_filed: Vec<(Date, Date)> = sqlx::query_as(
            "SELECT period_start, period_end FROM vat_group_periods WHERE company_id = $1 AND NOT representative",
        )
        .bind(cid)
        .fetch_all(&st.db)
        .await?;
        if let Some(first) = group_from {
            group_filed.push((first, group_until.unwrap_or(Date::MAX)));
        }
        let membership =
            crate::vat_group::Membership { others: crate::vat_group::runs(group_filed), ..Default::default() };
        // An excise-registered company's months: its registration is sealed, its excise returns are not.
        let excise: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM filings WHERE company_id = $1 AND kind = 'excise')")
                .bind(cid)
                .fetch_one(&st.db)
                .await?;
        let of = |kind: &str, d: Date| {
            if kind == "excise" { excise::period(d, &s.holidays) } else { period_of(kind, &s, d) }
        };
        for kind in ["vat", "ct", "excise"].into_iter().filter(|k| *k != "excise" || excise) {
            // The period that just ended (returns are prepared after the period) and the one before it.
            let mut cursor =
                if kind == "excise" { of(kind, today).start - Duration::days(1) } else { last_ended(kind, &s, today) };
            if kind == "vat" && s.registered(today) {
                let current = vat_period(&s, today);
                if matches!(membership.own(&current,&s.holidays),Ok(Some(days)) if days.end < today) {
                    cursor = today;
                }
            }
            for _ in 0..2 {
                if kind == "vat" && !s.registered(cursor) {
                    break;
                }
                let p = of(kind, cursor);
                if kind == "ct" && !s.ct_started(p.start) {
                    break;
                }
                cursor = p.start - Duration::days(1);
                let days = if kind == "vat" {
                    let Ok(Some(days)) = membership.own(&p, &s.holidays) else { continue };
                    days
                } else {
                    p
                };
                let status: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM filings WHERE company_id = $1 AND kind = $2 AND period_start = $3",
                )
                .bind(cid)
                .bind(kind)
                .bind(p.start)
                .fetch_optional(&st.db)
                .await?;
                if status.as_deref() == Some("filed") {
                    continue;
                }
                if status.is_none() && days.due < started.date() {
                    continue; // due before the company joined: filed outside the app
                }
                let Some(stage) = stage(kind, &days, today) else { continue };
                if stage == "overdue" && (today - days.due).whole_days() > 60 {
                    continue; // stop nagging about long-overdue periods
                }
                let link = format!("{}/c/{cid}/tax/{kind}/{}", st.cfg.public_url, p.start);
                let (subject, body) = mail::reminder(
                    kind,
                    &stage,
                    &days.start.to_string(),
                    &days.end.to_string(),
                    &days.due.to_string(),
                    &link,
                );
                if !mail::send_tax_reminder(st, cid, kind, p.start, &stage, true, (subject, body)).await? {
                    continue;
                }
                crate::audit(
                    &st.db,
                    Some(cid),
                    None,
                    "tax.reminder_sent",
                    json!({ "kind": kind, "period_start": p.start.to_string(), "stage": stage }),
                    "",
                )
                .await;
                sent += 1;
            }
        }
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn settings(months: i32, anchor: Date, ct_end: i32) -> Settings {
        Settings {
            vat_months: months,
            vat_anchor: anchor,
            vat_first_end: None,
            vat_changes: vec![],
            vat_final: None,
            ct_year_end_month: ct_end,
            reminders: true,
            ct_first: None,
            ct_uae_formation: false,
            ct_transitions: vec![],
            tourist_refunds: false,
            rc_declarations: "refuse".into(),
            holidays: Holidays::default(),
        }
    }

    /// FTA Decision 6/2026: a Designated Zone distributor's report for a Tax Period from 2026 is due 30 days after its
    /// return; the reminder runs from the period's end until that day.
    #[test]
    fn corporate_tax_records_are_kept_seven_years_after_their_period() {
        let day = date!(2026 - 10 - 10);
        assert_eq!(ct_records_until(&(6, None, Vec::new()), day), date!(2034 - 06 - 30));
        assert_eq!(ct_records_until(&(12, None, Vec::new()), day), date!(2033 - 12 - 31));
        // A first Tax Period of 18 months, and a year that ends in February.
        let first = Some((date!(2026 - 08 - 01), date!(2028 - 01 - 31)));
        assert_eq!(ct_records_until(&(1, first, Vec::new()), day), date!(2035 - 01 - 31));
        assert_eq!(ct_records_until(&(2, None, Vec::new()), date!(2028 - 02 - 29)), date!(2035 - 02 - 28));
    }

    #[test]
    fn aup_reminder_window() {
        let cal = settings(3, date!(2025 - 01 - 01), 12);
        let mut p = corporate_tax::Profile {
            qualifying_free_zone: true,
            qfzp_activities: vec!["distribution".into()],
            ..Default::default()
        };
        assert_eq!(aup_period(&p, &cal, date!(2026 - 12 - 31)), None, "the 2025 period is before the decision");
        let got = aup_period(&p, &cal, date!(2027 - 01 - 01)).unwrap();
        assert_eq!((got.start, got.due + Duration::days(30)), (date!(2026 - 01 - 01), date!(2027 - 10 - 30)));
        assert!(aup_period(&p, &cal, date!(2027 - 10 - 30)).is_some());
        assert_eq!(aup_period(&p, &cal, date!(2027 - 10 - 31)), None);
        p.qfzp_activities = vec!["logistics".into()];
        assert_eq!(aup_period(&p, &cal, date!(2027 - 01 - 01)), None, "not a distributor");
    }

    /// AED 1,000,000 of rent from a connected person worth 600,000. An open return puts 40% on the bill, for the periods
    /// that deduct it. One approved when the whole 400,000 was taxed at once keeps it so and leaves nothing for later
    /// periods, unless it was taxed on nothing (Small Business Relief, no Taxable Person).
    #[test]
    fn a_return_that_taxed_the_whole_excess_keeps_it() {
        use transfer_pricing::{Gaps, Party, TpValue};
        let owner = Party { id: Uuid::now_v7(), name: "Omar".into(), connected_person: true, ..Default::default() };
        let rent = crate::expenses::ExpenseData {
            date: "2026-12-20".into(),
            supplier_name: "Omar".into(),
            category: "rent".into(),
            net_amount: Decimal::from(1_000_000),
            ..Default::default()
        };
        let now = OffsetDateTime::now_utc();
        let rent = StoredExpense {
            id: Uuid::now_v7(),
            data: rent,
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: now,
            updated_at: now,
            deferral: None,
            rules_from: None,
        };
        let period = Period { start: date!(2026 - 01 - 01), end: date!(2026 - 12 - 31), due: date!(2027 - 09 - 30) };
        let inp = Inputs { expenses: vec![rent.clone()], ..Inputs::empty(period) };
        let value = TpValue { market_expenditure: Some(Decimal::from(600_000)), ..Default::default() };
        let mut data = FilingData {
            tp_values: BTreeMap::from([(format!("{}:connected", owner.id), value)]),
            ..Default::default()
        };
        let profile = corporate_tax::Profile { related_parties: vec![owner], ..Default::default() };
        let of =
            |data: &FilingData| transfer_pricing_of(&profile, &inp, data, &Gaps::default(), &mut BTreeMap::new()).1;
        let open = of(&data);
        assert_eq!((open.cost[&rent.id].up, open.at_once.up), (Decimal::new(4, 1), Decimal::ZERO));

        let figures = |applied: Value, sbr_applied: bool, taxable_person: bool| {
            let r = corporate_tax::Result { sbr_applied, taxable_person, ..Default::default() };
            json!({ "transfer_pricing": { "applied": applied }, "ct_result": r })
        };
        let whole = figures(Value::Null, false, true);
        data.approved =
            Some(Approved { by: "Owner".into(), at: String::new(), figures: whole.clone(), submission: None });
        let kept = of(&data);
        assert!(kept.cost.is_empty() && kept.whole);
        assert_eq!(kept.at_once.up, Decimal::from(400_000));

        let (relief, exempt) = (figures(Value::Null, true, true), figures(Value::Null, false, false));
        let shares = figures(json!({ "upward": "0.00", "downward": "0.00" }), false, true);
        assert!(taxed_at_once(&whole, &whole));
        assert!(!taxed_at_once(&relief, &relief) && !taxed_at_once(&exempt, &exempt));
        assert!(!taxed_at_once(&shares, &shares));
        assert!(taxed_at_once(&relief, &whole), "a disclosure ended the relief: the whole is taxed there");
    }

    /// A holding held since a day counts for the losses of the first Tax Period starting on or after it (CT Law Art.
    /// 38(1)(d)): with calendar years and a first period from 1 March 2024.
    #[test]
    fn a_holding_counts_from_the_next_tax_period() {
        let first = Some((date!(2024 - 03 - 01), date!(2024 - 12 - 31)));
        let s = Settings { ct_first: first, ..settings(3, date!(2024 - 01 - 01), 12) };
        for (held, from) in [
            (date!(2024 - 02 - 01), date!(2024 - 03 - 01)),
            (date!(2024 - 03 - 01), date!(2024 - 03 - 01)),
            (date!(2024 - 03 - 02), date!(2025 - 01 - 01)),
            (date!(2025 - 01 - 01), date!(2025 - 01 - 01)),
            (date!(2025 - 01 - 02), date!(2026 - 01 - 01)),
        ] {
            assert_eq!(next_ct_start(&s, held), from, "{held}");
        }
    }

    /// A document billed in 2027 whose service began in 2025, and the return whose schedule holds it: the first open one
    /// that recognises it, one approved with it, never one approved without it, and its own when that was approved before
    /// returns said what they hold.
    #[test]
    fn a_document_is_in_one_schedule() {
        let (id, year) = (Uuid::now_v7(), |y: i32| Date::from_calendar_date(y, Month::January, 1).unwrap());
        let returns = |kept: [Option<Option<Vec<Uuid>>>; 3], cash: bool| -> Vec<Holder> {
            let period = |y: i32| Period { start: year(y), end: year(y + 1) - Duration::days(1), due: year(y + 1) };
            (2025..).zip(kept).map(|(y, kept)| Holder { period: period(y), cash, kept }).collect()
        };
        let early = date!(2025 - 12 - 31);
        let of = |from: (Date, Date), kept, cash| schedule_period(id, from, year(2027), &returns(kept, cash)).year();
        let (with, without) = (|| Some(Some(vec![id])), || Some(Some(vec![])));
        let both = (early, early);
        assert_eq!(of(both, [None, None, None], false), 2025);
        assert_eq!(of(both, [with(), None, None], false), 2025);
        assert_eq!(of(both, [without(), None, None], false), 2026, "entered after that return was approved");
        assert_eq!(of(both, [without(), without(), without()], false), 2027);
        assert_eq!(of(both, [Some(None), Some(None), None], false), 2027, "approved with what was billed in them");
        assert_eq!(of(both, [None, None, with()], false), 2027, "a return reopened takes nothing from an approved one");
        assert_eq!(of(both, [None, None, Some(None)], false), 2027);
        // Paid in 2025, billed in 2027: recognised early on the cash basis only.
        let paid = (date!(2027 - 01 - 05), early);
        assert_eq!((of(paid, [None, None, None], true), of(paid, [None, None, None], false)), (2025, 2027));
    }

    #[test]
    fn a_zero_is_written_without_a_sign() {
        let mut v = json!({ "a": "-0.00", "b": ["-0", "-0.01", "-0.5", "-"], "c": { "d": "-00.0x" } });
        plain_zeros(&mut v);
        assert_eq!(v, json!({ "a": "0.00", "b": ["0", "-0.01", "-0.5", "-"], "c": { "d": "-00.0x" } }));
    }

    #[test]
    fn legacy_approved_credit_retains_the_original_tax_paid() {
        let figures = json!({"foreign_tax_credit":"9000.00","inputs":{}});
        let data = FilingData {
            adjustments: BTreeMap::from([("foreign_tax_credit".into(), Decimal::from(50000))]),
            approved: Some(Approved {
                by: "Owner".into(),
                at: String::new(),
                figures: figures.clone(),
                submission: None,
            }),
            ..Default::default()
        };
        let copy = ct_working_copy("ct", &data).unwrap();
        assert_eq!(copy["inputs"]["foreign_tax"][0]["tax_paid"], "50000");
        assert_eq!(data.approved.unwrap().figures, figures);
    }

    #[test]
    fn an_integrators_reply_is_a_known_outcome_with_short_texts() {
        let ok = StatusCode::OK;
        let (outcome, v) = http_answer(ok, br#"{"status":"filed","reference":"FTA-1","extra":"dropped"}"#).unwrap();
        assert_eq!(
            (outcome.as_str(), v),
            ("filed", json!({"status":"filed","id":null,"reference":"FTA-1","message":null}))
        );
        let long =
            json!({ "status": "done".repeat(100), "id": "i".repeat(999), "message": "\u{e9}".repeat(999) }).to_string();
        let (outcome, v) = http_answer(ok, long.as_bytes()).unwrap();
        assert_eq!((outcome.as_str(), v["id"].as_str().unwrap().len()), ("submitted", 100));
        assert_eq!(v["message"].as_str().unwrap().chars().count(), 500);
        assert_eq!(http_answer(StatusCode::BAD_REQUEST, br#"{"message":"no"}"#).unwrap().0, "rejected");
        // Nothing the integrator said: a gateway's page (also with 200), a cut answer, a refused key, a redirect.
        for (code, body) in [
            (StatusCode::BAD_GATEWAY, "{}"),
            (StatusCode::NOT_FOUND, "<html>404 Not Found</html>"),
            (ok, "<html>Sign in</html>"),
            (ok, r#"{"status":"fil"#),
            (StatusCode::UNAUTHORIZED, "{}"),
            (StatusCode::FOUND, "{}"),
        ] {
            assert!(http_answer(code, body.as_bytes()).is_err(), "{code} {body}");
        }
    }

    /// A part of the figures a later version adds is no change to an approved return; a change in what it held is.
    #[test]
    fn plugin_retries_keep_the_approval_identity_and_export_fields() {
        let export = json!({"kind":"vat","figures":{"payable":"1000.00"}});
        let first = plugin_submission(export.clone(), "a:vat:2026-01-01:1");
        assert_eq!(first, plugin_submission(export.clone(), "a:vat:2026-01-01:1"));
        assert_ne!(first, plugin_submission(export.clone(), "a:vat:2026-01-01:2"));
        assert_eq!(first["figures"], export["figures"]);
        assert_eq!(first["idempotency_key"], "a:vat:2026-01-01:1");
    }

    #[test]
    fn approved_figures_compare_by_their_own_parts() {
        let approved = json!({ "tax_due": "10.00" });
        assert!(!changed_since("ct", &approved, &json!({ "tax_due": "10.00", "qfzp_schedule": { "fte": "2" } })));
        assert!(changed_since("ct", &approved, &json!({ "tax_due": "11.00" })));
        assert!(!changed_since("ct", &approved, &json!({ "tax_due": "10" })), "the same number");
        // What the books hold for an R&D project is no part of the return; the credit is.
        let rd = |used: &str, books: &str| json!({ "rd": { "used": used, "projects": [{ "books": { "staff_costs": books } }] } });
        assert!(!changed_since("ct", &rd("5.00", "100.00"), &rd("5.00", "250.00")));
        assert!(changed_since("ct", &rd("5.00", "100.00"), &rd("6.00", "100.00")));
        // A list a later version adds inside a part, and loans shown as they fall due, are no part of the approval; what
        // is owed in all is.
        let deep = |tp: Value, short: &str, long: &str, total: &str| {
            let line = |k: &str, x: &str| json!({ "key": k, "amount": x, "aed": x });
            let position = [
                line("current_liabilities", short),
                line("non_current_liabilities", long),
                line("total_liabilities", total),
            ];
            json!({ "transfer_pricing": tp, "accounting_schedule": { "financial_position": position }, "ct_result": {} })
        };
        let row = json!({ "party": "a", "expenditure": "1000.00" });
        let then = deep(json!({ "related_party_schedule": [row] }), "120", "0", "120");
        let with = |mut row: Value| {
            row["upward"] = json!("0.00");
            json!({ "related_party_schedule": [row], "parties": [{ "party": "a" }] })
        };
        assert!(!changed_since("ct", &then, &deep(with(row.clone()), "30", "90", "120")));
        assert!(changed_since("ct", &then, &deep(with(row.clone()), "40", "90", "130")));
        assert!(changed_since(
            "ct",
            &then,
            &deep(with(json!({ "party": "a", "expenditure": "5" })), "120", "0", "120")
        ));
        let mut taxed = deep(with(row), "120", "0", "120");
        taxed["ct_result"] = json!({ "added": "1" });
        assert!(changed_since("ct", &then, &taxed), "the computation is compared whole");
        // A VAT return's optional part that appears is a change (`input_vat`, `bad_debt_relief` carry amounts).
        assert!(changed_since("vat", &approved, &json!({ "tax_due": "10.00", "bad_debt_relief": [] })));
        let listed = |due: &str| json!({ "tax_due": due, "member_years": [{ "adjustment": "0.00" }] });
        assert!(!changed_since("vat", &approved, &listed("10.00")) && changed_since("vat", &approved, &listed("9.00")));
        // Approved before boxes 9 and 10 held the full net value: only their amounts may differ.
        let boxes = |nine: &str, vat: &str| json!([{ "box": "9", "amount": nine, "vat": vat }, { "box": "10", "amount": nine, "vat": "1", "adjustment": null }]);
        let old = json!({ "boxes": boxes("50.00", "2.50") });
        let now = |nine: &str, vat: &str| json!({ "boxes": boxes(nine, vat), "input_net": "full" });
        assert!(!changed_since("vat", &old, &now("100.00", "2.50")));
        assert!(changed_since("vat", &old, &now("100.00", "3.00")));
        assert!(changed_since("vat", &now("50.00", "2.50"), &now("100.00", "2.50")));
    }

    /// B168: 300 documents of each kind at most, those the checks flagged first whatever their amount, and the coverage
    /// says so (300 of 301, 300 of 800, all of 300).
    #[test]
    fn the_ai_review_states_what_it_sampled() {
        let doc = |net: i64| (Uuid::now_v7(), json!({ "net_aed": format!("{net}.00") }));
        let none = std::collections::HashSet::new();
        let docs: Vec<_> = (1..=300).map(|i| doc(1000 + i)).collect();
        let (sent, c) = review_sample(docs, &none);
        assert_eq!(
            (sent.len(), &c["total"], &c["reviewed"], &c["left_out"]),
            (300, &json!(300), &json!(300), &json!(0))
        );
        assert_eq!(c["left_out_net_aed"], "0");
        // 301: the smallest is left out, and its value is named.
        let docs: Vec<_> = (1..=301).map(|i| doc(1000 + i)).collect();
        let (sent, c) = review_sample(docs, &none);
        assert_eq!((sent.len(), &c["reviewed"], &c["left_out"]), (300, &json!(300), &json!(1)));
        assert_eq!((c["left_out_net_aed"].as_str(), &sent[0]["net_aed"]), (Some("1001.00"), &json!("1301.00")));
        // 800 with one small flagged document: it is sent first; a credit note counts by its size.
        let mut docs: Vec<_> = (1..=798).map(|i| doc(1000 + i)).collect();
        docs.push(doc(-5000));
        let small = doc(3);
        let flagged: std::collections::HashSet<String> = [small.0.to_string()].into();
        docs.push(small);
        let flagged = flagged.iter().map(String::as_str).collect();
        let (sent, c) = review_sample(docs, &flagged);
        assert_eq!(
            (sent.len(), &c["total"], &c["reviewed"], &c["flagged"]),
            (300, &json!(800), &json!(300), &json!(1))
        );
        assert_eq!((&sent[0]["net_aed"], &sent[1]["net_aed"]), (&json!("3.00"), &json!("-5000.00")));
        assert_eq!(c["left_out"], 500);
        // Left out: 1001…1500 (the 798 others less the 298 largest sent beside the flagged one and the credit).
        let left: i64 = (1001..=1500).sum();
        assert_eq!(c["left_out_net_aed"].as_str(), Some(format!("{left}.00").as_str()));
    }

    #[test]
    fn deadlines_skip_weekends_and_official_holidays() {
        // A return due on Sunday 28 Feb 2027 is due on Monday; that Monday an official holiday, on Tuesday.
        let mut s = settings(3, date!(2026 - 02 - 01), 12);
        assert_eq!(vat_period(&s, date!(2026 - 12 - 09)).due, date!(2027 - 03 - 01));
        s.holidays = Holidays::of([date!(2027 - 03 - 01)]);
        assert_eq!(vat_period(&s, date!(2026 - 12 - 09)).due, date!(2027 - 03 - 02));
        // Due on a holiday itself (Corporate Tax, Thursday 30 Sep 2027): the next day.
        s.holidays = Holidays::of([date!(2027 - 09 - 30)]);
        assert_eq!(ct_period(&s, date!(2026 - 12 - 09)).due, date!(2027 - 10 - 01));
        // Consecutive holidays across the new year (Thursday 31 Dec, Friday 1 Jan), then the weekend.
        let h = Holidays::of([date!(2026 - 12 - 31), date!(2027 - 01 - 01)]);
        assert_eq!(business_day(&h, date!(2026 - 12 - 31)), date!(2027 - 01 - 04));
        assert_eq!(business_days_after(&h, date!(2026 - 12 - 30), 1), date!(2027 - 01 - 04));
        assert_eq!(business_day(&h, date!(2027 - 01 - 04)), date!(2027 - 01 - 04), "a business day stays");
    }

    #[test]
    fn business_days_after_skip_holiday_blocks() {
        let none = Holidays::default();
        // Four weeks from Monday 1 Mar 2027.
        assert_eq!(business_days_after(&none, date!(2027 - 03 - 01), 20), date!(2027 - 03 - 29));
        // Eid Al Fitr expected Tuesday 9 to Thursday 11 March: three business days later.
        let eid = Holidays::of([date!(2027 - 03 - 09), date!(2027 - 03 - 10), date!(2027 - 03 - 11)]);
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 01), 20), date!(2027 - 04 - 01));
        // The count reaching the block's first day goes past it; counting from the day before it starts after it.
        assert_eq!(business_days_after(&none, date!(2027 - 03 - 01), 6), date!(2027 - 03 - 09));
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 01), 6), date!(2027 - 03 - 12));
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 08), 1), date!(2027 - 03 - 12));
        // Found on the block's last day: the next business day is day 1.
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 11), 1), date!(2027 - 03 - 12));
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 11), 0), date!(2027 - 03 - 11));
    }

    #[test]
    fn vat_periods_follow_the_stagger() {
        // Stagger 1: Feb–Apr, May–Jul, Aug–Oct, Nov–Jan.
        let s = settings(3, date!(2026 - 02 - 01), 12);
        let p = vat_period(&s, date!(2026 - 12 - 09));
        assert_eq!((p.start, p.end), (date!(2026 - 11 - 01), date!(2027 - 01 - 31)));
        assert_eq!(p.due, date!(2027 - 03 - 01), "28 Feb 2027 is a Sunday → Monday 1 Mar");
        let before = vat_period(&s, date!(2025 - 03 - 15));
        assert_eq!((before.start, before.end), (date!(2025 - 02 - 01), date!(2025 - 04 - 30)));
        let monthly = vat_period(&settings(1, date!(2026 - 01 - 01), 12), date!(2026 - 02 - 28));
        assert_eq!(
            (monthly.start, monthly.end, monthly.due),
            (date!(2026 - 02 - 01), date!(2026 - 02 - 28), date!(2026 - 03 - 30))
        );
    }

    #[test]
    fn vat_periods_follow_the_ftas_changes_from_their_day() {
        let change = |start: Date, months: i32, end: Option<Date>| VatChange { start, months, end };
        let days = |s: &Settings, d: Date| {
            let p = vat_period(s, d);
            (p.start, p.end)
        };
        let quarters = settings(3, date!(2026 - 01 - 01), 12);
        // Months from 1 April, then quarters ending in July after a first one of two months.
        let s = Settings {
            vat_changes: vec![
                change(date!(2026 - 04 - 01), 1, None),
                change(date!(2026 - 06 - 01), 3, Some(date!(2026 - 07 - 31))),
            ],
            ..quarters.clone()
        };
        assert_eq!(vat_period(&s, date!(2026 - 03 - 31)), vat_period(&quarters, date!(2026 - 03 - 31)));
        assert_eq!(days(&s, date!(2026 - 04 - 30)), (date!(2026 - 04 - 01), date!(2026 - 04 - 30)));
        assert_eq!(vat_period(&s, date!(2026 - 04 - 01)).due, date!(2026 - 05 - 28));
        assert_eq!(days(&s, date!(2026 - 06 - 15)), (date!(2026 - 06 - 01), date!(2026 - 07 - 31)));
        assert_eq!(days(&s, date!(2026 - 08 - 01)), (date!(2026 - 08 - 01), date!(2026 - 10 - 31)));
        // Within a quarter: the old period ends the day before, and the last day of registration still cuts.
        let mut mid = Settings { vat_changes: vec![change(date!(2026 - 05 - 01), 1, None)], ..quarters.clone() };
        mid.vat_final = Some(date!(2026 - 06 - 10));
        assert_eq!(days(&mid, date!(2026 - 04 - 02)), (date!(2026 - 04 - 01), date!(2026 - 04 - 30)));
        assert_eq!(days(&mid, date!(2026 - 06 - 02)), (date!(2026 - 06 - 01), date!(2026 - 06 - 10)));

        let first = Some(date!(2026 - 01 - 01));
        let refused = |c: VatChange| invalid_vat_change(&[c], first, Some(date!(2027 - 12 - 31))).map(|x| (x.1, x.2));
        assert_eq!(refused(change(date!(2026 - 04 - 01), 1, None)), None);
        assert_eq!(refused(change(date!(2025 - 12 - 01), 1, None)), Some(("start", "out_of_range")));
        assert_eq!(refused(change(date!(2028 - 01 - 01), 1, None)), Some(("start", "out_of_range")));
        assert_eq!(refused(change(date!(2026 - 04 - 01), 2, None)), Some(("months", "invalid")));
        assert_eq!(refused(change(date!(2026 - 04 - 15), 3, None)), Some(("end", "required")));
        assert_eq!(
            refused(change(date!(2026 - 04 - 15), 3, Some(date!(2026 - 05 - 30)))),
            Some(("end", "not_month_end"))
        );
        assert_eq!(refused(change(date!(2026 - 04 - 15), 3, Some(date!(2026 - 05 - 31)))), None);
        let twice = [change(date!(2026 - 04 - 01), 1, None), change(date!(2026 - 04 - 01), 3, None)];
        assert_eq!(invalid_vat_change(&twice, first, None), Some((1, "start", "out_of_range")));
    }

    #[test]
    fn a_member_takes_its_vat_groups_periods_while_it_is_in_it() {
        let rep = settings(3, date!(2026 - 01 - 01), 12);
        let own = settings(3, date!(2026 - 02 - 01), 12);
        let change = |start: Date, months: i32, end: Option<Date>| VatChange { start, months, end };
        assert_eq!(vat_changes_in_group(&rep, &rep, date!(2026 - 07 - 01), None, false), []);
        // Quarters from February (May to July) joining with the group's quarter, or within it on a day the FTA set.
        let july = vat_changes_in_group(&own, &rep, date!(2026 - 07 - 01), None, false);
        assert_eq!(july, [change(date!(2026 - 07 - 01), 3, None)]);
        let august = vat_changes_in_group(&own, &rep, date!(2026 - 08 - 01), None, false);
        assert_eq!(august, [change(date!(2026 - 08 - 01), 3, Some(date!(2026 - 09 - 30)))]);
        let joined = Settings { vat_changes: august.clone(), ..own };
        let days = |d: Date| (vat_period(&joined, d).start, vat_period(&joined, d).end);
        assert_eq!(days(date!(2026 - 07 - 31)), (date!(2026 - 05 - 01), date!(2026 - 07 - 31)));
        assert_eq!(days(date!(2026 - 12 - 01)), (date!(2026 - 10 - 01), date!(2026 - 12 - 31)));
        // Registered again, nothing moves; a later change of the group's periods is the member's until it leaves.
        assert_eq!(vat_changes_in_group(&joined, &rep, date!(2026 - 08 - 01), None, false), august);
        let monthly = change(date!(2027 - 01 - 01), 1, None);
        let rep = Settings { vat_changes: vec![monthly.clone()], ..rep };
        let both = [august[0].clone(), monthly];
        assert_eq!(vat_changes_in_group(&joined, &rep, date!(2026 - 08 - 01), None, false), both);
        let left = Some(date!(2026 - 12 - 31));
        assert_eq!(vat_changes_in_group(&joined, &rep, date!(2026 - 08 - 01), left, true), august);
        // It took the group's change as a member; the day it left before it is recorded: the change is not its own. One
        // of its own after that day stays, also one like the group's recorded once it has left.
        let member = Settings { vat_changes: both.to_vec(), ..joined.clone() };
        assert_eq!(vat_changes_in_group(&member, &rep, date!(2026 - 08 - 01), left, true), august);
        assert_eq!(vat_changes_in_group(&member, &rep, date!(2026 - 08 - 01), left, false), both);
        let yearly = change(date!(2027 - 04 - 01), 12, None);
        let own = Settings { vat_changes: vec![august[0].clone(), yearly.clone()], ..joined.clone() };
        let kept = [august[0].clone(), yearly];
        assert_eq!(vat_changes_in_group(&own, &rep, date!(2026 - 08 - 01), left, true), kept);
    }

    /// `expense_without_einvoice`: a supplier known from its first converted e-invoice is warned of from that day, not
    /// before (information from 1 January 2027 while its phase is unknown, a warning for everyone from 1 July 2027); one
    /// whose profile gives a later day is not listed before it; nothing before the company's go-live.
    #[test]
    fn typed_purchases_warn_from_the_suppliers_day_on_the_system() {
        let now = OffsetDateTime::now_utc();
        let buy = |date: &str, trn: &str| StoredExpense {
            id: Uuid::now_v7(),
            data: expenses::ExpenseData {
                date: date.into(),
                supplier_country: "AE".into(),
                supplier_trn: Some(trn.into()),
                ..Default::default()
            },
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: now,
            updated_at: now,
            deferral: None,
            rules_from: None,
        };
        let s = EinvoiceSources {
            golive: date!(2027 - 01 - 01),
            linked: Default::default(),
            since: [
                ("100765432100003".into(), (date!(2027 - 04 - 01), false)),
                ("100222333444003".into(), (date!(2027 - 09 - 01), true)),
            ]
            .into(),
        };
        let all = [
            buy("2026-12-31", "100222333400003"),
            buy("2027-03-31", "100765432100003"),
            buy("2027-04-01", "100765432100003"),
            buy("2027-06-30", "100222333400003"),
            buy("2027-07-01", "100222333400003"),
            buy("2027-08-31", "100222333444003"),
            buy("2027-09-01", "100222333444003"),
        ];
        let ids = |i: &[usize]| i.iter().map(|&i| all[i].id.to_string()).collect::<Vec<_>>();
        assert_eq!(einvoice_missing(&s, &all, &|_| true), (ids(&[2, 4, 6]), ids(&[1, 3])));
    }

    /// VATP017: input tax claimed more than one period after the first it could be is late; a purchase used for exempt
    /// supplies claims none, so it is never late.
    #[test]
    fn only_input_tax_recovered_is_claimed_late() {
        let cal = settings(3, date!(2026 - 01 - 01), 12);
        let now = OffsetDateTime::now_utc();
        let buy = |attribution: &str| StoredExpense {
            id: Uuid::now_v7(),
            data: expenses::ExpenseData {
                date: "2026-01-10".into(),
                currency: "AED".into(),
                treatment: "standard".into(),
                net_amount: Decimal::from(1000),
                vat_amount: Decimal::from(50),
                recoverable_percent: Decimal::ONE_HUNDRED,
                attribution: attribution.into(),
                ..Default::default()
            },
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: now,
            updated_at: now,
            deferral: None,
            rules_from: None,
        };
        let q3 = vat_period(&cal, date!(2026 - 07 - 01));
        let (taxable, residual, exempt) = (buy("taxable"), buy("residual"), buy("exempt"));
        let late = claimed_late(&cal, &[taxable.clone(), residual.clone(), exempt], &q3);
        assert_eq!(late, vec![taxable.id, residual.id]);
        assert!(claimed_late(&cal, &[taxable], &vat_period(&cal, date!(2026 - 04 - 01))).is_empty(), "the next one");
    }

    /// The return that has just ended, which reminders and the current return name: after a registration ended
    /// mid-quarter, the final period (Executive Regulation Art. 14: the final return), not the empty quarter after it.
    #[test]
    fn the_last_period_ended_is_the_final_one_after_deregistration() {
        let mut s = settings(3, date!(2026 - 01 - 01), 12);
        let last = |s: &Settings, today: Date| {
            let p = vat_period(s, last_ended("vat", s, today));
            (p.start, p.end)
        };
        assert_eq!(last(&s, date!(2026 - 10 - 05)), (date!(2026 - 07 - 01), date!(2026 - 09 - 30)));
        s.vat_final = Some(date!(2026 - 09 - 10));
        for today in [date!(2026 - 09 - 11), date!(2026 - 10 - 05), date!(2027 - 02 - 01)] {
            assert_eq!(last(&s, today), (date!(2026 - 07 - 01), date!(2026 - 09 - 10)), "{today}");
        }
        assert_eq!(vat_period(&s, date!(2026 - 09 - 10)).due, date!(2026 - 10 - 08));
        assert_eq!(last(&s, date!(2026 - 09 - 10)), (date!(2026 - 04 - 01), date!(2026 - 06 - 30)), "not ended yet");
        // Corporate Tax years do not end with the VAT registration.
        assert_eq!(ct_period(&s, last_ended("ct", &s, date!(2027 - 02 - 01))).end, date!(2026 - 12 - 31));
    }

    #[test]
    fn ct_financial_years() {
        let start = date!(2023 - 07 - 01);
        let mut cal = settings(3, start, 12);
        cal.ct_first = Some((start, date!(2023 - 12 - 31)));
        assert_eq!(ct_period(&cal, start).due, date!(2024 - 09 - 30));
        cal.ct_uae_formation = true;
        for end in [date!(2023 - 12 - 31), date!(2024 - 02 - 29)] {
            cal.ct_first = Some((start, end));
            assert_eq!(ct_period(&cal, start).due, date!(2024 - 12 - 31));
        }
        assert!(!postponable(start, date!(2024 - 03 - 31)));
        cal.ct_first = Some((start, date!(2024 - 03 - 31)));
        assert_eq!(ct_period(&cal, start).due, date!(2024 - 12 - 31));
        assert_eq!(filed_due(Some(("filed", date!(2024 - 09 - 30))), date!(2024 - 12 - 31)), date!(2024 - 09 - 30));
        let s = settings(3, date!(2026 - 01 - 01), 12);
        let p = ct_period(&s, date!(2026 - 12 - 09));
        assert_eq!((p.start, p.end, p.due), (date!(2026 - 01 - 01), date!(2026 - 12 - 31), date!(2027 - 09 - 30)));
        let march = ct_period(&settings(3, date!(2026 - 01 - 01), 3), date!(2026 - 12 - 09));
        assert_eq!((march.start, march.end), (date!(2026 - 04 - 01), date!(2027 - 03 - 31)));
        assert_eq!(march.due, date!(2027 - 12 - 31));
        // A first Tax Period of 18 months, then regular calendar years.
        let mut first = settings(3, date!(2025 - 07 - 01), 12);
        first.ct_first = Some((date!(2025 - 07 - 01), date!(2026 - 12 - 31)));
        let p = ct_period(&first, date!(2026 - 03 - 15));
        assert_eq!((p.start, p.end, p.due), (date!(2025 - 07 - 01), date!(2026 - 12 - 31), date!(2027 - 09 - 30)));
        let next = ct_period(&first, date!(2027 - 05 - 01));
        assert_eq!((next.start, next.end), (date!(2027 - 01 - 01), date!(2027 - 12 - 31)));
    }

    #[test]
    fn reminder_stages() {
        let q = Period { start: date!(2026 - 10 - 01), end: date!(2026 - 12 - 31), due: date!(2027 - 01 - 28) };
        let m = crate::vat_group::Membership { others: vec![(date!(2026 - 11 - 15), Date::MAX)], ..Default::default() };
        let part = m.own(&q, &Holidays::default()).unwrap().unwrap();
        assert_eq!(part.due, date!(2026 - 12 - 14));
        assert_eq!(stage("vat", &part, date!(2026 - 11 - 15)).as_deref(), Some("closed"));
        assert_eq!(stage("vat", &part, date!(2026 - 12 - 07)).as_deref(), Some("due_7"));
        assert_eq!(summary("vat", &part, "open", date!(2026 - 12 - 27), None)["state"], "overdue");
        let p = Period { start: date!(2026 - 08 - 01), end: date!(2026 - 10 - 31), due: date!(2026 - 11 - 28) };
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 01)).as_deref(), Some("closed"));
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 10)), None);
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 14)).as_deref(), Some("due_14"));
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 26)).as_deref(), Some("due_3"));
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 29)).as_deref(), Some("overdue"));
    }

    #[test]
    fn legacy_loss_dates_are_not_a_change() {
        let r = corporate_tax::Result {
            losses_after: vec![corporate_tax::LossBlock { origin_end: date!(2025 - 12 - 31), amount: Decimal::ONE }],
            ..Default::default()
        };
        let live = json!({ "tax_due": "0.00", "ct_result": r });
        let mut legacy = live.clone();
        legacy["ct_result"]["losses_after"][0]["origin_end"] = json!([2025, 365]);
        assert_ne!(legacy, live);
        assert_eq!(current_form(&legacy), live);
        legacy["tax_due"] = json!("1.00");
        assert_ne!(current_form(&legacy), live, "a real change still shows");
        assert!(current_form(&live).get("boxes").is_none(), "nothing added to a Corporate Tax snapshot");
    }

    /// EmaraTax's VAT 201 has no box 10 adjustment: one stored by a return before is box 9's, and an approved snapshot
    /// holding one reads as the same return in box 9 (the totals unchanged), so it shows no change and fills the
    /// template's box 9 cell.
    #[test]
    fn box_10s_adjustment_is_box_9s() {
        let d = |x: &str| x.parse::<Decimal>().unwrap();
        let mut stored: BTreeMap<String, Decimal> = [("1b".into(), d("-40.00")), ("10".into(), d("25.00"))].into();
        fold_box10(&mut stored);
        assert_eq!(stored, [("1b".into(), d("-40.00")), ("9".into(), d("25.00"))].into());
        let mut both: BTreeMap<String, Decimal> = [("9".into(), d("-5.50")), ("10".into(), d("0.00"))].into();
        fold_box10(&mut both);
        assert_eq!(both, [("9".into(), d("-5.50"))].into(), "a zero is dropped");
        let b = |id: &str, adj: Value| json!({ "box": id, "amount": "100.00", "vat": "5.00", "adjustment": adj });
        let old = json!({ "boxes": [b("9", json!("-5.50")), b("10", json!("25.00")), b("11", json!("19.50"))] });
        let now = json!({ "boxes": [b("9", json!("19.50")), b("10", Value::Null), b("11", json!("19.50"))] });
        assert_eq!(current_form(&old), now);
        assert_eq!(current_form(&now), now);
        let zero = json!({ "boxes": [b("9", json!("-5.50")), b("10", json!("0.00"))] });
        assert_eq!(current_form(&zero), json!({ "boxes": [b("9", json!("-5.50")), b("10", Value::Null)] }));
    }

    /// B027: the VAT accounts against boxes 12 and 13. Settlement with the FTA is left out, a document of the return
    /// booked in another period is timing, and a return figure the books do not hold is unexplained.
    #[test]
    fn vat_accounts_reconcile_and_show_a_mismatch() {
        use ledger::PostLine as L;
        let post = |date: Date, source: &'static str, id: Uuid, lines: Vec<L>| ledger::Posting {
            date,
            source,
            source_id: Some(id),
            reference: String::new(),
            memo: String::new(),
            lines,
        };
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let (sale, early, buy) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let books = vec![
            post(
                date!(2026 - 05 - 10),
                "invoice",
                sale,
                vec![L::debit("1100", d("1050")), L::credit("4000", d("1000")), L::credit("2100", d("50"))],
            ),
            // Supplied in this period, invoiced in the one before: in this return, in the books before it.
            post(
                date!(2026 - 03 - 30),
                "invoice",
                early,
                vec![L::debit("1100", d("210")), L::credit("4000", d("200")), L::credit("2100", d("10"))],
            ),
            post(
                date!(2026 - 05 - 11),
                "expense",
                buy,
                vec![L::debit("6000", d("100")), L::debit("1300", d("5")), L::credit("2000", d("105"))],
            ),
            // VAT paid to the FTA: settlement, left out.
            post(
                date!(2026 - 05 - 28),
                "bank",
                Uuid::now_v7(),
                vec![L::debit("2100", d("45")), L::credit("1000", d("45"))],
            ),
            // The opening journal of 30 April: VAT of earlier periods, no return's here.
            post(
                date!(2026 - 04 - 30),
                "journal",
                Uuid::now_v7(),
                vec![L::debit("1010", d("2300")), L::debit("1300", d("200")), L::credit("2100", d("2500"))],
            ),
        ];
        let ids: std::collections::HashSet<Uuid> = [sale, early, buy].into();
        let (period, none) = ((date!(2026 - 04 - 01), date!(2026 - 06 - 30)), (Decimal::ZERO, Decimal::ZERO));
        let figures =
            |output: &str| json!({ "boxes": [{ "box": "12", "vat": output }, { "box": "13", "vat": "5.00" }] });
        let ok =
            vat_accounts((&books, &books, ledger::Basis::Accrual), period, &ids, &figures("60.00"), none, zero(), &[]);
        assert_eq!(
            (&ok["ok"], &ok["output"]["books"], &ok["output"]["timing"], &ok["input"]["books"]),
            (&json!(true), &json!("50.00"), &json!("10.00"), &json!("5.00")),
            "{ok}"
        );
        assert_eq!((&ok["output"]["opening"], &ok["input"]["opening"]), (&json!("2500.00"), &json!("200.00")), "{ok}");
        // A return that says 0.01 more than its documents book.
        let off =
            vat_accounts((&books, &books, ledger::Basis::Accrual), period, &ids, &figures("60.01"), none, zero(), &[]);
        assert_eq!((&off["ok"], &off["output"]["unexplained"]), (&json!(false), &json!("0.01")), "{off}");
        // The same figure entered in the return (a correction of an earlier one) explains it.
        let entered = vat_accounts(
            (&books, &books, ledger::Basis::Accrual),
            period,
            &ids,
            &figures("60.01"),
            (d("0.01"), Decimal::ZERO),
            zero(),
            &[],
        );
        assert_eq!(entered["ok"], true, "{entered}");
    }

    /// A move on 31 August: the opening journal brings 5,100 of output VAT and 200 of input VAT, of which the previous
    /// app's report has 5,000 and 200 in this quarter. The return adds them to what was sold here since (100 of VAT); the
    /// 100 left is VAT of a return that app filed, and none of it is timing.
    #[test]
    fn vat_accounts_explain_an_opening_journal_by_the_previous_apps_figures() {
        use ledger::PostLine as L;
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let sale = Uuid::now_v7();
        let post = |date: Date, source: &'static str, id: Uuid, lines: Vec<L>| ledger::Posting {
            date,
            source,
            source_id: Some(id),
            reference: String::new(),
            memo: String::new(),
            lines,
        };
        let on = date!(2026 - 08 - 31);
        let opening = vec![L::debit("1000", d("4900")), L::debit("1300", d("200")), L::credit("2100", d("5100"))];
        let new = vec![L::debit("1100", d("2100")), L::credit("4000", d("2000")), L::credit("2100", d("100"))];
        let books = [post(on, "journal", Uuid::now_v7(), opening), post(date!(2026 - 09 - 10), "invoice", sale, new)];
        let period = (date!(2026 - 07 - 01), date!(2026 - 09 - 30));
        let reconciled = |figures: &Value| {
            let cut = [CutOver { company: Uuid::nil(), from: period.0, on, within: true }];
            let books = (&books[..], &books[..], ledger::Basis::Accrual);
            vat_accounts(books, period, &[sale].into(), figures, (Decimal::ZERO, Decimal::ZERO), zero(), &cut)
        };
        let boxes = [("1b", "5000.00"), ("4", "0.00"), ("9", "200.00")]
            .map(|(b, vat)| json!({ "box": b, "amount": "100000.00", "vat": vat }));
        let r = reconciled(&json!({
            "boxes": [{ "box": "12", "vat": "5100.00" }, { "box": "13", "vat": "200.00" }],
            "previous_app": [{ "company": Uuid::nil(), "from": "2026-07-01", "to": "2026-08-31", "boxes": boxes }],
        }));
        let row = |books: &str, ret: &str, previous: &str, opening: &str| {
            json!({ "books": books, "return": ret, "entered": "0.00", "timing": "0.00", "unexplained": "0.00",
                    "previous_app": previous, "opening": opening })
        };
        assert_eq!(
            (&r["output"], &r["input"]),
            (&row("100.00", "5100.00", "5000.00", "5100.00"), &row("0.00", "200.00", "200.00", "200.00"))
        );
        assert_eq!(r["ok"], true);
        // Before they are entered.
        let r = reconciled(&json!({ "boxes": [{ "box": "12", "vat": "100.00" }, { "box": "13", "vat": "0.00" }] }));
        assert_eq!((&r["output"]["previous_app"], &r["output"]["timing"]), (&json!("0.00"), &json!("0.00")));
        assert_eq!((&r["output"]["opening"], &r["ok"]), (&json!("5100.00"), &json!(true)));
    }

    /// B177: where deferred input tax goes. Quarters from January; Q4 2026 is due 28 January 2027.
    #[test]
    fn deferred_input_tax_is_released_once_into_the_right_return() {
        let cal = settings(3, date!(2026 - 01 - 01), 12);
        let (id, tp) = (Uuid::now_v7(), date!(2026 - 10 - 05));
        let none = std::collections::HashMap::new();
        let window =
            |received: Date, verified: Option<Date>, on: bool, filed: &std::collections::HashMap<Date, Deferred>| {
                let released = filed.values().find_map(|f| f.released.get(&id)).copied();
                deferral_window(
                    &cal,
                    &Default::default(),
                    received,
                    tp,
                    id,
                    verified,
                    |_| on,
                    |d| filed.get(&vat_period(&cal, d).start),
                    released,
                    false,
                )
            };
        let w = |verified: Option<Date>, on: bool, filed: &std::collections::HashMap<Date, Deferred>| {
            window(tp, verified, on, filed)
        };
        // Not verified: out of box 9 from its tax point, not released yet.
        assert_eq!(w(None, true, &none), Some((tp, None)));
        // Q1 filed first, releasing it on 1 February: Q4 keeps it out, whatever the setting or the checks say now, or the
        // two returns together would take it twice.
        let released = Deferred { released: [(id, date!(2027 - 02 - 01))].into(), ..Default::default() };
        let q1_first = std::collections::HashMap::from([(date!(2027 - 01 - 01), released)]);
        for (verified, on) in [(None, false), (None, true), (Some(date!(2027 - 01 - 20)), true)] {
            assert_eq!(w(verified, on, &q1_first), Some((tp, Some(date!(2027 - 02 - 01)))), "{verified:?} {on}");
        }
        // Q4 approved recovering it, not filed yet, then the setting switched on: nothing is left for Q1 to release.
        let approved = |released, recovered| {
            let checks = |_| true;
            deferral_window(&cal, &Default::default(), tp, tp, id, None, checks, |_| None, released, recovered)
        };
        assert_eq!(approved(None, true), None);
        assert_eq!(approved(None, false), Some((tp, None)));
        assert_eq!(approved(Some(date!(2027 - 02 - 01)), true), Some((tp, Some(date!(2027 - 02 - 01)))));
        // Verified on 20 January 2027, Q4 2026 not filed: in Q4 itself (verified by its due date), never deferred.
        assert_eq!(w(Some(date!(2027 - 01 - 20)), true, &none), None);
        assert_eq!(w(Some(date!(2027 - 01 - 28)), true, &none), None, "on the due date itself");
        // Verified on 29 January 2027: Q1 2027 takes it, on that day.
        assert_eq!(w(Some(date!(2027 - 01 - 29)), true, &none), Some((tp, Some(date!(2027 - 01 - 29)))));
        // Q4 filed on 15 January deferring it, verified on 20 January: Q1 2027, the filed Q4 as it was.
        let q4 = Deferred { deferred: [(id, Decimal::ONE)].into(), ..Default::default() };
        let filed = std::collections::HashMap::from([(date!(2026 - 10 - 01), q4)]);
        assert_eq!(w(Some(date!(2027 - 01 - 20)), true, &filed), Some((tp, Some(date!(2027 - 01 - 20)))));
        // Verified after Q1's period, before its due date: Q1 still, on its last day.
        assert_eq!(w(Some(date!(2027 - 04 - 10)), true, &filed), Some((tp, Some(date!(2027 - 03 - 31)))));
        // VATP017: after the following return, only a disclosure.
        assert_eq!(w(Some(date!(2027 - 04 - 28)), true, &filed), Some((tp, Some(date!(2027 - 03 - 31)))));
        assert_eq!(w(Some(date!(2027 - 04 - 29)), true, &filed), Some((tp, None)));
        // A later VAT date does not restart the two-period window.
        assert_eq!(window(date!(2026 - 09 - 30), None, false, &filed), Some((tp, None)));
        // Q1 filed releasing it: the release stays where Q1 put it, whatever is verified later.
        let mut q1 = Deferred::default();
        q1.released.insert(id, date!(2027 - 02 - 01));
        let both = std::collections::HashMap::from([
            (date!(2026 - 10 - 01), Deferred { deferred: [(id, Decimal::ONE)].into(), ..Default::default() }),
            (date!(2027 - 01 - 01), q1),
        ]);
        assert_eq!(w(Some(date!(2027 - 06 - 01)), true, &both), Some((tp, Some(date!(2027 - 02 - 01)))));
        // A filed Q4 that claimed it (filed before the setting): never deferred.
        let claimed = std::collections::HashMap::from([(date!(2026 - 10 - 01), Deferred::default())]);
        assert_eq!(w(None, true, &claimed), None);
        // The setting off: nothing new is deferred, and what Q4 deferred comes back on the first day of Q1.
        assert_eq!(w(None, false, &none), None);
        assert_eq!(w(None, false, &filed), Some((tp, Some(date!(2027 - 01 - 01)))));
        let mut expired = filed;
        expired.insert(date!(2027 - 01 - 01), Deferred::default());
        assert_eq!(w(None, false, &expired), Some((tp, None)));
        assert_eq!(w(Some(date!(2027 - 04 - 29)), true, &expired), Some((tp, None)));
        // A VAT group member that joined on 15 November, a day the FTA set: a purchase of its days in the group follows
        // the group's setting and returns, one before its own (its own return of 1 October to 14 November filed).
        let joined = date!(2026 - 11 - 15);
        let own_q4 = Deferred::default();
        let mine = |d: Date| (d < joined).then_some(&own_q4);
        let member = crate::vat_group::Membership { others: vec![(joined, Date::MAX)], ..Default::default() };
        let check =
            |verified| deferral_window(&cal, &member, tp, tp, id, Some(verified), |_| true, |_| None, None, false);
        assert_eq!(check(date!(2026 - 12 - 14)), None);
        assert_eq!(check(date!(2026 - 12 - 15)), Some((tp, Some(date!(2027 - 01 - 01)))));
        assert_eq!(check(date!(2027 - 01 - 05)), Some((tp, Some(date!(2027 - 01 - 05)))));
        let window = |day: Date| deferral_window(&cal, &member, day, day, id, None, |d| d >= joined, mine, None, false);
        assert_eq!(window(date!(2026 - 11 - 20)), Some((date!(2026 - 11 - 20), None)));
        assert_eq!(window(date!(2026 - 11 - 10)), None);
        // Its next period split on a day the FTA set: released in the part still open, whichever part was filed first.
        // The side of the days to 15 February (the group's when the member left that day, its own when it joined the
        // next) deferred it in Q4 and filed its part of Q1 releasing nothing; verified on 10 March.
        let q4 = Deferred { deferred: [(id, Decimal::ONE)].into(), ..Default::default() };
        let first = std::collections::HashMap::from([
            (date!(2026 - 10 - 01), q4),
            (date!(2027 - 01 - 01), Deferred::default()),
        ]);
        let second = std::collections::HashMap::new();
        let cut = date!(2027 - 02 - 15);
        let filed = |d: Date| (if d <= cut { &first } else { &second }).get(&vat_period(&cal, d).start);
        let member =
            crate::vat_group::Membership { others: vec![(date!(2027 - 02 - 16), Date::MAX)], ..Default::default() };
        let split =
            |verified: Date| deferral_window(&cal, &member, tp, tp, id, Some(verified), |_| true, filed, None, false);
        assert_eq!(split(date!(2027 - 03 - 10)), Some((tp, Some(date!(2027 - 03 - 10)))));
        assert_eq!(split(date!(2027 - 02 - 01)), Some((tp, Some(date!(2027 - 02 - 16)))), "from its first day");
        assert_eq!(split(date!(2027 - 04 - 20)), Some((tp, Some(date!(2027 - 03 - 31)))), "by Q1's due date");
        assert_eq!(split(date!(2027 - 04 - 29)), Some((tp, None)));
    }

    #[test]
    fn plugin_confirmation_survives_reload() {
        let v = json!({"status":"filed","id":"job-1","reference":"FTA-42"});
        let mut rec = FilingRecord { reference: Some("job-1".into()), ..Default::default() };
        rec.plugin_answer = integrator_answer(&v, &rec);
        let rec: FilingRecord = serde_json::from_value(json!(rec)).unwrap();
        assert_eq!(integrator_answer(&Value::Null, &rec).unwrap()["reference"], "FTA-42");
        assert_eq!(integrator_answer(&json!({"status":"filed"}), &rec).unwrap()["reference"], "FTA-42");
        assert_eq!(rec.reference.as_deref(), Some("job-1"));
    }

    #[test]
    fn registration_uses_forward_voluntary_threshold() {
        let h = Holidays::default();
        let today = date!(2026 - 12 - 27);
        let known = date!(2026 - 11 - 25);
        let supply = date!(2026 - 12 - 29);
        for expense in [true, false] {
            for (amount, qualifies) in [("187500.00", false), ("187500.01", true), ("200000", true)] {
                let first = month_index(date!(2025 - 12 - 01));
                let mut t = Thresholds { first: Some(first), ..Default::default() };
                for m in 0..12 {
                    t.supplies.insert(first + m, Decimal::from(12500));
                }
                if expense {
                    Thresholds::forecast(&mut t.expense_forecast, known, supply, amount.parse().unwrap());
                } else {
                    t.supply(known, supply, amount.parse().unwrap(), false);
                }
                let check = |reg| registration(&t, reg, t.expected(today, None), today, &h);
                assert_eq!(check(false)["status"] == "voluntary", qualifies);
                assert_eq!(check(true)["status"].is_null(), qualifies);
            }
        }
    }

    /// B097: the registration thresholds, to the fils.
    #[test]
    fn registration_thresholds() {
        let h = Holidays::default();
        let today = date!(2026 - 12 - 14);
        let months = |values: &[(i32, &str)]| -> BTreeMap<i32, Decimal> {
            values.iter().map(|(m, v)| (month_index(date!(2026 - 01 - 01)) + m, v.parse().unwrap())).collect()
        };
        let t = |supplies: BTreeMap<i32, Decimal>, expenses: BTreeMap<i32, Decimal>| Thresholds {
            first: supplies.keys().next().copied(),
            supplies,
            expenses,
            ..Default::default()
        };
        let at = Thresholds { supplies: months(&[(9, "375000.00")]), ..Default::default() };
        assert_eq!(
            registration(&at, false, (Decimal::ZERO, None), today, &h)["status"],
            "voluntary",
            "375,000.00 is not above"
        );
        let over = Thresholds { supplies: months(&[(9, "375000.01")]), ..Default::default() };
        let r = registration(&over, false, (Decimal::ZERO, None), today, &h);
        assert_eq!(
            (r["status"].as_str(), r["since"].as_str(), r["apply_by"].as_str()),
            (Some("required"), Some("2026-10-31"), Some("2026-11-30"))
        );
        // 30 days after 31 July 2026 is a Sunday: the next business day (Tax Procedures Law Art. 49), the day after a
        // holiday on it.
        let july = Thresholds { supplies: months(&[(6, "375000.01")]), ..Default::default() };
        let by = |h: &Holidays| registration(&july, false, (Decimal::ZERO, None), today, h)["apply_by"].clone();
        assert_eq!(by(&Holidays::default()), "2026-08-31");
        assert_eq!(by(&Holidays::of([date!(2026 - 08 - 31)])), "2026-09-01");
        let expected =
            registration(&Thresholds::default(), false, ("375000.01".parse().unwrap(), Some(today)), today, &h);
        assert_eq!(
            (expected["status"].as_str(), expected["apply_by"].as_str()),
            (Some("expected"), Some("2027-01-13"))
        );
        assert_eq!(
            registration(&Thresholds::default(), false, (Decimal::ZERO, None), today, &h)["status"],
            Value::Null
        );
        // A registrant with twelve months of 12,500 (150,000): deregistration, 20 Business Days after the first month
        // the twelve months were below.
        let year: Vec<(i32, &str)> = (-13..=10).map(|m| (m, "12500")).collect();
        let r = registration(&t(months(&year), BTreeMap::new()), true, (Decimal::ZERO, None), today, &h);
        assert_eq!(r["status"], "deregistration_due");
        assert_eq!(
            r["apply_by"].as_str(),
            Some(business_days_after(&h, date!(2025 - 11 - 30), 20).to_string().as_str())
        );
        // Expenses above the voluntary threshold keep it registered (Art. 21(1)(b), 17(2)); so does a short history.
        let r = registration(&t(months(&year), months(&[(5, "187500.01")])), true, (Decimal::ZERO, None), today, &h);
        assert_eq!(r["status"], Value::Null);
        let r = registration(&t(months(&[(5, "1000")]), BTreeMap::new()), true, (Decimal::ZERO, None), today, &h);
        assert_eq!(r["status"], Value::Null, "less than 12 months in the books");
    }

    /// Income a bank line booked while exempt was the default stays in box 5 and is listed until somebody chooses; a chosen
    /// exemption is not questioned, and deposit interest outside the scope (VATP010) is in no box.
    #[test]
    fn income_nobody_chose_a_treatment_for_is_listed() {
        let line = |treatment: &str, unchosen: bool, aed: &str| crate::bank::Income {
            id: Uuid::now_v7(),
            known_on: date!(2028 - 01 - 10),
            part: 1,
            date: date!(2028 - 01 - 10),
            aed: aed.parse().unwrap(),
            amount: aed.parse().unwrap(),
            currency: "AED".into(),
            treatment: treatment.into(),
            unchosen,
            counterparty: String::new(),
            reference: String::new(),
            description: String::new(),
            einvoice_reason: None,
        };
        let period = Period { start: date!(2028 - 01 - 01), end: date!(2028 - 01 - 31), due: date!(2028 - 02 - 28) };
        let mut inp = Inputs::empty(period);
        inp.income =
            vec![line("exempt", true, "100"), line("exempt", false, "200"), line("out_of_scope", false, "400")];
        let (figures, checks) = vat_figures(&CompanyProfile::default(), &inp, &BTreeMap::new(), false);
        assert_eq!(box_value(&figures, "5", "amount"), Decimal::from(300));
        let listed = checks.iter().find(|c| c.code == "bank_income_treatment_unchosen").unwrap();
        assert_eq!(listed.refs, [inp.income[0].id.to_string()]);
    }

    fn late_sale(category: &str) -> Inputs {
        let cal = settings(3, date!(2026 - 01 - 01), 12);
        let mut inp = Inputs::empty(vat_period(&cal, date!(2026 - 07 - 01)));
        inp.calendar = Some(cal);
        let mut doc = invoices::InvoiceDoc::default();
        doc.input.issue_date = "2026-07-21".into();
        doc.supply_dropped = Some("2026-03-28".into());
        doc.input.lines.push(invoices::Line {
            quantity: Decimal::ONE,
            unit_price: Decimal::from(100_000),
            tax_category: category.into(),
            ..Default::default()
        });
        inp.invoices.push(Stored {
            id: Uuid::nil(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: None,
            doc,
            imported: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        });
        inp
    }

    #[test]
    fn late_sales_and_rows_share_the_limit_only_for_the_same_return() {
        let mut inp = late_sale("S");
        inp.corrected_before.insert("2026-01-01".into(), Decimal::from(1000));
        for (day, vat, over) in [("2026-04-01", 5000, false), ("2026-01-01", 4000, false), ("2026-03-10", 4001, true)] {
            inp.corrections = vec![Correction {
                period: day.into(),
                box_id: "1b".into(),
                vat: Decimal::from(vat),
                ..Default::default()
            }];
            let (_, checks) = vat_figures(&CompanyProfile::default(), &inp, &BTreeMap::new(), false);
            let find = |code: &str| checks.iter().find(|c| c.code == code);
            assert_eq!(find("late_supplies").unwrap().severity, if over { "warning" } else { "info" });
            assert_eq!(find("correction_needs_voluntary_disclosure").is_some(), over);
        }
    }

    #[test]
    fn late_sales_and_rows_move_boxes_together() {
        let row = |id: &str, amount: i32, vat: i32| Correction {
            period: "2026-01-01".into(),
            box_id: id.into(),
            amount: amount.into(),
            vat: vat.into(),
            ..Default::default()
        };
        let checks = |category: &str, rows: Vec<Correction>, disclosed: bool| {
            let mut inp = late_sale(category);
            inp.corrections = rows;
            inp.disclosed = disclosed.then(|| "2026-01-01".into()).into_iter().collect();
            let (_, checks) = vat_figures(&CompanyProfile::default(), &inp, &BTreeMap::new(), false);
            let warned = checks.iter().find(|c| c.code == "late_supplies").unwrap().severity == "warning";
            (warned, checks.iter().any(|c| c.code == "correction_no_tax_difference"))
        };
        for (category, rows, disclosed, required) in [
            ("E", vec![], false, true),
            ("Z", vec![], false, true),
            ("O", vec![], false, false),
            ("Z", vec![row("5", -100000, 0)], false, true),
            ("E", vec![row("5", -100000, 0)], true, false),
            ("S", vec![row("1a", -100000, -5000)], false, true),
            ("S", vec![row("1b", -100000, -5000)], true, false),
            ("Z", vec![row("1a", 100, 5)], false, false),
        ] {
            let blocks = required && !rows.is_empty();
            assert_eq!(checks(category, rows, disclosed), (required, blocks), "{category}");
        }
        // A sale is off exactly when a disclosure holds it: else it is declared nowhere, or twice.
        assert_eq!(checks("S", vec![], false), (false, false));
        assert_eq!(checks("S", vec![row("1b", -100000, -5000)], false), (true, false));
        assert_eq!(checks("S", vec![], true), (true, false));
    }

    /// Tax Procedures Executive Regulation Art. 10(1): corrected by 1,000 in a filed return, a return takes 9,000 more; a
    /// fils above goes to a disclosure, as 12,000 does. A lowering, before or now, never makes room.
    #[test]
    fn errors_of_one_return_add_up_to_the_limit() {
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        for (net, before, over) in [
            ("9000", "1000", false),
            ("9000.01", "1000", true),
            ("12000", "-5000", true),
            ("-10000", "1000", false),
            ("-10000.01", "0", true),
        ] {
            assert_eq!(over_limit(d(net), d(before)), over, "{net} after {before}");
        }
    }

    /// B097: a supplier credit note lowers what the thresholds count, once; goods under a customs suspension count when
    /// released, not when they arrive (Executive Regulation Art. 47(1)).
    #[test]
    fn threshold_purchases_net_credit_notes_and_count_imports_when_released() {
        let buy = |treatment: &str, customs: &str, net: &str, credit_note: bool, customs_release: bool| {
            let now = OffsetDateTime::now_utc();
            StoredExpense {
                id: Uuid::now_v7(),
                data: expenses::ExpenseData {
                    date: "2026-05-10".into(),
                    currency: "AED".into(),
                    treatment: treatment.into(),
                    customs: customs.into(),
                    net_amount: net.parse().unwrap(),
                    credit_note,
                    customs_release,
                    ..Default::default()
                },
                attachment_type: None,
                approval: None,
                ever_booked: true,
                submitted_by: None,
                decision: None,
                imported: None,
                created_at: now,
                updated_at: now,
                deferral: None,
                rules_from: None,
            }
        };
        let month = month_index(date!(2026 - 05 - 10));
        let of = |list: &[StoredExpense]| {
            let t = Thresholds::of(&[], list, &[], false);
            (t.supplies.get(&month).copied().unwrap_or_default(), t.expenses.get(&month).copied().unwrap_or_default())
        };
        let services = buy("reverse_charge", "reverse_charge", "200000", false, false);
        let credited = buy("reverse_charge", "reverse_charge", "200000", true, false);
        assert_eq!(of(&[services, credited]), (Decimal::ZERO, Decimal::ZERO), "credited in full: nothing");
        let standard = buy("standard", "reverse_charge", "1000", false, false);
        let returned = buy("standard", "reverse_charge", "400", true, false);
        assert_eq!(of(&[standard, returned]), (Decimal::ZERO, "600.00".parse().unwrap()));
        let suspended = buy("import_goods", "suspended", "300000", false, false);
        assert_eq!(of(std::slice::from_ref(&suspended)), (Decimal::ZERO, Decimal::ZERO), "not imported yet");
        let released = buy("import_goods", "paid_at_customs", "300000", false, true);
        let value: Decimal = "300000.00".parse().unwrap();
        assert_eq!(of(&[suspended, released]), (value, value));
    }

    /// B097: the Exempt Person's application, 90 Business Days after the Tax Period (FTA Decision 15/2026 Art. 2-3).
    #[test]
    fn exempt_person_application_deadline() {
        let mut p = corporate_tax::Profile { exempt: true, ..Default::default() };
        let end = date!(2026 - 12 - 31);
        assert_eq!(exemption_deadline(&p, end, &Holidays::default()), None, "no category");
        p.exemption = Some(corporate_tax::Exemption { category: "f".into(), ..Default::default() });
        // Monday to Friday only: 6 May 2027; New Year's Day (a Friday) a holiday: 7 May.
        assert_eq!(exemption_deadline(&p, end, &Holidays::default()), Some((end, date!(2027 - 05 - 06))));
        let new_year = Holidays::of([date!(2027 - 01 - 01)]);
        assert_eq!(exemption_deadline(&p, end, &new_year), Some((end, date!(2027 - 05 - 07))));
        p.exemption.as_mut().unwrap().applied_on = Some("2027-02-01".into());
        assert_eq!(exemption_deadline(&p, end, &Holidays::default()), None, "applied");
        p.exemption = Some(corporate_tax::Exemption { category: "a".into(), ..Default::default() });
        assert_eq!(exemption_deadline(&p, end, &Holidays::default()), None, "a government entity does not apply");
        // The reminder is about the year just ended until its deadline (6 May 2027), then the current one; never a
        // year before the first Tax Period.
        let mut cal = settings(3, date!(2026 - 01 - 01), 12);
        let on = |cal: &Settings, d: Date| exemption_period_end(cal, d, &Holidays::default());
        assert_eq!(on(&cal, date!(2026 - 12 - 14)), date!(2026 - 12 - 31));
        assert_eq!(on(&cal, date!(2027 - 05 - 06)), date!(2026 - 12 - 31));
        assert_eq!(on(&cal, date!(2027 - 05 - 07)), date!(2027 - 12 - 31));
        cal.ct_first = Some((date!(2027 - 01 - 01), date!(2027 - 12 - 31)));
        assert_eq!(on(&cal, date!(2027 - 02 - 01)), date!(2027 - 12 - 31));
    }

    #[test]
    fn csv_cells_are_quoted_and_safe() {
        assert_eq!(csv_cell(&json!("=HYPERLINK(1)")), "\"'=HYPERLINK(1)\"");
        assert_eq!(csv_cell(&json!("-12.50")), "\"-12.50\"");
        assert_eq!(csv_cell(&json!("-0.00")), "\"0.00\"");
        assert_eq!(csv_cell(&json!("a\"b")), "\"a\"\"b\"");
    }
}
