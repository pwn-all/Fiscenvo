//! An employee's pay over time (docs/PAYROLL.md "A change of pay"): the pay saved applies from its first day, and the
//! pays it replaced stay on the record, taken from the version each change replaced (the amendment history has the same
//! changes with who made them). A month whose pay changes within it is paid by the days of each pay, and everything that
//! depends on the month's pay takes it from `RunLine::pay`.
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use super::{EmployeeData, Run, RunLine, month_bounds};
use crate::validate as v;

/// A monthly pay and the first day it applies on (none: since the employee joined).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Pay {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub basic: Decimal,
    pub housing: Decimal,
    pub transport: Decimal,
    pub other_allowances: Decimal,
}

impl Pay {
    pub fn fixed(&self) -> Decimal {
        self.basic + self.housing + self.transport + self.other_allowances
    }

    fn since(&self) -> Option<Date> {
        self.from.as_deref().and_then(v::parse_date)
    }

    fn same(&self, other: &Self) -> bool {
        Self { from: None, ..self.clone() } == Self { from: None, ..other.clone() }
    }
}

/// `of` each pay times the days it covers, up to `end`, and the days: divided last, so that a sum loses no fils. Every
/// pay has its first day (`EmployeeData::pays_in`).
pub(super) fn weigh(pays: &[Pay], end: Date, of: impl Fn(&Pay) -> Decimal) -> (Decimal, Decimal) {
    let after = end.next_day().expect("a day");
    let first = |p: &Pay| p.since().expect("dated pay");
    let mut sum = Decimal::ZERO;
    for (i, p) in pays.iter().enumerate() {
        let next = pays.get(i + 1).map_or(after, first);
        sum += of(p) * Decimal::from((next - first(p)).whole_days());
    }
    (sum, Decimal::from((after - first(&pays[0])).whole_days()))
}

fn average(pays: &[Pay], end: Date) -> Pay {
    let of = |f: fn(&Pay) -> Decimal| {
        let (sum, days) = weigh(pays, end, f);
        sum / days
    };
    Pay {
        from: None,
        basic: of(|p| p.basic),
        housing: of(|p| p.housing),
        transport: of(|p| p.transport),
        other_allowances: of(|p| p.other_allowances),
    }
}

impl EmployeeData {
    fn pay(&self) -> Pay {
        Pay {
            from: self.pay_from.clone(),
            basic: self.basic,
            housing: self.housing,
            transport: self.transport,
            other_allowances: self.other_allowances,
        }
    }

    /// The same person with this pay, whatever the day.
    pub(super) fn paid(&self, p: Pay) -> Self {
        let Pay { basic, housing, transport, other_allowances, .. } = p;
        Self { basic, housing, transport, other_allowances, pay_from: None, pay_before: Vec::new(), ..self.clone() }
    }

    /// The same person with the pay of a line, each part from its first day.
    pub(super) fn paid_as(&self, l: &RunLine) -> Self {
        let mut parts = l.pay_parts.clone();
        let last = parts.pop().unwrap_or_else(|| l.pay());
        Self { pay_from: last.from.clone(), pay_before: parts, ..self.paid(last) }
    }

    /// Every pay of the record, the oldest first; the first one counts for all the days before it too.
    fn pays(&self) -> Vec<Pay> {
        self.pay_before.iter().cloned().chain([self.pay()]).collect()
    }

    /// The employee as paid on `day`, whatever change is still to come or came later.
    pub(crate) fn on(&self, day: Date) -> Self {
        let mut pays = self.pays();
        let at = pays.iter().rposition(|p| p.since().is_none_or(|from| from <= day)).unwrap_or(0);
        self.paid(pays.swap_remove(at))
    }

    /// The pays of the days `from`..=`to`, each from its first day among them.
    pub(super) fn pays_in(&self, from: Date, to: Date) -> Vec<Pay> {
        let mut out = vec![Pay { from: Some(from.to_string()), ..self.on(from).pay() }];
        for p in self.pays().into_iter().filter(|p| p.since().is_some_and(|d| from < d && d <= to)) {
            if !out.last().is_some_and(|last| last.same(&p)) {
                out.push(p);
            }
        }
        out
    }

    /// The employee as paid for the days `from`..=`to`: each pay by its days.
    pub(crate) fn over(&self, from: Date, to: Date) -> Self {
        self.paid(average(&self.pays_in(from, to), to))
    }

    /// Whether the record says itself what the pay of `day` was: a dated change came by then, or replaced its pay.
    pub(super) fn knows_pay_of(&self, day: Date) -> bool {
        self.pays().iter().any(|p| p.since().is_some_and(|from| from <= day))
    }

    /// The change of pay still to come on `today`, with its first day.
    pub(crate) fn coming(&self, today: Date) -> Option<Date> {
        self.pay().since().filter(|from| *from > today)
    }

    /// Dates the pay saved over `previous`: from the day given, else from `prepared`. A pay that stays the same keeps its
    /// day, or moves to the one given. Pays from that day on are replaced, the ones before it are kept.
    pub(super) fn date_pay(&mut self, previous: &Self, prepared: Date) {
        let (new, old) = (self.pay(), previous.pay());
        self.pay_before.clone_from(&previous.pay_before);
        // People adds employees before their pay is set: there was none before it.
        let changed = !new.same(&old) && !old.basic.is_zero();
        let given = new.since().filter(|_| changed || new.from != old.from);
        if !changed && given.is_none() {
            self.pay_from = old.from;
            return;
        }
        if changed {
            self.pay_before.push(old);
        }
        let mut from = Some(given.unwrap_or(prepared));
        self.pay_before.retain(|p| p.since().is_none_or(|day| Some(day) < from));
        // Changed back: the pay never stopped.
        while self.pay_before.last().is_some_and(|p| p.same(&new)) {
            from = self.pay_before.pop().and_then(|p| p.since());
        }
        // The first pay of all has no first day: it is the one they joined on.
        if self.pay_before.is_empty() || v::parse_date(&self.joining_date) >= from {
            self.pay_before.clear();
            from = None;
        }
        self.pay_from = from.map(|d| d.to_string());
    }
}

impl RunLine {
    /// The monthly pay the line's days are paid on: the contract's, or, where it changed within them, each pay by its
    /// days. Unpaid days, overtime, contributions, the limits on deductions and the slip all count on this one; what is
    /// owed at the month end (provisions, encashed leave) counts on the pay of the last day, `basic` and `fixed`.
    pub fn pay(&self) -> Pay {
        if self.pay_parts.is_empty() {
            let [housing, transport, other_allowances] =
                self.allowances.unwrap_or([Decimal::ZERO, Decimal::ZERO, self.fixed - self.basic]);
            return Pay { from: None, basic: self.basic, housing, transport, other_allowances };
        }
        average(&self.pay_parts, self.period().1)
    }

    /// The fixed pay of `from`..=`to` within the line, a month, summed over the days (`weigh`).
    pub(super) fn fixed_over(&self, from: Date, to: Date) -> Decimal {
        if self.pay_parts.is_empty() {
            return self.fixed * Decimal::from((to - from).whole_days() + 1);
        }
        let day = |p: &Pay| p.since().expect("dated pay");
        let mut parts: Vec<Pay> = self.pay_parts.iter().filter(|p| day(p) <= to).cloned().collect();
        let before = parts.iter().filter(|p| day(p) <= from).count();
        parts.drain(..before.saturating_sub(1));
        if let Some(p) = parts.first_mut() {
            p.from = Some(from.to_string());
        }
        weigh(&parts, to, Pay::fixed).0
    }
}

/// The first of the month being prepared for an employee, which a change of pay applies from unless another day is
/// given: the month after the last approved run that paid them; before any, the day they joined.
pub(super) fn prepared(runs: &[Run], employee: Uuid, joining: &str) -> Date {
    let paid = runs.iter().filter(|r| r.status != "draft" && r.kind == "regular");
    let months = paid.filter(|r| r.data.lines.iter().any(|l| l.employee_id == employee)).map(|r| r.month);
    let next = months.max().map(|m| month_bounds(m).1.next_day().expect("a day"));
    next.or_else(|| v::parse_date(joining)).unwrap_or(Date::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payroll::{Employee, new_line, provisions};
    use std::str::FromStr;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn paid(basic: &str) -> EmployeeData {
        EmployeeData { joining_date: "2024-01-01".into(), basic: d(basic), ..Default::default() }
    }

    /// `previous` saved again with another basic and first day, November the last month paid.
    fn saved(previous: &EmployeeData, basic: &str, from: Option<&str>) -> EmployeeData {
        let mut e = EmployeeData { basic: d(basic), pay_from: from.map(Into::into), ..previous.clone() };
        e.date_pay(previous, date!(2026 - 12 - 01));
        e
    }

    fn basics(e: &EmployeeData) -> Vec<(Option<&str>, Decimal)> {
        let before = e.pay_before.iter().map(|p| (p.from.as_deref(), p.basic));
        before.chain([(e.pay_from.as_deref(), e.basic)]).collect()
    }

    #[test]
    fn a_change_keeps_the_pay_before_it() {
        let e = paid("10000");
        let raised = saved(&e, "16000", Some("2026-12-16"));
        assert_eq!(basics(&raised), [(None, d("10000")), (Some("2026-12-16"), d("16000"))]);
        assert_eq!(raised.on(date!(2026 - 12 - 15)).basic, d("10000"));
        assert_eq!(raised.on(date!(2026 - 12 - 16)).basic, d("16000"));
        assert_eq!(raised.coming(date!(2026 - 12 - 15)), Some(date!(2026 - 12 - 16)));
        assert_eq!(raised.coming(date!(2026 - 12 - 16)), None);
        // Without a day: the month being prepared. Another edit keeps the day.
        assert_eq!(saved(&e, "16000", None).pay_from.as_deref(), Some("2026-12-01"));
        assert_eq!(basics(&saved(&raised, "16000", None)), basics(&raised));
        // The same pay on another day moves the change; a further one follows it.
        let moved = saved(&raised, "16000", Some("2027-01-01"));
        assert_eq!(basics(&moved), [(None, d("10000")), (Some("2027-01-01"), d("16000"))]);
        let more = saved(&raised, "18000", Some("2027-02-01"));
        assert_eq!(more.on(date!(2027 - 01 - 31)).basic, d("16000"));
        assert_eq!((more.pay_before.len(), more.on(date!(2027 - 02 - 01)).basic), (2, d("18000")));
        // From an earlier day it replaces what was to come; the old pay from the same day takes the change back.
        assert_eq!(saved(&more, "17000", Some("2026-12-10")).pay_before.len(), 1);
        assert_eq!(basics(&saved(&raised, "10000", Some("2026-12-16"))), [(None, d("10000"))]);
        // Before anything was paid the change counts from the joining day, and so does the first pay of all.
        let mut new = paid("12000");
        new.date_pay(&e, prepared(&[], Uuid::nil(), "2024-01-01"));
        assert_eq!(basics(&new), [(None, d("12000"))]);
        assert_eq!(basics(&saved(&paid("0"), "9000", None)), [(None, d("9000"))]);
    }

    /// 10,000 raised to 16,000 on 16 December: 10,000 × 15 / 31 + 16,000 × 16 / 31 = 13,096.77, whatever counts on the
    /// month's pay on the same, and what is owed at the month end on 16,000.
    #[test]
    fn a_month_is_paid_by_the_days_of_each_pay() {
        let mut data = saved(&paid("10000"), "16000", Some("2026-12-16"));
        data.eos = Some(provisions::Eos { scheme: "dews".into(), from: "2024-01-01".into(), basic: None });
        let terms = provisions::Terms::default();
        let line = |data: &EmployeeData, from, to| {
            new_line(&Employee { id: Uuid::nil(), data: data.clone() }, from, to, &terms)
        };
        let december = line(&data, date!(2026 - 12 - 01), date!(2026 - 12 - 31));
        assert_eq!((december.fixed_paid(), december.basic, december.fixed), (d("13096.77"), d("16000"), d("16000")));
        assert_eq!(december.sif_amounts(), (d("13096.77"), d("0")));
        // Contributions: 5.83% to DEWS, 763.54.
        assert_eq!(december.scheme.as_ref().unwrap().amount, d("763.54"));
        // Five unpaid days: 406,000 / 31 × 26 / 31.
        assert_eq!(RunLine { leave_days: 5, ..december.clone() }.fixed_paid(), d("10984.39"));
        // The months around it are paid on one pay each.
        let november = line(&data, date!(2026 - 11 - 01), date!(2026 - 11 - 30));
        assert_eq!((november.fixed_paid(), november.pay_parts.len()), (d("10000.00"), 0));
        assert_eq!(line(&data, date!(2027 - 01 - 01), date!(2027 - 01 - 31)).fixed_paid(), d("16000.00"));
        // Joined on 10 December: 6 days on 10,000 and 16 on 16,000, of 31.
        let joined = line(&data, date!(2026 - 12 - 10), date!(2026 - 12 - 31));
        assert_eq!((joined.fixed_paid(), joined.pay_parts.len()), (d("10193.55"), 2));
        assert_eq!(joined.fixed_over(date!(2026 - 12 - 12), date!(2026 - 12 - 17)), d("72000"));
        // An ADPF member first registered in 2024: 11% of the month's pay, 1,440.65.
        data.nationality = "AE".into();
        data.eos = None;
        data.pension = Some(crate::payroll::pension::Pension {
            scheme: "adpf".into(),
            registered_on: "2024-01-01".into(),
            ..Default::default()
        });
        let insured = line(&data, date!(2026 - 12 - 01), date!(2026 - 12 - 31)).pension.unwrap();
        assert_eq!((insured.salary, insured.employee), (d("13096.77"), d("1440.65")));
    }
}
