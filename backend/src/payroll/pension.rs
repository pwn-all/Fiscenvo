//! Pension contributions for UAE and GCC nationals (docs/PAYROLL.md "Pensions"): the contribution salary, the
//! employee share deducted from pay, the employer share and the government's support.
//!
//! - GPSSA (federal), by the day the person was first insured: Federal Law No. 7 of 1999 before 31 October 2023
//!   (5% insured, 12.5% employer, 2.5% government; salary AED 1,000–50,000), Federal Decree-Law No. 57 of 2023
//!   from then (11% insured, 15% employer, of which the government bears 2.5% while the contribution salary is
//!   below AED 20,000, Art. 4; salary AED 3,000–70,000 in the private sector).
//!   The contribution salary is January's for the whole calendar year (`bases`). A person hired again within the month they
//!   left owes the month once, on a record that has pay for it (`rehired`, `Left`).
//! - ADPF (Abu Dhabi Pension Fund, Law No. 2 of 2000 as amended by Law No. 18 of 2023): members first registered from
//!   1 December 2023 11% and 15% (salary AED 6,000–100,000), earlier members 5% and 15% (AED 6,000–150,000).
//! - GCC nationals (the GCC insurance protection extension, paid through GPSSA): their home country's rates, which
//!   the employer enters; the employer bears at most what it bears for a UAE national (15%), the insured the rest.
//!
//! Every rate can be overridden on the employee: the Cabinet may change them, and the GCC cap could not be checked
//! against the law's text.
use std::collections::HashMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::macros::{date, offset};
use time::{Date, Month, OffsetDateTime};
use uuid::Uuid;

use super::{Employee, EmployeeData, Run, RunLine, month_bounds};
use crate::AppState;
use crate::calc::round2;
use crate::company::CompanyCtx;
use crate::error::AppResult;
use crate::validate::{self as v, Errors};

pub const SCHEMES: &[&str] = &["gpssa", "adpf", "gcc"];
pub const GCC: &[&str] = &["SA", "KW", "BH", "OM", "QA"];
/// Fixed pay components a contribution salary can be built from (`EmployeeData`).
pub const COMPONENTS: &[&str] = &["basic", "housing", "transport", "other_allowances"];
/// The employer's GPSSA rate for a UAE national (Decree-Law 57/2023): what it bears at most for a GCC national.
const GCC_EMPLOYER_CAP: Decimal = Decimal::from_parts(15, 0, 0, false, 0);
/// First insured from this day: Decree-Law 57/2023 (GPSSA); first registered from the next: ADPF's new members.
pub const GPSSA_2023: Date = date!(2023 - 10 - 31);
pub const ADPF_2023: Date = date!(2023 - 12 - 01);

/// An employee's pension insurance (`EmployeeData.pension`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Pension {
    /// `gpssa`, `adpf` or `gcc`.
    pub scheme: String,
    /// The day the person was first insured with the fund, with any employer: it picks the cohort.
    pub registered_on: String,
    pub number: Option<String>,
    /// GCC: the home country.
    pub country: Option<String>,
    /// Percentages of the contribution salary, instead of the scheme's (a GCC scheme needs the first two).
    pub employee_rate: Option<Decimal>,
    pub employer_rate: Option<Decimal>,
    pub government_rate: Option<Decimal>,
    /// The contribution salary registered with the fund (set from the January salary each year), instead of
    /// the components below (`bases`).
    pub salary: Option<Decimal>,
    /// The fixed pay components the contribution salary is made of; empty: all of them.
    pub components: Vec<String>,
    /// End-of-service gratuity also accrues while insured. Off by default: UAE nationals have a pension instead
    /// (Decree-Law 33/2021 Art. 51), and a GCC national's home scheme is taken to replace it too.
    pub gratuity: bool,
}

/// One month's contributions on a run line (`RunLine.pension`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Contribution {
    /// `gpssa_1999`, `gpssa_2023`, `adpf_in_service`, `adpf_new` or `gcc_<country>`: the cohort the rates are of.
    pub scheme: String,
    /// The contribution salary after the floor and the cap.
    pub salary: Decimal,
    /// Deducted from pay (a deduction of the line).
    pub employee: Decimal,
    /// The employer's cost (6305), net of the government's support.
    pub employer: Decimal,
    /// Paid by the government: shown, never booked.
    pub government: Decimal,
    /// Gratuity also accrues for these days (`Pension.gratuity`).
    pub gratuity: bool,
    /// The contribution salary was typed on the employee (`Pension.salary`): this line keeps it when that changes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub typed: bool,
}

impl Contribution {
    /// What of these contributions of a month, booked by its run, a service that ended on `last` within it does not owe,
    /// below 0; `None`: nothing. Under Law 7/1999 Art. 10(b) the partial final month does not count at all, under Decree-Law
    /// 57/2023 Art. 11(3) it counts in full, and the other funds count its days (`for_salary`): on the pay of those days
    /// where it changed within the line (`data`: the employee as the line paid them), unless the salary was typed.
    pub(super) fn not_owed(
        &self,
        insurance: Pension,
        data: &EmployeeData,
        from: Date,
        last: Date,
    ) -> Option<Contribution> {
        insurance.rates().filter(|r| r.scheme == self.scheme)?;
        let by_days = insurance.scheme != "gpssa" && !self.typed && !data.pay_before.is_empty();
        let insurance = if by_days { Pension { salary: None, ..insurance } } else { insurance.counting(Some(self)) };
        let due = insurance.for_salary(data, from, last, last).unwrap_or_default();
        let back = Contribution {
            employee: due.employee - self.employee,
            employer: due.employer - self.employer,
            government: due.government - self.government,
            ..self.clone()
        };
        (![back.employee, back.employer, back.government].iter().all(Decimal::is_zero)).then_some(back)
    }
}

struct Rates {
    scheme: String,
    employee: Decimal,
    /// The employer side in full, the government's support included.
    employer: Decimal,
    government: Decimal,
    /// The government supports only salaries below this (`None`: all).
    support_below: Option<Decimal>,
    floor: Decimal,
    cap: Option<Decimal>,
}

fn pct(n: i64, scale: u32) -> Decimal {
    Decimal::new(n, scale)
}

impl Pension {
    pub fn check(&self, e: &mut Errors) {
        if !SCHEMES.contains(&self.scheme.as_str()) {
            e.add("pension.scheme", "invalid");
        }
        if v::parse_date(&self.registered_on).is_none() {
            e.add("pension.registered_on", if self.registered_on.is_empty() { "required" } else { "invalid_date" });
        }
        e.opt_text("pension.number", &self.number, 40);
        let gcc = self.scheme == "gcc";
        match self.country.as_deref() {
            Some(c) if !gcc || !GCC.contains(&c) => e.add("pension.country", "invalid"),
            None if gcc => e.add("pension.country", "required"),
            _ => {}
        }
        let hundred = Decimal::ONE_HUNDRED;
        for (k, r) in [
            ("pension.employee_rate", self.employee_rate),
            ("pension.employer_rate", self.employer_rate),
            ("pension.government_rate", self.government_rate),
        ] {
            match r {
                Some(r) => e.decimal(k, r, Decimal::ZERO, hundred, 3),
                None if gcc && !k.ends_with("government_rate") => e.add(k, "required"),
                None => {}
            }
        }
        if self.government_rate.is_some_and(|g| self.employer_rate.is_some_and(|r| g > r)) {
            e.add("pension.government_rate", "out_of_range");
        }
        if let Some(s) = self.salary {
            e.decimal("pension.salary", s, Decimal::ZERO, Decimal::from(10_000_000), 2);
        }
        if self.components.iter().any(|c| !COMPONENTS.contains(&c.as_str())) || self.components.len() > COMPONENTS.len()
        {
            e.add("pension.components", "invalid");
        }
    }

    fn rates(&self) -> Option<Rates> {
        let first = v::parse_date(&self.registered_on)?;
        let mut r = match self.scheme.as_str() {
            "gpssa" if first < GPSSA_2023 => Rates {
                scheme: "gpssa_1999".into(),
                employee: pct(5, 0),
                employer: pct(15, 0),
                government: pct(25, 1),
                support_below: None,
                floor: Decimal::from(1_000),
                cap: Some(Decimal::from(50_000)),
            },
            "gpssa" => Rates {
                scheme: "gpssa_2023".into(),
                employee: pct(11, 0),
                employer: pct(15, 0),
                government: pct(25, 1),
                support_below: Some(Decimal::from(20_000)),
                floor: Decimal::from(3_000),
                cap: Some(Decimal::from(70_000)),
            },
            "adpf" => {
                let new = first >= ADPF_2023;
                Rates {
                    scheme: if new { "adpf_new" } else { "adpf_in_service" }.into(),
                    employee: if new { pct(11, 0) } else { pct(5, 0) },
                    employer: pct(15, 0),
                    government: Decimal::ZERO,
                    support_below: None,
                    floor: Decimal::from(6_000),
                    cap: Some(Decimal::from(if new { 100_000 } else { 150_000 })),
                }
            }
            "gcc" => Rates {
                scheme: format!("gcc_{}", self.country.as_deref().unwrap_or("").to_lowercase()),
                employee: Decimal::ZERO,
                employer: Decimal::ZERO,
                government: Decimal::ZERO,
                support_below: None,
                floor: Decimal::ZERO,
                cap: None,
            },
            _ => return None,
        };
        r.employee = self.employee_rate.unwrap_or(r.employee);
        r.employer = self.employer_rate.unwrap_or(r.employer);
        r.government = self.government_rate.unwrap_or(r.government).min(r.employer);
        Some(r)
    }

    /// The contribution salary before the floor and the cap.
    fn base(&self, data: &super::EmployeeData) -> Decimal {
        if let Some(s) = self.salary {
            return s;
        }
        let all = self.components.is_empty();
        let has = |c: &str| all || self.components.iter().any(|x| x == c);
        [
            ("basic", data.basic),
            ("housing", data.housing),
            ("transport", data.transport),
            ("other_allowances", data.other_allowances),
        ]
        .into_iter()
        .filter(|(c, _)| has(c))
        .map(|(_, a)| a)
        .sum()
    }

    /// With the contribution salary a line counted already, under the same law.
    pub(super) fn counting(mut self, line: Option<&Contribution>) -> Self {
        if let Some(c) = line.filter(|c| self.rates().is_some_and(|r| r.scheme == c.scheme)) {
            self.salary = Some(c.salary);
        }
        self
    }

    /// Allocate the month's contribution by cumulative insured days. A regular line and a settlement
    /// splitting the same month then add to exactly the one contribution, including rounding. The pay is that of the insured
    /// days among `start`..=`end`.
    pub(super) fn for_salary(
        &self,
        data: &super::EmployeeData,
        start: Date,
        end: Date,
        through: Date,
    ) -> Option<Contribution> {
        let (first, last) = super::month_bounds(end);
        let (joined, left) = data.active_in(first, through.min(last))?;
        let registered = v::parse_date(&self.registered_on)?;
        let insured = joined.max(registered);
        let (start, end) = (start.max(insured), end.min(left));
        if start > end {
            return None;
        }
        let data = &data.over(start, end);
        let days = |a: Date, b: Date| ((b - a).whole_days() + 1) as u32;
        let denominator = if self.scheme == "gpssa" {
            // Private sector: Decree-Law 57/2023 Art. 11(3) counts a partial month in full.
            // Under Law 7/1999 Art. 10(b) a partial final month is excluded.
            if registered < GPSSA_2023 && left < last {
                return None;
            }
            days(insured, left)
        } else {
            u32::from(last.day())
        };
        let mut amount = self.contribution(data, days(insured, end), denominator)?;
        if start > insured {
            let prior = self.contribution(data, days(insured, start) - 1, denominator)?;
            amount.employee -= prior.employee;
            amount.employer -= prior.employer;
            amount.government -= prior.government;
        }
        Some(amount)
    }

    /// The contributions for a share of the month. Unpaid leave does not reduce the salary base.
    pub fn contribution(&self, data: &super::EmployeeData, days: u32, month_days: u32) -> Option<Contribution> {
        let r = self.rates()?;
        let mut salary = self.base(data).max(r.floor);
        if let Some(cap) = r.cap {
            salary = salary.min(cap);
        }
        let share = |rate: Decimal| {
            round2(salary * rate / Decimal::ONE_HUNDRED * Decimal::from(days) / Decimal::from(month_days))
        };
        let mut employee = share(r.employee);
        let total = share(r.employer);
        let government = if r.support_below.is_none_or(|below| salary < below) {
            share(r.government)
        } else {
            round2(Decimal::ZERO)
        };
        let mut employer = total - government;
        let capped = share(GCC_EMPLOYER_CAP);
        if self.scheme == "gcc" && employer > capped {
            // The employer bears what it would for a UAE national; the insured pays the excess.
            employee += employer - capped;
            employer = capped;
        }
        Some(Contribution {
            scheme: r.scheme,
            salary: round2(salary),
            employee,
            employer,
            government,
            gratuity: self.gratuity,
            typed: false,
        })
    }
}

/// GPSSA contribution salaries a run for `month` counts: January's pay holds for the whole calendar year, the pay of the
/// month of joining for who joined later in it (Decree-Law 57/2023 Art. 10(2); Law 7/1999 Art. 10). A salary typed on
/// the employee is not looked up: it is how a raise backdated to January is entered.
pub(super) async fn bases(
    st: &AppState,
    ctx: &CompanyCtx,
    employees: &[Employee],
    runs: &[Run],
    month: Date,
) -> AppResult<HashMap<Uuid, Decimal>> {
    let january = Date::from_calendar_date(month.year(), Month::January, 1).expect("a date");
    let this = month_bounds(month).0;
    let mut out = HashMap::new();
    for e in employees {
        let Some(p) = e.data.pension.as_ref().filter(|p| p.scheme == "gpssa" && p.salary.is_none()) else { continue };
        let Some(joined) = v::parse_date(&e.data.joining_date) else { continue };
        let (first, last) = month_bounds(joined.max(january));
        if first > this {
            continue;
        }
        let approved = super::paid_line(runs, e.id, first);
        // What the fund was told that month, under the same law.
        let told =
            approved.and_then(|l| l.pension.as_ref()).filter(|c| p.rates().is_some_and(|r| r.scheme == c.scheme));
        if let Some(c) = told {
            out.insert(e.id, c.salary);
            continue;
        }
        // A draft of the month itself keeps the pay it was made with; one being made has the pay as it is now.
        let drafted = || {
            let month = runs.iter().filter(|r| first == this && r.kind == "regular" && r.month == first);
            month.flat_map(|r| &r.data.lines).find(|l| l.employee_id == e.id)
        };
        // A register's line holds what it paid, not the pay in the contract.
        let line = approved.or_else(drafted).filter(|l| l.paid_fixed.is_none());
        // In the month itself a line's contribution follows the pay of its own insured days (`for_salary`).
        if first == this && line.is_none_or(|l| l.allowances.is_some()) {
            continue;
        }
        if let Some(l) = line.filter(|l| l.allowances.is_some()) {
            out.insert(e.id, p.base(&e.data.paid(l.pay())));
            continue;
        }
        if line.is_none() && e.data.knows_pay_of(last) {
            out.insert(e.id, p.base(&e.data.over(first, last)));
            continue;
        }
        let saved = crate::revisions::versions(st, ctx, "employees", e.id).await?;
        out.insert(e.id, p.base(&base_pay(&saved, &e.data, line, last).over(first, last)));
    }
    Ok(out)
}

/// The records of people insured with the GPSSA under Decree-Law 57/2023 who have more than one, hired again after leaving,
/// in the order they were hired. Art. 11(3) counts a partial month in full, so a month both are employed in owes one
/// contribution, not one each. (Law 7/1999 Art. 10(b) leaves the partial final month out and counts the joining one; the
/// other funds count days.)
pub(super) fn rehired(employees: &[Employee]) -> Vec<Employee> {
    let insured: Vec<&Employee> = employees
        .iter()
        .filter(|e| e.data.pension.as_ref().and_then(Pension::rates).is_some_and(|r| r.scheme == "gpssa_2023"))
        .collect();
    let again = |e: &&&Employee| insured.iter().any(|o| o.id != e.id && e.data.one_person(&o.data).is_some());
    let mut out: Vec<Employee> = insured.iter().filter(again).map(|e| (*e).clone()).collect();
    out.sort_by_key(|e| v::parse_date(&e.data.joining_date));
    out
}

/// One person's contribution for a month: the parts of the insured's, the employer's and the government's share no record
/// of theirs has yet, 1 being all of it.
pub(super) struct Left([Decimal; 3]);

impl Left {
    /// What the approved runs of `month` leave: a record whose line there has the contribution keeps it.
    pub(super) fn new(records: &[&Employee], runs: &[Run], month: Date) -> Self {
        let mut left = Self([Decimal::ONE; 3]);
        for l in runs.iter().filter(|r| r.status != "draft" && r.month == month).flat_map(|r| &r.data.lines) {
            if let (Some(e), Some(c)) = (records.iter().find(|e| e.id == l.employee_id), &l.pension) {
                left.less(e, c);
            }
        }
        left
    }

    /// The whole month's shares on the contribution salary of `c`.
    fn whole(e: &Employee, c: &Contribution) -> [Decimal; 3] {
        let p = e.data.pension.clone().map(|p| p.counting(Some(c)));
        let whole = p.and_then(|p| p.contribution(&e.data, 1, 1)).unwrap_or_default();
        [whole.employee, whole.employer, whole.government]
    }

    /// A share whose rate is zero there (no government support from AED 20,000) is used up with the others.
    fn less(&mut self, e: &Employee, c: &Contribution) {
        let mut parts = Self::whole(e, c).into_iter().zip([c.employee, c.employer, c.government]);
        let parts: [_; 3] = std::array::from_fn(|_| parts.next().and_then(|(whole, x)| x.checked_div(whole)));
        let most = parts.iter().flatten().copied().max_by_key(Decimal::abs).unwrap_or_default();
        for (left, part) in self.0.iter_mut().zip(parts) {
            *left -= part.unwrap_or(most);
        }
    }

    /// The contribution `c` of a line of `e`, up to what is left, which it takes.
    pub(super) fn take(&mut self, e: &Employee, c: Option<Contribution>) -> Option<Contribution> {
        let mut c = c?;
        let whole = Self::whole(e, &c);
        for (i, x) in [&mut c.employee, &mut c.employer, &mut c.government].into_iter().enumerate() {
            *x = (*x).min(round2(whole[i] * self.0[i].max(Decimal::ZERO)));
        }
        self.less(e, &c);
        (![c.employee, c.employer, c.government].iter().all(Decimal::is_zero)).then_some(c)
    }
}

/// The version of an employee whose pay was in force in the month ending on `last`: the one saved at its end, or first
/// since when the employee was added here later. Where the month's line was made from another pay (a raise saved ahead,
/// a run made late), the nearest version it was made from, the earlier ones first.
fn base_pay<'a>(
    saved: &'a [(OffsetDateTime, EmployeeData)],
    now: &'a EmployeeData,
    line: Option<&RunLine>,
    last: Date,
) -> &'a EmployeeData {
    let end = last.next_day().expect("a day").midnight().assume_offset(offset!(+4));
    let versions: Vec<_> = saved.iter().map(|(until, d)| (Some(*until), d)).chain([(None, now)]).collect();
    // People adds employees before their pay is set.
    let in_force = versions.iter().position(|(until, d)| until.is_none_or(|u| u > end) && !d.basic.is_zero());
    let at = in_force.unwrap_or(versions.len() - 1);
    let made = |i: &usize| line.is_some_and(|l| versions[*i].1.basic == l.basic && versions[*i].1.fixed() == l.fixed);
    versions[(0..=at).rev().chain(at + 1..versions.len()).find(made).unwrap_or(at)].1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn pay(basic: &str) -> EmployeeData {
        EmployeeData { basic: d(basic), ..Default::default() }
    }

    fn scheme(scheme: &str, registered_on: &str) -> Pension {
        Pension { scheme: scheme.into(), registered_on: registered_on.into(), ..Default::default() }
    }

    fn shares(c: &Contribution) -> (Decimal, Decimal, Decimal) {
        (c.employee, c.employer, c.government)
    }

    #[test]
    fn gpssa_cohorts_follow_the_day_first_insured() {
        // Decree-Law 57/2023: 11% insured, 15% employer of which the government bears 2.5% below AED 20,000.
        let new = scheme("gpssa", "2024-03-01").contribution(&pay("10000"), 30, 30).unwrap();
        assert_eq!((new.scheme.as_str(), shares(&new)), ("gpssa_2023", (d("1100"), d("1250"), d("250"))));
        // The day of the new law is in it; the day before is the 1999 law (5%, 12.5%, the government 2.5%).
        assert_eq!(scheme("gpssa", "2023-10-31").contribution(&pay("10000"), 30, 30).unwrap().scheme, "gpssa_2023");
        let old = scheme("gpssa", "2023-10-30").contribution(&pay("60000"), 30, 30).unwrap();
        assert_eq!((old.scheme.as_str(), old.salary), ("gpssa_1999", d("50000.00")), "capped at AED 50,000");
        assert_eq!(shares(&old), (d("2500"), d("6250"), d("1250")));
    }

    /// Left on 10 November, hired again on the 20th: one insured person and one month, counted in full on the first record
    /// that has pay for it (Decree-Law 57/2023 Art. 11(3)); what an approved run holds stays there, and a half its settlement
    /// booked leaves half. Under the 1999 law the first record's last month is left out, and the new one counts.
    #[test]
    fn someone_hired_again_in_the_month_owes_it_once() {
        let record = |joined: &str, end: Option<&str>, since: &str| Employee {
            id: Uuid::now_v7(),
            data: EmployeeData {
                person_id: "777".into(),
                joining_date: joined.into(),
                end_date: end.map(Into::into),
                pension: Some(scheme("gpssa", since)),
                ..pay("10000")
            },
        };
        let (left, back) = (Some("2026-11-10"), "2026-11-20");
        let staff = [record("2024-03-01", left, "2024-03-01"), record(back, None, "2024-03-01")];
        let of =
            |staff: &[Employee]| crate::payroll::provisions::Terms { rehired: rehired(staff), ..Default::default() };
        let terms = of(&staff);
        let november = date!(2026 - 11 - 01);
        let lines = |staff: &[Employee], month: Date, unpaid: [u32; 2], runs: &[Run]| -> Vec<RunLine> {
            let made = staff.iter().zip(unpaid).filter_map(|(e, leave_days)| {
                let (from, to) = e.data.active_in(month, month_bounds(month).1)?;
                Some(RunLine { leave_days, ..crate::payroll::new_line(e, from, to, &terms) })
            });
            let mut lines: Vec<RunLine> = made.collect();
            for l in &mut lines {
                let e = staff.iter().find(|e| e.id == l.employee_id).unwrap();
                crate::payroll::set_pension(l, e, &terms);
            }
            crate::payroll::once(&mut lines, runs, month, &of(staff));
            lines
        };
        let paid = |lines: &[RunLine]| -> Vec<_> {
            lines.iter().map(|l| l.pension.as_ref().map(|c| (c.employee, c.employer))).collect()
        };
        let whole = Some((d("1100.00"), d("1250.00")));
        for (unpaid, right) in [
            ([0, 0], [whole, None]),
            ([9, 0], [whole, None]),
            ([10, 0], [None, whole]),
            ([0, 11], [whole, None]),
            ([10, 11], [None, None]),
        ] {
            assert_eq!(paid(&lines(&staff, november, unpaid, &[])), right, "{unpaid:?}");
        }
        assert_eq!(paid(&lines(&staff, date!(2026 - 12 - 01), [0, 0], &[])), [whole]);
        let approved = |lines: Vec<RunLine>| Run {
            id: Uuid::now_v7(),
            month: november,
            status: "approved".into(),
            kind: "settlement".into(),
            data: crate::payroll::RunData { lines, ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        // The new record's line is approved with the whole of it: nothing for the first one, whose days turn out paid.
        let mut second = lines(&staff, november, [10, 0], &[]);
        second.remove(0);
        let mut first = lines(&staff, november, [0, 0], &[approved(second)]);
        first.truncate(1);
        assert_eq!(paid(&first), [None]);
        // Settled for 6 to 10 November, 5 of its 10 days; the run has five unpaid ones before and leaves half to the new one.
        let settled = crate::payroll::new_line(&staff[0], date!(2026 - 11 - 06), date!(2026 - 11 - 10), &terms);
        assert_eq!(paid(std::slice::from_ref(&settled)), [Some((d("550.00"), d("625.00")))]);
        let mut run = lines(&staff, november, [0, 0], &[]);
        (run[0].end, run[0].leave_days) = ("2026-11-05".into(), 5);
        crate::payroll::once(&mut run, &[approved(vec![settled])], november, &terms);
        assert_eq!(paid(&run), [None, Some((d("550.00"), d("625.00")))]);
        // On 20,000 the first record has no government support, and the second, on 10,000, owes none for the month either.
        let mut raised = staff.clone();
        raised[0].data.basic = d("20000");
        let made = lines(&raised, november, [0, 0], &[]);
        let all: Vec<_> = made.iter().map(|l| l.pension.as_ref().map(shares)).collect();
        assert_eq!(all, [Some((d("2200"), d("3000"), d("0"))), None]);
        // A month later, or under the 1999 law, both records count for themselves.
        let later = [record("2024-03-01", left, "2024-03-01"), record("2026-12-01", None, "2024-03-01")];
        assert_eq!(paid(&lines(&later, november, [0, 0], &[])), [whole]);
        assert_eq!(paid(&lines(&later, date!(2026 - 12 - 01), [0, 0], &[])), [whole]);
        assert!(rehired(&[record("2020-03-01", left, "2020-03-01"), record(back, None, "2020-03-01")]).is_empty());
    }

    #[test]
    fn the_salary_has_a_floor_a_cap_and_the_support_stops_at_20000() {
        let p = scheme("gpssa", "2024-01-01");
        let low = p.contribution(&pay("2000"), 31, 31).unwrap();
        assert_eq!((low.salary, low.employee), (d("3000.00"), d("330.00")), "raised to the AED 3,000 floor");
        let high = p.contribution(&pay("90000"), 31, 31).unwrap();
        assert_eq!((high.salary, shares(&high)), (d("70000.00"), (d("7700"), d("10500"), d("0"))));
        // Below AED 20,000 the government bears 2.5 points; at AED 20,000 the employer bears all 15%.
        assert_eq!(
            shares(&p.contribution(&pay("19999.99"), 30, 30).unwrap()),
            (d("2200.00"), d("2500.00"), d("500.00"))
        );
        assert_eq!(shares(&p.contribution(&pay("20000.00"), 30, 30).unwrap()), (d("2200.00"), d("3000.00"), d("0.00")));
        // A ten-day allocation from a full month of thirty days.
        assert_eq!(p.contribution(&pay("10000"), 10, 30).unwrap().employee, d("366.67"));
    }

    #[test]
    fn gpssa_final_month_depends_on_the_law_and_the_end_date() {
        let data = EmployeeData { joining_date: "2024-01-01".into(), ..pay("10000") };
        let first = date!(2026 - 04 - 01);
        let last = date!(2026 - 04 - 30);
        let part = date!(2026 - 04 - 29);
        let old = scheme("gpssa", "2023-10-30");
        assert!(old.for_salary(&data, first, part, part).is_none());
        assert_eq!(old.for_salary(&data, first, last, last).unwrap().employee, d("500"));
        let new = scheme("gpssa", "2023-10-31");
        let a = new.for_salary(&data, first, date!(2026 - 04 - 10), part).unwrap();
        let b = new.for_salary(&data, date!(2026 - 04 - 11), part, part).unwrap();
        assert_eq!(
            (a.employee + b.employee, a.employer + b.employer, a.government + b.government),
            (d("1100"), d("1250"), d("250"))
        );
    }

    /// November booked in full on 10,000, the last day then the 20th: under the 1999 law the partial final month does not
    /// count, under the 2023 one it counts in full, and the ADPF counts 20 of its 30 days.
    #[test]
    fn a_month_booked_past_the_last_day_is_put_right() {
        let data = EmployeeData { joining_date: "2022-01-01".into(), ..pay("10000") };
        let back = |fund: &str, since: &str| {
            let p = scheme(fund, since);
            let booked = p.contribution(&data, 30, 30).unwrap();
            booked.not_owed(p, &data, date!(2026 - 11 - 01), date!(2026 - 11 - 20)).map(|c| shares(&c))
        };
        assert_eq!(back("gpssa", "2020-01-01"), Some((d("-500"), d("-1250"), d("-250"))));
        assert_eq!(back("gpssa", "2024-01-01"), None);
        assert_eq!(back("adpf", "2020-01-01"), Some((d("-166.67"), d("-500"), d("0"))));
        // Raised to 16,000 on the 16th: booked on 13,000 (1,430 and 1,950), owed on (15 x 10,000 + 5 x 16,000) / 20 = 11,500
        // for 20 of 30 days, 843.33 and 1,150. A salary typed for the fund stays 13,000: 953.33 and 1,300.
        let before = vec![crate::payroll::pay::Pay { basic: d("10000"), ..Default::default() }];
        let raised =
            EmployeeData { pay_from: Some("2026-11-16".into()), pay_before: before, basic: d("16000"), ..data };
        let (from, end) = (date!(2026 - 11 - 01), date!(2026 - 11 - 30));
        let p = scheme("adpf", "2024-01-01");
        let booked = p.for_salary(&raised, from, end, end).unwrap();
        assert_eq!(shares(&booked), (d("1430"), d("1950"), d("0")));
        let back =
            |booked: Contribution| booked.not_owed(p.clone(), &raised, from, date!(2026 - 11 - 20)).map(|c| shares(&c));
        assert_eq!(back(booked.clone()), Some((d("-586.67"), d("-800"), d("0"))));
        assert_eq!(back(Contribution { typed: true, ..booked }), Some((d("-476.67"), d("-650"), d("0"))));
    }

    #[test]
    fn components_registered_salary_adpf_and_gcc() {
        let data = EmployeeData { basic: d("8000"), housing: d("3000"), transport: d("1000"), ..Default::default() };
        let mut p = scheme("gpssa", "2024-01-01");
        assert_eq!(p.contribution(&data, 30, 30).unwrap().salary, d("12000.00"), "all fixed pay by default");
        p.components = vec!["basic".into(), "housing".into()];
        assert_eq!(p.contribution(&data, 30, 30).unwrap().salary, d("11000.00"));
        p.salary = Some(d("9500"));
        assert_eq!(p.contribution(&data, 30, 30).unwrap().salary, d("9500.00"), "the registered salary wins");
        // ADPF: new members from 1 December 2023 pay 11%, earlier ones 5%; the employer 15%, no support.
        let new = scheme("adpf", "2023-12-01").contribution(&pay("10000"), 30, 30).unwrap();
        assert_eq!((new.scheme.as_str(), shares(&new)), ("adpf_new", (d("1100"), d("1500"), d("0"))));
        let old = scheme("adpf", "2023-11-30").contribution(&pay("10000"), 30, 30).unwrap();
        assert_eq!((old.scheme.as_str(), old.employee), ("adpf_in_service", d("500.00")));
        // Law 18/2023: at least AED 6,000 for both cohorts (5% is 300, 11% is 660).
        let low = |since: &str| scheme("adpf", since).contribution(&pay("5000"), 30, 30).unwrap();
        assert_eq!((low("2023-11-30").salary, low("2023-11-30").employee), (d("6000.00"), d("300.00")));
        assert_eq!((low("2023-12-01").salary, low("2023-12-01").employee), (d("6000.00"), d("660.00")));
        // A Saudi national whose home employer rate (16%) exceeds the UAE employer's 15%: he pays the excess.
        let gcc = Pension {
            country: Some("SA".into()),
            employee_rate: Some(d("9")),
            employer_rate: Some(d("16")),
            ..scheme("gcc", "2020-01-01")
        };
        let c = gcc.contribution(&pay("10000"), 30, 30).unwrap();
        assert_eq!((c.scheme.as_str(), shares(&c)), ("gcc_sa", (d("1000.00"), d("1500.00"), d("0.00"))));
        // A home rate above 15% that a support brings below it moves nothing to the insured.
        let supported = Pension { government_rate: Some(d("5")), ..gcc };
        assert_eq!(
            shares(&supported.contribution(&pay("10000"), 30, 30).unwrap()),
            (d("900.00"), d("1100.00"), d("500.00"))
        );
        // A rate override (the Cabinet changes the support): 3% of the employer's 15%.
        let p = Pension { government_rate: Some(d("3")), ..scheme("gpssa", "2024-01-01") };
        assert_eq!(shares(&p.contribution(&pay("10000"), 30, 30).unwrap()), (d("1100"), d("1200"), d("300")));
    }

    #[test]
    fn the_january_pay_is_the_base_of_the_year() {
        use time::macros::datetime;
        let last = date!(2026 - 01 - 31);
        // 15,000 until a raise saved on 2 July.
        let saved = [(datetime!(2026-07-02 09:00 +4), pay("15000"))];
        let now = pay("17000");
        assert_eq!(base_pay(&saved, &now, None, last).basic, d("15000"));
        // Saved on the last day of January (UAE time): in force; an hour into February: not.
        let evening = [(datetime!(2026-01-31 23:59 +4), pay("15000"))];
        assert_eq!(base_pay(&evening, &now, None, last).basic, d("17000"));
        let february = [(datetime!(2026-02-01 01:00 +4), pay("15000"))];
        assert_eq!(base_pay(&february, &now, None, last).basic, d("15000"));
        // A raise from February saved in January, after January's run was made: the run's pay was January's.
        let line = RunLine { basic: d("15000"), fixed: d("15000"), ..Default::default() };
        assert_eq!(base_pay(&evening, &now, Some(&line), last).basic, d("15000"));
        // Added here in June without pay, set two days later: the first pay known.
        let late = [(datetime!(2026-06-03 09:00 +4), pay("0")), (datetime!(2026-09-01 09:00 +4), pay("12000"))];
        assert_eq!(base_pay(&late, &now, None, last).basic, d("12000"));
        assert_eq!(base_pay(&[], &now, None, last).basic, d("17000"));
        // Pay moved between allowances, the total kept, before January: the version in force counts, not the first alike.
        let split = |housing: &str, transport: &str| EmployeeData {
            housing: d(housing),
            transport: d(transport),
            ..pay("10000")
        };
        let moved = [
            (datetime!(2025-12-31 09:00 +4), split("2000", "0")),
            (datetime!(2026-02-01 09:00 +4), split("1000", "1000")),
        ];
        let line = RunLine { basic: d("10000"), fixed: d("12000"), ..Default::default() };
        assert_eq!(base_pay(&moved, &now, Some(&line), last).housing, d("1000"));
    }

    #[test]
    fn validation() {
        let mut e = Errors::default();
        Pension { scheme: "gcc".into(), ..Default::default() }.check(&mut e);
        let fields: Vec<&str> = e.0.iter().map(|(f, _)| f.as_str()).collect();
        for f in ["pension.registered_on", "pension.country", "pension.employee_rate", "pension.employer_rate"] {
            assert!(fields.contains(&f), "{f}: {fields:?}");
        }
        let mut e = Errors::default();
        Pension { country: Some("SA".into()), ..scheme("gpssa", "2024-01-01") }.check(&mut e);
        assert_eq!(e.0, vec![("pension.country".to_string(), "invalid")]);
    }
}
