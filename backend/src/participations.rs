//! Participation exemption register (CT Law Art. 22-23; Ministerial Decisions 116/2023 and 302/2024). Rules: docs/CORPORATE-TAX.md,
//! "Participations".
//!
//! A company records each holding in another juridical person once (the CT profile) and, in each return, the income
//! from it: dividends, gains or losses on disposal, exchange differences and impairment (Art. 23(5)). Each line is
//! exempt when the holding passes the conditions on its date, else taxed with the condition that failed:
//! - Dividends from a juridical person resident in the UAE are exempt whatever the holding (Art. 22(1)).
//! - Otherwise (Art. 23(2)): 5% or more of the shares, or an acquisition cost of AED 4,000,000 or more (Art. 23(11);
//!   MD 116/2023 Art. 8(1)); held for 12 months, or the intention to (a disposal needs the 12 months to have passed,
//!   Art. 23(5)(b)); subject to a tax similar to Corporate Tax at 9% or more (Art. 23(2)(b); MD 116/2023 Art. 6),
//!   deemed met for a Qualifying Free Zone Person or an Exempt Person (Art. 23(4)) and for a UAE resident; at least 5%
//!   of the profits and of the liquidation proceeds (Art. 23(2)(c)); and the 50% asset test (Art. 23(2)(d)), which only
//!   the company can confirm. For periods from 2025 the cost alternative covers the rights condition too
//!   and the asset test applies to Related Parties (MD 302/2024 Arts. 8–10, 15–16).
//!
//! An impairment deducted before the holding qualified is taken back out of its later exempt income (Art. 23(6)(b);
//! [`recapture`]). Holdings linked by their issuer reference that reach the 5% or the cost only together need the 12
//! months together, from the day they did (MD 302/2024 Arts. 3, 8(6)).
//!
//! Not modelled: a loss on liquidation stays deductible (Art. 23(8)); the claw-back when a holding meant to be kept
//! 12 months is sold earlier (Art. 23(10)) is flagged, not computed. A common issuer reference links the
//! holdings of Tax Group members. Qualifying Group interests outside it need separate assessment.
use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::calc::round2;
use crate::validate::{self as v, Errors};

pub const MIN_PERCENT: i64 = 5;
/// MD 116/2023 Art. 8(1).
pub const MIN_COST: i64 = 4_000_000;
/// The Corporate Tax rate a Participation's own tax must reach (Art. 23(2)(b), Art. 3(1)(b)).
pub const MIN_RATE: i64 = 9;
/// Income from a Participating Interest (Art. 23(5)(a)-(d)); amounts are gains positive, losses negative.
pub const KINDS: [&str; 4] = ["dividend", "disposal", "fx", "impairment"];

/// A holding in another juridical person.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Participation {
    pub id: Uuid,
    pub name: String,
    /// Country of its tax residence, ISO alpha-2.
    pub country: String,
    /// Shared legal registration reference, scoped to the country. Never identify an issuer by name alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer_ref: Option<String>,
    /// Share of its capital held, in percent.
    pub percent: Decimal,
    /// Aggregated acquisition cost in AED (MD 116/2023 Art. 8(2)), when known.
    pub acquisition_cost: Option<Decimal>,
    pub acquired_on: String,
    /// Art. 23(9) exchange, first transfer for a continuous Art. 27 series.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange_on: Option<String>,
    /// Bought to be held for 12 months or more (Art. 23(2)(a)).
    pub intends_12_months: bool,
    /// The headline (or demonstrated effective) rate of the tax on its profits, in percent (MD 116/2023 Art. 6).
    pub tax_rate: Option<Decimal>,
    /// A Qualifying Free Zone Person or an Exempt Person (Art. 23(4)).
    pub qfzp_or_exempt: bool,
    /// Its shares give at least 5% of the profits available for distribution and of the liquidation proceeds.
    pub rights_5: bool,
    /// Confirmed: not more than 50% of its direct and indirect assets are holdings that would not qualify (Art. 23(2)(d)).
    pub asset_test: bool,
    /// Only an explicit unrelated holding can dispense with the asset test from 2025.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_party: Option<bool>,
    pub disposed_on: Option<String>,
}

/// Income from a participation in one Tax Period.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Income {
    pub participation: Uuid,
    pub kind: String,
    pub date: String,
    /// In AED, included in the accounting income: gains positive, losses negative.
    pub amount: Decimal,
    pub description: Option<String>,
    /// Art. 23(6)(a), deductible by the issuer under its own tax law.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer_deduction: Option<Decimal>,
}

/// One income line and whether it is exempt, with the condition that failed or the article that exempts it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Line {
    pub participation: Uuid,
    pub name: String,
    pub kind: String,
    pub date: String,
    pub amount: Decimal,
    pub exempt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exempt_portion: Option<Decimal>,
    /// "art_22_1" (UAE dividend) or "art_23"; the failed condition otherwise.
    pub reason: String,
    /// What of its exempt income stays taxed for impairments deducted before the holding qualified (`recapture`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recaptured: Option<Decimal>,
    /// The accounts of the realisation basis hold it too (Art. 20(3)): an exempt line leaves Taxable Income as exempt,
    /// once; another only as unrealised (`corporate_tax::participation_lines`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub election: bool,
    /// Those accounts may hold it among other entries, and nothing says so: the user is asked.
    #[serde(skip)]
    pub unmatched: bool,
}

impl Line {
    /// The realisation basis may leave it out too, or an impairment the holding's later income would be taxed for: the user
    /// is asked.
    pub(crate) fn unclear(&self) -> bool {
        self.unmatched && (self.exempt || self.kind == "impairment")
    }
}

/// The first day of its 12 months, that of the first exchange of a continuous series (MD 302/2024 Art. 4).
fn first_day(p: &Participation) -> Option<Date> {
    v::parse_date(p.exchange_on.as_deref().unwrap_or(&p.acquired_on))
}

fn same_issuer(p: &Participation, other: &Participation) -> bool {
    let reference = p.issuer_ref.as_ref().zip(other.issuer_ref.as_ref());
    other.country == p.country && reference.is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// `linked` reach the minimum interest together on `day` (Arts. 23(2), 23(11)).
fn enough(linked: &[&Participation], day: Date) -> bool {
    let (mut percent, mut cost) = (Decimal::ZERO, Decimal::ZERO);
    for p in linked {
        let ended = p.disposed_on.as_deref().is_some_and(|d| v::parse_date(d).is_none_or(|end| day > end));
        if !ended && first_day(p).is_some_and(|start| day >= start) {
            percent += p.percent;
            cost += p.acquisition_cost.unwrap_or_default();
        }
    }
    percent >= Decimal::from(MIN_PERCENT) || cost >= Decimal::from(MIN_COST)
}

/// The spans of days `linked` reach the minimum interest together without interruption, oldest first; the last day of one
/// still running is `None`.
fn spans(linked: &[&Participation]) -> Vec<(Date, Option<Date>)> {
    let end = |p: &Participation| p.disposed_on.as_deref().and_then(v::parse_date).and_then(Date::next_day);
    let mut days: Vec<Date> = linked.iter().flat_map(|p| [first_day(p), end(p)]).flatten().collect();
    days.sort();
    let mut out: Vec<(Date, Option<Date>)> = Vec::new();
    for day in days {
        let open = out.last_mut().filter(|span| span.1.is_none());
        if !enough(linked, day) {
            if let Some(span) = open {
                span.1 = day.previous_day();
            }
        } else if open.is_none() {
            out.push((day, None));
        }
    }
    out
}

/// 12 months from `start` end after `day`.
fn under_a_year(start: Date, day: Date) -> bool {
    crate::sales::add_months(start, 12).is_none_or(|full| day < full)
}

fn held_on(p: &Participation, day: Date) -> bool {
    v::parse_date(&p.acquired_on).is_some_and(|start| day >= start)
        && p.disposed_on.as_deref().is_none_or(|d| v::parse_date(d).is_some_and(|end| day <= end))
}

fn held_for_year(p: &Participation, day: Date) -> bool {
    first_day(p).is_some_and(|start| !under_a_year(start, day))
}

/// Why `p` does not exempt income of `kind` dated `day` (`None`: exempt), checked in the order of Art. 23(2).
fn failure(p: &Participation, kind: &str, day: Date, start: Date) -> Option<&'static str> {
    if !held_on(p, day) {
        return Some("outside_holding");
    }
    if p.country == "AE" && kind == "dividend" {
        return None; // Art. 22(1)
    }
    if let Some(exchange) = &p.exchange_on
        && v::parse_date(exchange).and_then(|d| crate::sales::add_months(d, 24)).is_none_or(|until| day < until)
    {
        return Some("exchange_restricted");
    }
    let cost = p.acquisition_cost.is_some_and(|c| c >= Decimal::from(MIN_COST));
    if p.percent < Decimal::from(MIN_PERCENT) && !cost {
        return Some("ownership_below_5");
    }
    if !held_for_year(p, day) && (kind == "disposal" || !p.intends_12_months) {
        return Some("held_under_12_months");
    }
    let taxed = p.country == "AE" || p.qfzp_or_exempt || p.tax_rate.is_some_and(|r| r >= Decimal::from(MIN_RATE));
    if !taxed {
        return Some("taxed_below_9");
    }
    // MD 302/2024 Arts. 8–9, 15–16. It is the Tax Period's start, not the income date.
    let revised = start.year() >= 2025;
    if !(p.rights_5 || revised && cost) {
        return Some("rights_below_5");
    }
    if !p.asset_test && (!revised || p.related_party != Some(false)) {
        return Some("asset_test");
    }
    None
}

/// The period's income lines, tested; a line whose holding was removed from the register is not exempt.
pub fn lines(register: &[Participation], income: &[Income], start: Date, end: Date) -> Vec<Line> {
    lines_with_holdings(register, income, start, end, &[])
}

/// MD 302/2024 Art. 3, CTGTGR1 §8.4.2. Combine ownership and acquisition
/// cost at the income date. Conditions on the earning holding, and its own
/// recorded amount, remain separate from the other members' income. A disposal needs
/// 12 months of the interest together where the holding alone is below it.
pub(crate) fn lines_with_holdings(
    register: &[Participation],
    income: &[Income],
    start: Date,
    end: Date,
    others: &[&Participation],
) -> Vec<Line> {
    let combined = |p: &Participation, day: Date| {
        let mut total = p.clone();
        for other in register.iter().filter(|x| x.id != p.id).chain(others.iter().copied()) {
            if same_issuer(p, other) && held_on(other, day) && (other.intends_12_months || held_for_year(other, day)) {
                total.percent += other.percent;
                if let Some(cost) = other.acquisition_cost {
                    *total.acquisition_cost.get_or_insert(Decimal::ZERO) += cost;
                }
            }
        }
        total
    };
    let young = |p: &Participation, day: Date| {
        !enough(&[p], day)
            && spans(&linked(p, register, others))
                .iter()
                .any(|(start, last)| *start <= day && last.is_none_or(|l| day <= l) && under_a_year(*start, day))
    };
    income
        .iter()
        .map(|i| {
            let p = register.iter().find(|p| p.id == i.participation);
            let fails = match (p, v::parse_date(&i.date)) {
                (_, Some(day)) if !(start..=end).contains(&day) => Some("outside_period"),
                (Some(p), Some(day)) => failure(&combined(p, day), &i.kind, day, start)
                    .or_else(|| (i.kind == "disposal" && young(p, day)).then_some("held_under_12_months")),
                _ => Some("unknown_participation"),
            };
            let reason = match (fails, p) {
                (Some(f), _) => f,
                (None, Some(p)) if p.country == "AE" && i.kind == "dividend" => "art_22_1",
                _ if i.kind == "dividend" && i.issuer_deduction.is_some_and(|v| v > Decimal::ZERO && v >= i.amount) => {
                    "issuer_deduction"
                }
                _ => "art_23",
            };
            Line {
                participation: i.participation,
                name: p.map(|p| p.name.clone()).unwrap_or_default(),
                kind: i.kind.clone(),
                date: i.date.clone(),
                amount: round2(i.amount),
                exempt: fails.is_none() && reason != "issuer_deduction",
                exempt_portion: i
                    .issuer_deduction
                    .filter(|v| reason == "art_23" && i.kind == "dividend" && *v > Decimal::ZERO)
                    .map(|v| round2(i.amount - v)),
                reason: reason.into(),
                recaptured: None,
                election: false,
                unmatched: false,
            }
        })
        .collect()
}

/// `p` and the other holdings in its issuer.
fn linked<'a>(
    p: &'a Participation,
    register: &'a [Participation],
    others: &[&'a Participation],
) -> Vec<&'a Participation> {
    let rest = register.iter().filter(|x| x.id != p.id).chain(others.iter().copied());
    [p].into_iter().chain(rest.filter(|x| same_issuer(p, x))).collect()
}

/// Impairments deducted while a holding did not qualify, not yet taken back, by holding.
pub(crate) type Deducted = BTreeMap<Uuid, Decimal>;

/// Art. 23(6)(b): exempt income of a holding stays taxed up to the impairments `deducted` before it qualified, in the
/// order of time. An impairment of these lines that is deducted joins them, its taxed reversal leaves them; one the
/// realisation basis leaves out was not deducted. `kept`: the lines are a filed return's and stay as they are; returns
/// whether they exempt income that had to be taxed.
pub(crate) fn recapture(lines: &mut [Line], deducted: &mut Deducted, kept: bool) -> bool {
    let mut missed = false;
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by_key(|&i| v::parse_date(&lines[i].date));
    for i in order {
        let l = &mut lines[i];
        let taken = l.recaptured.unwrap_or_default();
        if l.reason == "art_23" || !taken.is_zero() {
            let open = taken + if l.exempt { l.exempt_portion.unwrap_or(l.amount) } else { Decimal::ZERO };
            let Some(left) = deducted.get_mut(&l.participation) else { continue };
            let take = open.min(*left).max(Decimal::ZERO);
            *left -= take;
            if kept {
                missed |= take > taken;
            } else if !take.is_zero() {
                l.recaptured = Some(round2(take));
                l.exempt_portion = Some(round2(open - take));
                if take == open {
                    (l.exempt, l.reason) = (false, "impairment_deducted".into());
                }
            }
        } else if l.kind == "impairment"
            && !l.election
            && !matches!(l.reason.as_str(), "outside_period" | "unknown_participation")
        {
            let left = deducted.entry(l.participation).or_default();
            *left = (*left - l.amount).max(Decimal::ZERO);
        }
    }
    missed
}

/// What the exemption takes out of taxable income: exempt gains less exempt losses.
pub fn exempt(lines: &[Line]) -> Decimal {
    round2(lines.iter().filter(|l| l.exempt).map(|l| l.exempt_portion.unwrap_or(l.amount)).sum())
}

/// Holdings whose interest, with the others in their issuer (`others`: other Tax Group members'), fell below the minimum
/// within 12 months of reaching it: the income they exempted is taxed in the period it did (Art. 23(10), MD 302/2024 Art.
/// 8(6)), which the adviser works out.
pub fn clawbacks(register: &[Participation], others: &[&Participation]) -> Vec<Uuid> {
    let fell = |p: &&Participation| {
        spans(&linked(p, register, others)).into_iter().any(|(start, last)| {
            let Some(last) = last.filter(|last| under_a_year(start, *last)) else { return false };
            // Held in that span, and able to exempt income in it (Art. 23(2)(a)).
            first_day(p).is_some_and(|d| d <= last)
                && p.disposed_on.as_deref().and_then(v::parse_date).is_none_or(|d| d >= start)
                && (p.intends_12_months || held_for_year(p, last))
        })
    };
    register.iter().filter(fell).map(|p| p.id).collect()
}

pub fn validate(list: &mut [Participation], e: &mut Errors) {
    if list.len() > 200 {
        e.add("participations", "too_many");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    for (i, p) in list.iter_mut().enumerate() {
        let f = |name: &str| format!("participations.{i}.{name}");
        if p.id.is_nil() {
            p.id = Uuid::now_v7();
        }
        p.country = p.country.to_ascii_uppercase();
        p.issuer_ref = p.issuer_ref.take().map(|r| r.trim().to_owned()).filter(|r| !v::fold(r).is_empty());
        e.opt_text(&f("issuer_ref"), &p.issuer_ref, 100);
        e.text(&f("name"), p.name.trim(), 1, 200);
        if !v::is_country(&p.country) {
            e.add(f("country"), "invalid");
        }
        e.decimal(&f("percent"), p.percent, Decimal::ZERO, Decimal::ONE_HUNDRED, 4);
        if let Some(c) = p.acquisition_cost {
            e.decimal(&f("acquisition_cost"), c, Decimal::ZERO, max, 2);
        }
        if let Some(r) = p.tax_rate {
            e.decimal(&f("tax_rate"), r, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
        }
        let acquired = v::parse_date(&p.acquired_on);
        if acquired.is_none() {
            e.add(f("acquired_on"), "invalid_date");
        }
        p.exchange_on = p.exchange_on.take().filter(|d| !d.trim().is_empty());
        if let Some(day) = &p.exchange_on {
            match v::parse_date(day) {
                None => e.add(f("exchange_on"), "invalid_date"),
                Some(d) if acquired.is_some_and(|a| d > a) => e.add(f("exchange_on"), "out_of_range"),
                _ => {}
            }
        }
        p.disposed_on = p.disposed_on.take().filter(|d| !d.trim().is_empty());
        match p.disposed_on.as_deref().map(v::parse_date) {
            Some(None) => e.add(f("disposed_on"), "invalid_date"),
            Some(Some(d)) if acquired.is_some_and(|a| d < a) => e.add(f("disposed_on"), "before_acquired"),
            _ => {}
        }
    }
}

pub fn validate_income(list: &[Income], register: &[Participation], start: Date, end: Date, e: &mut Errors) {
    if list.len() > 200 {
        e.add("ct.participation_income", "too_many");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    for (i, x) in list.iter().enumerate() {
        let f = |name: &str| format!("ct.participation_income.{i}.{name}");
        let holding = register.iter().find(|p| p.id == x.participation);
        if holding.is_none() {
            e.add(f("participation"), "invalid");
        }
        if !KINDS.contains(&x.kind.as_str()) {
            e.add(f("kind"), "invalid");
        }
        match v::parse_date(&x.date) {
            None => e.add(f("date"), "invalid_date"),
            Some(day) if !(start..=end).contains(&day) || holding.is_some_and(|p| !held_on(p, day)) => {
                e.add(f("date"), "out_of_range")
            }
            Some(_) => {}
        }
        e.decimal(&f("amount"), x.amount, -max, max, 2);
        if let Some(value) = x.issuer_deduction {
            if x.kind != "dividend" || holding.is_some_and(|p| p.country == "AE") {
                e.add(f("issuer_deduction"), "invalid");
            } else {
                e.decimal(&f("issuer_deduction"), value, Decimal::ZERO, x.amount.min(max), 2);
            }
        }
        e.opt_text(&f("description"), &x.description, 200);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn holding(percent: &str, acquired: &str, country: &str, rate: &str) -> Participation {
        Participation {
            id: Uuid::now_v7(),
            name: "Gulf Holdings Ltd".into(),
            country: country.into(),
            percent: d(percent),
            acquired_on: acquired.into(),
            tax_rate: Some(d(rate)),
            rights_5: true,
            asset_test: true,
            ..Default::default()
        }
    }

    fn failure(p: &Participation, kind: &str, day: Date) -> Option<&'static str> {
        super::failure(p, kind, day, date!(2026 - 01 - 01))
    }

    #[test]
    fn acquisition_cost_uses_period_start_even_across_new_year() {
        let p = Participation {
            rights_5: false,
            acquisition_cost: Some(d("4000000")),
            ..holding("2", "2022-01-01", "SA", "20")
        };
        let day = date!(2025 - 01 - 01);
        assert_eq!(super::failure(&p, "dividend", day, date!(2024 - 12 - 31)), Some("rights_below_5"));
        assert_eq!(super::failure(&p, "dividend", day, day), None);
    }

    #[test]
    fn group_interest_is_measured_on_the_dividend_day() {
        let mut own = holding("2.5", "2022-01-01", "GB", "20");
        own.issuer_ref = Some("GB-45".into());
        let mut other = Participation { id: Uuid::now_v7(), disposed_on: Some("2025-06-30".into()), ..own.clone() };
        let exempt = |day: &str, second: &Participation| {
            let item = Income {
                participation: own.id,
                kind: "dividend".into(),
                date: day.into(),
                amount: d("100"),
                ..Default::default()
            };
            lines_with_holdings(
                std::slice::from_ref(&own),
                &[item],
                date!(2025 - 01 - 01),
                date!(2025 - 12 - 31),
                &[second],
            )[0]
            .exempt
        };
        assert!(exempt("2025-06-30", &other));
        assert!(!exempt("2025-07-01", &other));
        other.percent = d("2.4999");
        assert!(!exempt("2025-06-30", &other));
        other.percent = d("3");
        other.country = "IE".into();
        assert!(!exempt("2025-06-30", &other));
    }

    /// A 5% holding bought 13 months ago in a country taxing at 9% exempts a dividend; 4%, or two months without the
    /// intention to hold, does not, and says why (Art. 23(2)).
    #[test]
    fn dividend_exempt_only_when_every_condition_holds() {
        let day = date!(2026 - 06 - 30);
        let ok = holding("5", "2025-05-15", "SA", "9");
        assert_eq!(failure(&ok, "dividend", day), None);
        for (deduction, expected) in [("0", "100000"), ("40000", "60000"), ("100000", "0")] {
            let item = Income {
                participation: ok.id,
                kind: "dividend".into(),
                date: "2026-06-30".into(),
                amount: d("100000"),
                issuer_deduction: Some(d(deduction)),
                ..Default::default()
            };
            let rows = lines(std::slice::from_ref(&ok), &[item], day, day);
            assert_eq!(exempt(&rows), d(expected));
            assert_eq!(rows[0].exempt, expected != "0");
        }
        assert_eq!(failure(&holding("4.9999", "2025-05-15", "SA", "9"), "dividend", day), Some("ownership_below_5"));
        let young = holding("5", "2026-04-30", "SA", "9");
        assert_eq!(failure(&young, "dividend", day), Some("held_under_12_months"));
        let intended = Participation { intends_12_months: true, ..young.clone() };
        assert_eq!(failure(&intended, "dividend", day), None, "the intention to hold 12 months is enough");
        // A disposal needs the 12 months to have passed (Art. 23(5)(b)): the intention is not enough.
        assert_eq!(failure(&intended, "disposal", day), Some("held_under_12_months"));
        assert_eq!(failure(&holding("5", "2025-05-15", "SA", "8.99"), "dividend", day), Some("taxed_below_9"));
        let free_zone = Participation { qfzp_or_exempt: true, ..holding("5", "2025-05-15", "AE", "0") };
        assert_eq!(failure(&free_zone, "disposal", day), None, "Art. 23(4)");
        assert_eq!(failure(&Participation { rights_5: false, ..ok.clone() }, "fx", day), Some("rights_below_5"));
        assert_eq!(failure(&Participation { asset_test: false, ..ok.clone() }, "fx", day), Some("asset_test"));
    }

    /// 12 months to the day: bought 15 March 2025, held on 15 March 2026, not on the 14th; AED 4m of cost stands in for
    /// 5% (MD 116/2023 Art. 8(1)); a UAE dividend is exempt whatever the holding (Art. 22(1)).
    #[test]
    fn boundaries_and_the_uae_dividend() {
        let p = holding("10", "2025-03-15", "GB", "25");
        assert_eq!(failure(&p, "disposal", date!(2026 - 03 - 14)), Some("held_under_12_months"));
        assert_eq!(failure(&p, "disposal", date!(2026 - 03 - 15)), None);
        let mut exchange =
            Participation { exchange_on: Some("2025-01-01".into()), ..holding("10", "2025-01-01", "GB", "25") };
        for day in [date!(2026 - 07 - 01), date!(2026 - 12 - 31)] {
            assert_eq!(failure(&exchange, "disposal", day), Some("exchange_restricted"));
        }
        assert_eq!(failure(&exchange, "disposal", date!(2027 - 01 - 01)), None);
        exchange.acquired_on = "2026-10-01".into();
        assert_eq!(failure(&exchange, "disposal", date!(2027 - 01 - 01)), None);
        exchange.country = "AE".into();
        assert_eq!(failure(&exchange, "dividend", date!(2026 - 11 - 01)), None);
        let small =
            |cost: &str| Participation { acquisition_cost: Some(d(cost)), ..holding("1", "2024-01-01", "GB", "25") };
        assert_eq!(failure(&small("3999999.99"), "dividend", date!(2026 - 01 - 01)), Some("ownership_below_5"));
        assert_eq!(failure(&small("4000000"), "dividend", date!(2026 - 01 - 01)), None);
        let uae = Participation { rights_5: false, asset_test: false, ..holding("1", "2026-06-01", "AE", "0") };
        assert_eq!(failure(&uae, "dividend", date!(2026 - 06 - 02)), None);
        assert_eq!(failure(&uae, "disposal", date!(2026 - 06 - 02)), Some("ownership_below_5"));
    }

    #[test]
    fn lines_exempt_net_and_clawback() {
        let p = holding("20", "2024-01-01", "SA", "20");
        let gone = Participation {
            intends_12_months: true,
            disposed_on: Some("2026-05-01".into()),
            ..holding("20", "2025-12-01", "SA", "20")
        };
        let inc = |kind: &str, amount: &str| Income {
            participation: p.id,
            kind: kind.into(),
            date: "2026-06-30".into(),
            amount: d(amount),
            description: None,
            issuer_deduction: None,
        };
        let ls = lines(
            &[p.clone(), gone.clone()],
            &[
                inc("dividend", "100000"),
                inc("impairment", "-30000"),
                Income { participation: Uuid::now_v7(), ..inc("fx", "5000") },
            ],
            date!(2026 - 01 - 01),
            date!(2026 - 12 - 31),
        );
        assert_eq!(
            ls.iter().map(|l| (l.exempt, l.reason.as_str())).collect::<Vec<_>>(),
            [(true, "art_23"), (true, "art_23"), (false, "unknown_participation")]
        );
        // A dividend taken out, an impairment loss on the participation added back (Art. 23(5)(d)).
        assert_eq!(exempt(&ls), d("70000.00"));
        assert_eq!(clawbacks(&[p, gone.clone()], &[]), [gone.id]);
    }

    /// Two holdings of 2% and AED 2m in one issuer, bought on 10 January 2024 and 1 April 2025: together they reach AED 4m
    /// from 1 April 2025, so they need to 1 April 2026 (MD 302/2024 Art. 8(6)). Alone neither ever qualifies.
    #[test]
    fn holdings_that_qualify_together_need_the_year_together() {
        let part = |acquired: &str, disposed: Option<&str>| Participation {
            issuer_ref: Some("GB-77".into()),
            acquisition_cost: Some(d("2000000")),
            intends_12_months: true,
            disposed_on: disposed.map(Into::into),
            ..holding("2", acquired, "GB", "25")
        };
        let run = |sold: &str| {
            let register = [part("2024-01-10", Some(sold)), part("2025-04-01", None)];
            let gain = Income {
                participation: register[0].id,
                kind: "disposal".into(),
                date: sold.into(),
                amount: d("1000"),
                ..Default::default()
            };
            let year = v::parse_date(sold).unwrap().year();
            let (start, end) =
                (Date::from_ordinal_date(year, 1).unwrap(), v::parse_date(&format!("{year}-12-31")).unwrap());
            let ids = [register[0].id, register[1].id];
            (lines(&register, &[gain], start, end)[0].reason.clone(), clawbacks(&register, &[]) == ids)
        };
        assert_eq!(run("2025-09-15"), ("held_under_12_months".into(), true));
        assert_eq!(run("2026-03-31"), ("held_under_12_months".into(), true));
        assert_eq!(run("2026-04-01"), ("art_23".into(), false));
        // The rest still reaches 5% on its own: the interest did not fall below it.
        let small = part("2025-12-01", Some("2026-02-01"));
        let large = Participation { percent: d("10"), ..part("2024-01-10", None) };
        assert!(clawbacks(&[small.clone(), large.clone()], &[]).is_empty());
        // The other holding is another Tax Group member's.
        assert!(clawbacks(std::slice::from_ref(&small), &[&large]).is_empty());
        let (one, other) = (part("2024-01-10", Some("2025-09-15")), part("2025-04-01", None));
        assert_eq!(clawbacks(std::slice::from_ref(&other), &[&one]), [other.id]);
    }

    /// 100,000 deducted while the holding did not qualify: a dividend of 150,000 is exempt for 50,000 only, once.
    #[test]
    fn a_deducted_impairment_is_taken_back_out_of_exempt_income() {
        let p = holding("10", "2022-01-01", "GB", "25");
        let inc = |kind: &str, date: &str, amount: &str| Income {
            participation: p.id,
            kind: kind.into(),
            date: date.into(),
            amount: d(amount),
            ..Default::default()
        };
        let year = |y: i32, assets: bool, rows: &[Income]| {
            let register = [Participation { asset_test: assets, related_party: Some(false), ..p.clone() }];
            let day = |m: u8, d: u8| Date::from_calendar_date(y, m.try_into().unwrap(), d).unwrap();
            lines(&register, rows, day(1, 1), day(12, 31))
        };
        let mut left = Deducted::new();
        // The asset test fails for a period of 2024 (MD 116/2023), and is not asked of an unrelated holding from 2025.
        let mut y24 = year(2024, false, &[inc("impairment", "2024-12-31", "-100000")]);
        recapture(&mut y24, &mut left, false);
        assert_eq!((y24[0].reason.as_str(), left[&p.id]), ("asset_test", d("100000")));
        // In the order of time, whatever the order of the rows.
        let rows = [inc("dividend", "2025-06-30", "150000"), inc("dividend", "2025-03-31", "30000")];
        let mut y25 = year(2025, false, &rows);
        let filed = y25.clone();
        let before = left.clone();
        assert!(!recapture(&mut y25, &mut left, false));
        assert_eq!(
            y25.iter().map(|l| (l.recaptured, l.exempt, l.reason.as_str())).collect::<Vec<_>>(),
            [(Some(d("70000.00")), true, "art_23"), (Some(d("30000.00")), false, "impairment_deducted")]
        );
        assert_eq!((exempt(&y25), left[&p.id]), (d("80000.00"), d("0")));
        // Filed so, it passes the same on; filed with all of it exempt, it says so.
        let mut again = before.clone();
        assert!(!recapture(&mut y25, &mut again, true));
        assert_eq!(again[&p.id], d("0"));
        let (mut filed, mut again) = (filed, before);
        assert!(recapture(&mut filed, &mut again, true));
        assert_eq!((exempt(&filed), again[&p.id]), (d("180000.00"), d("0")));
    }
}
