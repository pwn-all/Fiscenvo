//! Invoice arithmetic. Every amount is a `Decimal`; rounding is half away from zero to 2 places,
//! applied per line and per VAT category, exactly as PINT AE / EN 16931 expect.

use rust_decimal::{Decimal, RoundingStrategy};
use serde::Serialize;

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
    r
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

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Breakdown {
    pub category: String,
    pub rate: Option<Decimal>,
    pub taxable: Decimal,
    pub tax: Decimal,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Totals {
    pub line_total: Decimal,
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
    let aed = |d: Decimal| round2(d * fx);
    let line_totals: Vec<LineTotals> = lines
        .iter()
        .map(|l| {
            let gross = round2(l.quantity * l.unit_price);
            let discount = round2(gross * l.discount_percent.unwrap_or_default() / HUNDRED);
            let net = gross - discount;
            let tax = round2(net * charged_rate(&l.tax_category) / HUNDRED);
            let margin_vat =
                if l.tax_category == MARGIN { margin_vat(net, l.quantity, l.purchase_price) } else { Decimal::ZERO };
            LineTotals {
                gross,
                discount,
                net,
                tax,
                net_aed: aed(net),
                tax_aed: aed(tax),
                margin_vat,
                margin_vat_aed: aed(margin_vat),
            }
        })
        .collect();

    let mut breakdown: Vec<Breakdown> = Vec::new();
    for cat in CATEGORIES.into_iter().chain([MARGIN]) {
        let taxable: Decimal =
            lines.iter().zip(&line_totals).filter(|(l, _)| l.tax_category == cat).map(|(_, t)| t.net).sum();
        if lines.iter().any(|l| l.tax_category == cat) {
            let tax = round2(taxable * charged_rate(cat) / HUNDRED);
            breakdown.push(Breakdown { category: cat.into(), rate: display_rate(cat), taxable: round2(taxable), tax });
        }
    }

    let line_total = round2(line_totals.iter().map(|t| t.net).sum());
    let tax_total = round2(breakdown.iter().map(|b| b.tax).sum());
    let tax_inclusive = line_total + tax_total;
    let paid = round2(payments.iter().map(|p| p.amount).sum());
    Totals {
        line_total,
        tax_exclusive: line_total,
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn overpayment_never_goes_negative() {
        let payments = [Payment { amount: d("5000"), ..Default::default() }];
        assert_eq!(compute(&[line("1", "10", None, "S")], &payments, Decimal::ONE).due, d("0.00"));
    }
}
