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
/// Monthly Basic Wage.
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
    let basic = if dews { e.basic.max(e.fixed() / Decimal::TWO) } else { e.basic };
    // The month as it is served, also when a run and the settlement share its days.
    let until = e.end_date.as_deref().and_then(v::parse_date).map_or(end, |d| d.min(last));
    let part = joining.max(s.from()) > first || until < last;
    let (wage, per) = if dews && part && !(first < sixth_year && sixth_year <= until) {
        (basic * Decimal::from(12), Decimal::from(365))
    } else {
        (basic, Decimal::from(last.day()))
    };
    let before = round2(wage * days(from, split.previous_day()?) / per);
    let after = round2(wage * days(split, end) / per);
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
}

impl Default for Terms {
    fn default() -> Self {
        Self { full_time: Decimal::from(48), temporary: HashSet::new(), bases: HashMap::new() }
    }
}

impl Terms {
    pub(super) async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        let full_time = super::load_settings(st, ctx).await?.full_time();
        Ok(Self { full_time, temporary: crate::people::short_temporary(st, ctx).await?, ..Default::default() })
    }

    /// The employee's pension with the contribution salary this run counts.
    pub(super) fn pension(&self, e: &super::Employee) -> Option<super::pension::Pension> {
        let p = e.data.pension.clone()?;
        Some(super::pension::Pension { salary: p.salary.or_else(|| self.bases.get(&e.id).copied()), ..p })
    }

    pub(super) fn ratio(&self, e: &EmployeeData) -> Option<Decimal> {
        ratio(e.hours_per_week, self.full_time)
    }
}

/// Month-end gratuity held in 2300, including the cover already recognised by earlier runs.
#[derive(Default)]
struct Gratuity {
    balance: Decimal,
    unpaid: u32,
    insured: bool,
    scheme: Option<(Date, Option<Decimal>)>,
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
        g.unpaid += super::not_service(l, Date::MAX);
        g.insured |= super::covered(l);
        if let Some(terms) = l.savings() {
            g.scheme = Some(terms);
        }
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
        g.balance - before
    }

    /// Encashed leave and a ticket paid with a line: out of the provisions the employee has, else costs.
    pub fn pay(&mut self, l: &RunLine) -> Paid {
        let encashed = l.leave_encashment.as_ref().map_or(Decimal::ZERO, |x| x.amount);
        // A later regular payday can still include leave or a ticket. The settlement has already
        // released the employee's provisions, so the entire amount is now an expense.
        if self.settled(&l.employee_id) {
            return [Decimal::ZERO, encashed, Decimal::ZERO, l.air_ticket];
        }
        let measured = l.provision.as_ref();
        let mut out = [Decimal::ZERO; 4];
        if self.leave.contains_key(&l.employee_id) || measured.is_some_and(|p| p.leave.is_some()) {
            *self.leave.entry(l.employee_id).or_default() -= encashed;
            out[0] = encashed;
        } else {
            out[1] = encashed;
        }
        if self.ticket.contains_key(&l.employee_id) || measured.is_some_and(|p| !p.ticket.is_zero()) {
            *self.ticket.entry(l.employee_id).or_default() -= l.air_ticket;
            out[2] = l.air_ticket;
        } else {
            out[3] = l.air_ticket;
        }
        out
    }

    /// The month end: the leave provision becomes what the approval measured, the ticket accrual is added. Returns
    /// the changes of 2330 and 2340.
    pub fn measure(&mut self, l: &RunLine) -> (Decimal, Decimal) {
        let Some(p) = &l.provision else { return (Decimal::ZERO, Decimal::ZERO) };
        let mut leave = Decimal::ZERO;
        if let Some(target) = p.leave {
            leave = target - self.leave.insert(l.employee_id, target).unwrap_or_default();
            self.days.insert(l.employee_id, p.leave_days.unwrap_or_default());
        }
        if !p.ticket.is_zero() {
            *self.ticket.entry(l.employee_id).or_default() += p.ticket;
        }
        (leave, p.ticket)
    }

    /// A final settlement pays the unused leave and the ticket: what each provision holds for the employee, which is
    /// then 0 (`None` where no approval measured it: the settlement books as before provisions).
    pub fn settle(&mut self, employee: Uuid) -> (Option<Decimal>, Option<Decimal>) {
        self.settled.insert(employee);
        self.gratuities.remove(&employee);
        self.days.remove(&employee);
        (self.leave.get_mut(&employee).map(std::mem::take), self.ticket.get_mut(&employee).map(std::mem::take))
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

    #[test]
    fn part_time_ratio_and_ticket_accrual() {
        assert_eq!(ratio(Some(d("20")), d("40")), Some(d("0.5")));
        assert_eq!(ratio(Some(d("40")), d("40")), None, "full time");
        assert_eq!(ratio(None, d("48")), None);
        let t = AirTicket { amount: d("2400"), every_months: 12 };
        assert_eq!((t.accrual(30, 30), t.accrual(15, 30)), (d("200.00"), d("100.00")));
    }
}
