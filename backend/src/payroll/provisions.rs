//! What a worker earns besides the monthly pay and the Labour Law gratuity (docs/PAYROLL.md):
//! - the leave-salary provision: unused annual leave at the month end × a day's wage, re-measured when each regular run
//!   is approved (IAS 19.13–16: accumulating paid absences); leave encashed during the service is paid out of it
//!   (Executive Regulation of the Labour Law, Cabinet Resolution No. 1 of 2022, Art. 19(1));
//! - the air-ticket provision: a contractual ticket accrued monthly and paid out of it;
//! - savings schemes that replace gratuity from a date: DIFC's DEWS (DIFC Employment Law No. 2 of 2019, Art. 66) and the
//!   voluntary alternative end-of-service scheme (Cabinet Resolution No. 96 of 2023): monthly contributions instead of
//!   the provision, gratuity for the service before them frozen;
//! - part-time work: gratuity and annual leave pro rata to the contracted hours (Executive Regulation Arts. 18, 30).
//!
//! Every figure a posting needs is kept on the run line when the run is created or approved, so a later change of the
//! employee or the settings never moves a booked month.
use std::collections::{HashMap, HashSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use super::{EmployeeData, RunLine};
use crate::AppState;
use crate::calc::round2;
use crate::company::CompanyCtx;
use crate::error::AppResult;
use crate::validate::{self as v, Errors};

/// `dews`: DIFC Employee Workplace Savings; `savings`: the alternative end-of-service scheme of Cabinet Resolution
/// No. 96 of 2023.
pub const SCHEMES: &[&str] = &["dews", "savings"];

/// A savings scheme that replaces gratuity from `from`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Eos {
    pub scheme: String,
    /// The first day the scheme covers: gratuity counts the service before it (DEWS: 1 February 2020 at the earliest).
    pub from: String,
    /// The savings scheme values the gratuity of the service before it on the basic wage at enrolment (Cabinet
    /// Resolution 96/2023 Art. 5(3)); DEWS on the last basic wage (DIFC Employment Law Art. 66), so none is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basic: Option<Decimal>,
}

impl Eos {
    pub(super) fn check(&self, joining: Option<Date>, e: &mut Errors) {
        if !SCHEMES.contains(&self.scheme.as_str()) {
            e.add("eos.scheme", "invalid");
        }
        match v::parse_date(&self.from) {
            None => e.add("eos.from", if self.from.is_empty() { "required" } else { "invalid_date" }),
            Some(f) if self.scheme == "savings" && self.basic.is_none() && joining.is_some_and(|j| j < f) => {
                e.add("eos.basic", "required")
            }
            _ => {}
        }
        if let Some(b) = self.basic {
            e.decimal("eos.basic", b, Decimal::new(1, 2), Decimal::from(10_000_000), 2);
        }
    }

    pub fn from(&self) -> Date {
        v::parse_date(&self.from).expect("validated scheme")
    }
}

impl EmployeeData {
    /// In DEWS, which only employers of the DIFC have: the DIFC Employment Law values their unused leave.
    pub(super) fn in_difc(&self) -> bool {
        self.eos.as_ref().is_some_and(|s| s.scheme == "dews")
    }
}

/// A contractual air ticket: `amount` every `every_months` months (the Labour Law owes only the ticket home at the
/// end of the service, Art. 13(12)).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct AirTicket {
    pub amount: Decimal,
    pub every_months: u32,
}

impl AirTicket {
    pub(super) fn check(&self, e: &mut Errors) {
        e.decimal("air_ticket.amount", self.amount, Decimal::new(1, 2), Decimal::from(1_000_000), 2);
        if !(1..=60).contains(&self.every_months) {
            e.add("air_ticket.every_months", "out_of_range");
        }
    }

    /// What the ticket of the current cycle has earned at the end of `until`, by the completed months since `joining`: all of
    /// it when a cycle just ended. The runs know nothing of the tickets paid before them.
    fn earned(&self, joining: Date, until: Date) -> Decimal {
        let end = until.next_day().expect("a day");
        let mut months = 0;
        while crate::sales::add_months(joining, months + 1).is_some_and(|d| d <= end) {
            months += 1;
        }
        let into = match months % self.every_months {
            0 if months > 0 => self.every_months,
            into => into,
        };
        round2(self.amount * Decimal::from(into) / Decimal::from(self.every_months))
    }

    /// What `days` of a month of `month_days` accrue.
    pub fn accrual(&self, days: u32, month_days: u32) -> Decimal {
        round2(self.amount * Decimal::from(days) / Decimal::from(self.every_months * month_days))
    }
}

/// Leave encashed with a run: the days, at the wage of the time (basic and fixed allowances / 30, Art. 19(1)); a
/// part-time worker's is the one they are paid.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Encashment {
    pub days: Decimal,
    pub amount: Decimal,
}

/// A run line's savings-scheme contribution, with what the gratuity before the scheme is frozen at.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Contribution {
    pub scheme: String,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basic: Option<Decimal>,
    /// 5.83% or 8.33%, of the basic wage of the line's days in the scheme (`salary`).
    pub rate: Decimal,
    pub salary: Decimal,
    pub amount: Decimal,
}

/// What a regular run's approval measured: the unused annual leave at the month end (Attendance's balance; none when
/// the company keeps no leave there) and the leave-salary provision it makes, and the month's air-ticket accrual.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Provision {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leave_days: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leave: Option<Decimal>,
    pub ticket: Decimal,
    /// The leave days cannot be taken yet: the first six months of service are not over.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
}

/// An amount of each provision: end-of-service gratuity (2300), leave salary (2330) and air tickets (2340).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Amounts {
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub gratuity: Decimal,
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub leave: Decimal,
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub ticket: Decimal,
}

impl Amounts {
    pub fn some(self) -> Option<Self> {
        (self != Self::default()).then_some(self)
    }
}

impl std::ops::Add for Amounts {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self { gratuity: self.gratuity + o.gratuity, leave: self.leave + o.leave, ticket: self.ticket + o.ticket }
    }
}

/// A part-time worker's contracted hours as a share of the full-time week (`None`: full time), rounded: kept on the run
/// line and shown. Days of leave are worked out from the hours themselves (`attendance::calc::annual_days`).
// shortcut: the share of the hours as they are now applies to the whole service (gratuity and leave); keep the hours
// by period once workers move between full and part time.
pub fn ratio(hours: Option<Decimal>, full_time: Decimal) -> Option<Decimal> {
    hours.filter(|h| *h < full_time).map(|h| (h / full_time).round_dp(6))
}

/// The savings-scheme contribution for the days `start`..`end` of a month (DIFC Employment Law Art. 66; Cabinet
/// Resolution 96/2023 Art. 6): 5.83% of the basic wage for the first five years of service and 8.33% after, the
/// service counted from the joining day (Art. 6(2)). Pro rata to the days in the scheme, like pension contributions;
/// the month the fifth year ends in pays each rate for its own days, `rate` then being what they average: DIFC counts the
/// day of the fifth anniversary at the lower rate (Art. 66(8)(c)(ii)), the savings scheme, which has no such words, at the
/// higher. DIFC counts at least half the monthly pay as the basic wage (Art. 66(8)(b)), and a day of a month served or
/// covered in part as a year's basic wage / 365 (Art. 66(8)(c)). The month the rate changes in is divided by its days
/// (Art. 66(8)(c)(i)), on the basic wage, though the words there are "Monthly Wage": the rates of Art. 66(7) are of the
/// Monthly Basic Wage. A pay that changed among the days counts for its own (`EmployeeData::pays_in`), so that a run and a
/// settlement sharing them come to the same.
pub fn contribution(e: &EmployeeData, start: Date, end: Date) -> Option<Contribution> {
    let s = e.eos.as_ref()?;
    let from = s.from().max(start);
    let days = |a: Date, b: Date| Decimal::from((b - a).whole_days() + 1).max(Decimal::ZERO);
    if days(from, end).is_zero() {
        return None;
    }
    let (first, last) = super::month_bounds(start);
    let dews = s.scheme == "dews";
    let joining = v::parse_date(&e.joining_date)?;
    let anniversary = crate::sales::add_months(joining, 60)?;
    let sixth_year = if dews { anniversary.next_day()? } else { anniversary };
    let (low, high) = (Decimal::new(583, 2), Decimal::new(833, 2));
    let split = sixth_year.clamp(from, end.next_day()?);
    let basic = |p: &super::pay::Pay| if dews { p.basic.max(p.fixed() / Decimal::TWO) } else { p.basic };
    // The month as it is served, also when a run and the settlement share its days.
    let until = e.end_date.as_deref().and_then(v::parse_date).map_or(end, |d| d.min(last));
    let part = joining.max(s.from()) > first || until < last;
    let (times, per) = if dews && part && !(first < sixth_year && sixth_year <= until) {
        (Decimal::from(12), Decimal::from(365))
    } else {
        (Decimal::ONE, Decimal::from(last.day()))
    };
    let earned = |a: Date, b: Date| match a <= b {
        true => round2(super::pay::weigh(&e.pays_in(a, b), b, basic).0 * times / per),
        false => Decimal::ZERO,
    };
    let (before, after) = (earned(from, split.previous_day()?), earned(split, end));
    let (salary, amount) = (before + after, round2((before * low + after * high) / Decimal::ONE_HUNDRED));
    let rate = match (before.is_zero(), after.is_zero()) {
        (_, true) => low,
        (true, false) => high,
        (false, false) => (amount * Decimal::ONE_HUNDRED / salary).round_dp(2),
    };
    Some(Contribution { scheme: s.scheme.clone(), from: s.from.clone(), basic: s.basic, rate, salary, amount })
}

/// What a run needs of each employee beyond the payroll record: the full-time week and who works a temporary contract
/// of less than a year (People's contract type and end).
pub(crate) struct Terms {
    pub full_time: Decimal,
    pub temporary: HashSet<Uuid>,
    /// GPSSA contribution salaries kept from January, or from the month of joining (`pension::bases`).
    pub bases: HashMap<Uuid, Decimal>,
    /// The records of those hired again, whose contribution a month they share owes once (`pension::rehired`).
    pub rehired: Vec<super::Employee>,
    /// The work days of each employee's week.
    pub weeks: crate::attendance::Weeks,
}

impl Default for Terms {
    fn default() -> Self {
        Self {
            full_time: Decimal::from(48),
            temporary: HashSet::new(),
            bases: HashMap::new(),
            rehired: Vec::new(),
            weeks: Default::default(),
        }
    }
}

impl Terms {
    pub(super) async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        let full_time = super::load_settings(st, ctx).await?.full_time();
        Ok(Self {
            full_time,
            temporary: crate::people::short_temporary(st, ctx).await?,
            rehired: super::pension::rehired(&super::load_employees(st, ctx).await?),
            weeks: crate::attendance::weeks(st, ctx).await?,
            ..Default::default()
        })
    }

    /// The records of the person of `e` employed in `month`, in the order they were hired, when there are others than `e`.
    pub(super) fn records(&self, e: &super::Employee, month: Date) -> Option<Vec<&super::Employee>> {
        let (first, last) = super::month_bounds(month);
        let theirs = |o: &&super::Employee| o.id == e.id || e.data.one_person(&o.data).is_some();
        let employed = |o: &&super::Employee| o.data.active_in(first, last).is_some();
        let all: Vec<_> = self.rehired.iter().filter(theirs).filter(employed).collect();
        (all.len() > 1 && all.iter().any(|o| o.id == e.id)).then_some(all)
    }

    /// The employee's pension with the contribution salary this run counts.
    pub(super) fn pension(&self, e: &super::Employee) -> Option<super::pension::Pension> {
        let p = e.data.pension.clone()?;
        Some(super::pension::Pension { salary: p.salary.or_else(|| self.bases.get(&e.id).copied()), ..p })
    }

    pub(super) fn ratio(&self, e: &EmployeeData) -> Option<Decimal> {
        ratio(e.hours_per_week, self.full_time)
    }

    /// The unit unused leave is paid in, of `days` of an Attendance balance: for a member of DEWS, a scheme of DIFC
    /// employers, the work days in them (DIFC Employment Law Art. 27(1)).
    pub(super) fn leave_days(&self, e: &super::Employee, days: Decimal) -> Decimal {
        if e.data.in_difc() { self.weeks.in_work_days(e.id, days) } else { days }
    }

    /// What `days` of unused leave are worth on a monthly `basic` and `fixed` pay: a day of the basic wage / 30 (Decree-Law
    /// 33/2021 Art. 29(9)); in the DIFC the Daily Wage, the annual wage with its allowances over 260 for five work days a
    /// week, else over the week's work days × 52 (Employment Law Arts. 19(1)(c), 28(3), Schedule 1).
    pub(super) fn leave_value(&self, e: &super::Employee, basic: Decimal, fixed: Decimal, days: Decimal) -> Decimal {
        if e.data.in_difc() {
            return round2(fixed * Decimal::from(12) * days / Decimal::from(self.weeks.work_days(e.id) * 52));
        }
        super::settlement::days_of(basic, days)
    }
}

/// Month-end gratuity held in 2300, including the cover already recognised by earlier runs.
#[derive(Default)]
struct Gratuity {
    balance: Decimal,
    unpaid: u32,
    insured: bool,
    scheme: Option<(Date, Option<Decimal>)>,
    /// The lines with unpaid days so far: which of the days count follows the first day of the cover, as it stands now.
    away: Vec<RunLine>,
}

/// What the leave-salary (2330) and air-ticket (2340) provisions hold per employee, run after run. An employee is in
/// a map once an approval measured that provision for them: before that, and for companies that never do, encashed
/// leave and tickets are costs as they are paid.
#[derive(Default)]
pub(super) struct Held {
    gratuities: HashMap<Uuid, Gratuity>,
    settled: HashSet<Uuid>,
    pub leave: HashMap<Uuid, Decimal>,
    pub days: HashMap<Uuid, Decimal>,
    pub ticket: HashMap<Uuid, Decimal>,
    /// What the runs charged to cost for gratuity and leave, and released from it, before what they took over from the
    /// books (`RunLine.taken_over`): no approval takes over more.
    pub charged: Amounts,
}

/// Splits `total` by `weights`, to the fils: the parts add up to it. Without any weight the first one takes it.
fn split(total: Decimal, weights: &[Decimal]) -> Vec<Decimal> {
    let all: Decimal = weights.iter().sum();
    let (mut seen, mut given) = (Decimal::ZERO, Decimal::ZERO);
    let part = |w: &Decimal| {
        seen += *w;
        let upto = if all.is_zero() { total } else { round2(total * seen / all) };
        upto - std::mem::replace(&mut given, upto)
    };
    weights.iter().map(part).collect()
}

/// Entries on the three provisions that payroll did not make: the day, whether they are the opening balances by name, and
/// what they credit.
pub(super) type Outside = (Date, bool, Amounts);

/// The provisions the company made before payroll ran here, brought in by its opening entry or the books of another app,
/// are provisions already made: the approval of `run` counts them as held. They are what entries other than payroll's
/// put on the accounts up to the first day of the first approved run's month, and what opening balances put there by the day
/// the run is booked, less what later entries took off again (someone corrected or used them), less what approvals took
/// over or named as left before. Of these the run takes over:
/// - gratuity and leave: up to all that payroll charged to cost so far, this run included. The runs work the whole of
///   both out for each employee, so what was brought in is then in the books twice;
/// - tickets: what each employee's ticket has earned beyond what the runs hold for them, as the runs add the month's share
///   only; in a settlement, what the ticket paid costs beyond that.
///
/// What a regular run leaves of an account it measured is nobody's: kept in `left_over` and never released by itself.
/// `runs`: the others. Every amount stands on the run's lines (`RunLine.taken_over`), so that an entry by tracking
/// dimension and each employee's share follow.
pub(super) fn take_over(run: &mut super::Run, runs: &[super::Run], employees: &[super::Employee], outside: &[Outside]) {
    let approved = || runs.iter().filter(|r| r.status != "draft" && r.id != run.id);
    let (booked_on, regular) = (run.booked_on(), run.data.settlement.is_none());
    let first = approved().map(|r| r.month).min().map_or(run.month, |m| m.min(run.month));
    let taken =
        |r: &super::Run| r.data.lines.iter().filter_map(|l| l.taken_over).fold(Amounts::default(), |a, b| a + b);
    let before = approved().map(taken).fold(Amounts::default(), |a, b| a + b);
    let named =
        |of: fn(&Amounts) -> Decimal| -> Decimal { approved().filter_map(|r| r.data.left_over.as_ref().map(of)).sum() };
    // What the entries still give, of one account.
    let open = |of: fn(&Amounts) -> Decimal| -> Decimal {
        let brought = |(day, named, _): &&Outside| *day <= first || (*named && *day <= booked_on);
        let opening: Decimal = outside.iter().filter(brought).map(|x| of(&x.2)).sum();
        let later: Decimal = outside.iter().filter(|x| !brought(x)).map(|x| of(&x.2)).sum();
        (opening + later.min(Decimal::ZERO) - of(&before) - named(of)).max(Decimal::ZERO)
    };
    let brought = Amounts { gratuity: open(|a| a.gratuity), leave: open(|a| a.leave), ticket: open(|a| a.ticket) };
    if brought == Amounts::default() {
        return;
    }
    let mut all: Vec<super::Run> = approved().cloned().collect();
    let held_before = super::held_at(&all, employees, booked_on);
    all.push(super::Run { status: "approved".into(), ..run.clone() });
    let held = super::held_at(&all, employees, booked_on);
    let within = |brought: Decimal, most: Decimal| brought.min(most).max(Decimal::ZERO);
    let lines = &run.data.lines;
    let of = |m: &HashMap<Uuid, Decimal>, l: &RunLine| m.get(&l.employee_id).copied().unwrap_or_default();
    let rooms: Vec<Decimal> = match &run.data.settlement {
        Some(s) => vec![(s.ticket - of(&held_before.ticket, &lines[0])).max(Decimal::ZERO)],
        None => {
            let room = |l: &RunLine| {
                let d = &employees.iter().find(|e| e.id == l.employee_id)?.data;
                let earned = d.air_ticket.as_ref()?.earned(v::parse_date(&d.joining_date)?, l.period().1);
                Some((earned - of(&held.ticket, l)).max(Decimal::ZERO)).filter(|_| !held.settled(&l.employee_id))
            };
            lines.iter().map(|l| room(l).unwrap_or_default()).collect()
        }
    };
    let take = Amounts {
        gratuity: within(brought.gratuity, held.charged.gratuity - before.gratuity),
        leave: within(brought.leave, held.charged.leave - before.leave),
        ticket: within(brought.ticket, rooms.iter().sum()),
    };
    let gratuities: Vec<Decimal> = lines.iter().map(|l| held.gratuity(l.employee_id)).collect();
    let leaves: Vec<Decimal> = lines.iter().map(|l| of(&held.leave, l).max(Decimal::ZERO)).collect();
    let measured = lines.iter().any(|l| l.provision.as_ref().is_some_and(|p| p.leave.is_some()));
    let parts = [split(take.gratuity, &gratuities), split(take.leave, &leaves), split(take.ticket, &rooms)];
    for (i, l) in run.data.lines.iter_mut().enumerate() {
        l.taken_over = Amounts { gratuity: parts[0][i], leave: parts[1][i], ticket: parts[2][i] }.some();
    }
    if regular {
        run.data.left_over = Amounts {
            gratuity: brought.gratuity - take.gratuity,
            leave: if measured { brought.leave - take.leave } else { Decimal::ZERO },
            ticket: brought.ticket - take.ticket,
        }
        .some();
    }
}

/// What a run line's extras book to: [leave from 2330, leave as a cost, ticket from 2340, ticket as a cost].
pub(super) type Paid = [Decimal; 4];

impl Held {
    pub fn settled(&self, employee: &Uuid) -> bool {
        self.settled.contains(employee)
    }

    pub fn gratuity(&self, employee: Uuid) -> Decimal {
        self.gratuities.get(&employee).map_or(Decimal::ZERO, |g| g.balance)
    }

    /// The change to 2300. Both the ledger and the as-of report use the same approved service history.
    pub fn accrue(&mut self, l: &RunLine, employee: Option<&super::Employee>, month_end: Date) -> Decimal {
        let g = self.gratuities.entry(l.employee_id).or_default();
        g.insured |= super::covered(l);
        if super::unpaid_in(l, Date::MAX) > 0 {
            g.away.push(l.clone());
        }
        let whole_cover = l.service.is_some_and(|s| s.whole_cover);
        if let Some(terms) = l.savings() {
            g.scheme = Some(terms);
        } else if whole_cover {
            // Enrolled by mistake before: the gratuity runs on.
            g.scheme = None;
        }
        // An enrolment taken off or moved since an earlier month: its unpaid days before the cover count, no others.
        g.unpaid = if whole_cover {
            let by = super::before_cover(l).unwrap_or(Date::MAX);
            g.away.iter().map(|x| super::unpaid_in(x, by)).sum()
        } else {
            g.unpaid + super::not_service(l)
        };
        let Some(dates) = l.service.or_else(|| {
            let d = &employee?.data;
            d.legacy_service.or_else(|| d.service())
        }) else {
            return Decimal::ZERO;
        };
        let mut until = dates.end.map_or(month_end, |end| end.min(month_end));
        if g.insured {
            until = dates.before_pension(until);
        }
        let mut basic = l.basic;
        if let Some((from, frozen)) = g.scheme {
            until = until.min(from.previous_day().expect("valid date"));
            basic = frozen.unwrap_or(basic);
        }
        let before = g.balance;
        if l.nationality == "AE" && l.service.is_none() {
            return Decimal::ZERO; // Older runs skipped nationals entirely.
        }
        let national = l.nationality == "AE" && !l.service.is_some_and(|s| s.gratuity);
        g.balance = if l.temporary || national {
            Decimal::ZERO
        } else if !l.service.is_some_and(|s| s.on_wage) {
            let days = super::service_days(dates.joining, until, g.unpaid);
            round2(super::accrued(basic, basic, days) * l.hours_ratio.unwrap_or(Decimal::ONE).min(Decimal::ONE))
        } else {
            super::gratuity(basic, l.fixed, dates.joining, until, g.unpaid).1
        };
        self.charged.gratuity += g.balance - before;
        g.balance - before
    }

    /// Encashed leave and a ticket paid with a line: out of the provisions the employee has, else costs.
    pub fn pay(&mut self, l: &RunLine) -> Paid {
        let encashed = l.leave_encashment.as_ref().map_or(Decimal::ZERO, |x| x.amount);
        // A later regular payday can still include leave or a ticket. The settlement has already
        // released the employee's provisions, so the entire amount is now an expense.
        if self.settled(&l.employee_id) {
            self.charged.leave += encashed;
            return [Decimal::ZERO, encashed, Decimal::ZERO, l.air_ticket];
        }
        let measured = l.provision.as_ref();
        let mut out = [Decimal::ZERO; 4];
        if self.leave.contains_key(&l.employee_id) || measured.is_some_and(|p| p.leave.is_some()) {
            *self.leave.entry(l.employee_id).or_default() -= encashed;
            out[0] = encashed;
        } else {
            out[1] = encashed;
            self.charged.leave += encashed;
        }
        if self.ticket.contains_key(&l.employee_id) || measured.is_some_and(|p| !p.ticket.is_zero()) {
            *self.ticket.entry(l.employee_id).or_default() -= l.air_ticket;
            out[2] = l.air_ticket;
        } else {
            out[3] = l.air_ticket;
        }
        out
    }

    /// The month end: the leave provision becomes what the approval measured, the ticket accrual is added, and what the
    /// line took over of the tickets provided for before. Returns the changes of 2330 and 2340 the month costs.
    pub fn measure(&mut self, l: &RunLine) -> (Decimal, Decimal) {
        if let Some(t) = l.taken_over.filter(|t| !t.ticket.is_zero()) {
            *self.ticket.entry(l.employee_id).or_default() += t.ticket;
        }
        let Some(p) = &l.provision else { return (Decimal::ZERO, Decimal::ZERO) };
        let mut leave = Decimal::ZERO;
        if let Some(target) = p.leave {
            leave = target - self.leave.insert(l.employee_id, target).unwrap_or_default();
            self.days.insert(l.employee_id, p.leave_days.unwrap_or_default());
            self.charged.leave += leave;
        }
        if !p.ticket.is_zero() {
            *self.ticket.entry(l.employee_id).or_default() += p.ticket;
        }
        (leave, p.ticket)
    }

    /// A final settlement pays the unused leave and the ticket: what each provision holds for the employee, which is
    /// then 0 (`None` where no approval measured it: the settlement books as before provisions).
    pub fn settle(&mut self, s: &super::settlement::Settlement) -> (Option<Decimal>, Option<Decimal>) {
        let employee = s.employee_id;
        self.settled.insert(employee);
        self.charged.gratuity += s.gratuity - self.gratuity(employee);
        self.gratuities.remove(&employee);
        self.days.remove(&employee);
        let leave = self.leave.get_mut(&employee).map(std::mem::take);
        self.charged.leave += s.leave_pay - leave.unwrap_or_default();
        (leave, self.ticket.get_mut(&employee).map(std::mem::take))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn scheme_contributions_follow_the_service() {
        let mut e = EmployeeData {
            joining_date: "2018-01-01".into(),
            basic: d("12000"),
            eos: Some(Eos { scheme: "dews".into(), from: "2020-02-01".into(), basic: None }),
            ..Default::default()
        };
        // Before the scheme: none; the month the fifth year ends: 5.83%; after the anniversary's month: 8.33%.
        assert_eq!(contribution(&e, date!(2020 - 01 - 01), date!(2020 - 01 - 31)), None);
        let dec = contribution(&e, date!(2022 - 12 - 01), date!(2022 - 12 - 31)).unwrap();
        assert_eq!((dec.rate, dec.amount), (d("5.83"), d("699.60")));
        let feb = contribution(&e, date!(2023 - 02 - 01), date!(2023 - 02 - 28)).unwrap();
        assert_eq!((feb.rate, feb.amount), (d("8.33"), d("999.60")));
        // DIFC: the basic wage counts as at least half the monthly pay, 15,000 of 30,000; the savings scheme as it is.
        let half = EmployeeData { basic: d("10000"), housing: d("20000"), ..e.clone() };
        let in_scheme = |scheme: &str, from: &str| {
            let eos = Some(Eos { scheme: scheme.into(), from: from.into(), basic: None });
            let e = EmployeeData { joining_date: from.into(), eos, ..half.clone() };
            contribution(&e, date!(2026 - 11 - 01), date!(2026 - 11 - 30)).unwrap()
        };
        let dews = in_scheme("dews", "2025-01-01");
        assert_eq!((dews.salary, dews.amount), (d("15000.00"), d("874.50")));
        assert_eq!(in_scheme("savings", "2025-01-01").amount, d("583.00"));
        // A leaver's last month split between the month's run (1–10 December) and the settlement (11–15): a day is
        // 20,000 × 12 / 365, ten 6,575.34 and five 3,287.67, at 8.33%.
        let leaver = EmployeeData { basic: d("20000"), joining_date: "2019-01-01".into(), ..e.clone() };
        let part = |a, b| contribution(&leaver, a, b).unwrap().amount;
        let (run, settled) =
            (part(date!(2026 - 12 - 01), date!(2026 - 12 - 10)), part(date!(2026 - 12 - 11), date!(2026 - 12 - 15)));
        assert_eq!((run, settled, run + settled), (d("547.73"), d("273.86"), d("821.59")));
        // Leaving on the 31st the month is a whole one, whoever pays its days: 20,000 × 8.33%.
        let whole = EmployeeData { end_date: Some("2026-12-31".into()), ..leaver.clone() };
        let part = |a, b| contribution(&whole, a, b).unwrap().amount;
        let (run, settled) =
            (part(date!(2026 - 12 - 01), date!(2026 - 12 - 10)), part(date!(2026 - 12 - 11), date!(2026 - 12 - 31)));
        assert_eq!((run, settled, run + settled), (d("537.42"), d("1128.58"), d("1666.00")));
        // A joiner's 15 days: 12,000 × 12 × 15 / 365 = 5,917.81 at 5.83%.
        e.joining_date = "2026-11-16".into();
        let half = contribution(&e, date!(2026 - 11 - 16), date!(2026 - 11 - 30)).unwrap();
        assert_eq!((half.salary, half.amount), (d("5917.81"), d("345.01")));
        // Joined 16 November 2021 on 20,000. DEWS pays the lower rate up to and including the anniversary, 16 days, and the
        // higher for 14: 20,000 × (16 × 5.83% + 14 × 8.33%) / 30. The savings scheme changes on the anniversary, 15 and 15.
        let fifth = |scheme: &str| {
            let eos = Some(Eos { scheme: scheme.into(), from: "2021-11-16".into(), basic: None });
            let e = EmployeeData { joining_date: "2021-11-16".into(), basic: d("20000"), eos, ..Default::default() };
            contribution(&e, date!(2026 - 11 - 01), date!(2026 - 11 - 30)).unwrap().amount
        };
        assert_eq!((fifth("dews"), fifth("savings")), (d("1399.33"), d("1416.00")));
        // Leaving in that month: before the anniversary a day is a year's / 365 (ten days, 6,575.34 × 5.83%); after it
        // the month is divided by its days, 20,000 × (16 × 5.83% + 4 × 8.33%) / 30, by the month's run and the settlement
        // alike.
        let eos = Some(Eos { scheme: "dews".into(), from: "2021-11-16".into(), basic: None });
        let mut e5 = EmployeeData { joining_date: "2021-11-16".into(), basic: d("20000"), eos, ..Default::default() };
        let mut left = |last: u8, a: u8, b: u8| {
            e5.end_date = Some(format!("2026-11-{last}"));
            let day = |n| date!(2026 - 11 - 01).replace_day(n).unwrap();
            contribution(&e5, day(a), day(b)).unwrap().amount
        };
        assert_eq!((left(10, 1, 10), left(20, 1, 20)), (d("383.34"), d("844.00")));
        assert_eq!((left(20, 1, 10), left(20, 11, 20)), (d("388.67"), d("455.33")));
        // The floor of half the monthly pay counts in a part month too: 15,000 of 30,000, 15 days, 7,397.26 × 5.83%.
        let joined = |scheme: &str| {
            let eos = Some(Eos { scheme: scheme.into(), from: "2026-11-16".into(), basic: None });
            let (basic, housing) = (d("10000"), d("20000"));
            let e = EmployeeData { joining_date: "2026-11-16".into(), basic, housing, eos, ..Default::default() };
            contribution(&e, date!(2026 - 11 - 16), date!(2026 - 11 - 30)).unwrap().amount
        };
        // The savings scheme has no such rules: half of 10,000 × 5.83%.
        assert_eq!((joined("dews"), joined("savings")), (d("431.26"), d("291.50")));
        // The savings scheme from here on. The fifth year ending on 15 January 2023 (joined 16 January 2018): 15 days at
        // 5.83%, 16 at 8.33%; then the day before a month's first anniversary day and the day itself.
        e.joining_date = "2018-01-16".into();
        e.eos.as_mut().unwrap().scheme = "savings".into();
        let jan = contribution(&e, date!(2023 - 01 - 01), date!(2023 - 01 - 31)).unwrap();
        // 12,000 × 15 / 31 = 5,806.45 at 5.83% = 338.52; 12,000 × 16 / 31 = 6,193.55 at 8.33% = 515.92.
        assert_eq!((jan.salary, jan.amount, jan.rate), (d("12000.00"), d("854.44"), d("7.12")));
        e.joining_date = "2018-02-01".into();
        let feb = |m| contribution(&e, m, crate::payroll::month_bounds(m).1).unwrap();
        assert_eq!((feb(date!(2023 - 01 - 01)).rate, feb(date!(2023 - 02 - 01)).rate), (d("5.83"), d("8.33")));
        e.joining_date = "2018-01-31".into();
        let last = contribution(&e, date!(2023 - 01 - 01), date!(2023 - 01 - 31)).unwrap();
        // 30 days at 5.83% (11,612.90 → 677.03), the 31st at 8.33% (387.10 → 32.25).
        assert_eq!((last.salary, last.amount), (d("12000.00"), d("709.28")));
    }

    /// A raise from 10,000 to 16,000 on 16 November 2026 for someone who joined in 2024. Enrolled on the 16th, the 15 days
    /// covered earned 16,000 × 15 / 30 = 8,000: 466.40 at 5.83%, by a run of the whole month or by the settlement of those
    /// days. Enrolled before, 5,000 of 10,000 and 8,000 of 16,000: 757.90, in one go or in two. With the fifth anniversary on
    /// the 21st: 20 days at 5.83% on 5,000 + 2,666.67 and 10 at 8.33% on 5,333.33, 446.967 + 444.266.
    #[test]
    fn contributions_follow_the_pay_of_the_days_they_cover() {
        let e = |joined: &str, from: &str| EmployeeData {
            joining_date: joined.into(),
            basic: d("16000"),
            pay_from: Some("2026-11-16".into()),
            pay_before: vec![super::super::pay::Pay { basic: d("10000"), ..Default::default() }],
            eos: Some(Eos { scheme: "savings".into(), from: from.into(), basic: None }),
            ..Default::default()
        };
        let part = |e: &EmployeeData, a: u8, b: u8| {
            let day = |n| date!(2026 - 11 - 01).replace_day(n).unwrap();
            contribution(e, day(a), day(b)).map(|c| (c.salary, c.amount))
        };
        let enrolled = e("2024-01-01", "2026-11-16");
        let covered = Some((d("8000.00"), d("466.40")));
        assert_eq!((part(&enrolled, 1, 30), part(&enrolled, 16, 30), part(&enrolled, 1, 15)), (covered, covered, None));
        let before = e("2024-01-01", "2024-01-01");
        assert_eq!(part(&before, 1, 30), Some((d("13000.00"), d("757.90"))));
        assert_eq!((part(&before, 1, 15), part(&before, 16, 30)), (Some((d("5000.00"), d("291.50"))), covered));
        assert_eq!(part(&e("2021-11-21", "2021-11-21"), 1, 30), Some((d("13000.00"), d("891.23"))));
        // The run's line, which keeps the pays of its days, comes to the same.
        let staff = super::super::Employee { id: Uuid::nil(), data: enrolled };
        let line = super::super::new_line(&staff, date!(2026 - 11 - 01), date!(2026 - 11 - 30), &Terms::default());
        assert_eq!(line.scheme.map(|c| (c.salary, c.amount)), covered);
        // A pension that counts days likewise: ADPF from the 16th on 16,000, 11% and 15% for half the month.
        let insured = EmployeeData {
            pension: Some(super::super::pension::Pension {
                scheme: "adpf".into(),
                registered_on: "2026-11-16".into(),
                ..Default::default()
            }),
            ..staff.data.clone()
        };
        let staff = super::super::Employee { id: Uuid::nil(), data: insured };
        let line = super::super::new_line(&staff, date!(2026 - 11 - 01), date!(2026 - 11 - 30), &Terms::default());
        assert_eq!(line.pension.map(|c| (c.salary, c.employee)), Some((d("16000.00"), d("880.00"))));
    }

    #[test]
    fn part_time_ratio_and_ticket_accrual() {
        assert_eq!(ratio(Some(d("20")), d("40")), Some(d("0.5")));
        assert_eq!(ratio(Some(d("40")), d("40")), None, "full time");
        assert_eq!(ratio(None, d("48")), None);
        let t = AirTicket { amount: d("2400"), every_months: 12 };
        assert_eq!((t.accrual(30, 30), t.accrual(15, 30)), (d("200.00"), d("100.00")));
        // Of the current cycle: eleven months, a whole one on its last day, one month of the next.
        let earned = |until| t.earned(date!(2021 - 12 - 01), until);
        assert_eq!((earned(date!(2026 - 10 - 31)), earned(date!(2026 - 11 - 30))), (d("2200.00"), d("2400.00")));
        assert_eq!((earned(date!(2026 - 12 - 31)), earned(date!(2021 - 12 - 30))), (d("200.00"), d("0")));
        // Shares add up to the fils: a third of 100 each.
        assert_eq!(split(d("100"), &[d("1"); 3]), [d("33.33"), d("33.34"), d("33.33")]);
        assert_eq!(split(d("5"), &[d("0"); 2]), [d("5"), d("0")]);
    }
}
