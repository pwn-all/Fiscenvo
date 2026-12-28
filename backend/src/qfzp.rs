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
/// `qualifying_ip`: income from Qualifying Intellectual Property, Qualifying Income only in the proportion of the
/// nexus fraction (CD 100/2023 Art. 7; MD 229/2025 Art. 4; [`nexus`]); the rest is taxed like excluded revenue.
pub const CLASSES: [&str; 4] = ["qualifying", "non_qualifying", "excluded", "qualifying_ip"];
/// The conditions other than the de minimis a CT return answers for its Tax Period (CT Law Art. 18(1)(a), (c), (d);
/// MD 229/2025 Art. 5(1)(b); CD 100/2023 Art. 8), as the return's confirmations 12.1.33-12.1.38 ask them; `false` is
/// a failure. Returns answered before they were asked one by one hold `substance` (the three adequacy answers) and
/// `transfer_pricing` (with the documentation): [`answer`].
pub const CONDITIONS: [&str; 7] = [
    "adequate_assets",
    "adequate_employees",
    "adequate_opex",
    "audited_accounts",
    "no_election",
    "transfer_pricing",
    "tp_documentation",
];
/// Keys a return may still send: the conditions and the earlier `substance`.
pub const ANSWER_KEYS: [&str; 8] = [
    "adequate_assets",
    "adequate_employees",
    "adequate_opex",
    "audited_accounts",
    "no_election",
    "transfer_pricing",
    "tp_documentation",
    "substance",
];
/// Qualifying Activities, MD 229/2025 Art. 2(1)(a)-(n) (return field 12.1.18).
pub const ACTIVITIES: [&str; 14] = [
    "manufacturing",
    "processing",
    "commodities_trading",
    "holding_shares",
    "ships",
    "reinsurance",
    "fund_management",
    "wealth_management",
    "headquarter_services",
    "treasury_financing",
    "aircraft_financing",
    "distribution",
    "logistics",
    "ancillary",
];

/// The return's answer to condition `c`: its own, else the one it was part of before it was asked on its own, else the
/// audit answer of the return for the audited financial statements (`PeriodInputs::audited`).
pub fn answer(conditions: &BTreeMap<String, bool>, audited: Option<bool>, c: &str) -> Option<bool> {
    conditions.get(c).copied().or_else(|| match c {
        "adequate_assets" | "adequate_employees" | "adequate_opex" => conditions.get("substance").copied(),
        "tp_documentation" => conditions.get("transfer_pricing").copied(),
        "audited_accounts" => audited,
        _ => None,
    })
}

/// A Qualifying Intellectual Property asset of the Tax Period (return schedule 12.2; amounts in AED).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct IpAsset {
    pub name: String,
    /// Royalties and other income from it, embedded income from products and processes included (MD 229/2025
    /// Art. 4(2)(c)).
    pub overall_income: Decimal,
    /// Research and development for it done by the person itself or outsourced to anyone but a Related Party.
    pub qualifying_expenditure: Decimal,
    /// All such expenditure, acquisition costs included (Art. 4(2)(b)).
    pub overall_expenditure: Decimal,
    /// The records Art. 4(4) asks for are kept: ownership, the expenditures, the income and the link between them.
    pub records_kept: bool,
}

/// One asset's Qualifying Income (return fields 12.2.5-12.2.7).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct IpResult {
    pub name: String,
    pub overall_income: Decimal,
    pub uplift: Decimal,
    pub qualifying_income: Decimal,
    pub excess: Decimal,
}

/// MD 229/2025 Art. 4: Qualifying Income = (qualifying expenditure + uplift) / overall expenditure x overall income. The
/// uplift is 30% of the qualifying expenditure, only as far as the two together stay within the overall expenditure
/// (Art. 4(2)(d), (3)); no overall expenditure, no Qualifying Income.
pub fn nexus(a: &IpAsset) -> IpResult {
    let (qe, oe, income) = (a.qualifying_expenditure.max(Decimal::ZERO), a.overall_expenditure, a.overall_income);
    let uplift = round2((qe * Decimal::new(30, 2)).min((oe - qe).max(Decimal::ZERO)));
    let qualifying = if oe > Decimal::ZERO {
        round2(((qe + uplift) / oe).min(Decimal::ONE) * income)
    } else {
        round2(Decimal::ZERO)
    };
    IpResult {
        name: a.name.clone(),
        overall_income: round2(income),
        uplift,
        qualifying_income: qualifying,
        excess: round2(income) - qualifying,
    }
}

pub fn validate_ip(list: &[IpAsset], e: &mut Errors) {
    if list.len() > 50 {
        e.add("ct.ip_assets", "too_many");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    for (i, a) in list.iter().enumerate() {
        let f = |name: &str| format!("ct.ip_assets.{i}.{name}");
        e.text(&f("name"), a.name.trim(), 1, 200);
        e.decimal(&f("overall_income"), a.overall_income, Decimal::ZERO, max, 2);
        e.decimal(&f("overall_expenditure"), a.overall_expenditure, Decimal::ZERO, max, 2);
        e.decimal(
            &f("qualifying_expenditure"),
            a.qualifying_expenditure,
            Decimal::ZERO,
            a.overall_expenditure.min(max),
            2,
        );
    }
}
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
    /// The customer's id, for the split by Free Zone Person ([`Schedule`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub customer_id: Option<Uuid>,
    /// `None`: unclassified.
    pub class: Option<String>,
    /// "document", "item", "customer", "item_type", "account" or "none".
    pub by: &'static str,
    pub amount: Decimal,
    /// `amount` by transfer pricing type, for a market value recorded for one of them (`market_revenue`).
    #[serde(skip)]
    pub types: BTreeMap<&'static str, Decimal>,
}

fn rule(rules: &[Rule], by: &'static str, key: &str) -> Option<(Option<String>, &'static str)> {
    rules.iter().find(|r| r.by == by && r.key == key).map(|r| (Some(r.class.clone()), by))
}

/// A share of an amount: its class and what decided it, its weight, and that weight by transfer pricing type.
type Share = ((Option<String>, &'static str), Decimal, BTreeMap<&'static str, Decimal>);

/// Class of each invoice line booked to `account` (B116: each line's income account; an asset sold, other income),
/// as shares of their net amount with the document's allowances and charges of their VAT category; all supply lines
/// when none is (revenue of document-level charges).
fn invoice_shares(s: &Stored, rules: &[Rule], account: &str) -> Vec<Share> {
    let customer = s.doc.customer.as_ref().map(|c| c.id.to_string());
    let mut out: Vec<Share> = Vec::new();
    let booked = |l: &crate::invoices::Line| {
        let default = if l.asset_id.is_some() { crate::ledger::acct::OTHER_INCOME } else { crate::ledger::acct::SALES };
        l.account.as_deref().unwrap_or(default) == account
    };
    let any = s.doc.input.lines.iter().any(|l| l.is_supply() && booked(l));
    let totals = s.doc.totals();
    let values = s.doc.line_values_by_category(&totals);
    // The books spread a charge that belongs to no line over the revenue of all (`ledger::apportion`): the class follows the
    // lines, the type is its own.
    let alone = crate::transfer_pricing::standalone_charges(s, &totals);
    // Assets sold alone take all the invoice bills, such a charge with it (`InvoiceDoc::asset_net_aed`).
    let assets = s.doc.asset_only_net && s.doc.input.lines.iter().all(|l| l.asset_id.is_some());
    let shares = |l: &crate::invoices::Line| l.asset_id.is_none() || assets;
    let sold: Decimal = (s.doc.input.lines.iter().zip(&values))
        .filter(|(l, _)| l.is_supply() && shares(l))
        .map(|(_, value)| *value)
        .sum();
    let charged = |l: &crate::invoices::Line| match !shares(l) || (sold + alone).is_zero() {
        true => Decimal::ZERO,
        false => alone / (sold + alone),
    };
    for ((l, t), value) in s
        .doc
        .input
        .lines
        .iter()
        .zip(&totals.lines)
        .zip(values)
        .filter(|((l, _), _)| l.is_supply() && (!any || booked(l)))
    {
        let class = l
            .item_id
            .and_then(|id| rule(rules, "item", &id.to_string()))
            .or_else(|| customer.as_deref().and_then(|c| rule(rules, "customer", c)))
            .or_else(|| rule(rules, "item_type", &l.item_type))
            .or_else(|| rule(rules, "account", account))
            .unwrap_or((None, "none"));
        // A margin-scheme line's revenue is its price less the VAT on its margin, as the ledger books it.
        let revenue = value - t.margin_vat_aed;
        let at = out.iter().position(|(c, ..)| *c == class).unwrap_or_else(|| {
            out.push((class, Decimal::ZERO, BTreeMap::new()));
            out.len() - 1
        });
        out[at].1 += revenue;
        let charge = revenue * charged(l);
        *out[at].2.entry(crate::transfer_pricing::default_sale_type(&l.item_type)).or_default() += revenue - charge;
        if !charge.is_zero() {
            *out[at].2.entry(crate::transfer_pricing::STANDALONE_TYPE).or_default() += charge;
        }
    }
    if out.is_empty() {
        // A release alone can still produce a cash-basis posting. Classify the account in that case.
        out.push((rule(rules, "account", account).unwrap_or((None, "none")), Decimal::ONE, BTreeMap::new()));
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
        for l in &p.lines {
            // CD 100 Art. 4 uses gross proceeds. An invoice (or its credit note)
            // already carries the sale. Ignore disposal gains and clearing lines.
            // A direct disposal instead receives the proceeds in the bank.
            let (account, amount) = if p.source == "disposal" {
                if l.account != crate::ledger::acct::BANK {
                    continue;
                }
                (crate::ledger::acct::OTHER_INCOME, l.debit - l.credit)
            } else if is_income(&l.account) {
                (l.account.as_str(), l.credit - l.debit)
            } else {
                continue;
            };
            if amount.is_zero() {
                continue;
            }
            let shares = match (p.source_id.and_then(|id| overrides.get(&id)), invoice) {
                (Some(class), s) => {
                    // The whole document has one class, not one type.
                    let mut types: BTreeMap<&'static str, Decimal> = BTreeMap::new();
                    for (kind, w) in s.into_iter().flat_map(|s| invoice_shares(s, rules, account)).flat_map(|x| x.2) {
                        *types.entry(kind).or_default() += w;
                    }
                    vec![((Some(class.clone()), "document"), types.values().sum::<Decimal>(), types)]
                }
                (None, Some(s)) => invoice_shares(s, rules, account),
                (None, None) => {
                    vec![(rule(rules, "account", account).unwrap_or((None, "none")), Decimal::ONE, BTreeMap::new())]
                }
            };
            let weight: Decimal = shares.iter().map(|s| s.1).sum();
            let mut left = amount;
            for (i, ((class, by), w, types)) in shares.iter().enumerate() {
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
                let customer_id = invoice.and_then(|s| s.doc.customer.as_ref()).map(|c| c.id);
                let key =
                    p.source_id.map(|id| id.to_string()).unwrap_or_else(|| format!("{}:{}", p.source, p.reference));
                let line = out.entry((key, class.clone(), by)).or_insert_with(|| Line {
                    id: p.source_id,
                    source,
                    reference,
                    customer,
                    customer_id,
                    class: class.clone(),
                    by,
                    amount: Decimal::ZERO,
                    types: BTreeMap::new(),
                });
                line.amount += part;
                for (kind, x) in types.iter().filter(|_| !w.is_zero()) {
                    *line.types.entry(*kind).or_default() += part * x / w;
                }
                if weight.is_zero() {
                    break;
                }
            }
        }
    }
    out.into_values().filter(|l| !l.amount.is_zero()).collect()
}

/// Directive 9/2026. A party/type assessment follows the documents whose revenue the period holds and each document's
/// class mix; in a document of several types it moves the revenue of its own type only (`Gaps::types`). What no document
/// carries stays unclassified. Each class takes its assessment to the fils, however many documents share it.
pub(crate) fn market_revenue(lines: &mut Vec<Line>, start: Date, gaps: &crate::transfer_pricing::Gaps) {
    if start.year() < 2026 {
        return;
    }
    let mut classes: HashMap<Option<String>, (Decimal, Decimal)> = HashMap::new();
    for line in lines.iter_mut() {
        if let Some(share) = line.id.and_then(|id| gaps.income.get(&id)) {
            let (exact, given) = classes.entry(line.class.clone()).or_default();
            *exact += match line.id.and_then(|id| gaps.types.get(&id)).filter(|_| !line.types.is_empty()) {
                Some(by) => {
                    line.types.iter().map(|(k, x)| x * by.get(*k).copied().unwrap_or_default()).sum::<Decimal>()
                }
                None => line.amount * share.revenue,
            };
            let part = round2(*exact) - *given;
            *given += part;
            line.amount += part;
        }
    }
    let unknown = round2(gaps.at_once.revenue);
    if !unknown.is_zero() {
        lines.push(Line {
            id: None,
            source: "manual",
            reference: "Art. 34".into(),
            customer: None,
            customer_id: None,
            class: None,
            by: "none",
            amount: unknown,
            types: BTreeMap::new(),
        });
    }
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
    /// Combined result before allocating costs, the interest cap and tax losses.
    pub taxable_income: Decimal,
    /// Signed result of the qualifying activities. A loss here never enters the tax loss pool.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub qualifying_income: Decimal,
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
    /// Revenue classified as income from Qualifying IP, the part of it that is Qualifying Income by the nexus fraction
    /// (return field 12.1.19; the rest is in `excluded`), and each asset (schedule 12.2). Left out while empty, so
    /// figures approved before keep comparing equal.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub ip_revenue: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub ip_qualifying: Decimal,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ip_assets: Vec<IpResult>,
}

impl Result {
    /// Use the full fraction, not the percentage displayed on the schedule. Credit notes cannot
    /// turn a charge into a deduction or allocate more than all of it.
    pub fn taxable_share(&self) -> Decimal {
        let all = self.total_revenue + self.excluded;
        if self.excluded <= Decimal::ZERO {
            Decimal::ZERO
        } else if all <= Decimal::ZERO {
            Decimal::ONE
        } else {
            (self.excluded / all).min(Decimal::ONE)
        }
    }

    /// Taxed at the normal rates: the status was lost in the Tax Period starting `from` (CT Law Art. 18(2)).
    pub fn lose(&mut self, from: Date, reason: &str, until: Date) {
        self.tax = None;
        self.status_lost_from = Some(from.to_string());
        self.status_lost_reason = Some(reason.into());
        self.status_lost_until = Some(until.to_string());
    }
}

/// Split the classified revenue for the de minimis test before deciding the tax regime.
/// Revenue classified as income from Qualifying IP is split by the assets' nexus fractions taken together (their
/// Qualifying Income over their overall income): that part is Qualifying Income and counts in the de minimis test, the
/// rest is taxed at 9% and left out of it like excluded revenue (CD 100/2023 Art. 4(3)(c), 7(2)).
pub fn revenue(lines: &[Line], ip: &[IpAsset]) -> Result {
    let sum = |class: Option<&str>| {
        round2(lines.iter().filter(|l| l.class.as_deref() == class).map(|l| l.amount).sum::<Decimal>())
    };
    let assets: Vec<IpResult> = ip.iter().map(nexus).collect();
    let (overall, qualifying): (Decimal, Decimal) =
        assets.iter().fold((Decimal::ZERO, Decimal::ZERO), |(o, q), a| (o + a.overall_income, q + a.qualifying_income));
    let ip_revenue = sum(Some("qualifying_ip"));
    let ip_qualifying =
        if overall > Decimal::ZERO { round2(ip_revenue * qualifying / overall) } else { round2(Decimal::ZERO) };
    let (q, nq, ex, unc) = (
        sum(Some("qualifying")) + ip_qualifying,
        sum(Some("non_qualifying")),
        sum(Some("excluded")) + ip_revenue - ip_qualifying,
        sum(None),
    );
    let total = q + nq + unc;
    let numerator = nq + unc;
    // Rounded down to the fils: "does not exceed" 5% must not gain the half fils rounding up would add.
    let five = (total * Decimal::from(DE_MINIMIS_PERCENT) / Decimal::ONE_HUNDRED).max(Decimal::ZERO);
    let limit =
        round2(five.round_dp_with_strategy(2, RoundingStrategy::ToZero)).min(round2(Decimal::from(DE_MINIMIS_AMOUNT)));
    let met = numerator <= limit;
    let mut result = Result {
        qualifying: q,
        non_qualifying: nq,
        excluded: ex,
        unclassified: unc,
        total_revenue: total,
        de_minimis_revenue: numerator,
        de_minimis_limit: limit,
        de_minimis_met: met,
        allocation: "revenue_share".into(),
        ip_revenue,
        ip_qualifying,
        ip_assets: assets,
        ..Default::default()
    };
    result.non_qualifying_share = round2(result.taxable_share() * Decimal::ONE_HUNDRED);
    result
}

impl Result {
    /// CTGFZP1 §5.5.1, Example 19. The taxable component can exceed the combined profit
    /// or be a loss even when the qualifying business is profitable.
    pub fn allocate(&mut self, combined: Decimal, manual: Option<Decimal>) -> Decimal {
        self.taxable_income = round2(combined);
        self.allocation = if manual.is_some() { "manual" } else { "revenue_share" }.into();
        let taxable = round2(manual.unwrap_or_else(|| combined * self.taxable_share()));
        self.qualifying_income = self.taxable_income - taxable;
        taxable
    }
}

/// What the Free Zone Person schedule of the return asks besides the de minimis test (CTGTXR1 §12.1, fields
/// 12.1.11-12.1.39), from the classified revenue, the customers' flags, the people and the payroll.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Schedule {
    /// 12.1.11-12.1.12: non-qualifying revenue (unclassified included) from Non-Free Zone Persons, and from Free Zone
    /// Persons that are its Beneficial Recipient (an Excluded Activity, since anything else from them qualifies).
    pub non_qualifying_other: Decimal,
    /// 12.1.13: non-qualifying revenue from Free Zone Persons that are not the Beneficial Recipient.
    pub non_qualifying_not_beneficial: Decimal,
    /// 12.1.16: revenue from Free Zone Persons; with the de minimis met, their non-qualifying revenue too (CD 100/2023
    /// Art. 3(1)(a), (d); CTGTXR1 §12.1.16).
    pub fzp_revenue: Decimal,
    /// 12.1.17: qualifying revenue from Non-Free Zone Persons (Qualifying Activities, Art. 3(1)(b)).
    pub non_fzp_qualifying: Decimal,
    /// 12.1.18 (the profile's) and 12.1.19.
    pub activities: Vec<String>,
    pub qualifying_ip: Decimal,
    /// 12.1.20-12.1.22: (N1 + N2) / 2 with N1, N2 the full-time employees on the first and last day (CTGTXR1 §12.1.21);
    /// `None`: nobody employed.
    pub all_in_free_zone: Option<bool>,
    pub fte: Decimal,
    pub fte_free_zone: Decimal,
    /// 12.1.23-12.1.24 and how they were found: "revenue_share" (the qualifying share of revenue) or "manual".
    pub opex: Decimal,
    pub capex: Decimal,
    pub costs_by: String,
    /// 12.1.25-12.1.32.
    pub outsourcing: Vec<Provider>,
    /// 12.1.33-12.1.38: the return's answers ([`answer`]); `None` not answered.
    pub confirmations: BTreeMap<String, Option<bool>>,
    /// 12.1.39: EBITDA and salaries per emirate (salaries only for members who see payroll totals).
    pub emirates: Vec<EmirateRow>,
    /// FTA Decision 6/2026: a distributor in or from a Designated Zone files an agreed-upon procedures report 30 days
    /// after the return is due (Tax Periods from 1 January 2026).
    pub aup_due: Option<String>,
}

/// An outsourcing provider of core income-generating activities (12.1.27-12.1.32).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Provider {
    pub name: String,
    pub address: Option<String>,
    pub ct_trn: Option<String>,
    /// What the period's expenses from it come to, AED net of VAT.
    pub spend: Decimal,
    pub fte: Option<Decimal>,
    pub supervised: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct EmirateRow {
    pub emirate: String,
    pub ebitda: Decimal,
    pub salaries: Option<Decimal>,
}

/// The revenue fields of the schedule from the classified lines: `fzp(customer)` is `Some(beneficial recipient)` for a
/// customer flagged as a Free Zone Person. Excluded and Qualifying IP revenue have fields of their own.
pub fn revenue_split(s: &mut Schedule, lines: &[Line], fzp: impl Fn(Uuid) -> Option<bool>, de_minimis_met: bool) {
    for l in lines {
        let who = l.customer_id.and_then(&fzp);
        match (l.class.as_deref(), who) {
            (Some("qualifying"), Some(_)) => s.fzp_revenue += l.amount,
            (Some("qualifying"), None) => s.non_fzp_qualifying += l.amount,
            (Some("non_qualifying") | None, Some(beneficial)) => {
                if de_minimis_met {
                    s.fzp_revenue += l.amount;
                }
                if beneficial {
                    s.non_qualifying_other += l.amount;
                } else {
                    s.non_qualifying_not_beneficial += l.amount;
                }
            }
            (Some("non_qualifying") | None, None) => s.non_qualifying_other += l.amount,
            _ => {}
        }
    }
    for x in [
        &mut s.fzp_revenue,
        &mut s.non_fzp_qualifying,
        &mut s.non_qualifying_other,
        &mut s.non_qualifying_not_beneficial,
    ] {
        *x = round2(*x);
    }
}

/// (N1 + N2) / 2 to one decimal (CTGTXR1 §12.1.21): an average of two whole counts is exact at one decimal.
pub fn average(n1: usize, n2: usize) -> Decimal {
    (Decimal::from(n1 + n2) / Decimal::TWO).round_dp(1)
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

    fn compute(lines: &[Line], income: Decimal, manual: Option<Decimal>, ip: &[IpAsset]) -> Result {
        let mut r = revenue(lines, ip);
        r.taxable_non_qualifying = round2(r.allocate(income, manual).max(Decimal::ZERO));
        r.tax = r.de_minimis_met.then(|| round2(r.taxable_non_qualifying * crate::corporate_tax::RATE));
        r
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn line(class: Option<&str>, amount: &str) -> Line {
        Line {
            id: None,
            source: "journal",
            reference: String::new(),
            customer: None,
            customer_id: None,
            class: class.map(String::from),
            by: "account",
            amount: d(amount),
            types: BTreeMap::new(),
        }
    }

    #[test]
    fn market_income_changes_de_minimis() {
        use crate::transfer_pricing::{self as tp, Party, TpValue, Txn};
        let p = Party { id: Uuid::now_v7(), related_party: true, ..Default::default() };
        let id = Uuid::now_v7();
        let txns = [Txn {
            id: Some(id),
            party: p.id,
            source: "invoice",
            reference: String::new(),
            date: None,
            kind: "services".into(),
            income: true,
            amount: d("50000"),
            capital: false,
            billed: Vec::new(),
            by: "default",
        }];
        let values = BTreeMap::from([(
            tp::value_key(p.id, "services"),
            TpValue { market_income: Some(d("60000")), ..Default::default() },
        )]);
        let schedule = tp::schedule(&[p], &txns, &values);
        let mut lines =
            vec![line(Some("qualifying"), "950000"), Line { id: Some(id), ..line(Some("non_qualifying"), "50000") }];
        market_revenue(&mut lines, date!(2026 - 01 - 01), &tp::gaps(&schedule, &txns));
        let result = revenue(&lines, &[]);
        assert_eq!(
            (result.de_minimis_revenue, result.de_minimis_limit, result.de_minimis_met),
            (d("60000"), d("50500"), false)
        );
    }

    /// Zero-rated goods of 30,000 with a standard-rated delivery charge of 10,000, sold to a Related Party beside qualifying
    /// sales of 960,000. Goods and delivery are worth 30,000 each: the delivery is a service in the schedule and here, so the
    /// other revenue is 60,000, above 5% of 1,020,000. The same with a fixed asset alone on the invoice.
    #[test]
    fn a_charge_of_no_line_is_a_service_in_both_calculations() {
        use crate::customers::{Customer, CustomerData};
        use crate::invoices::{InvoiceDoc, InvoiceInput, Line as InvLine};
        use crate::transfer_pricing::{self as tp, Party, TpValue};
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let customer = Customer {
            id: Uuid::now_v7(),
            data: CustomerData::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let p = Party { id: Uuid::now_v7(), related_party: true, customer_id: Some(customer.id), ..Default::default() };
        let day = date!(2026 - 03 - 01);
        let rules = [
            Rule { by: "item".into(), key: a.to_string(), class: "qualifying".into() },
            Rule { by: "item".into(), key: b.to_string(), class: "non_qualifying".into() },
        ];
        for (allocate_adjustments, asset) in [(true, false), (false, false), (true, true)] {
            let sale = |item: Uuid, price: &str, customer: Option<Customer>, adjustments| Stored {
                id: Uuid::now_v7(),
                kind: "invoice".into(),
                status: "issued".into(),
                number: Some("INV-7".into()),
                doc: InvoiceDoc {
                    input: InvoiceInput {
                        issue_date: "2026-03-01".into(),
                        lines: vec![InvLine {
                            item_type: "G".into(),
                            quantity: Decimal::ONE,
                            unit_price: d(price),
                            tax_category: "Z".into(),
                            item_id: Some(item),
                            asset_id: (asset && customer.is_some()).then(Uuid::now_v7),
                            ..Default::default()
                        }],
                        adjustments,
                        ..Default::default()
                    },
                    asset_only_net: asset,
                    customer,
                    allocate_adjustments,
                    ..Default::default()
                },
                imported: None,
                created_at: time::OffsetDateTime::UNIX_EPOCH,
                updated_at: time::OffsetDateTime::UNIX_EPOCH,
            };
            let delivery = crate::calc::Adjustment {
                charge: true,
                amount: Some(d("10000")),
                reason: Some("Delivery".into()),
                tax_category: "S".into(),
                ..Default::default()
            };
            let invoices =
                [sale(a, "960000", None, Vec::new()), sale(b, "30000", Some(customer.clone()), vec![delivery])];
            let txns = tp::collect(std::slice::from_ref(&p), &invoices, &[], &BTreeMap::new(), &[]);
            let sold: Vec<_> = txns.iter().map(|t| (t.kind.as_str(), t.amount)).collect();
            assert_eq!(sold, [("goods", d("30000")), ("services", d("10000"))]);
            let worth = || TpValue { market_income: Some(d("30000")), ..Default::default() };
            let values =
                BTreeMap::from([(tp::value_key(p.id, "goods"), worth()), (tp::value_key(p.id, "services"), worth())]);
            let gaps = tp::gaps(&tp::schedule(std::slice::from_ref(&p), &txns, &values), &txns);
            let postings: Vec<Posting> = invoices
                .iter()
                .flat_map(|s| crate::ledger::invoice_postings(s, crate::ledger::Basis::Accrual))
                .collect();
            let mut lines = classify(&postings, &invoices, |a| a.starts_with('4'), day, day, &rules, &BTreeMap::new());
            market_revenue(&mut lines, date!(2026 - 01 - 01), &gaps);
            let r = revenue(&lines, &[]);
            assert_eq!(
                (r.qualifying, r.de_minimis_revenue),
                (d("960000"), d("60000")),
                "{allocate_adjustments} {asset}"
            );
            assert_eq!((r.de_minimis_limit, r.de_minimis_met), (d("51000"), false));
        }
    }

    /// One invoice of 960,000 of goods and 40,000 of consultancy worth 60,000: the 20,000 is the consultancy's, so other
    /// revenue is 60,000 of 1,020,000 and above 5% (51,000), as on two invoices.
    #[test]
    fn a_market_value_moves_only_the_revenue_of_its_type() {
        use crate::transfer_pricing::{self as tp, Party, TpValue, Txn};
        let p = Party { id: Uuid::now_v7(), related_party: true, ..Default::default() };
        let (one, other) = (Uuid::now_v7(), Uuid::now_v7());
        for second in [one, other] {
            let txn = |id: Uuid, kind: &str, amount: &str| Txn {
                id: Some(id),
                party: p.id,
                source: "invoice",
                reference: String::new(),
                date: None,
                kind: kind.into(),
                income: true,
                amount: d(amount),
                capital: false,
                billed: Vec::new(),
                by: "default",
            };
            let txns = [txn(one, "goods", "960000"), txn(second, "services", "40000")];
            let worth = |x: &str| TpValue { market_income: Some(d(x)), ..Default::default() };
            let values = BTreeMap::from([
                (tp::value_key(p.id, "goods"), worth("960000")),
                (tp::value_key(p.id, "services"), worth("60000")),
            ]);
            let gaps = tp::gaps(&tp::schedule(std::slice::from_ref(&p), &txns, &values), &txns);
            let sold = |id: Uuid, class: &str, kind: &'static str, amount: &str| Line {
                id: Some(id),
                types: BTreeMap::from([(kind, d(amount))]),
                ..line(Some(class), amount)
            };
            let mut lines =
                vec![sold(one, "qualifying", "goods", "960000"), sold(second, "non_qualifying", "services", "40000")];
            market_revenue(&mut lines, date!(2026 - 01 - 01), &gaps);
            let r = revenue(&lines, &[]);
            assert_eq!((r.qualifying, r.de_minimis_revenue), (d("960000"), d("60000")), "{}", second == one);
            assert_eq!((r.de_minimis_limit, r.de_minimis_met), (d("51000"), false));
        }
    }

    /// AED 50,000.40 of market income on 50,000 of non-qualifying revenue beside 950,000 of qualifying: 5% of 1,000,000.40
    /// is 50,000.02, so the status is lost, by one invoice as by a hundred of 500 whose shares are 0.004 each.
    #[test]
    fn a_small_assessment_is_not_rounded_away_over_many_invoices() {
        use crate::transfer_pricing::{Gap, Gaps};
        for invoices in [1, 100] {
            let amount = d("50000") / Decimal::from(invoices);
            let one = |_| Line { id: Some(Uuid::now_v7()), amount, ..line(Some("non_qualifying"), "0") };
            let mut lines: Vec<Line> = (0..invoices).map(one).collect();
            let share = Gap { up: d("0.000008"), revenue: d("0.000008"), ..Default::default() };
            let income = lines.iter().filter_map(|l| Some((l.id?, share))).collect();
            lines.push(line(Some("qualifying"), "950000"));
            market_revenue(&mut lines, date!(2026 - 01 - 01), &Gaps { income, ..Default::default() });
            let r = revenue(&lines, &[]);
            assert_eq!(
                (r.de_minimis_revenue, r.de_minimis_limit, r.de_minimis_met),
                (d("50000.40"), d("50000.02"), false),
                "{invoices}"
            );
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
        let r = compute(&pass, d("10700000"), None, &[]);
        assert_eq!((r.total_revenue, r.de_minimis_limit, r.de_minimis_met), (d("100000000.00"), d("5000000.00"), true));
        // Within the de minimis the 5m is Qualifying Income too (CD 100/2023 Art. 3(1)(d)): 9% on the excluded
        // revenue's share only, 7m / 107m of 10.7m = 700k.
        assert_eq!(
            (r.non_qualifying_share, r.taxable_non_qualifying, r.tax),
            (d("6.54"), d("700000.00"), Some(d("63000.00")))
        );
        assert_eq!(r.status_lost_until, None);

        let fail = [line(Some("qualifying"), "94999999.99"), line(Some("non_qualifying"), "5000000.01")];
        let r = compute(&fail, d("1000000"), None, &[]);
        assert!(!r.de_minimis_met && r.tax.is_none(), "taxed at the normal rates");

        // AED 40m of revenue: 5% = 2m is the lower limit. Unclassified revenue counts as non-qualifying.
        let small =
            [line(Some("qualifying"), "38000000"), line(Some("non_qualifying"), "1500000"), line(None, "500000")];
        let r = compute(&small, d("0"), None, &[]);
        assert_eq!(
            (r.de_minimis_limit, r.de_minimis_revenue, r.de_minimis_met),
            (d("2000000.00"), d("2000000.00"), true)
        );
        let r = compute(&[line(Some("qualifying"), "38000000"), line(None, "2000000.01")], d("0"), None, &[]);
        assert!(!r.de_minimis_met);
    }

    #[test]
    fn de_minimis_revenue_is_qualifying_and_the_advisers_allocation_wins() {
        let lines = [line(Some("qualifying"), "980000"), line(Some("non_qualifying"), "20000")];
        // 20k of other revenue within the de minimis is Qualifying Income: nothing is taxed.
        let r = compute(&lines, d("300000"), None, &[]);
        assert_eq!((r.non_qualifying_share, r.taxable_non_qualifying, r.tax), (d("0.00"), d("0.00"), Some(d("0.00"))));
        // A permanent establishment's 7m (excluded) is taxed at 9% from the first dirham: no AED 375,000 band.
        let pe = [lines[0].clone(), lines[1].clone(), line(Some("excluded"), "7000000")];
        let r = compute(&pe, d("300000"), None, &[]);
        assert!(r.de_minimis_met, "excluded revenue is outside the test");
        assert_eq!(
            (r.non_qualifying_share, r.taxable_non_qualifying, r.tax),
            (d("87.50"), d("262500.00"), Some(d("23625.00")))
        );
        let r = compute(&pe, d("300000"), Some(d("50000")), &[]);
        assert_eq!((r.allocation.as_str(), r.tax), ("manual", Some(d("4500.00"))));
        // A loss leaves nothing to tax.
        assert_eq!(compute(&pe, d("-5000"), None, &[]).tax, Some(d("0.00")));
    }

    #[test]
    fn negative_classes_and_the_limit_to_the_fils() {
        // Credit notes leave non-qualifying revenue negative: nothing is taxed, never a negative tax.
        let r = compute(
            &[line(Some("qualifying"), "1000000"), line(Some("non_qualifying"), "-50000")],
            d("200000"),
            None,
            &[],
        );
        assert_eq!((r.non_qualifying_share, r.tax), (d("0.00"), Some(d("0.00"))));
        // Negative qualifying revenue cannot tax more than the whole taxable income.
        let r =
            compute(&[line(Some("qualifying"), "-100000"), line(Some("excluded"), "500000")], d("200000"), None, &[]);
        assert_eq!((r.taxable_non_qualifying, r.tax), (d("200000.00"), Some(d("18000.00"))));
        // A negative total must not flip the split: excluded income with qualifying credit notes is taxed...
        let r =
            compute(&[line(Some("qualifying"), "-200000"), line(Some("excluded"), "100000")], d("80000"), None, &[]);
        assert_eq!((r.non_qualifying_share, r.tax), (d("100.00"), Some(d("7200.00"))));
        // ...and qualifying income is not taxed because non-qualifying credit notes exceed it.
        let r = compute(
            &[line(Some("qualifying"), "100000"), line(Some("non_qualifying"), "-200000")],
            d("80000"),
            None,
            &[],
        );
        assert_eq!((r.non_qualifying_share, r.tax), (d("0.00"), Some(d("0.00"))));
        // 5% of 1,000,000.11 is 50,000.0055: 50,000.01 exceeds it.
        let r = compute(
            &[line(Some("qualifying"), "950000.10"), line(Some("non_qualifying"), "50000.01")],
            d("0"),
            None,
            &[],
        );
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

    /// 950,000 of zero-rated goods and 50,000 of standard-rated consultancy on one invoice and one income account. An
    /// allowance of 100,000 on the goods leaves 850,000 and 50,000 (above 5% of 900,000, 45,000); one of 10,000 on the
    /// consultancy leaves 950,000 and 40,000 (within 5% of 990,000, 49,500). So on a document whose books share it over
    /// all lines (`allocate_adjustments`).
    #[test]
    fn an_allowance_lowers_the_class_of_its_own_category() {
        use crate::invoices::{InvoiceDoc, InvoiceInput, Line as InvLine};
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let line = |item: Uuid, item_type: &str, price: &str, category: &str| InvLine {
            item_type: item_type.into(),
            quantity: Decimal::ONE,
            unit_price: d(price),
            tax_category: category.into(),
            item_id: Some(item),
            ..Default::default()
        };
        let day = date!(2026 - 03 - 01);
        let rules = [
            Rule { by: "item".into(), key: a.to_string(), class: "qualifying".into() },
            Rule { by: "item".into(), key: b.to_string(), class: "non_qualifying".into() },
        ];
        for allocate_adjustments in [true, false] {
            for (category, amount, qualifying, other, met) in
                [("Z", "100000", "850000", "50000", false), ("S", "10000", "950000", "40000", true)]
            {
                let allowance = crate::calc::Adjustment {
                    amount: Some(d(amount)),
                    reason: Some("Discount".into()),
                    tax_category: category.into(),
                    ..Default::default()
                };
                let inv = Stored {
                    id: Uuid::now_v7(),
                    kind: "invoice".into(),
                    status: "issued".into(),
                    number: Some("INV-4".into()),
                    doc: InvoiceDoc {
                        input: InvoiceInput {
                            issue_date: "2026-03-01".into(),
                            lines: vec![line(a, "G", "950000", "Z"), line(b, "S", "50000", "S")],
                            adjustments: vec![allowance],
                            ..Default::default()
                        },
                        allocate_adjustments,
                        ..Default::default()
                    },
                    imported: None,
                    created_at: time::OffsetDateTime::UNIX_EPOCH,
                    updated_at: time::OffsetDateTime::UNIX_EPOCH,
                };
                let postings = crate::ledger::invoice_postings(&inv, crate::ledger::Basis::Accrual);
                let ls = classify(&postings, &[inv], |a| a.starts_with('4'), day, day, &rules, &BTreeMap::new());
                let r = revenue(&ls, &[]);
                assert_eq!(
                    (r.qualifying, r.de_minimis_revenue, r.de_minimis_met),
                    (d(qualifying), d(other), met),
                    "{category} {allocate_adjustments}"
                );
            }
        }
    }

    #[test]
    fn gross_disposal_threshold() {
        let day = date!(2026 - 03 - 01);
        let post = |source, lines| Posting {
            date: day,
            source,
            source_id: Some(Uuid::now_v7()),
            reference: "Van".into(),
            memo: String::new(),
            lines,
        };
        let rules = [Rule { by: "account".into(), key: "4100".into(), class: "non_qualifying".into() }];
        for (price, met) in [("99999.99", true), ("100000", true), ("100000.01", false)] {
            let amount = d(price);
            let mut rows = vec![
                post("invoice", vec![PostLine::credit("4100", amount)]),
                post("disposal", vec![PostLine::debit("4100", amount), PostLine::credit("1500", amount)]),
            ];
            let run = |entries: &[Posting]| {
                let mut ls = classify(entries, &[], |a| a.starts_with('4'), day, day, &rules, &BTreeMap::new());
                ls.extend([line(Some("qualifying"), "9500000"), line(Some("non_qualifying"), "400000")]);
                revenue(&ls, &[])
            };
            assert_eq!(run(&rows).de_minimis_met, met);
            assert_eq!(run(&rows).non_qualifying, d("400000") + amount);
            rows.push(post("credit_note", vec![PostLine::debit("4100", amount)]));
            rows.push(post("disposal", vec![PostLine::credit("4100", amount), PostLine::debit("1500", amount)]));
            assert_eq!(run(&rows).total_revenue, d("9900000"));
            let direct = post("disposal", vec![PostLine::debit("1010", amount), PostLine::credit("4100", d("5000"))]);
            assert_eq!(run(&[direct]).non_qualifying, d("400000") + amount);
        }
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
            service_code: None,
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
            project_work: false,
            asset_id: None,
            would_be_taxable: false,
            summary: false,
            purchase_price: None,
            order_line: None,
            deposit_id: None,
            deposit_rate: None,
            deposit_aed: None,
            lots: Vec::new(),
            components: Vec::new(),
            kit_deliveries: Vec::new(),
            attributes: Vec::new(),
            origin_country: None,
            margin_sources: Vec::new(),
            margin_cost: None,
            margin_credit: Vec::new(),
            retention: false,
            retention_of: None,
            retention_rate: None,
            retention_aed: None,
            rounding: None,
            account: None,
            dims: Default::default(),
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

    #[test]
    fn advance_deduction_is_not_revenue() {
        use crate::invoices::{InvoiceDoc, InvoiceInput, Line as InvLine};
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let supply = |price: &str, item_id| InvLine {
            item_type: "S".into(),
            quantity: Decimal::ONE,
            unit_price: d(price),
            item_id,
            tax_category: "S".into(),
            ..Default::default()
        };
        let deduction = InvLine { deposit_id: Some(Uuid::now_v7()), quantity: -Decimal::ONE, ..supply("100000", None) };
        let lines = vec![supply("900000", Some(a)), supply("100000", Some(b)), deduction];
        let inv = Stored {
            id: Uuid::now_v7(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some("INV-3".into()),
            doc: InvoiceDoc {
                input: InvoiceInput { issue_date: "2026-03-01".into(), lines, ..Default::default() },
                ..Default::default()
            },
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let postings = crate::ledger::invoice_postings(&inv, crate::ledger::Basis::Accrual);
        let rules = [
            Rule { by: "item".into(), key: a.to_string(), class: "qualifying".into() },
            Rule { by: "item".into(), key: b.to_string(), class: "non_qualifying".into() },
        ];
        let day = date!(2026 - 03 - 01);
        let ls = classify(&postings, &[inv], |a| a.starts_with('4'), day, day, &rules, &BTreeMap::new());
        let r = compute(&ls, d("1000000"), None, &[]);
        assert_eq!((r.de_minimis_limit, r.de_minimis_revenue, r.de_minimis_met), (d("50000"), d("100000"), false));
    }

    /// B116: each line's revenue is classified under its own income account, by the line's own rules; a line on another
    /// account takes no share of it.
    #[test]
    fn revenue_is_classified_under_each_lines_account() {
        use crate::invoices::{InvoiceDoc, InvoiceInput, Line as InvLine};
        let item = Uuid::now_v7();
        let line = |price: &str, item_id: Option<Uuid>, account: &str| InvLine {
            description: "x".into(),
            item_type: "S".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: d(price),
            tax_category: "S".into(),
            item_id,
            account: Some(account.into()),
            ..Default::default()
        };
        let lines = vec![line("600", Some(item), "4010"), line("400", None, "4020")];
        let doc = InvoiceDoc {
            input: InvoiceInput { issue_date: "2026-03-01".into(), lines, ..Default::default() },
            ..Default::default()
        };
        let inv = Stored {
            id: Uuid::now_v7(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some("INV-2".into()),
            doc,
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let postings = crate::ledger::invoice_postings(&inv, crate::ledger::Basis::Accrual);
        let rules = vec![
            Rule { by: "item".into(), key: item.to_string(), class: "qualifying".into() },
            Rule { by: "account".into(), key: "4020".into(), class: "non_qualifying".into() },
        ];
        let day = date!(2026 - 03 - 01);
        let income = |a: &str| a.starts_with('4');
        let ls = classify(&postings, std::slice::from_ref(&inv), income, day, day, &rules, &BTreeMap::new());
        let got: Vec<(Option<&str>, &str, Decimal)> = ls.iter().map(|l| (l.class.as_deref(), l.by, l.amount)).collect();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.contains(&(Some("qualifying"), "item", d("600.00"))), "{got:?}");
        assert!(got.contains(&(Some("non_qualifying"), "account", d("400.00"))), "{got:?}");
    }

    /// MD 229/2025 Art. 4: qualifying expenditure 70 of 100 overall and 1,000 of income: the uplift is 21 (30% of 70,
    /// within the 100), so (70 + 21) / 100 x 1,000 = 910 is Qualifying Income. Without qualifying expenditure, nothing;
    /// the uplift never takes the fraction above one.
    #[test]
    fn ip_nexus_fraction() {
        let asset = |qe: &str, oe: &str| IpAsset {
            name: "Patent".into(),
            overall_income: d("1000"),
            qualifying_expenditure: d(qe),
            overall_expenditure: d(oe),
            records_kept: true,
        };
        let r = nexus(&asset("70", "100"));
        assert_eq!((r.uplift, r.qualifying_income, r.excess), (d("21.00"), d("910.00"), d("90.00")));
        assert_eq!(nexus(&asset("0", "100")).qualifying_income, d("0.00"));
        let r = nexus(&asset("80", "100"));
        assert_eq!((r.uplift, r.qualifying_income), (d("20.00"), d("1000.00")), "capped at the overall expenditure");
        assert_eq!(nexus(&asset("0", "0")).qualifying_income, d("0.00"));
        // Revenue classified as Qualifying IP income splits by that fraction: 91% qualifying, 9% taxed at 9%.
        let lines = [line(Some("qualifying"), "1000000"), line(Some("qualifying_ip"), "100000")];
        let r = compute(&lines, d("110000"), None, &[asset("70", "100")]);
        assert_eq!(
            (r.ip_revenue, r.ip_qualifying, r.qualifying, r.excluded),
            (d("100000.00"), d("91000.00"), d("1091000.00"), d("9000.00"))
        );
        // 9,000 of 1,100,000 revenue: that share of the taxable income is taxed.
        assert_eq!((r.taxable_non_qualifying, r.tax), (d("900.00"), Some(d("81.00"))));
        // No assets entered: none of it qualifies.
        assert_eq!(compute(&lines, d("110000"), None, &[]).excluded, d("100000.00"));
    }

    /// Revenue from a customer flagged as a Free Zone Person goes to 12.1.16, mainland revenue for a Qualifying Activity
    /// to 12.1.17; 10 employees on both days, 6 then 8 of them in a Free Zone, average 10 of which 7.
    #[test]
    fn schedule_revenue_split_and_averages() {
        let (fz, reseller, mainland) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let with = |class: Option<&str>, amount: &str, c: Uuid| Line { customer_id: Some(c), ..line(class, amount) };
        let lines = [
            with(Some("qualifying"), "500000", fz),
            with(Some("qualifying"), "300000", mainland),
            with(Some("non_qualifying"), "20000", mainland),
            with(None, "10000", reseller),
            with(Some("excluded"), "70000", fz),
        ];
        let flags = |c: Uuid| (c == fz).then_some(true).or((c == reseller).then_some(false));
        let mut s = Schedule::default();
        revenue_split(&mut s, &lines, flags, true);
        assert_eq!(
            (s.fzp_revenue, s.non_fzp_qualifying, s.non_qualifying_other, s.non_qualifying_not_beneficial),
            (d("510000.00"), d("300000.00"), d("20000.00"), d("10000.00"))
        );
        let mut s = Schedule::default();
        revenue_split(&mut s, &lines, flags, false);
        assert_eq!(s.fzp_revenue, d("500000.00"), "beyond the de minimis only qualifying revenue counts");
        assert_eq!((average(10, 10), average(6, 8), average(6, 7)), (d("10"), d("7"), d("6.5")));
    }
}
