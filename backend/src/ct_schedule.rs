//! The Corporate Tax return as EmaraTax shows it (B117; FTA CT return user manual pp. 43-57; CTGTXR1 §6; docs/
//! CORPORATE-TAX.md "The return as EmaraTax shows it"): the accounting schedule (statement of profit or loss, other
//! comprehensive income and statement of financial position, none of the two on the cash basis; the average number of
//! employees, EBITDA and the audit) and the tax summary, lines 1 to 26, from the books and the computation. Every amount
//! comes with the whole dirhams EmaraTax shows (a filed return shows the tax line so too).
use std::collections::BTreeMap;

use rust_decimal::{Decimal, RoundingStrategy};
use serde::Serialize;
use serde_json::{Value, json};
use time::Date;

use crate::calc::round2;
use crate::company::CompanyCtx;
use crate::corporate_tax::{AddBacks, Result as CtResult};
use crate::error::AppResult;
use crate::ledger::{Basis, Books, PostLine, Posting};
use crate::{AppState, validate as v};

/// An amount in whole dirhams as EmaraTax shows it. Half a dirham goes away from zero: the direction EmaraTax takes
/// for .5 is not confirmed (docs/CORPORATE-TAX.md "Open points").
pub fn whole(d: Decimal) -> Decimal {
    d.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
}

/// A line of the schedule: its amount and the whole dirhams EmaraTax shows.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Line {
    pub key: &'static str,
    pub amount: Decimal,
    pub aed: Decimal,
}

fn line(key: &'static str, amount: Decimal) -> Line {
    Line { key, amount: nz(round2(amount)), aed: nz(whole(amount)) }
}

/// A zero without its sign: negating one gives "-0" in `Decimal`.
fn nz(d: Decimal) -> Decimal {
    if d.is_zero() { d.abs() } else { d }
}

/// The statement of profit or loss from `ledger::Books::emaratax_pnl`: its lines sum to the accounting income
/// (profit before Corporate Tax), the last line. Gains and losses on disposals of one period are netted.
// shortcut: disposals at a gain and at a loss in one period show as their net; split them per asset when a company
// needs both lines.
pub fn profit_or_loss(m: &BTreeMap<String, Decimal>) -> Vec<Line> {
    let g = |k: &str| m.get(k).copied().unwrap_or_default();
    let (revenue, cost) = (g("operating_revenue"), g("cost_of_revenue"));
    let costs = ["salaries", "depreciation", "fines", "donations", "client_entertainment", "other_expenses"];
    let expenses: Decimal = costs.iter().map(|k| g(k)).sum();
    let (interest_in, interest_out, disposals) = (g("interest_income"), g("interest_expense"), g("disposals"));
    let fx = m.iter().filter(|(k, _)| k.starts_with("fx_")).map(|x| *x.1);
    let (fx_gains, fx_losses) =
        fx.fold((Decimal::ZERO, Decimal::ZERO), |(a, b), x| (a + x.max(Decimal::ZERO), b + (-x).max(Decimal::ZERO)));
    let net = revenue - cost - expenses + g("dividends") + g("other_revenue") + interest_in - interest_out
        + disposals
        + fx_gains
        - fx_losses;
    let mut out =
        vec![line("operating_revenue", revenue), line("cost_of_revenue", cost), line("gross_profit", revenue - cost)];
    out.extend(costs.iter().map(|k| line(k, g(k))));
    out.extend([
        line("non_operating_expenses", expenses),
        line("dividends", g("dividends")),
        line("other_revenue", g("other_revenue")),
        line("interest_income", interest_in),
        line("interest_expense", interest_out),
        line("net_interest", interest_in - interest_out),
        line("disposal_gains", disposals.max(Decimal::ZERO)),
        line("disposal_losses", (-disposals).max(Decimal::ZERO)),
        line("net_disposals", disposals),
        line("fx_gains", fx_gains),
        line("fx_losses", fx_losses),
        line("net_fx", fx_gains - fx_losses),
        line("net_profit", net),
    ]);
    out
}

/// The statement of financial position from `ledger::Books::by_subtype`; what eliminations left unbalanced (a Tax
/// Group's members that booked a document differently) is a current asset, as the consolidation shows it.
pub fn financial_position(m: &BTreeMap<&str, Decimal>) -> Vec<Line> {
    let g = |k: &str| m.get(k).copied().unwrap_or_default();
    let current = g("current") + g("cash") - g("difference");
    let (ppe, intangible, financial, other) = (g("ppe"), g("intangible"), g("financial"), g("non_current"));
    let fixed = ppe + intangible + financial + other;
    let (short, long) = (g("current_liabilities"), g("non_current_liabilities"));
    let (capital, retained, reserves) = (g("share_capital"), g("retained_earnings"), g("other_equity"));
    let equity = capital + retained + reserves;
    vec![
        line("current_assets", current),
        line("ppe", ppe),
        line("intangible_assets", intangible),
        line("financial_assets", financial),
        line("other_non_current_assets", other),
        line("non_current_assets", fixed),
        line("total_assets", current + fixed),
        line("current_liabilities", short),
        line("non_current_liabilities", long),
        line("total_liabilities", short + long),
        line("share_capital", capital),
        line("retained_earnings", retained),
        line("other_equity", reserves),
        line("total_equity", equity),
        line("total_equity_and_liabilities", short + long + equity),
    ]
}

/// The schedule as the return carries it: on the accrual basis with other comprehensive income (none is booked: nil,
/// so the total is the net profit) and the statement of financial position; EBITDA as profit before interest,
/// depreciation and amortisation (the accounting figure, not the interest limitation's).
pub fn assemble(
    pnl: &BTreeMap<String, Decimal>,
    position: Option<&BTreeMap<&str, Decimal>>,
    employees: Decimal,
) -> Value {
    let pl = profit_or_loss(pnl);
    let get = |k: &str| pl.iter().find(|l| l.key == k).map_or(Decimal::ZERO, |l| l.amount);
    let net = get("net_profit");
    let zero = Decimal::ZERO;
    let mut out = json!({
        "basis": if position.is_some() { Basis::Accrual } else { Basis::Cash },
        "profit_or_loss": pl,
        "comprehensive_income": position.map(|_| [
            line("oci_not_reclassified", zero), line("oci_reclassified", zero), line("oci_other", zero),
            line("total_comprehensive_income", net),
        ]),
        "financial_position": position.map(financial_position),
        "employees": employees,
        "ebitda": line("ebitda", net - get("net_interest") + get("depreciation")),
    });
    if let Some(d) = position.and_then(|p| p.get("difference")).filter(|d| !d.is_zero()) {
        out["intercompany_difference"] = json!(round2(*d));
    }
    out
}

/// The schedule of one company's period on `basis` from postings derived on it. `dividends`: those the return names;
/// what of them the books hold as other income is moved to its own line.
// shortcut: a Tax Group's schedule has only what its members booked on accounts of sub-type dividends, pass the members'
// dividends once a group with holdings asks.
pub fn schedule(
    books: &Books,
    postings: &[Posting],
    period: (Date, Date),
    basis: Basis,
    interest_accounts: &[String],
    employees: Decimal,
    dividends: Decimal,
) -> Value {
    let none = |_: &Posting, _: &PostLine| false;
    let mut pnl =
        books.emaratax_pnl(postings, period, |a| crate::corporate_tax::is_interest(a, interest_accounts), none);
    let held = |k: &str| pnl.get(k).copied().unwrap_or_default().max(Decimal::ZERO);
    let part = (dividends - held("dividends")).clamp(Decimal::ZERO, held("other_revenue"));
    if !part.is_zero() {
        *pnl.entry("other_revenue".into()).or_default() -= part;
        *pnl.entry("dividends".into()).or_default() += part;
    }
    let position = (basis == Basis::Accrual).then(|| books.by_subtype(postings, period.1, none));
    assemble(&pnl, position.as_ref(), employees)
}

/// The average number of employees over `[start, end]` (EmaraTax: one decimal): the days each was employed in it,
/// joined to left, over the days of the period.
pub fn average_employees(spans: &[(Date, Option<Date>)], start: Date, end: Date) -> Decimal {
    let days = (end - start).whole_days() + 1;
    let employed: i64 = spans
        .iter()
        .map(|(joined, left)| {
            let (from, to) = ((*joined).max(start), left.map_or(end, |l| l.min(end)));
            if to >= from { (to - from).whole_days() + 1 } else { 0 }
        })
        .sum();
    (Decimal::from(employed) / Decimal::from(days.max(1)))
        .round_dp_with_strategy(1, RoundingStrategy::MidpointAwayFromZero)
}

/// Why a company's return needs audited financial statements (CT Law Art. 54(2); MD 84/2025 Art. 2(1), MD 82/2023
/// before 2025): revenue above AED 50 million (not at it), and every Qualifying Free Zone Person whatever its revenue.
pub fn audit_required(revenue: Decimal, qfzp: bool) -> Vec<String> {
    let mut why = Vec::new();
    if revenue > Decimal::from(crate::corporate_tax::IFRS_FOR_SMES_LIMIT) {
        why.push("revenue_above_50m".to_string());
    }
    if qfzp {
        why.push("qualifying_free_zone_person".to_string());
    }
    why
}

/// Whether a Tax Group's aggregated statements must be audited: every Tax Group for Tax Periods from 1 January 2025
/// (MD 84/2025 Art. 2(2); FTA Decision 7/2025 Art. 2(2)), before that above AED 50 million of revenue (MD 82/2023).
pub fn group_audit_required(start: Date, revenue: Decimal) -> bool {
    start >= Date::from_calendar_date(2025, time::Month::January, 1).expect("valid date")
        || revenue > Decimal::from(crate::corporate_tax::IFRS_FOR_SMES_LIMIT)
}

/// The company's average number of employees over the period, from People (joining and end dates).
pub async fn employees(st: &AppState, ctx: &CompanyCtx, start: Date, end: Date) -> AppResult<Decimal> {
    let spans: Vec<(Date, Option<Date>)> = crate::people::load_all(st, ctx)
        .await?
        .iter()
        .filter_map(|p| {
            Some((v::parse_date(&p.data.joining_date)?, p.data.end_date.as_deref().and_then(v::parse_date)))
        })
        .collect();
    Ok(average_employees(&spans, start, end))
}

/// A line of the tax summary.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SummaryLine {
    pub line: u8,
    pub key: &'static str,
    pub amount: Decimal,
    pub aed: Decimal,
}

/// The tax summary, lines 1-26 (CTGTXR1 §9-11), from the computation `r` and its add-backs `ab` (a Tax Group passes
/// none: its members' add-backs are one sum, line 14). Lines 1-18 add up to line 19 to the fils: the add-backs not
/// named elsewhere are non-deductible expenditure (14); interest disallowed by Art. 31 and the limitation is 15;
/// connected persons and transfer pricing 16; other add-backs, errors of earlier periods and other deductions 18. A loss
/// period shows lines 19 and 23 negative, as EmaraTax does; under Small Business Relief line 23 is nil. Lines the app
/// does not compute (equity method, partnerships, transitional rules, foreign permanent establishments, aircraft and
/// shipping, restructuring, investment funds) are nil; group transfers (12) are a Tax Group's when a member leaves it.
pub fn summary(r: &CtResult, ab: &AddBacks) -> Vec<SummaryLine> {
    let zero = Decimal::ZERO;
    let cap = r.interest.as_ref().map_or(zero, |c| c.adjustment);
    let (specific, connected, upward) =
        (round2(ab.interest_specific), round2(ab.connected_excess), round2(ab.transfer_pricing));
    let other = round2(ab.other) + round2(ab.prior_period_errors);
    let taxable = match (r.sbr_applied, r.income_before_losses <= zero) {
        (true, _) => zero,
        (_, true) => r.income_before_losses,
        _ => r.taxable_income,
    };
    let lines = [
        (1, "accounting_income", r.accounting_income),
        (2, "equity_method", zero),
        (3, "partnerships", zero),
        (4, "partnership_disposals", zero),
        (5, "not_recycled", zero),
        (6, "realisation_basis", -r.unrealised_excluded),
        (7, "transitional", zero),
        (8, "uae_dividends", -r.exempt_income),
        (9, "participations", -r.participation_exempt),
        (10, "foreign_pe", zero),
        (11, "aircraft_shipping", zero),
        (12, "group_transfers", r.group_transfers),
        (13, "restructuring", zero),
        (14, "non_deductible", r.add_backs - specific - connected - upward - other),
        (15, "interest", specific + cap),
        (16, "related_parties", connected + r.tp_adjustment),
        (17, "investment_funds", zero),
        (
            18,
            "other_adjustments",
            other - r.other_deductions - r.qualifying_income + r.basis_change.map_or(zero, |c| c.adjustment),
        ),
        (19, "before_losses", r.income_before_losses),
        (20, "losses_used", -(r.losses_used - r.pre_grouping_used)),
        (21, "group_losses", -r.losses_received),
        (22, "pre_grouping_losses", -r.pre_grouping_used),
        (23, "taxable_income", taxable),
        (24, "tax", r.tax),
        (25, "tax_credits", r.foreign_tax_credit + r.rd_tax_credit),
        (26, "payable", r.payable),
    ];
    lines
        .into_iter()
        .map(|(line, key, amount)| SummaryLine { line, key, amount: nz(round2(amount)), aed: nz(whole(amount)) })
        .collect()
}

/// EmaraTax's English labels of the schedule and summary keys (the app translates them on screen).
const LABELS: &[(&str, &str)] = &[
    ("operating_revenue", "Operating Revenue"),
    ("cost_of_revenue", "Expenditure incurred in deriving operating revenue"),
    ("gross_profit", "Gross Profit / Loss"),
    ("salaries", "Salaries, wages and related charges"),
    ("depreciation", "Depreciation and amortisation"),
    ("fines", "Fines and penalties"),
    ("donations", "Donations"),
    ("client_entertainment", "Client entertainment expenses"),
    ("other_expenses", "Other expenses"),
    ("non_operating_expenses", "Non-operating expenses (excluding other items listed below)"),
    ("dividends", "Dividends received"),
    ("other_revenue", "Other non-operating revenue"),
    ("interest_income", "Interest income"),
    ("interest_expense", "Interest expenditure"),
    ("net_interest", "Net interest income / (expense)"),
    ("disposal_gains", "Gains on disposal of assets"),
    ("disposal_losses", "Losses on disposal of assets"),
    ("net_disposals", "Net gains / (losses) on disposal of assets"),
    ("fx_gains", "Foreign exchange gains"),
    ("fx_losses", "Foreign exchange losses"),
    ("net_fx", "Net gains / (losses) on foreign exchange"),
    ("net_profit", "Net profit / (loss)"),
    ("oci_not_reclassified", "Income / (losses) that will not be reclassified to the income statement"),
    ("oci_reclassified", "Income / (losses) that may be reclassified to the income statement"),
    ("oci_other", "Other income / (losses) reported in OCI for the year, net of tax"),
    ("total_comprehensive_income", "Total comprehensive income for the year"),
    ("current_assets", "Total current assets"),
    ("ppe", "Property, plant and equipment"),
    ("intangible_assets", "Intangible assets"),
    ("financial_assets", "Financial assets"),
    ("other_non_current_assets", "Other non-current assets"),
    ("non_current_assets", "Total non-current assets"),
    ("total_assets", "Total assets"),
    ("current_liabilities", "Total current liabilities"),
    ("non_current_liabilities", "Total non-current liabilities"),
    ("total_liabilities", "Total liabilities"),
    ("share_capital", "Share capital"),
    ("retained_earnings", "Retained earnings"),
    ("other_equity", "Other equity"),
    ("total_equity", "Total equity"),
    ("total_equity_and_liabilities", "Total equity and liabilities"),
    ("ebitda", "EBITDA"),
    ("accounting_income", "Accounting Income for the Tax Period"),
    ("equity_method", "Share of profits / (losses) of investments accounted for under the equity method"),
    ("partnerships", "Accounting net profits / (losses) derived from Unincorporated Partnerships"),
    ("partnership_disposals", "Gains / (losses) on disposal of an interest in an Unincorporated Partnership"),
    (
        "not_recycled",
        "Gains / (losses) reported in the financial statements that would not subsequently be recognised in the income statement",
    ),
    ("realisation_basis", "Realisation basis adjustments"),
    ("transitional", "Transitional adjustments"),
    ("uae_dividends", "Dividends received from juridical persons that are Resident Persons"),
    ("participations", "Income / (losses) from Participating Interests"),
    ("foreign_pe", "Taxable Income / (Tax Losses) from Foreign Permanent Establishments"),
    ("aircraft_shipping", "Income from the operation of aircraft / ships in international transportation"),
    ("group_transfers", "Qualifying Group adjustments"),
    ("restructuring", "Business Restructuring Relief adjustments"),
    ("non_deductible", "Non-deductible expenditure"),
    ("interest", "Interest expenditure (adjustments)"),
    ("related_parties", "Transactions with Related Parties and Connected Persons"),
    ("investment_funds", "Qualifying Investment Funds adjustments"),
    ("other_adjustments", "Other adjustments"),
    ("before_losses", "Taxable Income / (Tax Loss) before any Tax Loss adjustments"),
    ("losses_used", "Tax Losses utilised"),
    ("group_losses", "Tax Losses claimed from other group entities"),
    ("pre_grouping_losses", "Pre-Grouping Tax Losses"),
    ("taxable_income", "Taxable Income / (Tax Loss) for the Tax Period"),
    ("tax", "Corporate Tax Liability"),
    ("tax_credits", "Tax Credits"),
    ("payable", "Corporate Tax Payable"),
];

fn label(key: &str) -> &str {
    LABELS.iter().find(|(k, _)| *k == key).map_or(key, |(_, l)| *l)
}

/// The schedule and the tax summary of return figures (`filings` CT figures) as a table for the return's files: one
/// row per line with the exact amount and the whole dirhams; the employees and the audit answers at the end.
pub fn table(figures: &Value) -> (Vec<String>, Vec<Vec<String>>) {
    let header = ["Section", "Line", "Item", "Amount (AED)", "EmaraTax (AED)"].map(String::from).to_vec();
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    };
    let mut rows = Vec::new();
    let s = &figures["accounting_schedule"];
    for (section, key) in [
        ("Statement of profit or loss", "profit_or_loss"),
        ("Other comprehensive income", "comprehensive_income"),
        ("Statement of financial position", "financial_position"),
    ] {
        for l in s[key].as_array().into_iter().flatten() {
            let k = l["key"].as_str().unwrap_or_default();
            rows.push(vec![section.into(), String::new(), label(k).into(), text(&l["amount"]), text(&l["aed"])]);
        }
    }
    if s.is_object() {
        let e = &s["ebitda"];
        rows.push(vec!["Other".into(), String::new(), "EBITDA".into(), text(&e["amount"]), text(&e["aed"])]);
        let employees = text(&s["employees"]);
        rows.push(vec![
            "Other".into(),
            String::new(),
            "Average number of employees".into(),
            employees.clone(),
            employees,
        ]);
    }
    let inputs = &figures["inputs"];
    let audited = match inputs["audited"].as_bool() {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "",
    };
    rows.push(vec![
        "Audit".into(),
        String::new(),
        "Audited financial statements".into(),
        audited.into(),
        String::new(),
    ]);
    rows.push(vec![
        "Audit".into(),
        String::new(),
        "Audit opinion".into(),
        text(&inputs["audit_opinion"]),
        String::new(),
    ]);
    rows.push(vec!["Audit".into(), String::new(), "Auditor".into(), text(&inputs["auditor"]), String::new()]);
    for l in figures["tax_summary"].as_array().into_iter().flatten() {
        let k = l["key"].as_str().unwrap_or_default();
        rows.push(vec!["Tax summary".into(), text(&l["line"]), label(k).into(), text(&l["amount"]), text(&l["aed"])]);
    }
    (header, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corporate_tax::{InterestCap, Result as R};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sum_to_19(lines: &[SummaryLine]) -> (Decimal, Decimal) {
        (lines[..18].iter().map(|l| l.amount).sum(), lines[18].amount)
    }

    #[test]
    fn audit_required_above_50m_for_qfzps_and_tax_groups() {
        let day = |s: &str| v::parse_date(s).unwrap();
        assert!(audit_required(d("50000000.00"), false).is_empty(), "at AED 50m: not above it");
        assert_eq!(audit_required(d("50000000.01"), false), ["revenue_above_50m"]);
        assert_eq!(audit_required(d("1"), true), ["qualifying_free_zone_person"], "whatever its revenue");
        assert!(!group_audit_required(day("2024-01-01"), d("50000000.00")), "before 2025: above AED 50m only");
        assert!(group_audit_required(day("2024-01-01"), d("50000000.01")));
        assert!(group_audit_required(day("2025-01-01"), d("0")), "from 2025 every Tax Group");
    }

    #[test]
    fn whole_dirhams_and_employees() {
        assert_eq!((whole(d("12345.24")), whole(d("12345.50")), whole(d("-0.5"))), (d("12345"), d("12346"), d("-1")));
        assert_eq!(whole(d("12345.49")), d("12345"));
        let day = |s: &str| v::parse_date(s).unwrap();
        let (start, end) = (day("2026-01-01"), day("2026-12-31"));
        // One all year, one from 1 July (184 days), one who left on 31 March (90 days) and one who left before.
        let spans = [
            (day("2020-01-01"), None),
            (day("2026-07-01"), None),
            (day("2025-05-01"), Some(day("2026-03-31"))),
            (day("2024-01-01"), Some(day("2025-12-31"))),
        ];
        assert_eq!(average_employees(&spans, start, end), d("1.8"), "(365 + 184 + 90) / 365 = 1.75…");
        assert_eq!(average_employees(&[], start, end), d("0"));
    }

    /// Lines 1-18 add up to 19, and 19-22 to 23: a profit with every kind of adjustment (entertainment's half-fils
    /// rounded in the total), a loss, and Small Business Relief.
    #[test]
    fn tax_summary_adds_up() {
        let ab = AddBacks {
            client_entertainment: d("1000.01"),
            fines: d("200"),
            interest_specific: d("300"),
            connected_excess: d("400"),
            transfer_pricing: d("500"),
            other: d("600"),
            prior_period_errors: d("700"),
            ..Default::default()
        };
        let r = R {
            taxable_person: true,
            accounting_income: d("1000000.00"),
            add_backs: ab.total(),
            exempt_income: d("1000.00"),
            other_deductions: d("2000.00"),
            participation_exempt: d("3000.00"),
            unrealised_excluded: d("-400.00"),
            tp_adjustment: d("450.00"),
            interest: Some(InterestCap { adjustment: d("5000.00"), ..Default::default() }),
            ..Default::default()
        };
        // Taxable income before losses as `compute` works it out (downward transfer pricing 50).
        let before =
            r.accounting_income + r.add_backs - d("1000") - d("2000") - d("3000") - d("-400") - d("50") + d("5000");
        let r = R {
            income_before_losses: before,
            losses_used: d("100000"),
            pre_grouping_used: d("20000"),
            losses_received: d("1000"),
            ..r
        };
        let r = R { taxable_income: before - d("101000"), tax: d("50000.24"), payable: d("50000.24"), ..r };
        let lines = summary(&r, &ab);
        assert_eq!(lines.len(), 26);
        assert_eq!(sum_to_19(&lines).0, sum_to_19(&lines).1);
        assert_eq!(
            lines[13].amount,
            d("700.01"),
            "half of 1,000.01 entertainment plus 200 of fines, as the total rounds it"
        );
        assert_eq!(lines[14].amount, d("5300.00"));
        assert_eq!(lines[15].amount, d("850.00"), "connected persons and transfer pricing net of the downward 50");
        assert_eq!(lines[19..22].iter().map(|l| l.amount).sum::<Decimal>() + lines[18].amount, lines[22].amount);
        assert_eq!((lines[23].amount, lines[23].aed), (d("50000.24"), d("50000")));
        // Line 25 holds both credits (CT Law Art. 44): 24 less 25 is 26.
        let credited = R { foreign_tax_credit: d("10000"), rd_tax_credit: d("30000"), payable: d("10000.24"), ..r };
        let lines = summary(&credited, &ab);
        assert_eq!((lines[24].amount, lines[23].amount - lines[24].amount), (d("40000.00"), lines[25].amount));

        let loss = R {
            taxable_person: true,
            accounting_income: d("-81234.40"),
            income_before_losses: d("-81234.40"),
            loss_created: d("81234.40"),
            ..Default::default()
        };
        let lines = summary(&loss, &AddBacks::default());
        assert!(lines.iter().all(|l| !l.amount.is_sign_negative() || !l.amount.is_zero()), "no -0: {lines:?}");
        assert_eq!(serde_json::to_value(&lines[5]).unwrap()["amount"], "0.00", "line 6 of nothing reads 0.00");
        assert_eq!((lines[18].amount, lines[22].amount, lines[22].aed), (d("-81234.40"), d("-81234.40"), d("-81234")));
        let relief = R {
            taxable_person: true,
            sbr_applied: true,
            accounting_income: d("90000"),
            income_before_losses: d("90000"),
            ..Default::default()
        };
        assert_eq!(summary(&relief, &AddBacks::default())[22].amount, Decimal::ZERO);
    }

    #[test]
    fn schedule_lines_add_up() {
        let m: BTreeMap<String, Decimal> = [
            ("operating_revenue", "10000"),
            ("cost_of_revenue", "4000"),
            ("salaries", "2000"),
            ("depreciation", "500"),
            ("client_entertainment", "100"),
            ("other_expenses", "300"),
            ("interest_income", "50"),
            ("interest_expense", "250"),
            ("disposals", "-120"),
            ("fx_7300", "-80"),
            ("fx_7310", "30"),
        ]
        .into_iter()
        .map(|(k, x)| (k.to_string(), d(x)))
        .collect();
        let pl = profit_or_loss(&m);
        let get = |k: &str| pl.iter().find(|l| l.key == k).unwrap().amount;
        assert_eq!(get("net_profit"), d("10000") - d("4000") - d("2900") + d("50") - d("250") - d("120") - d("50"));
        assert_eq!((get("disposal_losses"), get("fx_gains"), get("fx_losses")), (d("120"), d("30"), d("80")));
        let position: BTreeMap<&str, Decimal> = [
            ("cash", d("100")),
            ("current", d("50")),
            ("ppe", d("70")),
            ("current_liabilities", d("40")),
            ("share_capital", d("100")),
            ("retained_earnings", d("80")),
        ]
        .into();
        let s = assemble(&m, Some(&position), d("2.5"));
        let at = |k: &str| -> Decimal {
            let l = s["financial_position"].as_array().unwrap().iter().find(|l| l["key"] == k).unwrap();
            l["amount"].as_str().unwrap().parse().unwrap()
        };
        assert_eq!((at("total_assets"), at("total_equity_and_liabilities")), (d("220"), d("220")));
        let ebitda: Decimal = s["ebitda"]["amount"].as_str().unwrap().parse().unwrap();
        assert_eq!(ebitda, get("net_profit") - get("net_interest") + d("500"));
        let cash = assemble(&m, None, d("0"));
        assert!(cash["financial_position"].is_null() && cash["comprehensive_income"].is_null(), "cash basis: P&L only");
    }
}
