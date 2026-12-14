//! Qualifying Free Zone Person: revenue classified as Qualifying Income or not, the de minimis test,
//! and 0% / 9% on the two parts. Rules: docs/CORPORATE-TAX.md, "Qualifying Free Zone Persons".
//!
//! - Rates (CT Law Art. 3(2)): 0% on Qualifying Income, 9% on the rest of Taxable Income. The
//!   AED 375,000 band does not apply (Cabinet Decision 116/2022 Art. 2(1) covers Art. 3(1) only;
//!   FTA guide CTGFZP1 §3.3).
//! - De minimis (Cabinet Decision 100/2023 Art. 4; Ministerial Decision 229/2025 Art. 3):
//!   non-qualifying revenue at most the lower of 5% of total revenue and AED 5,000,000. Revenue from
//!   Free Zone immovable property (as defined there), from a Domestic or Foreign Permanent
//!   Establishment and from IP other than qualifying IP is left out of both sides ("excluded"); it
//!   is still taxed at 9% (CD 100/2023 Arts. 5-7).
//! - Met, the non-qualifying (and unclassified) revenue is Qualifying Income too ("any other income",
//!   CD 100/2023 Art. 3(1)(d)): only the excluded revenue's share of taxable income is taxed at 9%.
//! - Failing it, or another condition (adequate substance, audited financial statements, no election,
//!   arm's length and transfer pricing: CT Law Art. 18(1); MD 229/2025 Art. 5(1)), ends the status from
//!   the start of that Tax Period and for the next four (CT Law Art. 18(2); MD 229/2025 Art. 5(2)): those
//!   periods are taxed like any other ([`lost`]).
//!
//! Nothing is assumed: revenue no rule or choice covers stays "unclassified", counts as
//! non-qualifying and is reported until the user classifies it.
use std::collections::{BTreeMap, HashMap};

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::calc::round2;
use crate::invoices::Stored;
use crate::ledger::Posting;
use crate::validate::Errors;

pub const DE_MINIMIS_PERCENT: i64 = 5;
pub const DE_MINIMIS_AMOUNT: i64 = 5_000_000;
pub const CLASSES: [&str; 3] = ["qualifying", "non_qualifying", "excluded"];
/// The conditions other than the de minimis a CT return answers for its Tax Period (CT Law Art. 18(1)(a), (c), (d);
/// MD 229/2025 Art. 5(1)(b)); `false` is a failure.
pub const CONDITIONS: [&str; 4] = ["substance", "audited_accounts", "no_election", "transfer_pricing"];
/// What a rule matches, strongest first after a choice on the document itself.
pub const RULE_KINDS: [&str; 4] = ["item", "customer", "item_type", "account"];

/// Revenue matching `by` = `key` (an item id, a customer id, an item type G/S/B, an income account
/// code) belongs to `class`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Rule {
    pub by: String,
    pub key: String,
    pub class: String,
}

pub fn validate(rules: &[Rule], e: &mut Errors) {
    if rules.len() > 500 {
        e.add("rules", "too_many");
    }
    for (i, r) in rules.iter().enumerate() {
        if !RULE_KINDS.contains(&r.by.as_str()) {
            e.add(format!("rules.{i}.by"), "invalid");
        }
        e.text(&format!("rules.{i}.key"), &r.key, 1, 64);
        if !CLASSES.contains(&r.class.as_str()) {
            e.add(format!("rules.{i}.class"), "invalid");
        }
        if rules[..i].iter().any(|o| o.by == r.by && o.key == r.key) {
            e.add(format!("rules.{i}.key"), "duplicate");
        }
    }
}

/// Revenue of one document in the period with one class, and what decided it.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Line {
    /// The source document (the key for a choice on the document), when the posting has one.
    pub id: Option<Uuid>,
    pub source: &'static str,
    pub reference: String,
    pub customer: Option<String>,
    /// `None`: unclassified.
    pub class: Option<String>,
    /// "document", "item", "customer", "item_type", "account" or "none".
    pub by: &'static str,
    pub amount: Decimal,
}

fn rule(rules: &[Rule], by: &'static str, key: &str) -> Option<(Option<String>, &'static str)> {
    rules.iter().find(|r| r.by == by && r.key == key).map(|r| (Some(r.class.clone()), by))
}

/// Class of each invoice line, as shares of the invoice's net amount.
fn invoice_shares(s: &Stored, rules: &[Rule], account: &str) -> Vec<((Option<String>, &'static str), Decimal)> {
    let customer = s.doc.customer.as_ref().map(|c| c.id.to_string());
    let mut out: Vec<((Option<String>, &'static str), Decimal)> = Vec::new();
    for (l, t) in s.doc.input.lines.iter().zip(s.doc.totals().lines) {
        let class = l
            .item_id
            .and_then(|id| rule(rules, "item", &id.to_string()))
            .or_else(|| customer.as_deref().and_then(|c| rule(rules, "customer", c)))
            .or_else(|| rule(rules, "item_type", &l.item_type))
            .or_else(|| rule(rules, "account", account))
            .unwrap_or((None, "none"));
        // A margin-scheme line's revenue is its price less the VAT on its margin, as the ledger books it.
        let revenue = t.net_aed - t.margin_vat_aed;
        match out.iter_mut().find(|(c, _)| *c == class) {
            Some((_, n)) => *n += revenue,
            None => out.push((class, revenue)),
        }
    }
    out
}

/// Classifies every income posting line dated in `[from, to]`. Invoice revenue (also when spread
/// over a service period or counted when paid) is split in the proportion of the invoice's lines.
pub fn classify(
    postings: &[Posting],
    invoices: &[Stored],
    is_income: impl Fn(&str) -> bool,
    from: Date,
    to: Date,
    rules: &[Rule],
    overrides: &BTreeMap<Uuid, String>,
) -> Vec<Line> {
    let by_id: HashMap<Uuid, &Stored> = invoices.iter().map(|s| (s.id, s)).collect();
    let mut out: BTreeMap<(String, Option<String>, &'static str), Line> = BTreeMap::new();
    for p in postings.iter().filter(|p| p.date >= from && p.date <= to) {
        let invoice = p.source_id.and_then(|id| by_id.get(&id).copied());
        for l in p.lines.iter().filter(|l| is_income(&l.account)) {
            let amount = l.credit - l.debit;
            if amount.is_zero() {
                continue;
            }
            let shares = match (p.source_id.and_then(|id| overrides.get(&id)), invoice) {
                (Some(class), _) => vec![((Some(class.clone()), "document"), Decimal::ONE)],
                (None, Some(s)) => invoice_shares(s, rules, &l.account),
                (None, None) => vec![(rule(rules, "account", &l.account).unwrap_or((None, "none")), Decimal::ONE)],
            };
            let weight: Decimal = shares.iter().map(|s| s.1).sum();
            let mut left = amount;
            for (i, ((class, by), w)) in shares.iter().enumerate() {
                let part = if i + 1 == shares.len() || weight.is_zero() { left } else { round2(amount * w / weight) };
                left -= part;
                let (source, reference, customer) = match invoice {
                    Some(s) => (
                        if s.kind == "credit_note" { "credit_note" } else { "invoice" },
                        s.number.clone().unwrap_or_default(),
                        s.doc.customer.as_ref().map(|c| c.data.name.clone()),
                    ),
                    None => (p.source, p.reference.clone(), None),
                };
                let key =
                    p.source_id.map(|id| id.to_string()).unwrap_or_else(|| format!("{}:{}", p.source, p.reference));
                let line = out.entry((key, class.clone(), by)).or_insert_with(|| Line {
                    id: p.source_id,
                    source,
                    reference,
                    customer,
                    class: class.clone(),
                    by,
                    amount: Decimal::ZERO,
                });
                line.amount += part;
                if weight.is_zero() {
                    break;
                }
            }
        }
    }
    out.into_values().filter(|l| !l.amount.is_zero()).collect()
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Result {
    pub qualifying: Decimal,
    pub non_qualifying: Decimal,
    pub excluded: Decimal,
    pub unclassified: Decimal,
    /// Revenue the de minimis test divides by: everything but the excluded revenue.
    pub total_revenue: Decimal,
    /// Non-qualifying revenue for the test (unclassified included).
    pub de_minimis_revenue: Decimal,
    pub de_minimis_limit: Decimal,
    pub de_minimis_met: bool,
    /// Taxable income of the period after losses, before the split.
    pub taxable_income: Decimal,
    /// Part of the revenue taxed at 9% (the excluded revenue), in percent.
    pub non_qualifying_share: Decimal,
    /// Taxable income taxed at 9%: the excluded revenue's share, or the adviser's own figure.
    pub taxable_non_qualifying: Decimal,
    /// "revenue_share" (default) or "manual" (the adviser's own allocation of costs).
    pub allocation: String,
    /// 9% of `taxable_non_qualifying`; `None` when the status is lost and the period is taxed in full.
    pub tax: Option<Decimal>,
    /// The status is lost ([`Result::lose`]): the first day of the Tax Period that failed (this one or an earlier
    /// one), the condition it failed ("de_minimis" or one of [`CONDITIONS`]) and the last day of the fourth Tax
    /// Period after it.
    pub status_lost_from: Option<String>,
    pub status_lost_reason: Option<String>,
    pub status_lost_until: Option<String>,
}

impl Result {
    /// Taxed at the normal rates: the status was lost in the Tax Period starting `from` (CT Law Art. 18(2)).
    pub fn lose(&mut self, from: Date, reason: &str, until: Date) {
        self.tax = None;
        self.status_lost_from = Some(from.to_string());
        self.status_lost_reason = Some(reason.into());
        self.status_lost_until = Some(until.to_string());
    }
}

/// Splits the taxable income. With the de minimis met, non-qualifying and unclassified revenue are Qualifying
/// Income as well (CD 100/2023 Art. 3(1)(d)): only the share of the excluded revenue is taxed at 9%, unless `manual`
/// gives the adviser's own figure for it (costs are rarely spread evenly; CD 100/2023 leaves the method to the
/// taxpayer). Not met, `tax` is `None`: the caller records the loss ([`Result::lose`]).
pub fn compute(lines: &[Line], taxable_income: Decimal, manual: Option<Decimal>) -> Result {
    let sum = |class: Option<&str>| {
        round2(lines.iter().filter(|l| l.class.as_deref() == class).map(|l| l.amount).sum::<Decimal>())
    };
    let (q, nq, ex, unc) = (sum(Some("qualifying")), sum(Some("non_qualifying")), sum(Some("excluded")), sum(None));
    let total = q + nq + unc;
    let numerator = nq + unc;
    // Rounded down to the fils: "does not exceed" 5% must not gain the half fils rounding up would add.
    let five = (total * Decimal::from(DE_MINIMIS_PERCENT) / Decimal::ONE_HUNDRED).max(Decimal::ZERO);
    let limit =
        round2(five.round_dp_with_strategy(2, RoundingStrategy::ToZero)).min(round2(Decimal::from(DE_MINIMIS_AMOUNT)));
    let met = numerator <= limit;
    let all = total + ex;
    // Credit notes can make a class or the total negative: the taxed share stays within 0-100% and never flips
    // sign (taxed revenue with a negative total is all of the income; a negative taxed part is none of it).
    let share = if ex <= Decimal::ZERO {
        Decimal::ZERO
    } else if all <= Decimal::ZERO {
        Decimal::ONE
    } else {
        (ex / all).min(Decimal::ONE)
    };
    let ti = taxable_income.max(Decimal::ZERO);
    let taxable_nq = round2(match manual {
        Some(m) => m.max(Decimal::ZERO).min(ti),
        None => ti * share,
    });
    Result {
        qualifying: q,
        non_qualifying: nq,
        excluded: ex,
        unclassified: unc,
        total_revenue: total,
        de_minimis_revenue: numerator,
        de_minimis_limit: limit,
        de_minimis_met: met,
        taxable_income: round2(taxable_income),
        non_qualifying_share: round2(share * Decimal::ONE_HUNDRED),
        taxable_non_qualifying: taxable_nq,
        allocation: if manual.is_some() { "manual" } else { "revenue_share" }.into(),
        tax: met.then(|| round2(taxable_nq * Decimal::new(9, 2))),
        ..Default::default()
    }
}

/// Whether the last of consecutive Tax Periods (oldest first) has lost the status, and to which failure:
/// `(index of the failing period, why)`. A failure loses it from that period's start and for the next four, short
/// periods counted as periods (CT Law Art. 18(2); MD 229/2025 Art. 5(2)); a failure inside that window is no new one
/// (the person was not a Qualifying Free Zone Person then), and a later change of the profile cannot end it early.
pub fn lost<'a>(failed: &[Option<&'a str>]) -> Option<(usize, &'a str)> {
    let mut since: Option<(usize, &str)> = None;
    for (i, f) in failed.iter().enumerate() {
        if since.is_some_and(|(w, _)| i <= w + 4) {
            continue;
        }
        since = f.map(|r| (i, r));
    }
    since.filter(|(w, _)| failed.len() <= w + 5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::PostLine;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn line(class: Option<&str>, amount: &str) -> Line {
        Line {
            id: None,
            source: "journal",
            reference: String::new(),
            customer: None,
            class: class.map(String::from),
            by: "account",
            amount: d(amount),
        }
    }

    /// Worked example: AED 100m of revenue, the limit is the lower of 5m (5%) and AED 5m. Exactly
    /// 5m of non-qualifying revenue passes, one fils more fails; excluded revenue does not count.
    #[test]
    fn de_minimis_at_the_edges() {
        let pass = [
            line(Some("qualifying"), "95000000"),
            line(Some("non_qualifying"), "5000000"),
            line(Some("excluded"), "7000000"),
        ];
        let r = compute(&pass, d("10700000"), None);
        assert_eq!((r.total_revenue, r.de_minimis_limit, r.de_minimis_met), (d("100000000.00"), d("5000000.00"), true));
        // Within the de minimis the 5m is Qualifying Income too (CD 100/2023 Art. 3(1)(d)): 9% on the excluded
        // revenue's share only, 7m / 107m of 10.7m = 700k.
        assert_eq!(
            (r.non_qualifying_share, r.taxable_non_qualifying, r.tax),
            (d("6.54"), d("700000.00"), Some(d("63000.00")))
        );
        assert_eq!(r.status_lost_until, None);

        let fail = [line(Some("qualifying"), "94999999.99"), line(Some("non_qualifying"), "5000000.01")];
        let r = compute(&fail, d("1000000"), None);
        assert!(!r.de_minimis_met && r.tax.is_none(), "taxed at the normal rates");

        // AED 40m of revenue: 5% = 2m is the lower limit. Unclassified revenue counts as non-qualifying.
        let small =
            [line(Some("qualifying"), "38000000"), line(Some("non_qualifying"), "1500000"), line(None, "500000")];
        let r = compute(&small, d("0"), None);
        assert_eq!(
            (r.de_minimis_limit, r.de_minimis_revenue, r.de_minimis_met),
            (d("2000000.00"), d("2000000.00"), true)
        );
        let r = compute(&[line(Some("qualifying"), "38000000"), line(None, "2000000.01")], d("0"), None);
        assert!(!r.de_minimis_met);
    }

    #[test]
    fn de_minimis_revenue_is_qualifying_and_the_advisers_allocation_wins() {
        let lines = [line(Some("qualifying"), "980000"), line(Some("non_qualifying"), "20000")];
        // 20k of other revenue within the de minimis is Qualifying Income: nothing is taxed.
        let r = compute(&lines, d("300000"), None);
        assert_eq!((r.non_qualifying_share, r.taxable_non_qualifying, r.tax), (d("0.00"), d("0.00"), Some(d("0.00"))));
        // A permanent establishment's 7m (excluded) is taxed at 9% from the first dirham: no AED 375,000 band.
        let pe = [lines[0].clone(), lines[1].clone(), line(Some("excluded"), "7000000")];
        let r = compute(&pe, d("300000"), None);
        assert!(r.de_minimis_met, "excluded revenue is outside the test");
        assert_eq!(
            (r.non_qualifying_share, r.taxable_non_qualifying, r.tax),
            (d("87.50"), d("262500.00"), Some(d("23625.00")))
        );
        let r = compute(&pe, d("300000"), Some(d("50000")));
        assert_eq!((r.allocation.as_str(), r.tax), ("manual", Some(d("4500.00"))));
        // A loss leaves nothing to tax.
        assert_eq!(compute(&pe, d("-5000"), None).tax, Some(d("0.00")));
    }

    #[test]
    fn negative_classes_and_the_limit_to_the_fils() {
        // Credit notes leave non-qualifying revenue negative: nothing is taxed, never a negative tax.
        let r =
            compute(&[line(Some("qualifying"), "1000000"), line(Some("non_qualifying"), "-50000")], d("200000"), None);
        assert_eq!((r.non_qualifying_share, r.tax), (d("0.00"), Some(d("0.00"))));
        // Negative qualifying revenue cannot tax more than the whole taxable income.
        let r = compute(&[line(Some("qualifying"), "-100000"), line(Some("excluded"), "500000")], d("200000"), None);
        assert_eq!((r.taxable_non_qualifying, r.tax), (d("200000.00"), Some(d("18000.00"))));
        // A negative total must not flip the split: excluded income with qualifying credit notes is taxed...
        let r = compute(&[line(Some("qualifying"), "-200000"), line(Some("excluded"), "100000")], d("80000"), None);
        assert_eq!((r.non_qualifying_share, r.tax), (d("100.00"), Some(d("7200.00"))));
        // ...and qualifying income is not taxed because non-qualifying credit notes exceed it.
        let r =
            compute(&[line(Some("qualifying"), "100000"), line(Some("non_qualifying"), "-200000")], d("80000"), None);
        assert_eq!((r.non_qualifying_share, r.tax), (d("0.00"), Some(d("0.00"))));
        // 5% of 1,000,000.11 is 50,000.0055: 50,000.01 exceeds it.
        let r =
            compute(&[line(Some("qualifying"), "950000.10"), line(Some("non_qualifying"), "50000.01")], d("0"), None);
        assert_eq!((r.de_minimis_limit, r.de_minimis_met), (d("50000.00"), false));
    }

    /// FY2027 fails: FY2027 to FY2031 are taxed at the normal rates even if FY2028 meets the de minimis; FY2032 may
    /// qualify again. A failure inside the window starts nothing new.
    #[test]
    fn status_lost_for_the_failing_period_and_the_next_four() {
        let fails = |n: usize, at: &[(usize, &'static str)]| -> Vec<Option<&'static str>> {
            (0..n).map(|i| at.iter().find(|x| x.0 == i).map(|x| x.1)).collect()
        };
        assert_eq!(lost(&fails(1, &[(0, "de_minimis")])), Some((0, "de_minimis")), "the failing period itself");
        for n in 2..=5 {
            assert_eq!(lost(&fails(n, &[(0, "de_minimis")])), Some((0, "de_minimis")), "period {n}");
        }
        assert_eq!(lost(&fails(6, &[(0, "de_minimis")])), None, "the fifth period after it qualifies again");
        // Failing again inside the window (it was no QFZP then) does not extend it...
        assert_eq!(lost(&fails(6, &[(0, "de_minimis"), (2, "substance")])), None);
        // ...but failing once it is back starts a new one.
        assert_eq!(lost(&fails(7, &[(0, "de_minimis"), (5, "audited_accounts")])), Some((5, "audited_accounts")));
        assert_eq!(lost(&fails(4, &[])), None);
    }

    /// A margin-scheme sale is booked at its price less the VAT on its margins: each line weighs its own.
    #[test]
    fn margin_lines_weigh_their_revenue() {
        use crate::invoices::{InvoiceDoc, InvoiceInput, Line as InvLine};
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let line = |item: Uuid, bought: &str| InvLine {
            description: "Used car".into(),
            item_type: "G".into(),
            quantity: Decimal::ONE,
            unit_code: "H87".into(),
            unit_price: d("1000"),
            tax_category: "N".into(),
            item_id: Some(item),
            purchase_price: Some(d(bought)),
            ..Default::default()
        };
        let mut inv = Stored {
            id: Uuid::now_v7(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some("INV-2".into()),
            doc: InvoiceDoc {
                input: InvoiceInput {
                    transaction_flags: "00100000".into(),
                    lines: vec![line(a, "900"), line(b, "0")],
                    ..Default::default()
                },
                ..Default::default()
            },
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        // Margin VAT 100 × 5/105 = 4.76 and 1,000 × 5/105 = 47.62: revenue 995.24 + 952.38.
        assert_eq!(inv.doc.booked_aed(), (d("1947.62"), d("52.38")));
        let day = date!(2026 - 03 - 01);
        let posting = Posting {
            date: day,
            source: "invoice",
            source_id: Some(inv.id),
            reference: "INV-2".into(),
            memo: String::new(),
            lines: vec![
                PostLine::debit("1100", d("2000")),
                PostLine::credit("2100", d("52.38")),
                PostLine::credit("4000", d("1947.62")),
            ],
        };
        let rules = vec![
            Rule { by: "item".into(), key: a.to_string(), class: "qualifying".into() },
            Rule { by: "item".into(), key: b.to_string(), class: "non_qualifying".into() },
        ];
        let income = |x: &str| x.starts_with('4');
        let ls = classify(&[posting], std::slice::from_ref(&inv), income, day, day, &rules, &BTreeMap::new());
        let got: Vec<(Option<&str>, Decimal)> = ls.iter().map(|l| (l.class.as_deref(), l.amount)).collect();
        assert!(
            got.contains(&(Some("qualifying"), d("995.24"))) && got.contains(&(Some("non_qualifying"), d("952.38"))),
            "{got:?}"
        );
        // Billed as a disclosed agent it is the principal's sale: no revenue or VAT of ours.
        inv.doc.input.transaction_flags = "00000100".into();
        assert_eq!(inv.doc.booked_aed(), (d("0.00"), d("0.00")));
    }

    #[test]
    fn rules_in_order_and_document_choice_first() {
        use crate::customers::{Customer, CustomerData};
        use crate::invoices::{InvoiceDoc, InvoiceInput, Line as InvLine};
        let (item, cust) = (Uuid::now_v7(), Uuid::now_v7());
        let line = |price: &str, item_id: Option<Uuid>, item_type: &str| InvLine {
            description: "x".into(),
            name: None,
            item_type: item_type.into(),
            hs_code: None,
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: d(price),
            discount_percent: None,
            tax_category: "S".into(),
            exemption_code: None,
            rc_goods_type: None,
            gtin: None,
            item_id,
            project_id: None,
            asset_id: None,
            would_be_taxable: false,
            purchase_price: None,
            order_line: None,
            deposit_id: None,
            deposit_rate: None,
            deposit_aed: None,
            lots: Vec::new(),
            components: Vec::new(),
            attributes: Vec::new(),
            origin_country: None,
            margin_sources: Vec::new(),
            retention: false,
            retention_of: None,
            retention_rate: None,
        };
        let doc = InvoiceDoc {
            input: InvoiceInput {
                lines: vec![line("600", Some(item), "G"), line("300", None, "S"), line("100", None, "G")],
                ..Default::default()
            },
            customer: Some(Customer {
                id: cust,
                data: CustomerData { name: "FZ Co".into(), ..Default::default() },
                created_at: String::new(),
                updated_at: String::new(),
            }),
            ..Default::default()
        };
        let inv = Stored {
            id: Uuid::now_v7(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some("INV-1".into()),
            doc,
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let day = date!(2026 - 03 - 01);
        let postings = vec![
            Posting {
                date: day,
                source: "invoice",
                source_id: Some(inv.id),
                reference: "INV-1".into(),
                memo: String::new(),
                lines: vec![PostLine::debit("1100", d("1000")), PostLine::credit("4000", d("1000"))],
            },
            Posting {
                date: day,
                source: "journal",
                source_id: Some(Uuid::now_v7()),
                reference: "J-1".into(),
                memo: String::new(),
                lines: vec![PostLine::debit("1010", d("70")), PostLine::credit("4100", d("70"))],
            },
        ];
        let rules = vec![
            Rule { by: "item".into(), key: item.to_string(), class: "qualifying".into() },
            Rule { by: "customer".into(), key: cust.to_string(), class: "non_qualifying".into() },
        ];
        let income = |a: &str| a.starts_with('4');
        let ls = classify(&postings, std::slice::from_ref(&inv), income, day, day, &rules, &BTreeMap::new());
        let got: Vec<(Option<&str>, &str, Decimal)> = ls.iter().map(|l| (l.class.as_deref(), l.by, l.amount)).collect();
        // The item rule beats the customer rule; the journal's other income has no rule.
        assert!(got.contains(&(Some("qualifying"), "item", d("600"))), "{got:?}");
        assert!(got.contains(&(Some("non_qualifying"), "customer", d("400"))));
        assert!(got.contains(&(None, "none", d("70"))));
        // A choice on the document covers all of it.
        let overrides = BTreeMap::from([(inv.id, "excluded".to_string())]);
        let ls = classify(&postings, std::slice::from_ref(&inv), income, day, day, &rules, &overrides);
        assert!(
            ls.iter().any(|l| l.class.as_deref() == Some("excluded") && l.by == "document" && l.amount == d("1000"))
        );
    }
}
