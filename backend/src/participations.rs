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
//! Not modelled: a loss on liquidation stays deductible (Art. 23(8)); the claw-back when a holding meant to be kept
//! 12 months is sold earlier (Art. 23(10)) is flagged, not computed. A common issuer reference links the
//! holdings of Tax Group members. Qualifying Group interests outside it need separate assessment.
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
}

fn held_on(p: &Participation, day: Date) -> bool {
    v::parse_date(&p.acquired_on).is_some_and(|start| day >= start)
        && p.disposed_on.as_deref().is_none_or(|d| v::parse_date(d).is_some_and(|end| day <= end))
}

fn held_for_year(p: &Participation, day: Date) -> bool {
    v::parse_date(p.exchange_on.as_deref().unwrap_or(&p.acquired_on))
        .and_then(|a| crate::sales::add_months(a, 12))
        .is_some_and(|full| day >= full)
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
/// recorded amount, remain separate from the other members' income.
pub(crate) fn lines_with_holdings(
    register: &[Participation],
    income: &[Income],
    start: Date,
    end: Date,
    others: &[&Participation],
) -> Vec<Line> {
    let combined = |p: &Participation, day: Date| {
        let mut total = p.clone();
        let Some(reference) = &p.issuer_ref else { return total };
        for other in register.iter().filter(|x| x.id != p.id).chain(others.iter().copied()) {
            if other.country == p.country
                && other.issuer_ref.as_ref().is_some_and(|r| r.eq_ignore_ascii_case(reference))
                && held_on(other, day)
                && (other.intends_12_months || held_for_year(other, day))
            {
                total.percent += other.percent;
                if let Some(cost) = other.acquisition_cost {
                    *total.acquisition_cost.get_or_insert(Decimal::ZERO) += cost;
                }
            }
        }
        total
    };
    income
        .iter()
        .map(|i| {
            let p = register.iter().find(|p| p.id == i.participation);
            let fails = match (p, v::parse_date(&i.date)) {
                (_, Some(day)) if !(start..=end).contains(&day) => Some("outside_period"),
                (Some(p), Some(day)) => failure(&combined(p, day), &i.kind, day, start),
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
            }
        })
        .collect()
}

/// What the exemption takes out of taxable income: exempt gains less exempt losses.
pub fn exempt(lines: &[Line]) -> Decimal {
    round2(lines.iter().filter(|l| l.exempt).map(|l| l.exempt_portion.unwrap_or(l.amount)).sum())
}

/// Holdings meant to be kept 12 months but disposed of earlier: the income they exempted is taxed in the period of the
/// disposal (Art. 23(10)), which the adviser works out.
pub fn clawbacks(register: &[Participation]) -> Vec<Uuid> {
    register
        .iter()
        .filter(|p| {
            let (a, d) = (v::parse_date(&p.acquired_on), p.disposed_on.as_deref().and_then(v::parse_date));
            p.intends_12_months
                && a.zip(d).is_some_and(|(a, d)| crate::sales::add_months(a, 12).is_some_and(|full| d < full))
        })
        .map(|p| p.id)
        .collect()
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
        assert_eq!(clawbacks(&[p, gone.clone()]), [gone.id]);
    }
}
