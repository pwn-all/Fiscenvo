//! Invoice arithmetic. Every amount is a `Decimal`; rounding is half away from zero to 2 places,
//! applied per line and per VAT category, exactly as PINT AE / EN 16931 expect.

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use crate::invoices::{Line, Payment};

pub const CATEGORIES: [&str; 5] = ["S", "Z", "E", "O", "AE"];
/// PINT AE "Standard rate additional VAT": the category of every line of a profit margin scheme invoice
/// (ibr-116-ae). The document shows no VAT on it (ibr-108-ae; Executive Regulation Art. 29(7)); the supplier
/// owes VAT on the margin only (`margin_vat`). Not a catalogue category: only margin-scheme invoices use it.
pub const MARGIN: &str = "N";
const HUNDRED: Decimal = Decimal::ONE_HUNDRED;

pub fn round2(d: Decimal) -> Decimal {
    let mut r = d.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    r.rescale(2);
    // A negated or cancelled zero keeps its sign in `Decimal` and would be written "-0.00".
    if r.is_zero() {
        r.set_sign_positive(true);
    }
    r
}

/// A written amount without the minus sign of a zero ("-0.00"): the cells of exports and PDFs, figures saved earlier.
pub(crate) fn plain_zero(s: &str) -> &str {
    match s.strip_prefix('-') {
        Some(rest) if rest.starts_with('0') && rest.bytes().all(|b| matches!(b, b'0' | b'.')) => rest,
        _ => s,
    }
}

/// Distribute a rounded total over positive weights. Round the cumulative amount
/// so even very small shares cannot borrow a cent from a negative remainder.
pub(crate) fn running_shares(total: Decimal, whole: Decimal) -> impl FnMut(Decimal) -> Decimal {
    let (mut weight, mut given) = (Decimal::ZERO, Decimal::ZERO);
    move |part| {
        weight += part;
        let through = if weight == whole {
            total
        } else {
            // Large quantities can overflow an intermediate product even though the share fits.
            round2(total.checked_mul(weight).map_or_else(|| total * (weight / whole), |n| n / whole))
        };
        let share = through - given;
        given = through;
        share
    }
}

/// Rate printed on the document (`None` for exempt and out-of-scope supplies).
pub fn display_rate(category: &str) -> Option<Decimal> {
    match category {
        "S" | "AE" | MARGIN => Some(Decimal::from(5)),
        "Z" => Some(Decimal::ZERO),
        _ => None,
    }
}

/// Rate actually charged by the supplier. Reverse charge shows 5% but the buyer accounts for it.
pub fn charged_rate(category: &str) -> Decimal {
    if category == "S" { Decimal::from(5) } else { Decimal::ZERO }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct LineTotals {
    pub gross: Decimal,
    pub discount: Decimal,
    pub net: Decimal,
    pub tax: Decimal,
    pub net_aed: Decimal,
    pub tax_aed: Decimal,
    /// VAT the supplier owes on the profit margin of a margin-scheme (`N`) line, never shown on the document.
    pub margin_vat: Decimal,
    pub margin_vat_aed: Decimal,
}

/// A document-level allowance (a discount on the whole document, IBG-20) or charge (a surcharge, fee or freight,
/// IBG-21) in one VAT category (MoF e-invoicing guidelines §12.2(7), (8) and (13); docs/E-INVOICING.md "Discounts
/// and charges on the whole document"). It changes its category's taxable amount, and so its VAT: VAT is due on the
/// consideration after the discount (Decree-Law Art. 39).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Adjustment {
    /// A charge; otherwise an allowance.
    pub charge: bool,
    /// UNCL 5189 for an allowance, UNCL 7161 for a charge; this code or `reason` is required (ibr-033/038).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A fixed amount in the document's currency, or (`percent`) a share of the lines of its category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<Decimal>,
    pub tax_category: String,
    /// Why an exempt (`E`) one is exempt (ibr-168/169-ae).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exemption_code: Option<String>,
    /// A charge collected for someone else, such as the Tourism Dirham a hotel collects for the government: not our
    /// revenue (IFRS 15.47), it waits in 2050 until paid over (docs/LEDGER.md "Charges collected for others").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub on_behalf: bool,
    /// The percentage is of the lines before the retention left off them: a discount agreed on the work, whatever part
    /// of it is billed later. Set by the app (`invoices::normalize_document`); documents issued without it keep the
    /// base they were issued with.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub before_retention: bool,
}

/// What an adjustment comes to: its amount (positive) and, for a percentage, the lines' total it is taken of.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct AdjustmentTotals {
    pub amount: Decimal,
    pub base: Option<Decimal>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Breakdown {
    pub category: String,
    pub rate: Option<Decimal>,
    pub taxable: Decimal,
    pub tax: Decimal,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Totals {
    /// The lines' nets (IBT-106); `tax_exclusive` is it less the allowances plus the charges (ibr-co-13).
    pub line_total: Decimal,
    pub allowance_total: Decimal,
    pub charge_total: Decimal,
    pub tax_exclusive: Decimal,
    pub tax_total: Decimal,
    pub tax_inclusive: Decimal,
    pub paid: Decimal,
    pub due: Decimal,
    pub breakdown: Vec<Breakdown>,
    pub tax_total_aed: Decimal,
    pub tax_inclusive_aed: Decimal,
    /// VAT on the profit margins of the margin-scheme lines (sum of the lines): part of the total, owed by the
    /// supplier, not shown to the buyer.
    pub margin_vat: Decimal,
    pub margin_vat_aed: Decimal,
    pub lines: Vec<LineTotals>,
    /// Each document-level allowance and charge, in order.
    pub adjustments: Vec<AdjustmentTotals>,
    /// The charges collected for others (`Adjustment::on_behalf`), net, in the document's currency and in AED.
    pub on_behalf: Decimal,
    pub on_behalf_aed: Decimal,
    /// Retention withheld upfront and not yet released or written off: not in `due` (B151, `InvoiceDoc::totals`).
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub retention_held: Decimal,
    /// What a credit note's or a progress certificate's VAT is more or less than 5% of its net
    /// (`InvoiceDoc::credited_vat`), in `tax_total`.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub vat_rounding: Decimal,
}

/// VAT on the profit margin of one margin-scheme line: the margin is the selling price less the purchase price
/// and is VAT-inclusive (Executive Regulation, Cabinet Decision 52/2017 as amended, Art. 29(4)), so the VAT is
/// 5/105 of it; a sale at a loss or at cost owes none and is not set off against other sales (FTA guide
/// VATGPM1, January 2026, section 4.3).
pub fn margin_vat(net: Decimal, quantity: Decimal, purchase_price: Option<Decimal>) -> Decimal {
    let margin = net - round2(quantity * purchase_price.unwrap_or_default());
    round2(margin.max(Decimal::ZERO) * Decimal::from(5) / Decimal::from(105))
}

pub fn compute(lines: &[Line], payments: &[Payment], fx: Decimal) -> Totals {
    compute_doc(lines, &[], payments, fx)
}

/// Line amounts before VAT, shared by invoice totals and cumulative progress certificates.
pub(crate) fn line_amounts(l: &Line, quantity: Decimal) -> (Decimal, Decimal, Decimal) {
    let gross = round2(quantity * l.unit_price);
    let discount = round2(gross * l.discount_percent.unwrap_or_default() / HUNDRED);
    let net = gross - discount;
    (gross, discount, l.rounding.map_or(net, |r| (net + r).max(Decimal::ZERO)))
}

/// `compute` with document-level allowances and charges: each is added to (or taken from) its category's taxable
/// amount before the category's VAT is rounded, so a 5% discount on AED 1,000 of standard-rated lines leaves 950.00
/// taxed 47.50.
pub fn compute_doc(lines: &[Line], adjustments: &[Adjustment], payments: &[Payment], fx: Decimal) -> Totals {
    let aed = |d: Decimal| round2(d * fx);
    let line_totals: Vec<LineTotals> = lines
        .iter()
        .map(|l| {
            let (gross, discount, net) = line_amounts(l, l.quantity);
            let tax = round2(net * charged_rate(&l.tax_category) / HUNDRED);
            let margin_vat = if l.tax_category != MARGIN {
                Decimal::ZERO
            } else if !l.margin_credit.is_empty() {
                l.margin_credit.iter().map(|p| p.vat).sum()
            } else if let Some(cost) = l.margin_cost {
                margin_vat(net, Decimal::ONE, Some(cost))
            } else {
                margin_vat(net, l.quantity, l.purchase_price)
            };
            LineTotals {
                gross,
                discount,
                net,
                tax,
                net_aed: aed(net),
                tax_aed: aed(tax),
                margin_vat,
                margin_vat_aed: if l.tax_category == MARGIN && !l.margin_credit.is_empty() {
                    l.margin_credit.iter().map(|p| p.vat_aed).sum()
                } else {
                    aed(margin_vat)
                },
            }
        })
        .collect();

    let lines_of = |cat: &str| -> Decimal {
        lines.iter().zip(&line_totals).filter(|(l, _)| l.tax_category == cat).map(|(_, t)| t.net).sum()
    };
    let adjusted: Vec<AdjustmentTotals> = adjustments
        .iter()
        .map(|a| match (a.amount, a.percent) {
            (Some(x), _) => AdjustmentTotals { amount: round2(x), base: None },
            (None, p) => {
                let held = |l: &Line| a.before_retention && l.retention && l.tax_category == a.tax_category;
                let left_off: Decimal =
                    lines.iter().zip(&line_totals).filter(|(l, _)| held(l)).map(|(_, t)| t.net).sum();
                let base = round2(lines_of(&a.tax_category) - left_off);
                AdjustmentTotals { amount: round2(base * p.unwrap_or_default() / HUNDRED), base: Some(base) }
            }
        })
        .collect();
    let signed = |a: &Adjustment, t: &AdjustmentTotals| if a.charge { t.amount } else { -t.amount };

    let mut breakdown: Vec<Breakdown> = Vec::new();
    for cat in CATEGORIES.into_iter().chain([MARGIN]) {
        let of_cat = || adjustments.iter().zip(&adjusted).filter(|(a, _)| a.tax_category == cat);
        let taxable = lines_of(cat) + of_cat().map(|(a, t)| signed(a, t)).sum::<Decimal>();
        if lines.iter().any(|l| l.tax_category == cat) || of_cat().next().is_some() {
            let tax = round2(taxable * charged_rate(cat) / HUNDRED);
            breakdown.push(Breakdown { category: cat.into(), rate: display_rate(cat), taxable: round2(taxable), tax });
        }
    }

    let line_total = round2(line_totals.iter().map(|t| t.net).sum());
    let total_of = |charge: bool| -> Decimal {
        round2(adjustments.iter().zip(&adjusted).filter(|(a, _)| a.charge == charge).map(|(_, t)| t.amount).sum())
    };
    let (allowance_total, charge_total) = (total_of(false), total_of(true));
    let on_behalf: Decimal =
        adjustments.iter().zip(&adjusted).filter(|(a, _)| a.charge && a.on_behalf).map(|(_, t)| t.amount).sum();
    let tax_exclusive = line_total - allowance_total + charge_total;
    let tax_total = round2(breakdown.iter().map(|b| b.tax).sum());
    let tax_inclusive = tax_exclusive + tax_total;
    let paid = round2(payments.iter().map(|p| p.amount).sum());
    Totals {
        line_total,
        allowance_total,
        charge_total,
        tax_exclusive,
        tax_total,
        tax_inclusive,
        paid,
        due: (tax_inclusive - paid).max(round2(Decimal::ZERO)),
        breakdown,
        tax_total_aed: aed(tax_total),
        tax_inclusive_aed: aed(tax_inclusive),
        margin_vat: line_totals.iter().map(|t| t.margin_vat).sum(),
        margin_vat_aed: line_totals.iter().map(|t| t.margin_vat_aed).sum(),
        lines: line_totals,
        adjustments: adjusted,
        on_behalf: round2(on_behalf),
        on_behalf_aed: aed(on_behalf),
        retention_held: Decimal::ZERO,
        vat_rounding: Decimal::ZERO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_zero_has_no_sign() {
        for x in [-Decimal::ZERO, Decimal::new(-4, 3), Decimal::ONE - Decimal::ONE, -Decimal::new(0, 2)] {
            assert_eq!(round2(x).to_string(), "0.00");
        }
        assert_eq!(round2(Decimal::new(-5, 3)).to_string(), "-0.01");
    }
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn line(qty: &str, price: &str, disc: Option<&str>, cat: &str) -> Line {
        Line {
            quantity: d(qty),
            unit_price: d(price),
            discount_percent: disc.map(d),
            tax_category: cat.into(),
            ..Default::default()
        }
    }

    #[test]
    fn standard_invoice() {
        let t = compute(&[line("100", "10", None, "S")], &[], Decimal::ONE);
        assert_eq!((t.line_total, t.tax_total, t.tax_inclusive), (d("1000.00"), d("50.00"), d("1050.00")));
        assert_eq!(t.due.to_string(), "1050.00");
    }

    #[test]
    fn rounding_is_half_away_from_zero_per_category() {
        // 3 × 0.335 = 1.005 → 1.01; VAT 5% of (1.01 + 1.01) = 0.101 → 0.10
        let t = compute(&[line("3", "0.335", None, "S"), line("3", "0.335", None, "S")], &[], Decimal::ONE);
        assert_eq!(t.lines[0].net, d("1.01"));
        assert_eq!(t.tax_total, d("0.10"));
        assert_eq!(t.breakdown.len(), 1);
    }

    #[test]
    fn mixed_categories_discounts_and_fx() {
        let lines = [
            line("2", "1000", Some("10"), "S"), // 2000 - 200 = 1800, VAT 90
            line("1", "500", None, "Z"),
            line("1", "300", None, "E"),
            line("1", "1000", None, "AE"), // reverse charge: 0 VAT on the invoice
        ];
        let payments = [Payment { amount: d("100"), ..Default::default() }];
        let t = compute(&lines, &payments, d("3.6725"));
        assert_eq!(t.lines[0].discount, d("200.00"));
        assert_eq!(t.tax_exclusive, d("3600.00"));
        assert_eq!(t.tax_total, d("90.00"));
        assert_eq!(t.tax_inclusive, d("3690.00"));
        assert_eq!(t.due, d("3590.00"));
        assert_eq!(t.tax_total_aed, d("330.53")); // 90 × 3.6725 = 330.525 → 330.53
        let cats: Vec<_> = t.breakdown.iter().map(|b| (b.category.as_str(), b.rate)).collect();
        assert_eq!(cats, vec![("S", Some(d("5"))), ("Z", Some(d("0"))), ("E", None), ("AE", Some(d("5")))]);
    }

    #[test]
    fn margin_scheme_vat_is_on_the_margin_and_never_shown() {
        // FTA guide VATGPM1 section 6 example: four cars, 60,000 sold for 60,000 bought, VAT 714.29.
        let car =
            |price: &str, bought: &str| Line { purchase_price: Some(d(bought)), ..line("1", price, None, MARGIN) };
        let t = compute(
            &[car("10000", "5000"), car("20000", "10000"), car("25000", "25000"), car("5000", "20000")],
            &[],
            Decimal::ONE,
        );
        assert_eq!((t.tax_total, t.tax_inclusive), (d("0.00"), d("60000.00")), "the buyer sees no VAT");
        assert_eq!(t.margin_vat, d("714.29"), "a loss is not set off against the profits");
        assert_eq!(t.lines[0].margin_vat, d("238.10"));
        assert_eq!(t.breakdown.len(), 1);
        assert_eq!((t.breakdown[0].category.as_str(), t.breakdown[0].rate), ("N", Some(d("5"))));
        // AED 1,710 sold, 1,500 bought: margin 210, VAT 10 (VATGPM1 section 6.3).
        assert_eq!(margin_vat(d("1710"), Decimal::ONE, Some(d("1500"))), d("10.00"));
    }

    fn adj(charge: bool, amount: Option<&str>, percent: Option<&str>, cat: &str) -> Adjustment {
        Adjustment {
            charge,
            amount: amount.map(d),
            percent: percent.map(d),
            tax_category: cat.into(),
            ..Default::default()
        }
    }

    #[test]
    fn document_discounts_and_charges_change_their_category_before_its_vat_is_rounded() {
        // A 5% discount on AED 1,000 of standard-rated lines: 950.00 taxed 47.50 (not 1,000 × 5% − 5% of 50).
        let five = compute_doc(&[line("10", "100", None, "S")], &[adj(false, None, Some("5"), "S")], &[], Decimal::ONE);
        assert_eq!(
            (five.line_total, five.allowance_total, five.tax_exclusive),
            (d("1000.00"), d("50.00"), d("950.00"))
        );
        assert_eq!((five.tax_total, five.tax_inclusive), (d("47.50"), d("997.50")));
        assert_eq!(five.adjustments[0], AdjustmentTotals { amount: d("50.00"), base: Some(d("1000.00")) });
        assert_eq!((five.breakdown[0].taxable, five.breakdown[0].tax), (d("950.00"), d("47.50")));
        // An AED 10 tourism fee out of scope, collected for the government: a category of its own, no VAT, not revenue.
        let fee = Adjustment { on_behalf: true, ..adj(true, Some("10"), None, "O") };
        let t = compute_doc(&[line("1", "500", None, "S")], &[fee], &[], d("3.6725"));
        assert_eq!(
            (t.charge_total, t.tax_exclusive, t.tax_total, t.tax_inclusive),
            (d("10.00"), d("510.00"), d("25.00"), d("535.00"))
        );
        let cats: Vec<_> = t.breakdown.iter().map(|b| (b.category.as_str(), b.taxable, b.tax)).collect();
        assert_eq!(cats, [("S", d("500.00"), d("25.00")), ("O", d("10.00"), d("0.00"))]);
        assert_eq!((t.on_behalf, t.on_behalf_aed), (d("10.00"), d("36.73")));
        // Rounding at the boundary: 3 × 33.335 = 100.01 (100.005 rounded away from zero); 10% of it is 10.00 (10.001).
        let edge =
            compute_doc(&[line("3", "33.335", None, "S")], &[adj(false, None, Some("10"), "S")], &[], Decimal::ONE);
        assert_eq!(
            (edge.line_total, edge.allowance_total, edge.tax_exclusive, edge.tax_total),
            (d("100.01"), d("10.00"), d("90.01"), d("4.50"))
        );
        // 10% off work of 1,000 with 100 of retention left off: 100.00 of the 1,000, not 90.00 of what is billed now.
        let retained = Line { retention: true, ..line("-1", "100", None, "S") };
        let off = Adjustment { before_retention: true, ..adj(false, None, Some("10"), "S") };
        let work = [line("1", "1000", None, "S"), retained];
        let t = compute_doc(&work, std::slice::from_ref(&off), &[], Decimal::ONE);
        assert_eq!(t.adjustments[0], AdjustmentTotals { amount: d("100.00"), base: Some(d("1000.00")) });
        assert_eq!((t.breakdown[0].taxable, t.tax_total), (d("800.00"), d("40.00")));
        let issued = Adjustment { before_retention: false, ..off };
        assert_eq!(compute_doc(&work, &[issued], &[], Decimal::ONE).allowance_total, d("90.00"), "issued before");
        // Without adjustments nothing changes.
        assert_eq!(
            compute_doc(&[line("1", "10", None, "S")], &[], &[], Decimal::ONE),
            compute(&[line("1", "10", None, "S")], &[], Decimal::ONE)
        );
    }

    #[test]
    fn overpayment_never_goes_negative() {
        let payments = [Payment { amount: d("5000"), ..Default::default() }];
        assert_eq!(compute(&[line("1", "10", None, "S")], &payments, Decimal::ONE).due, d("0.00"));
    }
}
