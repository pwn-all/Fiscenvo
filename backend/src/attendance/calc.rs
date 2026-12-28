//! Time and attendance arithmetic, without storage: a day's plan from the schedule and the calendar
//! exceptions, worked time from punches, a day's and a month's figures, leave entitlements and overtime pay.
//! Legal sources are cited where each rule is applied; docs/ATTENDANCE.md lists them with what was verified.
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use time::{Date, Duration, OffsetDateTime, Time, UtcOffset};
use uuid::Uuid;

use crate::calc::round2;
use crate::validate as v;

/// Gulf Standard Time, all year (no daylight saving): every working day is a UAE calendar day.
pub const UAE: UtcOffset = time::macros::offset!(+4);
/// A shift open longer than this was not clocked out: no legal working day is longer (8 normal hours, at
/// most 2 of overtime, breaks).
pub const FORGOTTEN_AFTER: Duration = Duration::hours(16);

// ---------------------------------------------------------------------------
// Schedules and calendar exceptions
// ---------------------------------------------------------------------------

/// A working day of a schedule. `end` at or before `start` ends the next day (a night shift).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Hours {
    pub start: String,
    pub end: String,
    /// Unpaid rest during the day, not working time (Decree-Law 33/2021 Art. 18).
    pub break_minutes: u32,
}

pub fn parse_time(s: &str) -> Option<Time> {
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    Time::from_hms(h.parse().ok()?, m.parse().ok()?, 0).ok()
}

impl Hours {
    /// Start and end on `date`, in UAE time.
    pub fn span(&self, date: Date) -> Option<(OffsetDateTime, OffsetDateTime)> {
        let (s, e) = (parse_time(&self.start)?, parse_time(&self.end)?);
        let start = date.with_time(s).assume_offset(UAE);
        let mut end = date.with_time(e).assume_offset(UAE);
        if end <= start {
            end += Duration::days(1);
        }
        Some((start, end))
    }

    /// Normal working minutes: start to end less the break.
    pub fn normal(&self) -> u32 {
        self.span(Date::MIN.next_day().expect("a day"))
            .map_or(0, |(s, e)| minutes(e - s).saturating_sub(self.break_minutes))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Schedule {
    pub id: Uuid,
    pub name: String,
    /// Monday first; `None` is a rest day.
    pub days: [Option<Hours>; 7],
    /// Rotating shifts: the night-work premium does not apply to shift workers (Decree-Law Art. 19(3)).
    pub shifts: bool,
}

impl Schedule {
    pub fn hours(&self, date: Date) -> Option<&Hours> {
        self.days[usize::from(date.weekday().number_days_from_monday())].as_ref()
    }

    /// Normal minutes of an average working day: the hourly wage divides the daily wage by it.
    pub fn daily_normal(&self) -> u32 {
        let days: Vec<u32> = self.days.iter().flatten().map(Hours::normal).filter(|m| *m > 0).collect();
        if days.is_empty() { 8 * 60 } else { days.iter().sum::<u32>() / days.len() as u32 }
    }

    pub fn weekly_normal(&self) -> u32 {
        self.days.iter().flatten().map(Hours::normal).sum()
    }
}

pub const EXCEPTION_KINDS: [&str; 5] = ["holiday", "day_off", "short_day", "ramadan", "event"];

/// A change to the schedules for a date range, for everyone or for chosen employees.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Exception {
    pub id: Uuid,
    /// `holiday` (a public holiday), `day_off`, `short_day`, `ramadan` or `event`.
    pub kind: String,
    pub name: String,
    pub from: String,
    pub to: String,
    /// Empty: the whole company.
    pub employees: Vec<Uuid>,
    /// `short_day`: the day's normal hours; `ramadan`: hours less per day (at least 2).
    pub hours: Option<Decimal>,
    /// `event`: its time on each day of the range.
    pub start: Option<String>,
    pub end: Option<String>,
    /// `event`: required on top of the normal day (so worked, it is overtime); otherwise inside it.
    pub extra: bool,
}

impl Exception {
    fn covers(&self, employee: Uuid, date: Date) -> bool {
        let inside = matches!((v::parse_date(&self.from), v::parse_date(&self.to)), (Some(f), Some(t)) if f <= date && date <= t);
        inside && (self.employees.is_empty() || self.employees.contains(&employee))
    }

    fn hours_minutes(&self) -> Option<u32> {
        self.hours.and_then(|h| (h * Decimal::from(60)).round().to_u32())
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Event {
    pub name: String,
    pub start: String,
    pub end: String,
    pub extra: bool,
}

/// What a day asks of an employee.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DayPlan {
    #[serde(skip)]
    pub date: Date,
    /// `work`, `rest` (the weekly rest day), `holiday` or `day_off`.
    pub kind: &'static str,
    #[serde(with = "time::serde::rfc3339::option")]
    pub start: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub end: Option<OffsetDateTime>,
    /// The break taken off a long day without a clocked one, also on a rest day or a holiday somebody works.
    pub break_minutes: u32,
    /// Normal working minutes: beyond them is overtime.
    pub normal: u32,
    /// Normal minutes plus events required on top.
    pub required: u32,
    /// The holiday's or exception's name.
    pub label: Option<String>,
    /// A short day or a Ramadan day.
    pub reduced: bool,
    pub events: Vec<Event>,
}

/// Resolves a day: the schedule's weekday, then a holiday or a day off (no work), then a short day or the
/// Ramadan reduction (the lowest normal hours win; the day ends earlier by the difference), then events.
pub fn plan(schedule: Option<&Schedule>, exceptions: &[Exception], employee: Uuid, date: Date) -> DayPlan {
    let hours = schedule.and_then(|s| s.hours(date)).filter(|h| h.normal() > 0);
    let span = hours.and_then(|h| h.span(date));
    // A day without hours has the schedule's usual break, should somebody work it: the middle one of its days.
    let usual = || {
        let days = schedule.iter().flat_map(|s| s.days.iter().flatten()).filter(|h| h.normal() > 0);
        let mut breaks: Vec<u32> = days.map(|h| h.break_minutes).collect();
        breaks.sort_unstable();
        breaks.get(breaks.len().saturating_sub(1) / 2).copied().unwrap_or(0)
    };
    let mut p = DayPlan {
        date,
        kind: if hours.is_some() { "work" } else { "rest" },
        start: span.map(|s| s.0),
        end: span.map(|s| s.1),
        break_minutes: hours.map_or_else(usual, |h| h.break_minutes),
        normal: hours.map_or(0, Hours::normal),
        required: 0,
        label: None,
        reduced: false,
        events: Vec::new(),
    };
    let here: Vec<&Exception> = exceptions.iter().filter(|x| x.covers(employee, date)).collect();
    let first = |kind: &str| here.iter().find(|x| x.kind == kind);
    if let Some(x) = first("holiday").or_else(|| first("day_off")) {
        p.kind = if x.kind == "holiday" { "holiday" } else { "day_off" };
        (p.start, p.end, p.normal, p.label) = (None, None, 0, Some(x.name.clone()));
    } else if p.kind == "work" {
        let normal = p.normal;
        let reduced = here
            .iter()
            .filter_map(|x| match x.kind.as_str() {
                "short_day" => x.hours_minutes(),
                // Executive Regulation (Cabinet Resolution 1/2022) Art. 15(2): two hours less a day in Ramadan.
                "ramadan" => Some(normal.saturating_sub(x.hours_minutes().unwrap_or(120).max(120))),
                _ => None,
            })
            .min();
        if let Some(r) = reduced.filter(|r| *r < normal) {
            p.normal = r;
            p.end = p.end.map(|e| e - Duration::minutes(i64::from(normal - r)));
            p.reduced = true;
            p.label = here.iter().find(|x| x.kind == "short_day" || x.kind == "ramadan").map(|x| x.name.clone());
        }
    }
    let mut extra = 0;
    for x in here.iter().filter(|x| x.kind == "event") {
        let (Some(s), Some(e)) = (x.start.clone(), x.end.clone()) else { continue };
        if x.extra {
            extra += Hours { start: s.clone(), end: e.clone(), break_minutes: 0 }.normal();
        }
        p.events.push(Event { name: x.name.clone(), start: s, end: e, extra: x.extra });
    }
    p.required = p.normal + extra;
    p
}

// ---------------------------------------------------------------------------
// Punches
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PunchKind {
    In,
    BreakStart,
    BreakEnd,
    Out,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Punch {
    pub kind: PunchKind,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// `app` (the employee), `api`, `manager` (a correction), `request` (an approved edit request) or `auto`
    /// (a forgotten clock-out closed at the planned end).
    #[serde(default)]
    pub source: String,
    /// The employee's own note, e.g. where they work today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The network the punch came from, as a prefix (IPv4 /24, IPv6 /48), when the company records it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
}

/// What a shift's punches leave the employee in: `in`, `break` or `out`.
pub fn state(punches: &[Punch]) -> &'static str {
    match punches.last().map(|p| p.kind) {
        Some(PunchKind::In | PunchKind::BreakEnd) => "in",
        Some(PunchKind::BreakStart) => "break",
        _ => "out",
    }
}

/// Punches must run in, (break start, break end)…, out, in time order, within 24 hours. A shift without the
/// out punch is open. Returns whether it is open.
pub fn check(punches: &[Punch]) -> Result<bool, &'static str> {
    use PunchKind::*;
    let Some(first) = punches.first() else { return Err("required") };
    if first.kind != In {
        return Err("invalid_order");
    }
    for w in punches.windows(2) {
        let ok = matches!((w[0].kind, w[1].kind), (In | BreakEnd, BreakStart | Out) | (BreakStart, BreakEnd));
        if !ok {
            return Err("invalid_order");
        }
        if w[1].at < w[0].at {
            return Err("not_chronological");
        }
    }
    if punches.last().expect("not empty").at - first.at > Duration::hours(24) {
        return Err("too_long");
    }
    Ok(punches.last().expect("not empty").kind != Out)
}

/// Worked intervals (in to out, without breaks); an open shift counts until `until`.
pub fn intervals(punches: &[Punch], until: OffsetDateTime) -> Vec<(OffsetDateTime, OffsetDateTime)> {
    let mut out = Vec::new();
    let mut from: Option<OffsetDateTime> = None;
    for p in punches {
        match p.kind {
            PunchKind::In | PunchKind::BreakEnd => from = Some(p.at),
            PunchKind::BreakStart | PunchKind::Out => {
                if let Some(f) = from.take() {
                    out.push((f, p.at));
                }
            }
        }
    }
    if let Some(f) = from.filter(|f| *f < until) {
        out.push((f, until));
    }
    out
}

pub fn minutes(d: Duration) -> u32 {
    u32::try_from(d.whole_minutes()).unwrap_or(0)
}

fn breaks(punches: &[Punch]) -> u32 {
    punches.windows(2).filter(|w| w[0].kind == PunchKind::BreakStart).map(|w| minutes(w[1].at - w[0].at)).sum()
}

/// Minutes of `(from, to)` between 22:00 and 04:00 UAE time (Decree-Law Art. 19(3)).
fn night(from: OffsetDateTime, to: OffsetDateTime) -> u32 {
    let mut total = 0;
    let mut day = from.to_offset(UAE).date().previous_day().expect("a day");
    while day <= to.to_offset(UAE).date() {
        let start = day.with_time(time::macros::time!(22:00)).assume_offset(UAE);
        let end = start + Duration::hours(6);
        if from.max(start) < to.min(end) {
            total += minutes(to.min(end) - from.max(start));
        }
        day = day.next_day().expect("a day");
    }
    total
}

// ---------------------------------------------------------------------------
// A day's figures
// ---------------------------------------------------------------------------

/// How an approved leave day is paid.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Pay {
    Full,
    Half,
    Unpaid,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LeaveDay {
    pub kind: String,
    pub pay: Pay,
}

impl LeaveDay {
    /// Leave taken without pay, whatever it is called (sick days past the paid ones are not).
    pub fn without_pay(&self) -> bool {
        self.pay == Pay::Unpaid && ["unpaid", "other"].contains(&self.kind.as_str())
    }
}

/// A shift as the day's figures need it.
pub struct ShiftIn<'a> {
    pub punches: &'a [Punch],
    /// Open on a day that has ended: the clock-out was forgotten.
    pub forgotten: bool,
    pub pending: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct DayLine {
    pub date: String,
    pub kind: String,
    pub label: Option<String>,
    /// Required minutes (normal plus required events).
    pub expected: u32,
    pub worked: u32,
    /// Overtime on a working day or a day off, outside 22:00–04:00.
    pub overtime: u32,
    /// Overtime between 22:00 and 04:00.
    pub night: u32,
    /// Work on the weekly rest day.
    pub rest_day: u32,
    /// Work on a public holiday.
    pub holiday: u32,
    pub late: u32,
    pub early: u32,
    pub absent: bool,
    pub leave: Option<String>,
    pub leave_pay: Option<Pay>,
    pub missing_out: bool,
    pub pending: bool,
    pub first_in: Option<String>,
    pub last_out: Option<String>,
}

pub struct DayRules {
    pub grace_minutes: u32,
    /// Shift workers have no night premium (Decree-Law Art. 19(3)).
    pub shifts: bool,
}

/// Where a forgotten shift is taken to end: the planned end, never before its last punch. A planned end more
/// than `FORGOTTEN_AFTER` after the clock-in (a clock-in after midnight on a night shift's day plans the next
/// night) is not that shift's: it ends at its last punch, and a manager corrects it.
pub fn forgotten_end(plan: &DayPlan, first: OffsetDateTime, last: OffsetDateTime) -> OffsetDateTime {
    plan.end.filter(|e| *e - first <= FORGOTTEN_AFTER).unwrap_or(last).max(last)
}

/// A day's figures. `now` ends a running shift; a forgotten one counts to `forgotten_end` and is flagged,
/// never absent. Overlapping shifts count their common time once. Without a clocked break, the schedule's break is taken off a day of more than
/// 5 hours worked (Decree-Law Art. 18: no more than 5 consecutive hours without breaks, which are not working
/// time).
pub fn day(
    plan: &DayPlan,
    shifts: &[ShiftIn],
    leave: Option<&LeaveDay>,
    rules: &DayRules,
    now: OffsetDateTime,
) -> DayLine {
    let mut ivs = Vec::new();
    let mut clocked_breaks = 0;
    let mut line = DayLine {
        date: plan.date.to_string(),
        kind: plan.kind.into(),
        label: plan.label.clone(),
        expected: if leave.is_some() { 0 } else { plan.required },
        leave: leave.map(|l| l.kind.clone()),
        leave_pay: leave.map(|l| l.pay),
        ..Default::default()
    };
    for s in shifts {
        let until = match (s.forgotten, s.punches.first(), s.punches.last()) {
            (true, Some(first), Some(last)) => forgotten_end(plan, first.at, last.at),
            _ => now,
        };
        ivs.extend(intervals(s.punches, until));
        clocked_breaks += breaks(s.punches);
        line.missing_out |= s.forgotten;
        line.pending |= s.pending;
    }
    ivs.sort();
    let ivs = ivs.into_iter().fold(Vec::<(OffsetDateTime, OffsetDateTime)>::new(), |mut merged, (a, b)| {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
        merged
    });
    let span: u32 = ivs.iter().map(|(a, b)| minutes(*b - *a)).sum();
    let auto_break = if clocked_breaks == 0 && span > 5 * 60 { plan.break_minutes.min(span) } else { 0 };
    let worked = span - auto_break;
    line.worked = worked;
    line.first_in = ivs.first().map(|i| crate::rfc3339(i.0));
    line.last_out =
        ivs.last().filter(|_| shifts.iter().all(|s| state(s.punches) == "out")).map(|i| crate::rfc3339(i.1));
    match plan.kind {
        // Decree-Law Art. 19(4) and Art. 28(2): work on the rest day or a public holiday has its own premium.
        "rest" => line.rest_day = worked,
        "holiday" => line.holiday = worked,
        _ => {
            let normal = if leave.is_some() { 0 } else { plan.normal };
            let over = worked.saturating_sub(normal);
            // The overtime is the last minutes worked: find how many of them fall at night.
            let mut left = over;
            let mut at_night = 0;
            for (a, b) in ivs.iter().rev() {
                if left == 0 {
                    break;
                }
                let take = left.min(minutes(*b - *a));
                at_night += night(*b - Duration::minutes(i64::from(take)), *b);
                left -= take;
            }
            let at_night = if rules.shifts { 0 } else { at_night.min(over) };
            (line.overtime, line.night) = (over - at_night, at_night);
        }
    }
    if plan.kind == "work" && leave.is_none() {
        let past = plan.end.is_some_and(|e| e <= now) || plan.date < now.to_offset(UAE).date();
        line.absent = worked == 0 && plan.required > 0 && past && !line.pending && !line.missing_out;
        if let (Some(start), Some(first)) = (plan.start, ivs.first()) {
            let late = minutes(first.0 - start);
            line.late = if late > rules.grace_minutes { late } else { 0 };
        }
        if let (Some(end), Some(last), true) = (plan.end, ivs.last(), line.last_out.is_some()) {
            line.early = minutes(end - last.1);
        }
    }
    line
}

/// A period's totals, in minutes and days.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Totals {
    pub expected: u32,
    pub worked: u32,
    pub overtime: u32,
    pub night: u32,
    pub rest_day: u32,
    pub holiday: u32,
    pub late: u32,
    pub early: u32,
    pub absent_days: u32,
    pub paid_leave_days: u32,
    pub half_pay_days: u32,
    pub unpaid_leave_days: u32,
    pub missing_out: u32,
    pub pending: u32,
    /// Days with more than 2 hours of overtime (Decree-Law Art. 19(1)).
    pub over_daily_cap: u32,
    /// Normal minutes of the schedule's average working day, for the hourly wage.
    pub daily_normal: u32,
}

pub fn totals(days: &[DayLine], daily_normal: u32) -> Totals {
    let mut t = Totals { daily_normal, ..Default::default() };
    for d in days {
        t.expected += d.expected;
        t.worked += d.worked;
        t.overtime += d.overtime;
        t.night += d.night;
        t.rest_day += d.rest_day;
        t.holiday += d.holiday;
        t.late += d.late;
        t.early += d.early;
        t.absent_days += u32::from(d.absent);
        match d.leave_pay {
            Some(Pay::Full) => t.paid_leave_days += 1,
            Some(Pay::Half) => t.half_pay_days += 1,
            Some(Pay::Unpaid) => t.unpaid_leave_days += 1,
            None => {}
        }
        t.missing_out += u32::from(d.missing_out);
        t.pending += u32::from(d.pending);
        t.over_daily_cap += u32::from(d.overtime + d.night > 120);
    }
    t
}

// ---------------------------------------------------------------------------
// Overtime pay (payroll only)
// ---------------------------------------------------------------------------

/// Overtime premiums as multiples of the hourly wage, and the wage they apply to. The company may pay more
/// than the law's minimum, never less (`MINIMUM`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Rates {
    pub overtime: Decimal,
    pub night: Decimal,
    pub rest_day: Decimal,
    pub holiday: Decimal,
    /// `basic` (the law's wage for overtime, and for the increase on a rest day or a public holiday) or `fixed` (basic plus
    /// fixed allowances: more generous).
    pub basis: String,
    /// Work on a rest day or a public holiday is paid (`true`) or given back as another day off (`false`).
    pub pay_rest_days: bool,
}

/// Decree-Law 33/2021 Art. 19(2) +25%, Art. 19(3) night +50%, Art. 19(4) rest day +50%, Art. 28(2) public
/// holiday +50%, each increase on the basic wage (`overtime_pay`).
pub fn minimum() -> Rates {
    Rates {
        overtime: Decimal::new(125, 2),
        night: Decimal::new(150, 2),
        rest_day: Decimal::new(150, 2),
        holiday: Decimal::new(150, 2),
        basis: "basic".into(),
        pay_rest_days: true,
    }
}

impl Default for Rates {
    fn default() -> Self {
        minimum()
    }
}

/// Overtime pay for a period's minutes. Overtime-exempt employees get none. The hourly wage is the monthly wage over 30
/// days (Decree-Law Art. 67: a month is 30 days), over the normal hours of the schedule's working day. The law has no
/// formula; basic ÷ 30 ÷ 8 is common practice. Work on a rest day or a public holiday not given back is worth the wage of
/// that day, a normal working day's, allowances included (Arts. 1, 19(4), 28(2)), and the increase on the basic wage:
/// overtime alone is on the basic wage throughout (Art. 19(2)-(3)).
pub fn overtime_pay(t: &Totals, rates: &Rates, basic: Decimal, fixed: Decimal, exempt: bool) -> Decimal {
    if exempt {
        return round2(Decimal::ZERO);
    }
    let wage = if rates.basis == "fixed" { fixed } else { basic };
    let of = |minutes: u32, rate: Decimal| Decimal::from(minutes) * rate;
    let mut pay = wage * (of(t.overtime, rates.overtime) + of(t.night, rates.night));
    if rates.pay_rest_days {
        let one = Decimal::ONE;
        pay += fixed * Decimal::from(t.rest_day + t.holiday)
            + wage * (of(t.rest_day, rates.rest_day - one) + of(t.holiday, rates.holiday - one));
    }
    // Divided once, last: thirds of an hour's wage cut off before that can lose a fils.
    round2(pay / Decimal::from(30 * u64::from(t.daily_normal.max(1))))
}

// ---------------------------------------------------------------------------
// Leave
// ---------------------------------------------------------------------------

/// Decree-Law Arts. 29–33. Hajj, marriage and Umrah leave are not in the Decree-Law: use `other` (paid or not,
/// as agreed) or `unpaid`.
pub const LEAVE_KINDS: [&str; 9] =
    ["annual", "sick", "maternity", "parental", "bereavement", "study", "national_service", "unpaid", "other"];

/// Completed months between two dates (`to` inclusive of its day).
fn months_between(from: Date, to: Date) -> i32 {
    let mut m = (to.year() - from.year()) * 12 + i32::from(u8::from(to.month())) - i32::from(u8::from(from.month()));
    if to.day() < from.day() {
        m -= 1;
    }
    m.max(0)
}

/// Annual leave accrued from `joining` to `as_of` (Decree-Law Art. 29(1)): nothing in the first six months,
/// then what was earned since joining (`annual_earned`).
pub fn annual_accrued(joining: Date, as_of: Date, unpaid_days: u32, year: Decimal) -> Decimal {
    let (months, _) = leave_service(joining, as_of, unpaid_days);
    if months < 6 { Decimal::ZERO } else { annual_earned(joining, as_of, unpaid_days, year) }
}

/// Completed months and days from `joining` to `as_of`, less the unpaid days.
fn leave_service(joining: Date, as_of: Date, unpaid_days: u32) -> (i32, i64) {
    let end = as_of - Duration::days(i64::from(unpaid_days));
    if end < joining {
        return (0, 0);
    }
    (months_between(joining, end.next_day().expect("a day")), (end - joining).whole_days() + 1)
}

/// Annual leave earned from `joining` to `as_of`: two days for each month of service in the first year (Decree-Law
/// Art. 29(1)(b)), then 30 days a year, the last part-year pro rata. A year of service is 365 days, as for the gratuity
/// (`payroll::gratuity`), also when they include 29 February. The days of the first six months are owed before
/// they can be taken, which the provision counts (IAS 19.13(a), 19.15). Unpaid leave is not service (Art. 33(2)); unpaid absence is treated alike (as Art. 51(4) does for the
/// gratuity: the law has no express rule for leave). `year`: the days a full year earns (`annual_days`).
pub fn annual_earned(joining: Date, as_of: Date, unpaid_days: u32, year: Decimal) -> Decimal {
    let (months, days) = leave_service(joining, as_of, unpaid_days);
    if days < 365 {
        return round2(Decimal::from(2 * months) * year / Decimal::from(30));
    }
    round2(year * Decimal::from(days) / Decimal::from(365))
}

/// The annual leave days of a year: 30, and for a part-time worker of `hours` a week those times their share of the
/// `full_time` week, part of a day counted as a day, never below five (Executive Regulation, Cabinet Resolution No. 1 of
/// 2022, Art. 18). The hours are multiplied before they are divided: a rounded share would make a day of nothing.
// shortcut: leave taken in part days still uses whole days of the balance; count its hours once half days are kept.
pub fn annual_days(hours: Option<Decimal>, full_time: Decimal) -> Decimal {
    let full = Decimal::from(30);
    hours.map_or(full, |h| (full * h / full_time).ceil().max(Decimal::from(5)).min(full))
}

/// The service year (from the joining anniversary) a date falls in, from 0.
pub fn service_year(joining: Date, date: Date) -> i32 {
    months_between(joining, date) / 12
}

/// Pay of the `nth` sick day (from 1) after probation in a service year (Decree-Law Art. 31(3)): 15 days
/// full, 30 half, then unpaid (90 days a year at most). Sick days during probation are unpaid and not counted
/// here (Art. 31(2)). The law does not say which "year": the service year is used.
pub fn sick_pay(nth: u32) -> Pay {
    match nth {
        1..=15 => Pay::Full,
        16..=45 => Pay::Half,
        _ => Pay::Unpaid,
    }
}

/// Pay of the `nth` day of maternity leave (Decree-Law Art. 30(1)): 45 days full, 15 half; further leave
/// for illness of the mother or child is unpaid (Art. 30(2)).
pub fn maternity_pay(nth: u32) -> Pay {
    match nth {
        1..=45 => Pay::Full,
        46..=60 => Pay::Half,
        _ => Pay::Unpaid,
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

    fn office() -> Schedule {
        let h = || Some(Hours { start: "08:00".into(), end: "17:00".into(), break_minutes: 60 });
        // Monday to Friday, 8 hours a day after a one-hour break; Saturday and Sunday off.
        Schedule { id: Uuid::nil(), name: "Office".into(), days: [h(), h(), h(), h(), h(), None, None], shifts: false }
    }

    fn exc(kind: &str, from: &str, to: &str) -> Exception {
        Exception {
            id: Uuid::now_v7(),
            kind: kind.into(),
            name: kind.into(),
            from: from.into(),
            to: to.into(),
            ..Default::default()
        }
    }

    fn p(kind: PunchKind, at: OffsetDateTime) -> Punch {
        Punch { kind, at, source: "app".into(), note: None, network: None }
    }

    #[test]
    fn a_day_resolves_holidays_short_days_and_ramadan() {
        let s = office();
        let who = Uuid::now_v7();
        let monday = date!(2027 - 03 - 01);
        let plain = plan(Some(&s), &[], who, monday);
        assert_eq!((plain.kind, plain.normal, plain.required), ("work", 480, 480));
        assert_eq!(plan(Some(&s), &[], who, date!(2027 - 03 - 06)).kind, "rest", "Saturday");

        let holiday = exc("holiday", "2027-03-01", "2027-03-01");
        let h = plan(Some(&s), std::slice::from_ref(&holiday), who, monday);
        assert_eq!((h.kind, h.normal, h.label.as_deref()), ("holiday", 0, Some("holiday")));

        let mut short = exc("short_day", "2027-03-01", "2027-03-01");
        short.hours = Some(d("5"));
        let sd = plan(Some(&s), &[short.clone()], who, monday);
        assert_eq!((sd.normal, sd.end), (300, Some(datetime!(2027-03-01 14:00 +4))));

        // Ramadan: two hours less (Executive Regulation Art. 15(2)); a short day inside Ramadan takes the lower.
        let ramadan = exc("ramadan", "2027-02-08", "2027-03-09");
        let r = plan(Some(&s), std::slice::from_ref(&ramadan), who, monday);
        assert_eq!((r.normal, r.end, r.reduced), (360, Some(datetime!(2027-03-01 15:00 +4)), true));
        assert_eq!(plan(Some(&s), &[ramadan.clone(), short], who, monday).normal, 300);
        let mut less = ramadan.clone();
        less.hours = Some(d("1"));
        assert_eq!(plan(Some(&s), &[less], who, monday).normal, 360, "never less than the law's two hours");
        // A holiday beats Ramadan; an exception for someone else does not apply.
        assert_eq!(plan(Some(&s), &[ramadan, holiday.clone()], who, monday).kind, "holiday");
        let mut theirs = holiday;
        theirs.employees = vec![Uuid::now_v7()];
        assert_eq!(plan(Some(&s), &[theirs], who, monday).kind, "work");

        // A training on top of the day is required time; a meeting inside it is not.
        let mut training = exc("event", "2027-03-01", "2027-03-01");
        (training.start, training.end, training.extra) = (Some("17:00".into()), Some("19:00".into()), true);
        let mut meeting = exc("event", "2027-03-01", "2027-03-01");
        (meeting.start, meeting.end) = (Some("10:00".into()), Some("11:00".into()));
        let e = plan(Some(&s), &[training, meeting], who, monday);
        assert_eq!((e.normal, e.required, e.events.len()), (480, 600, 2));
    }

    #[test]
    fn punches_must_be_in_order() {
        let t = datetime!(2027-03-01 08:00 +4);
        let ok = [
            p(PunchKind::In, t),
            p(PunchKind::BreakStart, t + Duration::hours(4)),
            p(PunchKind::BreakEnd, t + Duration::hours(5)),
            p(PunchKind::Out, t + Duration::hours(9)),
        ];
        assert_eq!(check(&ok), Ok(false));
        assert_eq!(check(&ok[..3]), Ok(true), "open, back from the break");
        assert_eq!(state(&ok[..2]), "break");
        assert_eq!(check(&ok[1..]), Err("invalid_order"));
        assert_eq!(
            check(&[p(PunchKind::In, t), p(PunchKind::Out, t - Duration::minutes(1))]),
            Err("not_chronological")
        );
        assert_eq!(check(&[p(PunchKind::In, t), p(PunchKind::Out, t + Duration::hours(25))]), Err("too_long"));
        assert_eq!(check(&[]), Err("required"));
        let worked: u32 = intervals(&ok, t).iter().map(|(a, b)| minutes(*b - *a)).sum();
        assert_eq!(worked, 8 * 60);
    }

    fn rules() -> DayRules {
        DayRules { grace_minutes: 5, shifts: false }
    }

    #[test]
    fn a_day_counts_overtime_night_lateness_and_a_forgotten_clock_out() {
        let s = office();
        let who = Uuid::now_v7();
        let monday = date!(2027 - 03 - 01);
        let later = datetime!(2027-03-10 12:00 +4);
        let pl = plan(Some(&s), &[], who, monday);
        // 08:20 to 23:00 with a one-hour break: 13h40 worked, 5h40 over; 22:00–23:00 at night.
        let punches = [
            p(PunchKind::In, datetime!(2027-03-01 08:20 +4)),
            p(PunchKind::BreakStart, datetime!(2027-03-01 13:00 +4)),
            p(PunchKind::BreakEnd, datetime!(2027-03-01 14:00 +4)),
            p(PunchKind::Out, datetime!(2027-03-01 23:00 +4)),
        ];
        let l = day(&pl, &[ShiftIn { punches: &punches, forgotten: false, pending: false }], None, &rules(), later);
        assert_eq!((l.worked, l.overtime, l.night, l.late, l.early, l.absent), (820, 280, 60, 20, 0, false));
        let shift = DayRules { shifts: true, ..rules() };
        assert_eq!(
            day(&pl, &[ShiftIn { punches: &punches, forgotten: false, pending: false }], None, &shift, later).night,
            0
        );

        // No clocked break: the schedule's hour comes off a long day. Leaving at 16:00 is an hour early.
        let short =
            [p(PunchKind::In, datetime!(2027-03-01 08:00 +4)), p(PunchKind::Out, datetime!(2027-03-01 16:00 +4))];
        let l = day(&pl, &[ShiftIn { punches: &short, forgotten: false, pending: false }], None, &rules(), later);
        assert_eq!((l.worked, l.overtime, l.early, l.late), (420, 0, 60, 0));

        // Forgotten: counted to the planned end (17:00), flagged.
        let open = [p(PunchKind::In, datetime!(2027-03-01 08:00 +4))];
        let l = day(&pl, &[ShiftIn { punches: &open, forgotten: true, pending: false }], None, &rules(), later);
        assert_eq!((l.worked, l.missing_out, l.last_out), (480, true, None));

        // Nobody came: absent; on leave: not expected; on Saturday: rest-day work.
        assert!(day(&pl, &[], None, &rules(), later).absent);
        let leave = LeaveDay { kind: "annual".into(), pay: Pay::Full };
        let l = day(&pl, &[], Some(&leave), &rules(), later);
        assert_eq!((l.absent, l.expected, l.leave_pay), (false, 0, Some(Pay::Full)));
        let sat = plan(Some(&s), &[], who, date!(2027 - 03 - 06));
        let work =
            [p(PunchKind::In, datetime!(2027-03-06 09:00 +4)), p(PunchKind::Out, datetime!(2027-03-06 13:00 +4))];
        let l = day(&sat, &[ShiftIn { punches: &work, forgotten: false, pending: false }], None, &rules(), later);
        assert_eq!((l.rest_day, l.overtime), (240, 0));
        // Today, before the planned end: not absent yet.
        assert!(!day(&pl, &[], None, &rules(), datetime!(2027-03-01 09:00 +4)).absent);
    }

    /// 08:00 to 17:00 without a clocked break are 8 hours of work on any day: the hour's break is no working time (Art. 18).
    #[test]
    fn a_break_nobody_clocked_comes_off_every_kind_of_day() {
        let who = Uuid::now_v7();
        // Friday is a short day without a break: a rest day takes the usual hour, not Friday's.
        let mut s = office();
        s.days[4] = Some(Hours { start: "08:00".into(), end: "12:00".into(), break_minutes: 0 });
        let calendar = [exc("holiday", "2026-01-01", "2026-01-01"), exc("day_off", "2026-01-05", "2026-01-05")];
        let worked = |s: Option<&Schedule>, date: Date| {
            let at = |hour| date.with_hms(hour, 0, 0).unwrap().assume_offset(UAE);
            let punches = [p(PunchKind::In, at(8)), p(PunchKind::Out, at(17))];
            let shift = ShiftIn { punches: &punches, forgotten: false, pending: false };
            day(&plan(s, &calendar, who, date), &[shift], None, &rules(), at(18))
        };
        assert_eq!(worked(Some(&s), date!(2026 - 01 - 08)).worked, 480, "Thursday");
        assert_eq!(worked(Some(&s), date!(2026 - 01 - 10)).rest_day, 480, "Saturday");
        assert_eq!(worked(Some(&s), date!(2026 - 01 - 01)).holiday, 480, "a public holiday, a Thursday");
        assert_eq!(worked(Some(&s), date!(2026 - 01 - 05)).overtime, 480, "a day off, a Monday");
        assert_eq!(worked(None, date!(2026 - 01 - 10)).rest_day, 540, "no schedule, no break to take off");
    }

    #[test]
    fn overlapping_shifts_count_once_and_a_forgotten_night_shift_is_not_stretched() {
        let who = Uuid::now_v7();
        let later = datetime!(2027-03-10 12:00 +4);
        let pl = plan(Some(&office()), &[], who, date!(2027 - 03 - 01));
        let shift = |punches| ShiftIn { punches, forgotten: false, pending: false };
        let full =
            [p(PunchKind::In, datetime!(2027-03-01 08:00 +4)), p(PunchKind::Out, datetime!(2027-03-01 17:00 +4))];
        let l = day(&pl, &[shift(&full), shift(&full)], None, &rules(), later);
        assert_eq!((l.worked, l.overtime), (480, 0), "the same hours twice are worked once");
        // 08:00–17:00 and 16:00–18:00: ten hours on site, nine after the schedule's break, one over.
        let late =
            [p(PunchKind::In, datetime!(2027-03-01 16:00 +4)), p(PunchKind::Out, datetime!(2027-03-01 18:00 +4))];
        let l = day(&pl, &[shift(&full), shift(&late)], None, &rules(), later);
        assert_eq!((l.worked, l.overtime), (540, 60));

        // Nights 22:00–06:00. Clocked in at 00:30 on Tuesday and never out: Tuesday's plan ends on Wednesday
        // at 06:00, 29.5 hours later, so the shift counts nothing (flagged, not absent) until corrected.
        let n = || Some(Hours { start: "22:00".into(), end: "06:00".into(), break_minutes: 0 });
        let nights = Schedule { days: [n(), n(), n(), n(), n(), n(), n()], ..office() };
        let tuesday = plan(Some(&nights), &[], who, date!(2027 - 03 - 02));
        let open = [p(PunchKind::In, datetime!(2027-03-02 00:30 +4))];
        assert_eq!(forgotten_end(&tuesday, open[0].at, open[0].at), open[0].at);
        let l = day(&tuesday, &[ShiftIn { punches: &open, forgotten: true, pending: false }], None, &rules(), later);
        assert_eq!((l.worked, l.overtime, l.night, l.missing_out, l.absent), (0, 0, 0, true, false));
        // Clocked in at 21:50 for the night: the planned end the next morning is still its end.
        let evening = [p(PunchKind::In, datetime!(2027-03-02 21:50 +4))];
        assert_eq!(forgotten_end(&tuesday, evening[0].at, evening[0].at), datetime!(2027-03-03 06:00 +4));
    }

    /// Decree-Law Art. 19 applied to a basic wage of AED 6,000 with 3,000 of allowances and an 8-hour day: the basic hourly
    /// wage is 6,000 / 30 / 8 = 25. Two hours of overtime at +25% are 62.50; two night hours at +50% are 75.
    #[test]
    fn overtime_pay_follows_article_19() {
        let r = minimum();
        let t = |overtime, night, rest_day, holiday| Totals {
            overtime,
            night,
            rest_day,
            holiday,
            daily_normal: 480,
            ..Default::default()
        };
        assert_eq!(overtime_pay(&t(120, 0, 0, 0), &r, d("6000"), d("9000"), false), d("62.50"));
        assert_eq!(overtime_pay(&t(0, 120, 0, 0), &r, d("6000"), d("9000"), false), d("75.00"));
        // 4,150 / 240 × 2 × 1.5 is 51.875: half a fils goes up.
        assert_eq!(overtime_pay(&t(0, 120, 0, 0), &r, d("4150"), d("9000"), false), d("51.88"));
        // A rest day or a public holiday of eight hours: the day's wage, 9,000 / 30, and half the basic wage, 100.
        assert_eq!(overtime_pay(&t(0, 0, 480, 0), &r, d("6000"), d("9000"), false), d("400.00"));
        assert_eq!(overtime_pay(&t(0, 0, 0, 480), &r, d("6000"), d("9000"), false), d("400.00"));
        // Without allowances the day is the basic wage's: 200 and 100.
        assert_eq!(overtime_pay(&t(0, 0, 480, 0), &r, d("6000"), d("6000"), false), d("300.00"));
        // The company's own increase, 100%: 300 and 200.
        let double = Rates { rest_day: d("2"), ..minimum() };
        assert_eq!(overtime_pay(&t(0, 0, 480, 0), &double, d("6000"), d("9000"), false), d("500.00"));
        assert_eq!(overtime_pay(&t(120, 0, 0, 0), &r, d("6000"), d("9000"), true), d("0.00"), "exempt");
        let generous = Rates { basis: "fixed".into(), ..minimum() };
        assert_eq!(overtime_pay(&t(120, 0, 0, 0), &generous, d("6000"), d("9000"), false), d("93.75"));
        // On the allowances too, the rest day is 300 and 150.
        assert_eq!(overtime_pay(&t(0, 0, 480, 0), &generous, d("6000"), d("9000"), false), d("450.00"));
        let time_off = Rates { pay_rest_days: false, ..minimum() };
        assert_eq!(overtime_pay(&t(0, 0, 480, 480), &time_off, d("6000"), d("9000"), false), d("0.00"));
    }

    #[test]
    fn annual_leave_accrues_per_article_29() {
        let full = d("30");
        let join = date!(2026 - 01 - 15);
        assert_eq!(annual_accrued(join, date!(2026 - 07 - 13), 0, full), d("0"), "under six months");
        assert_eq!(annual_accrued(join, date!(2026 - 07 - 14), 0, full), d("12"), "six months: 2 days a month");
        assert_eq!(annual_accrued(join, date!(2026 - 12 - 31), 0, full), d("22"));
        assert_eq!(annual_accrued(join, date!(2027 - 01 - 14), 0, full), d("30.00"), "a full year");
        assert_eq!(annual_accrued(join, date!(2028 - 01 - 14), 0, full), d("60.00"), "two years");
        assert_eq!(
            annual_accrued(join, date!(2027 - 04 - 14), 0, full),
            d("37.40"),
            "the last part-year pro rata: 30 × 455 / 365"
        );
        assert_eq!(annual_accrued(join, date!(2027 - 01 - 14), 10, full), d("22"), "unpaid days are not service");
        // Joined 1 July: two days for each completed month are earned from the start, taken from six months on.
        let july = date!(2026 - 07 - 01);
        let both = |to| (annual_earned(july, to, 0, full), annual_accrued(july, to, 0, full));
        assert_eq!(both(date!(2026 - 07 - 30)), (d("0"), d("0")));
        assert_eq!(both(date!(2026 - 11 - 30)), (d("10"), d("0")));
        assert_eq!(both(date!(2026 - 12 - 31)), (d("12"), d("12")));
        assert_eq!(annual_earned(july, date!(2026 - 11 - 30), 0, d("15")), d("5.00"));
        assert_eq!(service_year(join, date!(2027 - 01 - 13)), 0);
        assert_eq!(service_year(join, date!(2027 - 01 - 14)), 0);
        assert_eq!(service_year(join, date!(2027 - 01 - 15)), 1);
        assert_eq!(service_year(date!(2024 - 02 - 29), date!(2025 - 02 - 28)), 0);
        assert_eq!(service_year(date!(2024 - 02 - 29), date!(2025 - 03 - 01)), 1);
        // Part time (Executive Regulation Art. 18): 20 of 40 hours, 15 days a year; never below five; part of a day
        // is a day.
        let year = |hours: &str, full: &str| annual_days(Some(d(hours)), d(full));
        let half = year("20", "40");
        assert_eq!(annual_accrued(join, date!(2027 - 01 - 14), 0, half), d("15.00"));
        assert_eq!(annual_accrued(join, date!(2026 - 07 - 14), 0, half), d("6.00"), "six months: one day a month");
        assert_eq!(annual_accrued(join, date!(2027 - 01 - 14), 0, year("4", "40")), d("5.00"));
        assert_eq!((year("18", "40"), year("8", "48")), (d("14"), d("5")));
        // 32 of 48 hours are 20 days exactly, a quarter of an hour more is a 21st; as many hours as full time, or more, 30.
        assert_eq!((year("32", "48"), year("32.25", "48")), (d("20"), d("21")));
        assert_eq!((year("48", "48"), year("50", "48"), annual_days(None, d("48"))), (d("30"), d("30"), d("30")));
        assert_eq!(annual_accrued(join, date!(2027 - 01 - 14), 0, year("32", "48")), d("20.00"));
        // 365 days of service are a year, also over 29 February: 1 January to 30 December 2028. A day less, or an unpaid
        // one, is eleven months.
        let leap = date!(2028 - 01 - 01);
        let to = |last, unpaid| annual_accrued(leap, last, unpaid, full);
        assert_eq!((to(date!(2028 - 12 - 29), 0), to(date!(2028 - 12 - 30), 0)), (d("22"), d("30")));
        assert_eq!((to(date!(2028 - 12 - 30), 1), to(date!(2028 - 12 - 31), 1)), (d("22"), d("30")));
        assert_eq!(to(date!(2028 - 12 - 31), 0), d("30.08"), "30 × 366 / 365");
    }

    #[test]
    fn sick_and_maternity_pay_tiers() {
        let tiers: Vec<Pay> = [1, 15, 16, 45, 46, 90].into_iter().map(sick_pay).collect();
        assert_eq!(tiers, [Pay::Full, Pay::Full, Pay::Half, Pay::Half, Pay::Unpaid, Pay::Unpaid]);
        assert_eq!([maternity_pay(45), maternity_pay(46), maternity_pay(60)], [Pay::Full, Pay::Half, Pay::Half]);
    }

    #[test]
    fn totals_add_up() {
        let a = DayLine { worked: 600, overtime: 100, night: 30, absent: false, leave_pay: None, ..Default::default() };
        let b = DayLine { absent: true, ..Default::default() };
        let c = DayLine { leave_pay: Some(Pay::Half), ..Default::default() };
        let t = totals(&[a, b, c], 480);
        assert_eq!(
            (t.worked, t.overtime, t.night, t.absent_days, t.half_pay_days, t.over_daily_cap),
            (600, 100, 30, 1, 1, 1)
        );
    }
}
