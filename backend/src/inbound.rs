//! Inbound supplier e-invoices (PINT AE / UBL 2.1): import, the sealed company inbox, conversion to
//! purchases.
//!
//! - Upload: a member posts the XML; it is parsed, checked and stored encrypted with the company key.
//! - Inbox: providers and integrators deliver XML to a secret URL without a logged-in user. The
//!   server seals each document to the company's inbox public key at once, so it cannot read stored
//!   deliveries. The inbox secret key is encrypted with the company key; the next member request
//!   opens the deliveries and re-encrypts them like any other record.
//! - Convert: a parsed invoice becomes an expense (supplier, TRN, amounts, VAT treatment) with the
//!   XML attached. Duplicates (same supplier and number) are flagged and need confirmation.
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use roxmltree::Node;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, ExpenseData};
use crate::invoices;
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Input};
use crate::{AppState, auth, crypto, rfc3339};

const XML_MAX: usize = crate::asp::INBOX_XML_MAX;
const CBC: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2";
const CAC: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2";

// ---------------------------------------------------------------------------
// UBL parsing
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PartyInfo {
    pub name: String,
    pub trn: Option<String>,
    /// The UAE TIN (scheme 0235): its identifier (IBT-046), else its electronic address unless a predefined one.
    pub tin: Option<String>,
    pub country: Option<String>,
    pub endpoint: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ParsedLine {
    pub description: String,
    /// The buyer's purchase order line it bills (BT-132, `OrderLineReference/LineID`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_line: Option<String>,
    pub quantity: Decimal,
    pub unit_code: Option<String>,
    pub unit_price: Option<Decimal>,
    pub net: Decimal,
    pub tax_category: Option<String>,
    pub tax_percent: Option<Decimal>,
    /// Goods, services or both (BTAE-13) and why an exempt line is exempt: what booking it as our sale needs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exemption_code: Option<String>,
    /// The seller's item identifier (BT-155, `Item/SellersItemIdentification/ID`) and the item's GTIN (BT-157,
    /// `Item/StandardItemIdentification/ID`, scheme 0160 or none): what `line_items` matches the company's items by.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seller_item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gtin: Option<String>,
    /// A reverse-charge line's goods type (BTAE-09, `Item/CommodityClassification/NatureCode`), which a sale booked
    /// from it needs as the GTIN.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rc_goods_type: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TaxLine {
    pub category: String,
    pub percent: Option<Decimal>,
    pub taxable: Decimal,
    pub tax: Decimal,
}

/// A document-level allowance (a discount, IBG-20) or charge (IBG-21), in its VAT category.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct DocCharge {
    pub charge: bool,
    pub amount: Decimal,
    pub reason: Option<String>,
    pub tax_category: Option<String>,
    pub tax_percent: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exemption_code: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Parsed {
    /// "invoice" or "credit_note".
    pub kind: String,
    pub type_code: Option<String>,
    /// The specification it follows (CustomizationID: PINT AE, or another UBL profile), its UUID (BTAE-07) and
    /// transaction flags (BTAE-02).
    pub profile: Option<String>,
    pub uuid: Option<String>,
    pub flags: Option<String>,
    pub number: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_reference: Option<String>,
    /// The earlier invoice it refers to (IBG-03): what a credit note corrects or a debit note adds to; its date.
    pub preceding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preceding_date: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_references: Vec<invoices::InvoiceRef>,
    /// A credit note's reason (BTAE-03) and an invoice's date of supply (IBT-007).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_point: Option<String>,
    pub issue_date: String,
    pub due_date: Option<String>,
    pub currency: String,
    /// Document currency to AED, when stated.
    pub exchange_rate: Option<Decimal>,
    pub supplier: PartyInfo,
    pub buyer: PartyInfo,
    pub lines: Vec<ParsedLine>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowance_charges: Vec<DocCharge>,
    pub taxes: Vec<TaxLine>,
    pub line_total: Decimal,
    pub allowances: Decimal,
    pub charges: Decimal,
    pub tax_exclusive: Decimal,
    pub tax: Decimal,
    /// VAT in AED for foreign-currency invoices (PINT AE requires it).
    pub tax_aed: Option<Decimal>,
    /// BTAE-20, before payment rounding and prepayments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_inclusive_aed: Option<Decimal>,
    pub tax_inclusive: Decimal,
    pub prepaid: Decimal,
    /// What the supplier rounded the amount payable by (IBT-114, `PayableRoundingAmount`; MoF e-invoicing guidelines
    /// §12.2(21)): part of what is owed, not of the supply.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub rounding: Decimal,
    pub payable: Decimal,
    /// Arithmetic and identity problems, as codes.
    pub checks: Vec<String>,
    /// The `PARSER` it was read with (0: before it was kept).
    pub parser: u16,
}

/// Raised whenever `parse_ubl` reads or checks more: a ready document read before is read again once (`InboundDoc::refresh`).
const PARSER: u16 = 4;

impl Parsed {
    /// Its date of supply (IBT-007) when an invoice states one before its issue date; a credit note counts on its own
    /// date (Decree-Law Art. 62-63).
    pub fn supply_date(&self) -> Option<&str> {
        self.tax_point
            .as_deref()
            .filter(|d| self.kind != "credit_note" && v::parse_date(d).is_some() && *d < self.issue_date.as_str())
    }
}

fn el<'a, 'i>(n: Node<'a, 'i>, ns: &str, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name && c.tag_name().namespace() == Some(ns))
}

fn els<'a, 'i: 'a>(n: Node<'a, 'i>, ns: &'a str, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children().filter(move |c| c.is_element() && c.tag_name().name() == name && c.tag_name().namespace() == Some(ns))
}

/// Follows `cac:`/`cbc:` steps such as "cac:Party/cbc:Name".
fn at<'a, 'i>(n: Node<'a, 'i>, path: &str) -> Option<Node<'a, 'i>> {
    path.split('/').try_fold(n, |node, step| {
        let (prefix, name) = step.split_once(':')?;
        el(node, if prefix == "cac" { CAC } else { CBC }, name)
    })
}

fn text(n: Option<Node>) -> Option<String> {
    n.and_then(|n| n.text()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// An amount or quantity; beyond 10^13 (no real invoice) it counts as unreadable, so the checks'
/// arithmetic on a hostile document cannot overflow.
fn amount(n: Option<Node>) -> Option<Decimal> {
    text(n).and_then(|s| s.parse::<Decimal>().ok()).filter(|d| d.abs() <= Decimal::from(10_000_000_000_000_i64))
}

/// A VAT rate (0-100%); anything outside counts as unreadable so line/subtotal math cannot overflow.
fn percent(n: Option<Node>) -> Option<Decimal> {
    amount(n).filter(|d| *d >= Decimal::ZERO && *d <= Decimal::ONE_HUNDRED)
}

/// An AED exchange rate within what purchases and sales accept (0.000001-100,000); zero, negative or extreme values
/// count as not given so review flags `exchange_rate_missing` instead of overflowing or failing on convert.
fn exchange_rate_ok(d: Decimal) -> Option<Decimal> {
    (d >= Decimal::new(1, 6) && d <= Decimal::from(100_000)).then_some(d)
}

fn party(n: Option<Node>, buyer: bool) -> PartyInfo {
    let Some(p) = n else { return PartyInfo::default() };
    let scheme_of = |t: Node| text(at(t, "cac:TaxScheme/cbc:ID"));
    // Only the VAT scheme (or an unnamed scheme on generic UBL) carries a TRN; `TIN` (IBT-032 on a non-VAT UAE party)
    // is its TIN, never a TRN.
    let vat_id = els(p, CAC, "PartyTaxScheme")
        .find(|t| scheme_of(*t).as_deref() == Some("VAT"))
        .or_else(|| els(p, CAC, "PartyTaxScheme").find(|t| scheme_of(*t).is_none()))
        .and_then(|t| text(at(t, "cbc:CompanyID")));
    let scheme_tin = els(p, CAC, "PartyTaxScheme")
        .find(|t| scheme_of(*t).as_deref() == Some("TIN"))
        .and_then(|t| text(at(t, "cbc:CompanyID")));
    let uae = |n: Option<Node>| n.filter(|n| n.attribute("schemeID") == Some("0235")).and_then(|n| text(Some(n)));
    // A predefined endpoint (9900000097-99) names no buyer (docs/E-INVOICING.md "Buyers not on Peppol").
    let endpoint_tin = uae(at(p, "cbc:EndpointID")).filter(|t| !t.starts_with("99000000"));
    let country = text(at(p, "cac:PostalAddress/cac:Country/cbc:IdentificationCode")).map(|c| c.to_ascii_uppercase());
    // IBT-046-1 is optional for UAE buyers (MoF Guidelines §18.2.1).
    let ids = || els(p, CAC, "PartyIdentification").filter_map(|i| at(i, "cbc:ID"));
    let tin = ids()
        .find_map(|i| uae(Some(i)))
        .or_else(|| {
            if !buyer || country.as_deref() != Some("AE") {
                return None;
            }
            ids().filter(|i| i.attribute("schemeID").is_none()).filter_map(|i| text(Some(i))).find(|s| v::is_tin(s))
        })
        .or(scheme_tin)
        .or(endpoint_tin);
    PartyInfo {
        name: text(at(p, "cac:PartyLegalEntity/cbc:RegistrationName"))
            .or_else(|| text(at(p, "cac:PartyName/cbc:Name")))
            .unwrap_or_default(),
        trn: vat_id.map(|t| v::compact_upper(&t)),
        tin: tin.map(|t| v::compact_upper(&t)),
        country,
        endpoint: text(at(p, "cbc:EndpointID")),
    }
}

/// How the reason starts for a document the provider lists without its XML so far, answers with an error for, or lists no
/// more since its feed moved on (`InboundDoc::awaited`, `asp::NotBrought`).
const NO_XML: &str = "Not brought in: the provider lists it without its XML";
const HTTP_ERROR: &str = "Not brought in: the provider answered HTTP";
const LEFT: &str = "Not brought in, and no longer asked for";

/// Why a stored document could not be read (`parse_ubl`, `fetch`), as the code the web translates (`inberr.<code>`). The
/// English text is kept: rows stored before have only it.
fn error_code(error: &str) -> Option<&'static str> {
    [
        ("Not well-formed XML", "not_xml"),
        ("Not a UBL 2.1", "not_ubl"),
        ("The invoice number", "no_number"),
        ("The issue date", "no_issue_date"),
        ("The supplier name", "no_supplier"),
        (NO_XML, "no_xml"),
        (HTTP_ERROR, "http_error"),
        (LEFT, "left"),
        ("Not brought in", "too_large"),
    ]
    .into_iter()
    .find_map(|(start, code)| error.starts_with(start).then_some(code))
}

/// Parses a UBL 2.1 invoice or credit note (PINT AE or any UBL profile) and checks its arithmetic.
/// The XML parser refuses DTDs, so external entities can never be fetched.
pub fn parse_ubl(xml: &str) -> Result<Parsed, String> {
    parse_ubl_in(xml, None)
}

/// The document names no currency, or its amounts are in another one: a person says which it is (`parse_ubl_in`).
const CURRENCY_CHECKS: [&str; 2] = ["currency_missing", "currency_conflict"];

fn currency_unsure(p: &Parsed) -> bool {
    p.checks.iter().any(|c| CURRENCY_CHECKS.contains(&c.as_str()))
}

/// `parse_ubl` with the currency a person said its amounts are in (`said`).
fn parse_ubl_in(xml: &str, said: Option<&str>) -> Result<Parsed, String> {
    let doc = v::xml(xml).map_err(|e| format!("Not well-formed XML: {e}"))?;
    let root = doc.root_element();
    // A Peppol delivery as received (Flick's inbound XML) wraps the document in a Standard Business Document.
    let root = match root.tag_name().name() {
        "StandardBusinessDocument" => root
            .children()
            .find(|c| c.is_element() && matches!(c.tag_name().name(), "Invoice" | "CreditNote"))
            .unwrap_or(root),
        _ => root,
    };
    let (kind, line_tag, qty_tag, type_tag) = match (root.tag_name().name(), root.tag_name().namespace()) {
        ("Invoice", Some("urn:oasis:names:specification:ubl:schema:xsd:Invoice-2")) => {
            ("invoice", "InvoiceLine", "InvoicedQuantity", "InvoiceTypeCode")
        }
        ("CreditNote", Some("urn:oasis:names:specification:ubl:schema:xsd:CreditNote-2")) => {
            ("credit_note", "CreditNoteLine", "CreditedQuantity", "CreditNoteTypeCode")
        }
        _ => return Err("Not a UBL 2.1 Invoice or CreditNote".into()),
    };
    let number = text(at(root, "cbc:ID")).ok_or("The invoice number (cbc:ID) is missing")?;
    let issue_date = text(at(root, "cbc:IssueDate"))
        .filter(|d| v::parse_date(d).is_some())
        .ok_or("The issue date is missing or invalid")?;
    // What the amounts themselves say (`currencyID`), but for the VAT and line totals PINT AE also gives in AED.
    let labels: std::collections::BTreeSet<String> =
        el(root, CAC, "LegalMonetaryTotal")
            .into_iter()
            .flat_map(|t| t.children())
            .chain(els(root, CAC, "AllowanceCharge").filter_map(|a| at(a, "cbc:Amount")))
            .chain(els(root, CAC, line_tag).flat_map(|l| {
                [at(l, "cbc:LineExtensionAmount"), at(l, "cac:Price/cbc:PriceAmount")].into_iter().flatten()
            }))
            .filter_map(|n| n.attribute("currencyID"))
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .collect();
    let stated =
        said.map(str::to_string).or_else(|| text(at(root, "cbc:DocumentCurrencyCode"))).map(|c| c.to_ascii_uppercase());
    // Without one it is shown in the currency its amounts agree on, and waits for a person.
    let currency = stated
        .clone()
        .or_else(|| labels.first().filter(|_| labels.len() == 1).cloned())
        .unwrap_or_else(|| "AED".into());
    let supplier = party(at(root, "cac:AccountingSupplierParty/cac:Party"), false);
    if supplier.name.is_empty() {
        return Err("The supplier name is missing".into());
    }
    let buyer = party(at(root, "cac:AccountingCustomerParty/cac:Party"), true);
    let lines: Vec<ParsedLine> = els(root, CAC, line_tag)
        .map(|l| {
            let tax = at(l, "cac:Item/cac:ClassifiedTaxCategory");
            // Item classification is 0..n (UBL 2.1; PINT AE BTAE-09, BTAE-13, IBT-158): each code from whichever has it.
            let class = |name: &str| {
                at(l, "cac:Item")
                    .into_iter()
                    .flat_map(|i| els(i, CAC, "CommodityClassification"))
                    .find_map(|c| text(el(c, CBC, name)))
            };
            ParsedLine {
                description: text(at(l, "cac:Item/cbc:Name"))
                    .or_else(|| text(at(l, "cac:Item/cbc:Description")))
                    .unwrap_or_default(),
                order_line: text(at(l, "cac:OrderLineReference/cbc:LineID")),
                quantity: amount(el(l, CBC, qty_tag)).unwrap_or(Decimal::ONE),
                unit_code: el(l, CBC, qty_tag).and_then(|q| q.attribute("unitCode")).map(str::to_string),
                unit_price: amount(at(l, "cac:Price/cbc:PriceAmount")),
                net: amount(at(l, "cbc:LineExtensionAmount")).unwrap_or_default(),
                tax_category: tax.and_then(|t| text(at(t, "cbc:ID"))),
                tax_percent: tax.and_then(|t| percent(at(t, "cbc:Percent"))),
                item_type: class("CommodityCode"),
                exemption_code: tax.and_then(|t| text(at(t, "cbc:TaxExemptionReasonCode"))),
                seller_item_id: text(at(l, "cac:Item/cac:SellersItemIdentification/cbc:ID")),
                gtin: at(l, "cac:Item/cac:StandardItemIdentification/cbc:ID")
                    .filter(|n| n.attribute("schemeID").is_none_or(|s| s == "0160"))
                    .and_then(|n| text(Some(n))),
                rc_goods_type: class("NatureCode"),
            }
        })
        .collect();
    // PINT AE carries VAT twice for foreign-currency invoices: in the document currency and in AED.
    let mut tax = None;
    let mut tax_aed = None;
    let mut taxes = Vec::new();
    let tax_currency = |t: Node| {
        let label = el(t, CBC, "TaxAmount").and_then(|a| a.attribute("currencyID"));
        label.unwrap_or(&currency).to_ascii_uppercase()
    };
    // The VAT of the document is the one in its currency, else (its amounts name another) the one labelled as they are.
    let own = els(root, CAC, "TaxTotal").map(tax_currency).find(|c| *c == currency || labels.contains(c));
    let own =
        if els(root, CAC, "TaxTotal").any(|t| tax_currency(t) == currency) { Some(currency.clone()) } else { own };
    for t in els(root, CAC, "TaxTotal") {
        let total = el(t, CBC, "TaxAmount");
        let cur = tax_currency(t);
        if Some(&cur) == own.as_ref() && tax.is_none() {
            tax = amount(total);
            taxes = els(t, CAC, "TaxSubtotal")
                .map(|s| TaxLine {
                    category: text(at(s, "cac:TaxCategory/cbc:ID")).unwrap_or_default(),
                    percent: percent(at(s, "cac:TaxCategory/cbc:Percent")),
                    taxable: amount(at(s, "cbc:TaxableAmount")).unwrap_or_default(),
                    tax: amount(at(s, "cbc:TaxAmount")).unwrap_or_default(),
                })
                .collect();
        } else if cur == "AED" {
            tax_aed = amount(total);
        }
    }
    let tax_inclusive_aed = els(root, CAC, "AdditionalDocumentReference")
        .find(|n| text(at(*n, "cbc:DocumentTypeCode")).as_deref() == Some("aedtotal-incl-vat"))
        .and_then(|n| amount(at(n, "cbc:DocumentDescription")));
    let allowance_charges: Vec<DocCharge> = els(root, CAC, "AllowanceCharge")
        .map(|a| DocCharge {
            charge: text(at(a, "cbc:ChargeIndicator")).is_some_and(|c| c.eq_ignore_ascii_case("true")),
            amount: amount(at(a, "cbc:Amount")).unwrap_or_default(),
            reason: text(at(a, "cbc:AllowanceChargeReason")),
            tax_category: text(at(a, "cac:TaxCategory/cbc:ID")),
            tax_percent: percent(at(a, "cac:TaxCategory/cbc:Percent")),
            reason_code: text(at(a, "cbc:AllowanceChargeReasonCode")),
            exemption_code: text(at(a, "cac:TaxCategory/cbc:TaxExemptionReasonCode")),
        })
        .collect();
    let m = |name: &str| amount(at(root, &format!("cac:LegalMonetaryTotal/cbc:{name}")));
    let tax = tax.unwrap_or_default();
    let line_total = m("LineExtensionAmount").unwrap_or_else(|| lines.iter().map(|l| l.net).sum());
    let (allowances, charges) =
        (m("AllowanceTotalAmount").unwrap_or_default(), m("ChargeTotalAmount").unwrap_or_default());
    let tax_exclusive = m("TaxExclusiveAmount").unwrap_or(line_total - allowances + charges);
    let tax_inclusive = m("TaxInclusiveAmount").unwrap_or(tax_exclusive + tax);
    let prepaid = m("PrepaidAmount").unwrap_or_default();
    let payable = m("PayableAmount").unwrap_or(tax_inclusive - prepaid);
    let rounding = m("PayableRoundingAmount").unwrap_or_default();
    let exchange_rate = amount(at(root, "cac:TaxExchangeRate/cbc:CalculationRate"))
        .and_then(exchange_rate_ok)
        .or_else(|| tax_aed.and_then(|aed| aed.checked_div(tax)).map(|r| r.round_dp(6)).and_then(exchange_rate_ok));

    let off = |a: Decimal, b: Decimal| (a - b).abs() > Decimal::new(1, 2);
    let mut checks = Vec::new();
    let mut flag = |cond: bool, code: &str| {
        if cond {
            checks.push(code.to_string());
        }
    };
    flag(off(lines.iter().map(|l| l.net).sum(), line_total), "lines_total");
    flag(off(line_total - allowances + charges, tax_exclusive), "tax_exclusive");
    flag(!taxes.is_empty() && off(taxes.iter().map(|t| t.tax).sum(), tax), "tax_subtotals");
    // Reverse charge (AE) states the recipient's rate with no supplier VAT, and profit margin scheme (N) states the
    // rate on the supplier's margin with no VAT shown (Executive Regulation Art. 29(7)): neither is a rate mismatch.
    let foreign_rate = |cat: Option<&str>, rate: Option<Decimal>| {
        cat == Some("AE") && rate.is_some_and(|r| !r.is_zero() && r != Decimal::from(5))
    };
    flag(
        lines.iter().any(|l| foreign_rate(l.tax_category.as_deref(), l.tax_percent))
            || allowance_charges.iter().any(|a| foreign_rate(a.tax_category.as_deref(), a.tax_percent))
            || taxes.iter().any(|t| {
                foreign_rate(Some(&t.category), t.percent)
                    || (!matches!(t.category.as_str(), "AE" | "N")
                        && t.percent.is_some_and(|p| off(round2(t.taxable * p / Decimal::ONE_HUNDRED), t.tax)))
            }),
        "tax_rate",
    );
    flag(off(tax_exclusive + tax, tax_inclusive), "tax_inclusive");
    flag(off(tax_inclusive - prepaid + rounding, payable), "payable");
    flag(supplier.trn.as_deref().is_some_and(|t| !v::is_trn(t)), "supplier_trn_invalid");
    flag(supplier.trn.is_none() && tax > Decimal::ZERO, "supplier_trn_missing");
    flag(currency != "AED" && exchange_rate.is_none(), "exchange_rate_missing");
    flag(stated.is_none(), "currency_missing");
    flag(said.is_none() && labels.iter().any(|l| *l != currency), "currency_conflict");
    let type_code = text(el(root, CBC, type_tag));
    let profile = text(at(root, "cbc:CustomizationID"));
    // PINT AE documents (urn:peppol:pint:billing-1@ae-1, selfbilling-1@ae-1) have the UAE's types only; any other
    // UBL is read for review (docs/INBOUND.md "Checks").
    let pint_ae = profile.as_deref().is_some_and(|c| c.contains("@ae-1"));
    let known: &[&str] = if kind == "invoice" { &["380", "389", "480"] } else { &["381", "261", "81"] };
    flag(pint_ae && !type_code.as_deref().is_some_and(|t| known.contains(&t)), "type_unknown");
    flag(!pint_ae, "not_pint_ae");
    let mut p = Parsed {
        parser: PARSER,
        kind: kind.into(),
        type_code,
        profile,
        uuid: text(at(root, "cbc:UUID")),
        flags: text(at(root, "cbc:ProfileExecutionID")),
        number,
        order_reference: text(at(root, "cac:OrderReference/cbc:ID")),
        preceding: text(at(root, "cac:BillingReference/cac:InvoiceDocumentReference/cbc:ID")),
        preceding_date: text(at(root, "cac:BillingReference/cac:InvoiceDocumentReference/cbc:IssueDate")),
        additional_references: els(root, CAC, "BillingReference")
            .skip(1)
            .map(|r| invoices::InvoiceRef {
                invoice_id: None,
                number: text(at(r, "cac:InvoiceDocumentReference/cbc:ID")).unwrap_or_default(),
                issue_date: text(at(r, "cac:InvoiceDocumentReference/cbc:IssueDate")).unwrap_or_default(),
            })
            .collect(),
        credit_reason: text(at(root, "cac:DiscrepancyResponse/cbc:ResponseCode")),
        tax_point: text(at(root, "cbc:TaxPointDate")),
        issue_date,
        due_date: text(at(root, "cbc:DueDate")).or_else(|| text(at(root, "cac:PaymentMeans/cbc:PaymentDueDate"))),
        currency,
        exchange_rate,
        supplier,
        buyer,
        lines,
        allowance_charges,
        taxes,
        line_total,
        allowances,
        charges,
        tax_exclusive,
        tax,
        tax_aed,
        tax_inclusive_aed,
        tax_inclusive,
        prepaid,
        rounding,
        payable,
        checks,
    };
    if !tax_base_gaps(&p).is_empty() {
        p.checks.push("tax_base".into());
    }
    Ok(p)
}

/// A VAT category (at one rate) whose taxable amount in the document's VAT breakdown is not what its lines and
/// document-level charges and allowances come to.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct TaxBaseGap {
    pub category: String,
    pub percent: Option<Decimal>,
    /// In the VAT breakdown (IBT-116).
    pub stated: Decimal,
    /// Of the lines, plus the charges, less the allowances.
    pub lines: Decimal,
}

/// The VAT category and rate of a line or charge: what it leaves out is that of the only row of the document's VAT
/// breakdown it can belong to. With several it stays open (`tax_base_gaps`).
fn vat_of(p: &Parsed, category: Option<&str>, percent: Option<Decimal>) -> (Option<String>, Option<Decimal>) {
    if category.is_some() && percent.is_some() {
        return (category.map(str::to_string), percent);
    }
    let fits = |t: &&TaxLine| {
        category.is_none_or(|c| c == t.category) && percent.is_none_or(|r| t.percent.is_none_or(|x| x == r))
    };
    let mut rows = p.taxes.iter().filter(fits).map(|t| (t.category.as_str(), t.percent));
    let only = rows.next().filter(|first| rows.all(|t| t == *first));
    let named = only.map(|t| t.0).filter(|c| !c.is_empty());
    (category.or(named).map(str::to_string), percent.or(only.and_then(|t| t.1)))
}

/// Reconciles the VAT breakdown with the lines, category by category: swapped bases can add up in every total, yet the VAT
/// would be booked on the wrong lines. The rate counts where the breakdown states one for every amount of the category:
/// reverse charge and the margin scheme state a rate that is not charged. A line whose category or rate stays open
/// (`vat_of`) is a gap of its own. A breakdown without categories can only be compared as a whole.
pub fn tax_base_gaps(p: &Parsed) -> Vec<TaxBaseGap> {
    if p.taxes.is_empty() {
        return Vec::new();
    }
    let of = |category: Option<&str>, percent, net| {
        let (category, percent) = vat_of(p, category, percent);
        (category.unwrap_or_else(|| "?".into()), percent, net)
    };
    let lines = p.lines.iter().map(|l| of(l.tax_category.as_deref(), l.tax_percent, l.net));
    let adjustments = p
        .allowance_charges
        .iter()
        .map(|a| of(a.tax_category.as_deref(), a.tax_percent, if a.charge { a.amount } else { -a.amount }));
    let priced: Vec<_> = lines.chain(adjustments).collect();
    let stated: Vec<_> = p.taxes.iter().map(|t| (t.category.clone(), t.percent, t.taxable)).collect();
    let named = stated.iter().all(|x| !x.0.is_empty());
    let key = |x: &(String, Option<Decimal>, Decimal)| {
        let rated = !matches!(x.0.as_str(), "AE" | "N") && stated.iter().all(|y| y.0 != x.0 || y.1.is_some());
        let category = if named { x.0.clone() } else { String::new() };
        (category, x.1.filter(|_| named && rated).map(|r| r.normalize()))
    };
    let mut sums: std::collections::BTreeMap<_, (Decimal, Decimal)> = std::collections::BTreeMap::new();
    for x in &stated {
        sums.entry(key(x)).or_default().0 += x.2;
    }
    for x in &priced {
        sums.entry(key(x)).or_default().1 += x.2;
    }
    sums.into_iter()
        .filter(|(_, (stated, lines))| (stated - lines).abs() > Decimal::new(1, 2))
        .map(|((category, percent), (stated, lines))| TaxBaseGap { category, percent, stated, lines })
        .collect()
}

/// Why `blocked` checks stop a conversion, with both figures of each taxable amount that does not add up.
fn blocking_error(p: &Parsed, blocked: &[String]) -> AppError {
    let gaps: String = tax_base_gaps(p)
        .iter()
        .map(|g| {
            let rate = g.percent.map(|r| format!(" at {r}%")).unwrap_or_default();
            format!(
                "The VAT breakdown states a taxable amount of {} in category {}{rate}, the lines and charges come to {}. ",
                g.stated, g.category, g.lines
            )
        })
        .collect();
    AppError::conflict(
        "blocking_checks",
        format!("{gaps}Checks failed ({}): confirm with a reason to book it all the same", blocked.join(", ")),
    )
}

/// The checks that stop a conversion until a person confirms it with a reason (docs/INBOUND.md "Checks"): amounts
/// that do not add up, a buyer that is not this company, a PINT AE document of a type it does not have, a currency that is
/// missing or contradicts the amounts (a person says which it is: `ConvertIn::currency`). The others
/// (`supplier_trn_*`, `exchange_rate_missing`, `not_pint_ae`) are for review.
pub const BLOCKING: [&str; 12] = [
    "currency_missing",
    "currency_conflict",
    "lines_total",
    "tax_base",
    "tax_exclusive",
    "tax_subtotals",
    "tax_rate",
    "tax_inclusive",
    "payable",
    "buyer_not_us",
    "type_unknown",
    "self_billing_agreement_missing",
];

/// The company's identifiers a received document must name as its buyer, and its customers that may raise its tax
/// invoices under self-billing (`CustomerData::self_billed_by`).
#[derive(Default)]
pub struct Us {
    pub(crate) trn: Option<String>,
    pub(crate) tin: Option<String>,
    /// VAT group TRN and this company's membership window, when registered in a group (Decree-Law Art. 14).
    pub(crate) vat_group: Option<(String, crate::vat_group::Member)>,
    /// `trn` is its VAT group's, the other members kept outside these books (`CompanyProfile::vat_group`).
    pub(crate) trn_is_group: bool,
    pub(crate) customers: Vec<crate::customers::Customer>,
}

impl Us {
    pub fn of(p: &crate::company::CompanyProfile) -> Self {
        Self {
            trn: p.trn.clone(),
            tin: p.tin.clone(),
            vat_group: None,
            trn_is_group: p.vat_group,
            customers: Vec::new(),
        }
    }

    /// `of` the company's profile, with its VAT group membership and customers.
    pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        let customers = crate::customers::load_all(&st.db, ctx).await?;
        let vat_group =
            crate::vat_group::load(st, ctx).await?.and_then(|g| g.member(ctx.id).cloned().map(|m| (g.trn, m)));
        Ok(Self { customers, vat_group, ..Self::of(&ctx.profile(&st.db).await?) })
    }

    /// TRNs identifying this company on document `p`: its own, plus its VAT group's while a member covers its date of
    /// supply (Decree-Law Art. 14: the group makes and receives the supplies of that day, whenever invoiced).
    fn trns_on<'a>(&'a self, p: &Parsed) -> impl Iterator<Item = &'a str> {
        let group = v::parse_date(p.supply_date().unwrap_or(&p.issue_date))
            .and_then(|on| self.vat_group.as_ref().filter(|(_, m)| m.covers(on)))
            .map(|(trn, _)| trn.as_str());
        self.trn.as_deref().into_iter().chain(group)
    }

    /// A VAT group's TRN, shared with other members.
    fn group_trn(&self, t: &str) -> bool {
        self.vat_group.as_ref().is_some_and(|(g, _)| g == t) || (self.trn_is_group && self.trn.as_deref() == Some(t))
    }

    // A TRN can identify an entire group, but the TIN identifies the member (MoF guidelines §13.2).
    fn customer(&self, p: &Parsed) -> Option<&crate::customers::Customer> {
        let buyer = &p.buyer;
        let exact = buyer.tin.is_some() && self.customers.iter().any(|c| c.data.tin == buyer.tin);
        let mut matches = self.customers.iter().filter(|c| {
            if exact {
                c.data.tin == buyer.tin
            } else {
                buyer.trn.is_some() && c.data.trn == buyer.trn && (buyer.tin.is_none() || c.data.tin.is_none())
            }
        });
        let first = matches.next()?;
        if matches.clone().next().is_none() {
            return Some(first);
        }
        let mut selected = first;
        let mut agreements = usize::from(first.data.self_billed_by.is_some());
        for c in matches {
            // Only a unique agreement can distinguish branches of the same legal entity.
            if c.data.tin != first.data.tin || c.data.trn != first.data.trn {
                return None;
            }
            if c.data.self_billed_by.is_some() {
                selected = c;
                agreements += 1;
            }
            if agreements > 1 {
                return None;
            }
        }
        (agreements == 1).then_some(selected)
    }
}

/// A tax invoice (389) or tax credit note (261) a customer raised for us under self-billing (Executive Regulation Art.
/// 59(9), 60(4); MD 243/2025 Art. 9; PINT AE Self-Billing), or a commercial invoice (480) or its credit note (81) it
/// issued on our behalf under that specification (`self_billed`): we are its seller. It is our sale, booked as one, never a
/// purchase (docs/E-INVOICING.md "Self-billed by your customers"). A VAT group's TRN is every member's, each with its
/// own TIN (MoF e-invoicing guidelines §13.2): with another member's TIN it is that member's document.
pub fn raised_by_buyer(p: &Parsed, us: &Us) -> bool {
    let other_tin = p.supplier.tin.as_ref().zip(us.tin.as_ref()).is_some_and(|(a, b)| a != b);
    let sister = |t: &str| other_tin && us.group_trn(t);
    let ours_trn = p.supplier.trn.as_deref().is_some_and(|t| !sister(t) && us.trns_on(p).any(|u| u == t));
    let ours_tin = p.supplier.tin.is_some() && p.supplier.tin == us.tin;
    self_billed(p) && (ours_trn || ours_tin)
}

/// The document's checks with `buyer_not_us`: its buyer's TRN or TIN differs from the company's (each compared only
/// when both sides have one; a document naming no buyer identifier is not flagged). A document a customer raised for
/// us names the customer as buyer instead: `self_billing_agreement_missing` unless that customer's agreement covers it
/// (MoF e-invoicing guidelines §10.3: "check any self-billing arrangements with customers").
pub fn checks(p: &Parsed, us: &Us) -> Vec<String> {
    let differs = |theirs: &Option<String>, ours: &Option<String>| {
        theirs.as_ref().zip(ours.as_ref()).is_some_and(|(a, b)| a != b)
    };
    let differs_trn = |theirs: &Option<String>| {
        theirs.as_deref().is_some_and(|t| {
            let mut ours = us.trns_on(p).peekable();
            ours.peek().is_some() && !ours.any(|u| u == t)
        })
    };
    let mut out = p.checks.clone();
    if raised_by_buyer(p, us) {
        let agreement = us.customer(p).and_then(|c| c.data.self_billed_by.as_ref());
        if !agreement.is_some_and(|a| a.covers(&p.issue_date, p.kind == "credit_note")) {
            out.push("self_billing_agreement_missing".into());
        }
    } else if differs_trn(&p.buyer.trn) || differs(&p.buyer.tin, &us.tin) {
        out.push("buyer_not_us".into());
    }
    out
}

/// The checks of `checks` that stop a conversion.
pub fn blocking(checks: &[String]) -> Vec<String> {
    checks.iter().filter(|c| BLOCKING.contains(&c.as_str())).cloned().collect()
}

/// VAT treatment for the expense: reverse charge, standard when VAT is charged, else the category.
pub fn suggest_treatment(p: &Parsed) -> &'static str {
    let cats: Vec<&str> = p
        .taxes
        .iter()
        .map(|t| t.category.as_str())
        .chain(p.lines.iter().filter_map(|l| l.tax_category.as_deref()))
        .collect();
    if cats.contains(&"AE") {
        "reverse_charge"
    } else if p.tax > Decimal::ZERO {
        "standard"
    } else if cats.contains(&"N") {
        "margin_goods"
    } else if cats.contains(&"Z") {
        "zero"
    } else if cats.contains(&"E") {
        "exempt"
    } else if cats.contains(&"O") {
        "out_of_scope"
    } else {
        "standard"
    }
}

/// Expense category from the line descriptions (keyword match; the accountant can change it).
pub fn suggest_category(p: &Parsed) -> &'static str {
    category_of(&p.lines.iter().map(|l| l.description.as_str()).collect::<Vec<_>>().join(" "))
}

fn category_of(text: &str) -> &'static str {
    let words = text.to_lowercase();
    const RULES: [(&str, &[&str]); 9] = [
        ("rent", &["rent", "lease", "tenancy"]),
        ("utilities", &["electricity", "water", "dewa", "sewa", "addc", "internet", "telecom", "etisalat", "du "]),
        ("software", &["software", "subscription", "licence", "license", "saas", "cloud", "hosting"]),
        ("professional_fees", &["consult", "legal", "audit", "accounting", "advisory"]),
        ("marketing", &["advertis", "marketing", "campaign", "printing"]),
        ("travel", &["hotel", "flight", "airfare", "travel", "taxi"]),
        ("vehicles", &["fuel", "petrol", "car ", "vehicle", "salik"]),
        ("office", &["stationery", "office", "furniture", "supplies"]),
        ("bank_charges", &["bank charge", "commission", "transfer fee"]),
    ];
    RULES.iter().find(|(_, keys)| keys.iter().any(|k| words.contains(k))).map_or("other", |(c, _)| c)
}

/// The VAT treatment of a line in VAT category `cat` (`None`: the document's).
fn treatment_of(cat: Option<&str>, p: &Parsed) -> &'static str {
    match cat {
        Some("AE") => "reverse_charge",
        Some("N") => "margin_goods",
        Some("Z") => "zero",
        Some("E") => "exempt",
        Some("O") => "out_of_scope",
        Some(_) => "standard",
        None => suggest_treatment(p),
    }
}

struct Part {
    category: &'static str,
    description: String,
    net: Decimal,
    cat: Option<String>,
    percent: Option<Decimal>,
    rounding: bool,
}

/// Return purchase positions for lines, then each positive header charge's first part. A long invoice may
/// combine several lines into the same group for VAT and accounting.
fn purchase_parts(p: &Parsed) -> (Vec<Part>, Vec<usize>) {
    let mut parts: Vec<Part> = p
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let (cat, percent) = vat_of(p, l.tax_category.as_deref(), l.tax_percent);
            Part {
                category: category_of(&l.description),
                description: Some(l.description.trim())
                    .filter(|d| !d.is_empty())
                    .map_or(format!("Line {}", i + 1), str::to_string),
                net: round2(l.net),
                cat,
                percent,
                rounding: false,
            }
        })
        .collect();
    let mut sources: Vec<_> = (0..p.lines.len()).collect();
    // A header adjustment shares its underlying purchases' input-tax restrictions (ER Art. 53).
    if !p.allowance_charges.is_empty() {
        let mut bases = std::collections::BTreeMap::new();
        for part in &parts {
            let weights = bases.entry((part.cat.clone(), part.percent)).or_insert_with(std::collections::BTreeMap::new);
            *weights.entry(part.category).or_insert(Decimal::ZERO) += part.net;
        }
        for a in &p.allowance_charges {
            let description = a.reason.clone().unwrap_or_else(|| if a.charge { "Charge" } else { "Allowance" }.into());
            let total = round2(if a.charge { a.amount } else { -a.amount });
            let (cat, percent) = vat_of(p, a.tax_category.as_deref(), a.tax_percent);
            if a.charge && total > Decimal::ZERO {
                sources.push(parts.len());
            }
            let weights =
                bases.get(&(cat.clone(), percent)).into_iter().flatten().filter(|(_, net)| **net > Decimal::ZERO);
            let whole: Decimal = weights.clone().map(|(_, net)| *net).sum();
            let mut add = |category, net| {
                parts.push(Part {
                    category,
                    description: description.clone(),
                    net,
                    cat: cat.clone(),
                    percent,
                    rounding: false,
                })
            };
            if whole.is_zero() {
                add(category_of(&description), total);
            } else {
                let mut share = crate::calc::running_shares(total, whole);
                for (&category, &net) in weights {
                    let amount = share(net);
                    if !amount.is_zero() {
                        add(category, amount);
                    }
                }
            }
        }
    }
    // The payable's rounding is owed with the bill but bears no VAT: a line of its own, out of scope.
    if !round2(p.rounding).is_zero() {
        let o = Some("O".to_string());
        parts.push(Part {
            category: "other",
            description: "Rounding".into(),
            net: round2(p.rounding),
            cat: o,
            percent: None,
            rounding: true,
        });
    }
    if parts.len() <= expenses::MAX_LINES {
        return (parts, sources);
    }
    let mut summed: Vec<Part> = Vec::new();
    let mut positions = Vec::with_capacity(parts.len());
    for x in parts {
        let i = match summed.iter().position(|s| {
            s.cat == x.cat && s.percent == x.percent && s.category == x.category && s.rounding == x.rounding
        }) {
            Some(i) => {
                summed[i].net += x.net;
                i
            }
            None => {
                summed.push(Part { description: format!("{} …", x.description), ..x });
                summed.len() - 1
            }
        };
        positions.push(i);
    }
    (summed, sources.into_iter().map(|i| positions[i]).collect())
}

/// The purchase lines of a received e-invoice: one for each of its lines and document-level allowances and charges,
/// in the treatment of its VAT category (all in `treatment` when one is given). The supplier's VAT of each category is
/// shared out over its lines by net, the last taking the rounding; a reverse-charge line carries the recipient's VAT
/// at its rate (5% when none or 0% is stated) on its net, which the supplier does not show (Decree-Law Art. 48(1)).
fn purchase_lines(
    p: &Parsed,
    treatment: Option<&str>,
    category: Option<&str>,
    recoverable_percent: Option<Decimal>,
) -> Vec<expenses::PurchaseLine> {
    let (parts, _) = purchase_parts(p);
    let mut vat = vec![Decimal::ZERO; parts.len()];
    let groups: std::collections::BTreeSet<(Option<String>, Option<Decimal>)> =
        parts.iter().map(|x| (x.cat.clone(), x.percent.map(|d| d.normalize()))).collect();
    let taxable_groups = groups.iter().filter(|(c, _)| c.as_deref().is_none_or(|c| c == "S")).count();
    for (cat, percent) in &groups {
        let members: Vec<usize> = (0..parts.len())
            .filter(|i| parts[*i].cat == *cat && parts[*i].percent.map(|d| d.normalize()) == *percent)
            .collect();
        let net: Decimal = members.iter().map(|i| parts[*i].net).sum();
        let tax = match cat.as_deref() {
            Some("AE" | "Z" | "E" | "O" | "N") => continue,
            // The category's VAT as the supplier states it, else the whole VAT of a document with one taxable rate.
            _ => p
                .taxes
                .iter()
                .find(|t| Some(&t.category) == cat.as_ref() && t.percent.map(|d| d.normalize()) == *percent)
                .map(|t| t.tax)
                .unwrap_or(if taxable_groups == 1 {
                    p.tax
                } else {
                    net * percent.unwrap_or_default() / Decimal::ONE_HUNDRED
                }),
        };
        let tax = round2(tax);
        if net.is_zero() {
            if let Some(&i) = members
                .iter()
                .rev()
                .find(|&&i| parts[i].net.is_sign_negative() == tax.is_sign_negative())
                .or_else(|| members.last())
            {
                vat[i] = tax;
            }
            continue;
        }
        // Cumulative rounding on the running net preserves exact total and monotonicity (no line gets an opposite sign).
        let mut so_far = Decimal::ZERO;
        let mut allocated = Decimal::ZERO;
        for (n, &i) in members.iter().enumerate() {
            so_far += parts[i].net;
            let target = if n + 1 == members.len() {
                tax
            } else {
                tax.checked_mul(so_far)
                    .and_then(|x| x.checked_div(net))
                    .or_else(|| so_far.checked_div(net).and_then(|r| r.checked_mul(tax)))
                    .map(round2)
                    .unwrap_or(allocated)
            };
            vat[i] = target - allocated;
            allocated = target;
        }
    }
    parts
        .into_iter()
        .zip(vat)
        .map(|(x, vat)| {
            let treatment = match treatment {
                _ if x.rounding => "out_of_scope".to_string(),
                Some(t) => t.to_string(),
                None => treatment_of(x.cat.as_deref(), p).to_string(),
            };
            let category = category.unwrap_or(x.category).to_string();
            let blocked = expenses::BLOCKED_CATEGORIES.contains(&category.as_str());
            let mut line = expenses::PurchaseLine {
                description: x.description.chars().take(500).collect(),
                category,
                net_amount: x.net,
                // A treatment chosen for the document: reverse charge carries the recipient's VAT at the UAE rate (an
                // imported service the supplier invoiced out of scope), and a line the supplier reverse-charged and the
                // person books otherwise carries none, as the supplier charged none.
                vat_amount: match (treatment == "reverse_charge", x.cat.as_deref() == Some("AE")) {
                    (true, _) => expenses::self_assessed_vat(x.net, &p.currency),
                    (false, true) => Decimal::ZERO,
                    _ => vat,
                },
                treatment,
                recoverable_percent: recoverable_percent.unwrap_or(if blocked {
                    Decimal::ZERO
                } else {
                    Decimal::ONE_HUNDRED
                }),
                ..Default::default()
            };
            let claims = ExpenseData { treatment: line.treatment.clone(), ..Default::default() }.claims_vat();
            if !claims {
                line.vat_amount = Decimal::ZERO;
            }
            line
        })
        .collect()
}

/// Goods booked as imported: the VAT the company accounts for itself on their customs value (Decree-Law Art. 35, 48), the
/// invoice's own amounts without one, and none while customs holds them (`customs` "suspended"). The supplier is owed
/// what it invoiced: VAT paid to customs is a purchase of its own, a release (`ExpenseData::customs_release`).
fn imported(data: &mut ExpenseData, customs: Option<&str>, value: Option<Decimal>) {
    let currency = data.currency.clone();
    let mut lines = data.as_lines();
    let goods = |l: &expenses::PurchaseLine| l.treatment == "import_goods";
    let whole: Decimal = lines.iter().filter(|l| goods(l)).map(|l| l.net_amount).sum();
    let mut share = crate::calc::running_shares(value.unwrap_or_default(), whole);
    let mut first = true;
    for l in lines.iter_mut().filter(|l| goods(l)) {
        l.customs = customs.unwrap_or("reverse_charge").into();
        // Shared by what the lines cost; goods sent free of charge have a value all the same, on the first line.
        l.import_value = value.filter(|_| l.customs != "suspended").map(|v| match whole.is_zero() {
            true if first => v,
            true => Decimal::ZERO,
            false => share(l.net_amount),
        });
        l.vat_amount = expenses::usual_vat(l, &currency);
        first = false;
    }
    if !first {
        data.lines = lines;
        data.normalize();
    }
}

/// The purchase a parsed supplier e-invoice records: supplier, TRN, number, amounts and VAT treatment, with the
/// category and treatment suggested unless given. Also books the self-billed invoices the company raises for
/// its suppliers (`invoices::issue_in_series`).
pub fn expense_from(
    p: &Parsed,
    treatment: Option<String>,
    category: Option<String>,
    recoverable_percent: Option<Decimal>,
    exchange_rate: Option<Decimal>,
) -> ExpenseData {
    let (given_treatment, given_category) = (treatment.clone(), category.clone());
    let treatment = treatment.unwrap_or_else(|| suggest_treatment(p).into());
    let category = category.unwrap_or_else(|| suggest_category(p).into());
    let blocked = crate::expenses::BLOCKED_CATEGORIES.contains(&category.as_str());
    // A debit note by its type code (UNTDID 1001 383, other UBL profiles). PINT AE has 380 and 480 only: a supplier's
    // further tax invoice for an increase (Decree-Law Art. 62(1)) and a final invoice naming its advance invoice (MoF
    // e-invoicing guidelines App. 5 §17.1) are both 380 with a reference, so neither is marked; the purchase's "debit
    // note" box says which one it is.
    let debit_note = document_of(p).debit;
    let mut data = ExpenseData {
        date: p.issue_date.clone(),
        // A supplier credit reduces input tax when received (Decree-Law Art. 63(2)). It stays
        // open until applied or refunded. Use the issue date when there is no usable due date.
        due_date: (p.kind == "credit_note" || p.payable > Decimal::ZERO || prepaid(p)).then(|| {
            let issued = v::parse_date(&p.issue_date);
            let usable = |d: &String| {
                v::parse_date(d).zip(issued).is_some_and(|(due, i)| due >= i && (due - i).whole_days() <= 366 * 5)
            };
            p.due_date.clone().filter(usable).unwrap_or_else(|| p.issue_date.clone())
        }),
        supplier_name: p.supplier.name.chars().take(200).collect(),
        supplier_trn: p.supplier.trn.clone().filter(|t| v::is_trn(t)),
        supplier_country: p.supplier.country.clone().filter(|c| v::is_country(c)).unwrap_or_else(|| "AE".into()),
        document_number: Some(p.number.chars().take(100).collect()),
        description: p
            .lines
            .iter()
            .map(|l| l.description.as_str())
            .collect::<Vec<_>>()
            .join("; ")
            .chars()
            .take(500)
            .collect(),
        category,
        currency: p.currency.clone(),
        exchange_rate: if p.currency == "AED" { None } else { exchange_rate.or(p.exchange_rate) },
        document_fx: p.currency != "AED",
        net_amount: round2(p.tax_exclusive),
        vat_amount: round2(p.tax),
        treatment,
        recoverable_percent: recoverable_percent.unwrap_or(if blocked { Decimal::ZERO } else { Decimal::ONE_HUNDRED }),
        notes: Some(match (p.kind == "credit_note", &p.preceding) {
            (true, _) => format!("Imported from supplier credit note {}", p.number),
            (false, Some(earlier)) if !debit_note => {
                format!("Imported from supplier e-invoice {}, referring to {earlier}", p.number)
            }
            (false, _) => format!("Imported from supplier e-invoice {}", p.number),
        }),
        credit_note: p.kind == "credit_note",
        debit_note,
        original_document: p.preceding.clone().map(|n| n.chars().take(100).collect()),
        // Its VAT group membership counts by the day of supply (`vat_group::Group::internal_purchase`).
        supply_date: p.supply_date().map(str::to_string),
        ..Default::default()
    };
    // Line by line (docs/INBOUND.md "Converting"): a document mixing VAT categories reports each in its own box.
    data.lines = purchase_lines(p, given_treatment.as_deref(), given_category.as_deref(), recoverable_percent);
    if !data.claims_vat() {
        data.vat_amount = Decimal::ZERO;
    }
    data.normalize();
    imported(&mut data, None, None);
    data
}

pub(crate) fn matches_aed(p: &Parsed, fx: Decimal, sale: bool) -> bool {
    let require = !sale || p.exchange_rate.is_some();
    // IBR-175-AE requires both IBT-111 and BTAE-20. Other UBL profiles can omit them.
    let mandatory = require && p.profile.as_deref().is_some_and(|c| c.contains("@ae-1"));
    let matches = |stated: Option<Decimal>, amount: Decimal| {
        stated.map_or(!mandatory, |aed| amount.checked_mul(fx).map(round2) == Some(aed))
    };
    // A buyer can add separately rounded AED net and VAT. Accept that exact sum
    // on a self-billed sale, never a tolerance on VAT or an arbitrary gross.
    let component_sum = || {
        sale && p.tax_inclusive_aed.is_some_and(|gross| {
            p.tax_exclusive.checked_mul(fx).map(round2).zip(p.tax_aed).and_then(|(net, tax)| net.checked_add(tax))
                == Some(gross)
                && p.tax_inclusive
                    .checked_mul(fx)
                    .map(round2)
                    .and_then(|total| total.checked_sub(gross))
                    .is_some_and(|diff| diff.abs() == Decimal::new(1, 2))
        })
    };
    p.currency == "AED"
        || (matches(p.tax_aed, p.tax) && (matches(p.tax_inclusive_aed, p.tax_inclusive) || component_sum()))
}

pub(crate) fn reconcile(p: &Parsed, data: &ExpenseData) -> AppResult<()> {
    // Recipient VAT on a reverse charge is not part of the supplier's gross; the payable's rounding is a line of it.
    let rounding = round2(p.rounding);
    if data.net_amount != round2(p.tax_exclusive) + rounding
        || data.gross() != round2(p.tax_inclusive) + rounding
        || !matches_aed(p, data.fx(), false)
    {
        return Err(AppError::conflict(
            "totals_mismatch",
            "The purchase lines do not match the supplier's totals. Check the treatment or record the purchase manually.",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct InboundDoc {
    #[serde(default)]
    intercompany: Option<(Uuid, Uuid)>,
    filename: Option<String>,
    xml: String,
    parsed: Option<Parsed>,
    error: Option<String>,
    /// The purchase order a supplier sent it against in its portal (docs/SUPPLIERS.md).
    #[serde(skip_serializing_if = "Option::is_none")]
    purchase_order_id: Option<Uuid>,
    /// Raised for us by a customer: the sale it was booked as (`raised_by_buyer`).
    #[serde(skip_serializing_if = "Option::is_none")]
    invoice_id: Option<Uuid>,
    /// Who emailed it to the bills mailbox (`source` "email", `bills_mailbox.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    sender: Option<String>,
    /// Why a blocking check was overridden when booked as a sale (kept here because the sale's notes are printed).
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmed: Option<String>,
    /// Purchases booked from it before and deleted: one of them restored has it again (`give_back`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<Uuid>,
    /// On the notice of a document the provider did not give: the one a member uploaded as it. The notice is out of sight
    /// while that one is there, and the provider goes on being asked: what it gives is what the document is.
    #[serde(skip_serializing_if = "Option::is_none")]
    uploaded: Option<Uuid>,
    /// On such a notice: the provider listed it since its list was last read to the end (`leave_unlisted`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    listed: bool,
}

impl InboundDoc {
    fn new(xml: String, filename: Option<String>) -> Self {
        match parse_ubl(&xml) {
            Ok(p) => Self { filename, xml, parsed: Some(p), ..Default::default() },
            Err(e) => Self { filename, xml, error: Some(e), ..Default::default() },
        }
    }

    /// Listed by the provider without its XML: replaced by the document once it comes, whether it is still asked for or
    /// listed anew.
    fn awaited(&self) -> bool {
        let starts = |e: &str| [NO_XML, HTTP_ERROR, LEFT].iter().any(|s| e.starts_with(s));
        self.xml.is_empty() && self.error.as_deref().is_some_and(starts)
    }

    /// A ready document read by an earlier `PARSER` (older rows kept the totals but no category detail, item
    /// identifiers, goods types or rounding: VAT Decree-Law Art. 39). Never a booked one: it stays as booked.
    fn stale(&self, status: &str) -> bool {
        status == "ready" && self.parsed.as_ref().is_some_and(|p| p.parser < PARSER)
    }

    /// Read again when `stale`, for `line_items` and booking.
    fn refresh(mut self, status: &str) -> Self {
        if self.stale(status)
            && let Ok(p) = parse_ubl(&self.xml)
        {
            self.parsed = Some(p);
        }
        self
    }

    fn identity(&self) -> (String, Option<String>) {
        if let Some(p) = &self.parsed
            && let Some(uuid) = &p.uuid
            && let Some(endpoint) = if self_billed(p) { &p.buyer.endpoint } else { &p.supplier.endpoint }
        {
            return (uuid.clone(), Some(endpoint.clone()));
        }
        (crypto::hex(&crypto::sha256(self.xml.as_bytes())), None)
    }

    /// The document read in the currency a person said, when it does not say itself.
    fn read_in(&self, currency: Option<&str>) -> AppResult<Parsed> {
        let p = self.parsed.clone().ok_or_else(AppError::not_found)?;
        match currency.map(|c| c.trim().to_ascii_uppercase()).filter(|c| !c.is_empty()) {
            Some(c) if currency_unsure(&p) => parse_ubl_in(&self.xml, Some(&c)).map_err(AppError::internal),
            Some(c) if c != p.currency => Err(AppError::field("currency", "invalid")),
            _ => Ok(p),
        }
    }

    fn status(&self) -> &'static str {
        if self.parsed.is_some() { "ready" } else { "invalid" }
    }
}

struct Stored {
    id: Uuid,
    source: String,
    status: String,
    expense_id: Option<Uuid>,
    received_at: time::OffsetDateTime,
    doc: InboundDoc,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
struct Duplicate {
    kind: &'static str,
    id: Uuid,
}

/// The company's item each received line is: the one whose barcode is the line's GTIN, else the one whose SKU is the
/// seller's item identifier (case aside); `None` when none or more than one is. Archived items are not matched.
pub(crate) fn line_items<'a>(
    lines: &[ParsedLine],
    items: &'a [crate::items::Item],
) -> Vec<Option<&'a crate::items::Item>> {
    let only = |mut found: Vec<&'a crate::items::Item>| if found.len() == 1 { found.pop() } else { None };
    let live = || items.iter().filter(|i| !i.data.archived);
    lines
        .iter()
        .map(|l| {
            let by_gtin =
                l.gtin.as_deref().and_then(|g| only(live().filter(|i| i.data.barcode.as_deref() == Some(g)).collect()));
            by_gtin.or_else(|| {
                let id = l.seller_item_id.as_deref()?;
                only(live().filter(|i| i.data.sku.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(id))).collect())
            })
        })
        .collect()
}

/// The rule a purchase entered by hand is checked with (`expenses::same_document`).
fn document_of(p: &Parsed) -> expenses::Document<'_> {
    // Self-billed documents are numbered in the buyer's series.
    let party = if self_billed(p) { &p.buyer } else { &p.supplier };
    expenses::Document {
        trn: party.trn.as_deref(),
        name: &party.name,
        number: Some(&p.number),
        credit: p.kind == "credit_note",
        debit: p.kind == "invoice" && p.type_code.as_deref() == Some("383"),
    }
}

/// Issued by the buyer: a self-billed 389 or 261, or a 480 or 81 under the self-billing specification. Commercial
/// invoices are not self-billed for VAT, but by agreement the buyer may issue the e-invoice on the supplier's behalf
/// (MoF e-invoicing guidelines §10.3).
fn self_billed(p: &Parsed) -> bool {
    match p.type_code.as_deref() {
        Some("389" | "261") => true,
        Some("480" | "81") => p.profile.as_deref() == Some(crate::pint_ae::SELF_BILLING_CUSTOMIZATION_ID),
        _ => false,
    }
}

fn same_inbound(p: &Parsed, q: &Parsed) -> bool {
    if self_billed(p) != self_billed(q) {
        return false;
    }
    if self_billed(p)
        && let (Some(a), Some(b)) = (&p.buyer.tin, &q.buyer.tin)
    {
        // Bills, credit notes and debit notes keep separate series (`expenses::Document`).
        let series = |d: expenses::Document<'_>| (d.credit, d.debit);
        return a == b
            && ((series(document_of(p)) == series(document_of(q)) && v::fold(&p.number) == v::fold(&q.number))
                || (p.uuid.is_some() && p.uuid == q.uuid));
    }
    if p.uuid.is_some() && p.uuid == q.uuid {
        return true;
    }
    expenses::same_document(document_of(p), document_of(q))
}

impl Stored {
    fn duplicate(&self, all: &[Stored], expenses: &[expenses::StoredExpense]) -> Option<Duplicate> {
        let p = self.doc.parsed.as_ref()?;
        if !self_billed(p)
            && let Some(e) = expenses
                .iter()
                .filter(|e| Some(e.id) != self.expense_id)
                .find(|e| expenses::same_document(document_of(p), expenses::document_of(&e.data)))
        {
            return Some(Duplicate { kind: "expense", id: e.id });
        }
        // The earliest delivery is the original; later copies are duplicates of it (same-batch ties break by id).
        all.iter()
            .filter(|o| {
                o.id != self.id && (o.received_at, o.id) < (self.received_at, self.id) && o.status != "dismissed"
            })
            .find(|o| o.doc.parsed.as_ref().is_some_and(|q| same_inbound(p, q)))
            .map(|o| Duplicate { kind: "inbound", id: o.id })
    }

    fn summary(&self, dup: Option<Duplicate>, us: &Us) -> Value {
        let p = self.doc.parsed.as_ref();
        let checks = p.map(|p| checks(p, us));
        json!({
            "id": self.id, "source": self.source, "status": self.status, "received_at": rfc3339(self.received_at),
            "expense_id": self.expense_id, "invoice_id": self.doc.invoice_id,
            "raised_by_buyer": p.is_some_and(|p| raised_by_buyer(p, us)), "filename": self.doc.filename, "error": self.doc.error,
            "error_code": self.doc.error.as_deref().and_then(error_code),
            "kind": p.map(|p| p.kind.clone()), "number": p.map(|p| p.number.clone()), "issue_date": p.map(|p| p.issue_date.clone()),
            "supplier_name": p.map(|p| p.supplier.name.clone()), "supplier_trn": p.and_then(|p| p.supplier.trn.clone()),
            "currency": p.map(|p| p.currency.clone()), "total": p.map(|p| p.payable), "sender": self.doc.sender,
            "confirmed": self.doc.confirmed,
            "blocking": checks.as_deref().map(blocking), "checks": checks, "duplicate_of": dup,
        })
    }

    fn detail(&self, dup: Option<Duplicate>, us: &Us) -> Value {
        self.preview(dup, us, &ConvertIn::default())
    }

    fn preview(&self, dup: Option<Duplicate>, us: &Us, choices: &ConvertIn) -> Value {
        let mut o = self.summary(dup, us);
        let read = self.doc.read_in(choices.currency.as_deref()).ok();
        o["parsed"] = json!(read);
        o["tax_base_gaps"] = json!(read.as_ref().map(tax_base_gaps));
        o["currency_unsure"] = json!(self.doc.parsed.as_ref().is_some_and(currency_unsure));
        if let Some(checks) = read.as_ref().filter(|_| choices.currency.is_some()).map(|p| checks(p, us)) {
            (o["blocking"], o["checks"]) = (json!(blocking(&checks)), json!(checks));
        }
        // A document a customer raised for us is booked as our sale: no purchase to preview.
        if let Some(p) = read.as_ref().filter(|p| !raised_by_buyer(p, us)) {
            o["suggestion"] = json!({ "treatment": suggest_treatment(p), "category": suggest_category(p) });
            let data = choices.purchase(p);
            o["totals_match"] = json!(reconcile(p, &data).is_ok());
            let lines = data.parts();
            o["preview"] = json!(
                lines
                    .iter()
                    .map(|l| json!({ "description": l.description, "category": l.category,
                "treatment": l.treatment, "net_amount": l.net_amount, "vat_amount": l.vat_amount }))
                    .collect::<Vec<_>>()
            );
        }
        o
    }
}

/// SQL: the purchase booked from document `i` was deleted. The document can be booked again, until it is restored.
macro_rules! freed {
    () => {
        "(i.status = 'converted' AND i.expense_id IS NOT NULL \
          AND NOT EXISTS (SELECT 1 FROM expenses x WHERE x.id = i.expense_id AND x.deleted_at IS NULL))"
    };
}

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    let mut all = load_kept(st, ctx).await?;
    let there: std::collections::HashSet<Uuid> = all.iter().filter(|s| s.status != "dismissed").map(|s| s.id).collect();
    all.retain(|s| s.doc.uploaded.is_none_or(|by| !there.contains(&by)));
    Ok(all)
}

/// Every document kept, with the notices an upload stands in for (`InboundDoc::uploaded`).
async fn load_kept(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    open_pending(st, ctx).await?;
    let rows = sqlx::query(concat!(
        "SELECT id, source, CASE WHEN ",
        freed!(),
        " THEN 'ready' ELSE status END AS status, CASE WHEN ",
        freed!(),
        " THEN NULL ELSE expense_id END AS expense_id, expense_id AS booked, received_at, data FROM inbound_invoices i \
         WHERE company_id = $1 AND data IS NOT NULL ORDER BY received_at DESC",
    ))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let (id, status, data): (Uuid, String, Vec<u8>) = (r.get("id"), r.get("status"), r.get("data"));
        let doc = open_doc::<InboundDoc>(&ctx.dek, "inbound_invoices", id, &data)?;
        let stale = doc.stale(&status);
        let mut doc = doc.refresh(&status);
        // Kept as read now, so it is read once: unless it was booked, dismissed or changed meanwhile.
        if stale && !doc.stale(&status) {
            sqlx::query(
                "UPDATE inbound_invoices SET data = $3 WHERE id = $1 AND company_id = $2 AND status = 'ready' \
                 AND data = $4",
            )
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
            .bind(&data)
            .execute(&st.db)
            .await?;
        }
        if status == "ready" {
            doc.earlier.extend(r.get::<Option<Uuid>, _>("booked"));
        }
        out.push(Stored {
            id,
            source: r.get("source"),
            status,
            expense_id: r.get("expense_id"),
            received_at: r.get("received_at"),
            doc,
        });
    }
    Ok(out)
}

/// A restored purchase has the received document it was booked from again; `409` when another living one has it by now
/// (`expenses::ensure_gone`).
pub(crate) async fn give_back(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, expense: Uuid) -> AppResult<()> {
    let rows: Vec<(Uuid, Option<Uuid>, Vec<u8>)> = sqlx::query_as(
        "SELECT id, expense_id, data FROM inbound_invoices WHERE company_id = $1 AND expense_id IS NOT NULL AND data IS NOT NULL",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    for (id, booked, data) in rows {
        let doc: InboundDoc = open_doc(&ctx.dek, "inbound_invoices", id, &data)?;
        if booked != Some(expense) && !doc.earlier.contains(&expense) {
            continue;
        }
        // Read again under its lock: a conversion under way holds it.
        let (booked, data): (Option<Uuid>, Vec<u8>) =
            sqlx::query_as("SELECT expense_id, data FROM inbound_invoices WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        let mut doc: InboundDoc = open_doc(&ctx.dek, "inbound_invoices", id, &data)?;
        let other = booked.filter(|o| *o != expense);
        expenses::ensure_gone(tx, ctx, other).await?;
        doc.earlier.retain(|e| *e != expense);
        doc.earlier.extend(other);
        sqlx::query(
            "UPDATE inbound_invoices SET status = 'converted', expense_id = $2, data = $3, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(expense)
        .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Whether the document a member uploaded for a notice (`InboundDoc::uploaded`) is still there.
async fn stands_in(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, by: Option<Uuid>) -> AppResult<bool> {
    let Some(by) = by else { return Ok(false) };
    let there =
        "SELECT EXISTS (SELECT 1 FROM inbound_invoices WHERE id = $1 AND company_id = $2 AND status <> 'dismissed')";
    Ok(sqlx::query_scalar(there).bind(by).bind(ctx.id).fetch_one(db).await?)
}

async fn with_duplicates(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Vec<Stored>, Vec<expenses::StoredExpense>)> {
    let mut docs = load_all(st, ctx).await?;
    let expenses = expenses::load_range(st, ctx, None, None).await?;
    // Earlier delivery evidence can arrive after posting. Keep the booked period intact.
    let booked: std::collections::HashMap<_, _> =
        expenses.iter().filter_map(|e| Some((e.id, v::parse_date(e.data.received_on.as_deref()?)?))).collect();
    for doc in &mut docs {
        if let Some(day) = doc.expense_id.and_then(|id| booked.get(&id))
            && let Some(p) = &mut doc.doc.parsed
            && doc.received_at.to_offset(time::macros::offset!(+4)).date() < *day
            && v::parse_date(&p.issue_date).is_some_and(|issue| issue < *day)
        {
            p.checks.push("earlier_receipt".into());
        }
    }
    Ok((docs, expenses))
}

fn inbox_aad(cid: Uuid) -> Vec<u8> {
    format!("inboxes:{cid}").into_bytes()
}

fn sealed_aad(cid: Uuid, id: Uuid) -> Vec<u8> {
    format!("inbound-sealed:{cid}:{id}").into_bytes()
}

/// Opens deliveries sealed to the inbox key and re-encrypts them with the company key.
async fn open_pending(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let rows = sqlx::query("SELECT id, sealed FROM inbound_invoices WHERE company_id = $1 AND sealed IS NOT NULL")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let enc: Vec<u8> = sqlx::query_scalar("SELECT secret_enc FROM inboxes WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| AppError::internal("sealed deliveries without an inbox key"))?;
    let secret = crypto::decrypt_key(&ctx.dek, &inbox_aad(ctx.id), &enc)?;
    let mut tx = ctx.begin(&st.db).await?;
    for r in &rows {
        let id: Uuid = r.get("id");
        let plain = crypto::open_sealed(&secret, &sealed_aad(ctx.id, id), r.get::<Vec<u8>, _>("sealed").as_slice())?;
        let doc = InboundDoc::new(String::from_utf8_lossy(&plain).into_owned(), None);
        // Still sealed: another request may have opened it (and someone converted it) since the read above.
        sqlx::query(
            "UPDATE inbound_invoices SET data = $3, sealed = NULL, status = $4, updated_at = now() \
             WHERE id = $1 AND company_id = $2 AND sealed IS NOT NULL",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
        .bind(doc.status())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(rows.len())
}

/// An invoice a supplier sent in its portal, against one of its orders: stored like a delivery to the inbox
/// (`source` "supplier"), in the caller's transaction.
pub(crate) async fn insert_from_supplier(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    xml: String,
    filename: Option<String>,
    po: Option<Uuid>,
) -> AppResult<Uuid> {
    let doc = InboundDoc { purchase_order_id: po, ..InboundDoc::new(xml, filename) };
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO inbound_invoices (id, company_id, source, status, data) VALUES ($1, $2, 'supplier', $3, $4)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(doc.status())
    .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
    .execute(db)
    .await?;
    Ok(id)
}

/// An e-invoice XML that arrived as an email attachment in the bills mailbox (`source` "email"): a copy, not a delivery
/// through the e-invoicing network (Ministerial Decision 243/2025: e-invoices are exchanged through accredited
/// providers), stored like an upload in the caller's transaction with who sent it.
pub(crate) async fn insert_from_mailbox(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    xml: String,
    filename: Option<String>,
    sender: String,
) -> AppResult<Uuid> {
    let doc = InboundDoc { sender: Some(sender), ..InboundDoc::new(xml, filename) };
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO inbound_invoices (id, company_id, source, status, data) VALUES ($1, $2, 'email', $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(doc.status())
        .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
        .execute(db)
        .await?;
    Ok(id)
}

pub(crate) async fn mirror(
    st: &AppState,
    ctx: &CompanyCtx,
    seller: Uuid,
    sale: &crate::invoices::Stored,
) -> AppResult<Value> {
    let number = sale.number.as_deref().ok_or_else(AppError::not_found)?;
    let xml = crate::pint_ae::to_xml(number, &sale.doc)?;
    if xml.len() > XML_MAX {
        return Err(AppError::field("xml", "too_large"));
    }
    let mut doc = InboundDoc::new(xml, Some(format!("intercompany-{}.xml", sale.id)));
    doc.intercompany = Some((seller, sale.id));
    let p = doc.parsed.as_ref().ok_or_else(|| AppError::field("invoice", "invalid"))?;
    let (all, expenses) = with_duplicates(st, ctx).await?;
    if expenses.iter().any(|e| expenses::same_document(document_of(p), expenses::document_of(&e.data)))
        || all.iter().any(|x| x.status != "dismissed" && x.doc.parsed.as_ref().is_some_and(|q| same_inbound(p, q)))
    {
        return Err(AppError::conflict("already_mirrored", "This purchase is already in the buyer's records"));
    }
    let us = Us::load(st, ctx).await?;
    let draft = store_doc(st, ctx, doc, None).await?;
    Ok(draft.detail(None, &us))
}

pub(crate) async fn mirrored(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Uuid)>> {
    Ok(load_all(st, ctx)
        .await?
        .iter()
        .filter(|x| x.status == "ready")
        .filter_map(|x| x.doc.intercompany.map(|(_, id)| (id, x.id)))
        .collect())
}

/// `notice`: the provider's document this is the XML of, as a member says, which could not be brought in. A readable one is
/// shown in its place, received when the notice was, until it is dismissed or the provider gives another one.
async fn store_doc(st: &AppState, ctx: &CompanyCtx, doc: InboundDoc, notice: Option<Uuid>) -> AppResult<Stored> {
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let mut first: Option<time::OffsetDateTime> = None;
    if let Some(notice) = notice.filter(|_| doc.parsed.is_some()) {
        let row = sqlx::query(
            "SELECT received_at, data FROM inbound_invoices WHERE id = $1 AND company_id = $2 AND source = 'asp' \
             AND status = 'invalid' AND data IS NOT NULL FOR UPDATE",
        )
        .bind(notice)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::field("notice", "invalid"))?;
        let was: InboundDoc = open_doc(&ctx.dek, "inbound_invoices", notice, &row.get::<Vec<u8>, _>("data"))?;
        if !was.xml.is_empty() || stands_in(&mut tx, ctx, was.uploaded).await? {
            return Err(AppError::field("notice", "invalid"));
        }
        first = Some(row.get("received_at"));
        let now = InboundDoc { uploaded: Some(id), ..was };
        sqlx::query("UPDATE inbound_invoices SET data = $2 WHERE id = $1")
            .bind(notice)
            .bind(seal_doc(&ctx.dek, "inbound_invoices", notice, &now))
            .execute(&mut *tx)
            .await?;
    }
    let received_at: time::OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO inbound_invoices (id, company_id, source, status, data, received_at) \
         VALUES ($1, $2, 'upload', $3, $4, coalesce($5, now())) RETURNING received_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(doc.status())
    .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
    .bind(first)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "inbound.uploaded", json!({ "inbound_id": id })).await;
    Ok(Stored { id, source: "upload".into(), status: doc.status().into(), expense_id: None, received_at, doc })
}

/// Received e-invoices the provider holds (docs/INBOUND.md "From the provider"): stored once each, by the provider's
/// reference. Additional references for the same sender and UUID (or identical XML) stay on that copy. The automation run fetches when Settings → E-invoicing says so (`automate`), "Fetch now" any time.
pub async fn fetch(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let settings = crate::company::load_asp(st, ctx).await?;
    if ["none", "sandbox"].contains(&settings.provider.as_str()) {
        return Err(AppError::conflict("conflict", "No e-invoicing provider to receive from (Settings → E-invoicing)"));
    }
    let Some(lease) = crate::try_lock(&st.db, &format!("einvoices-in:{}", ctx.id)).await? else {
        return Err(AppError::conflict("busy", "Received e-invoices are being fetched right now"));
    };
    let out = fetch_held(st, ctx, &settings).await;
    // What this fetch could not bring in, for the page and the bell (`last_problem`): kept until one brings in all.
    let problem = match &out {
        Ok(v) => v["incomplete"].as_u64().filter(|n| *n > 0).map(|n| json!({ "incomplete": n })),
        Err(AppError::Api { code: "company_changed", .. }) => None,
        Err(AppError::Api { code, .. }) => Some(json!({ "error": code })),
        Err(_) => Some(json!({ "error": "internal" })),
    };
    let problem = problem.map(|mut p| {
        p["at"] = json!(rfc3339(time::OffsetDateTime::now_utc()));
        p
    });
    let kept = sqlx::query("UPDATE companies SET einvoice_inbound_problem = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(problem)
        .execute(&st.db)
        .await;
    lease.release().await;
    kept?;
    out
}

/// The bell's notice of documents the provider no longer lists that never came (`LEFT`), for members who see Purchases:
/// until each is uploaded or dismissed.
pub(crate) async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    if ctx.role < Role::Viewer || !ctx.reaches(crate::access::Area::Purchases, false) {
        return Ok(Vec::new());
    }
    let rows: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id, data FROM inbound_invoices WHERE company_id = $1 AND source = 'asp' AND status = 'invalid' \
         AND data IS NOT NULL ORDER BY id",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut left = Vec::new();
    for (id, data) in rows {
        let doc: InboundDoc = open_doc(&ctx.dek, "inbound_invoices", id, &data)?;
        let said = doc.error.is_some_and(|e| e.starts_with(LEFT));
        if said && !stands_in(&mut *st.db.acquire().await?, ctx, doc.uploaded).await? {
            left.push(id);
        }
    }
    let Some(last) = left.last() else { return Ok(Vec::new()) };
    Ok(vec![json!({
        "code": "einvoice_in_left", "key": format!("einvoice_in_left:{last}"), "tone": "warn", "n": left.len(),
        "date": crate::invoices::today().to_string(), "href": format!("/c/{}/purchases?open={last}", ctx.id),
    })])
}

/// What the last fetch from the provider could not bring in: `{error, at}` when it failed, `{incomplete, at}`
/// when documents came without their XML or reference; `null` when it brought in everything.
pub(crate) async fn last_problem(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let problem: Option<Value> = sqlx::query_scalar("SELECT einvoice_inbound_problem FROM companies WHERE id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    Ok(json!(problem))
}

async fn last_fetch(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "problem": last_problem(&st, &ctx).await? })))
}

/// The automation step (`registry::automate`): `fetch` when the company asked for it. A provider that does not answer
/// leaves the run going: the documents come next time.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let settings = crate::company::load_asp(st, ctx).await?;
    if !settings.fetch_inbound || ["none", "sandbox"].contains(&settings.provider.as_str()) {
        return Ok(json!({ "fetched": 0 }));
    }
    match fetch(st, ctx).await {
        Ok(v) => Ok(v),
        Err(AppError::Api { code, .. }) => {
            tracing::info!("received e-invoices not fetched for {}: {code}", ctx.id);
            Ok(json!({ "fetched": 0, "error": code }))
        }
        Err(e) => Err(e),
    }
}

async fn fetch_held(st: &AppState, ctx: &CompanyCtx, settings: &crate::company::AspSettings) -> AppResult<Value> {
    let all = load_kept(st, ctx).await?;
    // The existing unique index covers the scoped reference. Unscoped legacy
    // references are learned again by sender/UUID (or identical XML).
    use crate::asp::feed;
    let prefix = feed(settings);
    let awaited: Vec<Uuid> = all.iter().filter(|s| s.doc.awaited()).map(|s| s.id).collect();
    let known: std::collections::HashSet<String> =
        sqlx::query_scalar("SELECT unnest(array_append(asp_aliases, asp_ref)) FROM inbound_invoices WHERE company_id = $1 AND asp_ref IS NOT NULL AND id <> ALL($2)")
            .bind(ctx.id)
            .bind(&awaited)
            .fetch_all(&st.db)
            .await?
            .into_iter()
            .filter_map(|s:String|s.strip_prefix(&prefix).map(str::to_owned))
            .collect();
    let (cursor, enc): (Option<String>, Vec<u8>) =
        sqlx::query_as("SELECT einvoice_inbound_cursor, asp_enc FROM companies WHERE id = $1")
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    let changed = || AppError::conflict("company_changed", "The provider changed. Fetch again");
    if feed(&open_doc(&ctx.dek, "companies-asp", ctx.id, &enc)?) != prefix {
        return Err(changed());
    }
    let tin = ctx.profile(&st.db).await?.tin;
    let crate::asp::Inbox { docs, next, complete } =
        match crate::asp::incoming(st, settings, tin.as_deref(), cursor.as_deref(), &known).await {
            Ok(x) => x,
            Err(AppError::Api { code: "asp_cursor", .. }) => {
                // The provider's feed starts over: documents stored already are skipped by their reference.
                sqlx::query("UPDATE companies SET einvoice_inbound_cursor = NULL WHERE id = $1 AND asp_enc=$2")
                    .bind(ctx.id)
                    .bind(&enc)
                    .execute(&st.db)
                    .await?;
                return Ok(json!({ "fetched": 0, "restarted": true }));
            }
            Err(e) => return Err(e),
        };
    // Dismissed and uploaded again, the one that stands is the document.
    let (gone, kept): (Vec<&Stored>, Vec<&Stored>) = all.iter().partition(|s| s.status == "dismissed");
    let mut seen: std::collections::HashMap<_, _> =
        gone.into_iter().chain(kept).map(|s| (s.doc.identity(), s.id)).collect();
    let mut tx = ctx.begin(&st.db).await?;
    let (mut stored, mut incomplete) = (0, 0);
    let listed: std::collections::HashSet<String> = docs.iter().map(|d| format!("{prefix}{}", d.asp_ref)).collect();
    leave_unlisted(&mut tx, ctx, &awaited, &listed, &prefix, complete).await?;
    let there = |by: &Uuid| all.iter().any(|s| s.id == *by && s.status != "dismissed");
    for d in docs {
        let scoped = format!("{prefix}{}", d.asp_ref);
        // Not brought in (`asp::NotBrought`): recorded by the provider's reference with the reason. A too large one is
        // known from then on.
        let xml = match d.xml {
            Ok(xml) => xml,
            Err(why) => {
                use crate::asp::NotBrought::{Left, Missing, TooLarge};
                let missing = matches!(why, Missing(_));
                if d.asp_ref.is_empty() {
                    incomplete += 1;
                    continue; // nothing to list it by: only counted
                }
                let reference = format!("(reference {})", d.asp_ref);
                let error = match why {
                    Missing(None) => format!("{NO_XML} {reference}. It is asked for again at every fetch."),
                    Missing(Some(code)) => {
                        format!("{HTTP_ERROR} {code} for it {reference}. It is asked for again at every fetch.")
                    }
                    Left => left(&d.asp_ref),
                    TooLarge => format!(
                        "Not brought in: the provider's copy is larger than {} MB or not UTF-8 text. Open it at the \
                         provider {reference}.",
                        crate::asp::INBOX_XML_MAX / (1024 * 1024),
                    ),
                };
                let mut doc = InboundDoc {
                    error: Some(error),
                    filename: Some(d.asp_ref.clone()),
                    listed: !complete,
                    ..Default::default()
                };
                // Its notice from an earlier fetch says what holds now.
                let notice: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
                    "SELECT id, data FROM inbound_invoices WHERE company_id = $1 AND asp_ref = $2 AND id = ANY($3) FOR UPDATE",
                )
                .bind(ctx.id)
                .bind(&scoped)
                .bind(&awaited)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some((id, was)) = notice {
                    doc.uploaded = open_doc::<InboundDoc>(&ctx.dek, "inbound_invoices", id, &was)?.uploaded;
                    // A member uploaded it: nothing is missing.
                    incomplete += u32::from(missing && !doc.uploaded.as_ref().is_some_and(there));
                    sqlx::query("UPDATE inbound_invoices SET data = $2 WHERE id = $1")
                        .bind(id)
                        .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
                        .execute(&mut *tx)
                        .await?;
                    continue;
                }
                incomplete += u32::from(missing);
                let new = insert_fetched(&mut tx, ctx, &doc, &scoped, d.received_at).await?.is_some();
                stored += u32::from(new && why == TooLarge);
                continue;
            }
        };
        // The document takes the place of its notice and was received when that first came, at the latest: its input tax
        // counts from then.
        let mut received = d.received_at;
        let doc = InboundDoc::new(xml, None);
        let identity = doc.identity();
        if !awaited.is_empty() {
            let notice: Option<(Uuid, time::OffsetDateTime, Vec<u8>)> = sqlx::query_as(
                "DELETE FROM inbound_invoices WHERE company_id = $1 AND asp_ref = $2 AND id = ANY($3) \
                 RETURNING id, received_at, data",
            )
            .bind(ctx.id)
            .bind(&scoped)
            .bind(&awaited)
            .fetch_optional(&mut *tx)
            .await?;
            received = received.into_iter().chain(notice.as_ref().map(|n| n.1)).min();
            // Another document was uploaded as this one: that one came on the day it was uploaded, unless the provider
            // gave it meanwhile with a day of its own.
            if let Some((id, _, was)) = notice
                && let Some(by) = open_doc::<InboundDoc>(&ctx.dek, "inbound_invoices", id, &was)?.uploaded
                && seen.get(&identity) != Some(&by)
            {
                sqlx::query(
                    "UPDATE inbound_invoices SET received_at = updated_at WHERE id = $1 AND company_id = $2 \
                     AND status = 'ready' AND asp_ref IS NULL",
                )
                .bind(by)
                .bind(ctx.id)
                .execute(&mut *tx)
                .await?;
            }
        }
        if let Some(same) = seen.get(&identity) {
            sqlx::query(
                "UPDATE inbound_invoices SET asp_ref = coalesce(asp_ref, $3), received_at = LEAST(received_at, $4), \
                 asp_aliases = CASE WHEN asp_ref IS NULL THEN asp_aliases ELSE array_append(asp_aliases, $3) END \
                 WHERE id = $1 AND company_id = $2",
            )
            .bind(same)
            .bind(ctx.id)
            .bind(&scoped)
            .bind(received)
            .execute(&mut *tx)
            .await?;
            continue;
        }
        if let Some(id) = insert_fetched(&mut tx, ctx, &doc, &scoped, received).await? {
            stored += 1;
            seen.insert(identity, id);
        }
    }
    if sqlx::query("UPDATE companies SET einvoice_inbound_cursor = $2 WHERE id = $1 AND asp_enc=$3")
        .bind(ctx.id)
        .bind(next) // A completed A-Cube scan starts at page one next time.
        .bind(&enc)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 0
    {
        return Err(changed());
    }
    tx.commit().await?;
    if stored > 0 {
        ctx.audit(&st.db, "inbound.fetched", json!({ "count": stored })).await;
    }
    Ok(json!({ "fetched": stored, "incomplete": incomplete }))
}

/// What the notice of a document says that nothing asks for any more.
fn left(asp_ref: &str) -> String {
    format!("{LEFT} (reference {asp_ref}): upload its XML here, or ask your provider for it.")
}

/// Notices (`awaited`) that still say their document is asked for, although nothing asks for it any more: another provider's,
/// and, once the list was read to its end (`complete`; a long one takes several fetches), those the list named nowhere
/// (`listed`: now, `InboundDoc::listed`: in an earlier fetch of the same reading).
async fn leave_unlisted(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    awaited: &[Uuid],
    listed: &std::collections::HashSet<String>,
    prefix: &str,
    complete: bool,
) -> AppResult<()> {
    let rows: Vec<(Uuid, String, Vec<u8>)> = sqlx::query_as(
        "SELECT id, asp_ref, data FROM inbound_invoices WHERE company_id = $1 AND id = ANY($2) AND status = 'invalid' \
         AND asp_ref IS NOT NULL ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(awaited)
    .fetch_all(&mut *tx)
    .await?;
    for (id, asp_ref, data) in rows {
        let was: InboundDoc = open_doc(&ctx.dek, "inbound_invoices", id, &data)?;
        let gone = was.error.as_deref().is_some_and(|e| e.starts_with(LEFT));
        if gone || listed.contains(&asp_ref) || (asp_ref.starts_with(prefix) && !complete) {
            continue; // said already, or said again below
        }
        let doc = if was.listed && asp_ref.starts_with(prefix) {
            InboundDoc { listed: false, ..was } // the next reading starts from the front
        } else {
            InboundDoc { error: Some(left(was.filename.as_deref().unwrap_or_default())), listed: false, ..was }
        };
        sqlx::query("UPDATE inbound_invoices SET data = $2 WHERE id = $1")
            .bind(id)
            .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// A document fetched from the provider, stored once by its reference there: its id, `None` when it was already.
async fn insert_fetched(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    doc: &InboundDoc,
    asp_ref: &str,
    received_at: Option<time::OffsetDateTime>,
) -> AppResult<Option<Uuid>> {
    let id = Uuid::now_v7();
    let done = sqlx::query(
        "INSERT INTO inbound_invoices (id, company_id, source, status, data, asp_ref, received_at) \
         VALUES ($1, $2, 'asp', $3, $4, $5, coalesce($6, now())) \
         ON CONFLICT (company_id, asp_ref) WHERE asp_ref IS NOT NULL DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(doc.status())
    .bind(seal_doc(&ctx.dek, "inbound_invoices", id, doc))
    .bind(asp_ref)
    .bind(received_at)
    .execute(&mut *tx)
    .await?;
    Ok((done.rows_affected() > 0).then_some(id))
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct ConvertIn {
    category: Option<String>,
    treatment: Option<String>,
    exchange_rate: Option<Decimal>,
    recoverable_percent: Option<Decimal>,
    allow_duplicate: bool,
    advance_id: Option<Uuid>,
    /// The open purchase order this invoice bills (see `purchasing::match_for`).
    purchase_order_id: Option<Uuid>,
    /// The expected bill (a recurring bill's, `expenses::expected_for`) this invoice is: it goes to the trash as the
    /// invoice is booked, so the cost and its VAT are there once.
    replaces: Option<Uuid>,
    /// The version of that bill the person was shown; needed with `kept`, which was read from it.
    replaces_updated_at: Option<String>,
    /// What it takes over from that bill, as the person left it; absent: all the person had confirmed about the bill.
    kept: Option<Kept>,
    /// Goods booked as imported: "reverse_charge" (default) or "suspended", and their value for customs in the
    /// document's currency (`imported`).
    customs: Option<String>,
    import_value: Option<Decimal>,
    /// The currency of a document that names none or whose amounts are in another (`currency_unsure`).
    currency: Option<String>,
    /// Why it is booked although a blocking check failed (`BLOCKING`): a person's decision, kept in the notes.
    confirm: Option<String>,
}

impl ConvertIn {
    /// The choices themselves, before they are worked with.
    fn check(&self) -> AppResult<()> {
        let mut e = v::Errors::default();
        e.opt_text("confirm", &self.confirm, 500);
        e.opt("currency", &self.currency, |c| v::is_currency(&c.trim().to_ascii_uppercase()), "invalid");
        if self.exchange_rate.is_some_and(|r| exchange_rate_ok(r).is_none()) {
            e.add("exchange_rate", "out_of_range");
        }
        if let Some(r) = self.recoverable_percent {
            e.decimal("recoverable_percent", r, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
        }
        let goods = self.treatment.as_deref() == Some("import_goods");
        // VAT paid at customs is not the supplier's: `imported`.
        if self.customs.as_deref().is_some_and(|c| !goods || !["reverse_charge", "suspended"].contains(&c)) {
            e.add("customs", "invalid");
        }
        if let Some(value) = self.import_value {
            e.decimal("import_value", value, Decimal::ZERO, Decimal::from(1_000_000_000), 2);
            if !goods {
                e.add("import_value", "invalid");
            }
        }
        e.finish()
    }

    /// The purchase of `p` with these choices.
    fn purchase(&self, p: &Parsed) -> ExpenseData {
        let (treatment, category) = (self.treatment.clone(), self.category.clone());
        let mut data = expense_from(p, treatment, category, self.recoverable_percent, self.exchange_rate);
        imported(&mut data, self.customs.as_deref(), self.import_value);
        data
    }
}

/// What a person had confirmed about an expected bill that is not in the supplier's document: the period its cost covers,
/// where the cost belongs and how it counts for tax. The document that takes the bill's place takes it over (`replaces`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Kept {
    service_start: Option<String>,
    service_end: Option<String>,
    project_id: Option<Uuid>,
    dims: crate::dimensions::Dims,
    private_percent: Decimal,
    connected_person: bool,
    intended_payment_method: Option<String>,
    custom_fields: crate::custom_fields::Values,
    /// One for every line of the document, or one for all of them.
    lines: Vec<KeptLine>,
}

/// `None`: as the document's line suggests.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct KeptLine {
    category: Option<String>,
    account: Option<String>,
    project_id: Option<Uuid>,
    dims: crate::dimensions::Dims,
    deductibility: Option<String>,
    attribution: Option<String>,
    recoverable_percent: Option<Decimal>,
    employee_benefit: Option<expenses::EmployeeBenefit>,
}

impl Kept {
    /// Of the bill `old`, for a document of `lines` lines (its rounding aside): line by line when both have as many,
    /// else what all lines of the bill agree on.
    fn of(old: &ExpenseData, lines: usize) -> Self {
        let line = |l: expenses::PurchaseLine| {
            let taxed =
                ExpenseData { treatment: l.treatment.clone(), customs: l.customs.clone(), ..Default::default() };
            KeptLine {
                category: Some(l.category),
                account: l.account,
                project_id: l.project_id,
                dims: l.dims,
                deductibility: l.deductibility,
                attribution: Some(l.attribution),
                recoverable_percent: taxed.claims_vat().then_some(l.recoverable_percent),
                employee_benefit: l.employee_benefit,
            }
        };
        let mut all: Vec<KeptLine> = old.as_lines().into_iter().map(line).collect();
        if all.len() != lines
            && let Some(mut one) = all.first().cloned()
        {
            for l in &all[1..] {
                one.category = one.category.filter(|x| Some(x) == l.category.as_ref());
                one.account = one.account.filter(|x| Some(x) == l.account.as_ref());
                one.project_id = one.project_id.filter(|x| Some(*x) == l.project_id);
                one.deductibility = one.deductibility.filter(|x| Some(x) == l.deductibility.as_ref());
                one.attribution = one.attribution.filter(|x| Some(x) == l.attribution.as_ref());
                one.recoverable_percent = one.recoverable_percent.filter(|x| Some(*x) == l.recoverable_percent);
                one.employee_benefit = one.employee_benefit.filter(|x| Some(x) == l.employee_benefit.as_ref());
                if one.dims != l.dims {
                    one.dims.clear();
                }
            }
            all = vec![one];
        }
        Self {
            service_start: old.service_start.clone(),
            service_end: old.service_end.clone(),
            project_id: old.project_id,
            dims: old.dims.clone(),
            private_percent: old.private_percent,
            connected_person: old.connected_person,
            intended_payment_method: old.intended_payment_method.clone(),
            custom_fields: old.custom_fields.clone(),
            lines: all,
        }
    }

    /// Lays it over the purchase `data` of `p`; a category or share chosen for the document (`opts`) stands.
    fn apply(self, data: &mut ExpenseData, p: &Parsed, opts: &ConvertIn) -> AppResult<()> {
        let mut lines = data.as_lines();
        let own = own_lines(lines.len(), p);
        if ![0, 1, own].contains(&self.lines.len()) {
            return Err(AppError::field("kept.lines", "invalid"));
        }
        let one = self.lines.len() == 1;
        for (i, l) in lines.iter_mut().enumerate() {
            let Some(k) = self.lines.get(if one { 0 } else { i }).cloned() else { continue };
            if let Some(c) = k.category.filter(|_| opts.category.is_none()) {
                l.category = c;
            }
            (l.account, l.project_id, l.dims) = (k.account, k.project_id, k.dims);
            (l.deductibility, l.employee_benefit) = (k.deductibility, k.employee_benefit);
            if let Some(a) = k.attribution {
                l.attribution = a;
            }
            if opts.recoverable_percent.is_none() {
                let usual = if expenses::usually_blocked(l) { Decimal::ZERO } else { Decimal::ONE_HUNDRED };
                l.recoverable_percent = k.recoverable_percent.unwrap_or(usual);
            }
        }
        data.lines = lines;
        (data.service_start, data.service_end) = (self.service_start, self.service_end);
        (data.project_id, data.dims) = (self.project_id, self.dims);
        (data.private_percent, data.connected_person) = (self.private_percent, self.connected_person);
        data.intended_payment_method = self.intended_payment_method;
        data.custom_fields = self.custom_fields;
        data.normalize();
        Ok(())
    }
}

/// The purchase lines of `p` that are its own: all but the rounding of the amount payable, the last one.
fn own_lines(lines: usize, p: &Parsed) -> usize {
    lines - usize::from(!round2(p.rounding).is_zero())
}

async fn convert(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    opts: ConvertIn,
) -> AppResult<(Stored, expenses::StoredExpense)> {
    ctx.require(Role::Accountant)?;
    opts.check()?;
    let (all, expenses_list) = with_duplicates(st, ctx).await?;
    let pos = all.iter().position(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let item = &all[pos];
    if item.status != "ready" {
        return Err(AppError::conflict(
            "not_ready",
            "Only a readable invoice that is not converted yet can become an expense",
        ));
    }
    let p = &item.doc.read_in(opts.currency.as_deref())?;
    if currency_unsure(p) {
        return Err(AppError::field("currency", "required"));
    }
    let us = Us::load(st, ctx).await?;
    if raised_by_buyer(p, &us) {
        return Err(AppError::conflict(
            "self_billed_by_buyer",
            "A customer raised this for you: it is booked as your sale",
        ));
    }
    let profiles = crate::suppliers::load_all(st, ctx).await?;
    let from = (p.supplier.trn.as_deref(), p.supplier.name.as_str());
    let mut po = if let Some(id) = opts.purchase_order_id {
        if p.kind != "invoice" || item.doc.purchase_order_id.is_some_and(|other| other != id) {
            return Err(AppError::field("purchase_order_id", "invalid"));
        }
        let (order, _) = crate::purchasing::match_for(st, ctx, &profiles, p, Some(id)).await?;
        Some(order.ok_or_else(|| AppError::field("purchase_order_id", "invalid"))?)
    } else {
        None
    };
    let mut blocked = blocking(&checks(p, &us));
    // A reason, not a blank: the person's decision is what the notes and the audit trail keep.
    let confirm = opts.confirm.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);
    if !blocked.is_empty() && confirm.is_none() {
        return Err(blocking_error(p, &blocked));
    }
    if !opts.allow_duplicate && item.duplicate(&all, &expenses_list).is_some() {
        return Err(AppError::conflict("duplicate", "This invoice looks like one that is already recorded"));
    }
    let mut data = opts.purchase(p);
    let old = match opts.replaces {
        Some(old) => match expenses::load_one(st, ctx, old).await {
            Ok(e) if e.approval.as_deref() == Some("expected") && e.data.received_from(&profiles, from).is_some() => {
                Some(e)
            }
            Ok(_) | Err(AppError::Api { code: "not_found", .. }) => {
                return Err(AppError::field("replaces", "invalid"));
            }
            Err(e) => return Err(e),
        },
        None => None,
    };
    let bill_changed =
        || AppError::conflict("expense_changed", "The expected bill was changed meanwhile; look at the invoice again");
    if let Some(old) = &old {
        let shown = v::version(&opts.replaces_updated_at)?;
        if opts.kept.is_some() && shown.is_none() {
            return Err(AppError::field("replaces_updated_at", "required"));
        }
        if shown.is_some_and(|x| x != old.updated_at) {
            return Err(bill_changed());
        }
        let kept = opts.kept.clone().unwrap_or_else(|| Kept::of(&old.data, own_lines(data.as_lines().len(), p)));
        kept.apply(&mut data, p, &opts)?;
        if data.custom_fields != old.data.custom_fields {
            crate::custom_fields::check(st, ctx, "expense", None, &mut data.custom_fields).await?;
        }
    }
    // Lines that do not add up to the supplier's totals (a rounding of its own, a treatment chosen here): booked as the
    // lines say only with an accountant's reason, kept in the notes and the audit trail like a failed check's.
    if reconcile(p, &data).is_err() {
        if confirm.is_none() {
            reconcile(p, &data)?;
        }
        blocked.push("totals_mismatch".into());
    }
    // Input tax is recovered from the day the tax invoice is received, and a credit note reduces it then (Decree-Law
    // Art. 55(1), 63(2)): the supplier's date stays, the received date decides the period and the lock (B039).
    let received = item.received_at.to_offset(time::macros::offset!(+4)).date();
    // Received on or before its own date (a document dated ahead): its date stands.
    data.received_on = v::parse_date(&data.date).filter(|d| received > *d).map(|_| received.to_string());
    if let Some(reason) = confirm.as_deref().filter(|_| !blocked.is_empty()) {
        let note = format!("Booked although checks failed ({}): {reason}", blocked.join(", "));
        data.notes = Some(data.notes.map_or(note.clone(), |n| format!("{n}\n{note}")));
    }
    data.normalize();
    let date = data.validate()?;
    // One commit for the expense and the converted mark, and only from `ready`: a retry or a second tab
    // gets a 409 and its expense is rolled back.
    // The order's lines it bills (B089): matched and checked line by line against what was ordered and received.
    let billing = match po.as_ref() {
        Some(po) => {
            let items = crate::items::load_items(st, ctx).await?;
            let lines: Vec<_> = p
                .lines
                .iter()
                .zip(line_items(&p.lines, &items))
                .map(|(l, i)| {
                    (l.order_line.clone(), i.map(|i| i.id), l.description.clone(), l.quantity, l.unit_price, l.net)
                })
                .collect();
            let (mut bill, mut unordered) = crate::purchasing::map_lines(&po.doc, &lines);
            for (i, a) in
                p.allowance_charges.iter().filter(|a| a.charge && round2(a.amount) > Decimal::ZERO).enumerate()
            {
                let net = round2(a.amount);
                if let Some(charge) = po.doc.match_charge(&bill, a.reason.as_deref(), net, lines.len() + i) {
                    bill.push(charge);
                } else {
                    unordered.push(net);
                }
            }
            let (_, positions) = purchase_parts(p);
            for b in &mut bill {
                b.purchase_line = b.purchase_line.map(|i| positions[i]);
            }
            Some(((bill, unordered), crate::purchasing::settings(st, ctx).await?.matching))
        }
        None => None,
    };
    let file = Some((item.doc.xml.as_bytes(), "application/xml"));
    let advance = if prepaid(p) {
        // apply_in refuses an advance a payment batch holds, under its lock.
        Some(opts.advance_id.ok_or_else(|| AppError::field("advance_id", "required"))?)
    } else {
        None
    };
    // Kept as it was read with the currency a person named, and with the deleted purchases booked from it before.
    let resolved = (!item.doc.earlier.is_empty() || item.doc.parsed.as_ref().is_some_and(currency_unsure))
        .then(|| InboundDoc { parsed: Some(p.clone()), ..item.doc.clone() });
    let (mut expense, mut tx) = expenses::insert_tx(st, ctx, data, date, file, opts.allow_duplicate).await?;
    if let Some(credit) = advance {
        let (after, pid) = expenses::apply_in(st, &mut tx, ctx, expense.id, credit, Some(p.prepaid), true).await?;
        ctx.audit_tx(
            &mut tx,
            "expense.credit_applied",
            json!({"expense_id":expense.id,"credit_id":credit,"payment_id":pid}),
        )
        .await?;
        expense = after;
    }
    // Locked by a statement of its own: the next one sees a purchase restored meanwhile (`give_back`).
    sqlx::query("SELECT 1 FROM inbound_invoices WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *tx).await?;
    let done = sqlx::query(concat!(
        "UPDATE inbound_invoices i SET status = 'converted', expense_id = $3, updated_at = now(), data = coalesce($5, data) \
         WHERE id = $1 AND company_id = $2 AND received_at = $4 AND (status = 'ready' OR ",
        freed!(),
        ")",
    ))
    .bind(id)
    .bind(ctx.id)
    .bind(expense.id)
    .bind(item.received_at)
    .bind(resolved.as_ref().map(|doc| seal_doc(&ctx.dek, "inbound_invoices", id, doc)))
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("not_ready", "This invoice was converted or dismissed meanwhile"));
    }
    if let Some(old) = old {
        // The version its details were taken from.
        let gone = sqlx::query(
            "UPDATE expenses SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 \
             AND approval = 'expected' AND deleted_at IS NULL AND updated_at = $4",
        )
        .bind(old.id)
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .bind(old.updated_at)
        .execute(&mut *tx)
        .await?;
        if gone.rows_affected() == 0 {
            return Err(bill_changed());
        }
        // Its schedule's history shows the bill that came instead.
        sqlx::query(
            "UPDATE recurring_runs SET invoice_id = $2 WHERE invoice_id = $1 \
             AND recurring_id IN (SELECT id FROM recurring WHERE company_id = $3)",
        )
        .bind(old.id)
        .bind(expense.id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    }
    // The purchase order it bills is marked in the same commit: billed meanwhile, nothing is recorded.
    let mut held = false;
    if let (Some(po), Some(((lines, unordered), matching))) = (po.as_mut(), billing) {
        held = crate::purchasing::claim_bill(st, &mut tx, ctx, po, &expense, lines, &unordered, &matching).await?;
    }
    let overridden = confirm.map(|_| blocked).filter(|b| !b.is_empty());
    let details =
        json!({ "inbound_id": id, "expense_id": expense.id, "overridden": overridden, "replaced": opts.replaces });
    ctx.audit_tx(&mut tx, "inbound.converted", details).await?;
    tx.commit().await?;
    expenses::inserted(st, ctx, &expense).await;
    if let Some(po) = &po {
        crate::purchasing::billed(st, ctx, po, &expense, held).await;
    }
    let mut item = all.into_iter().nth(pos).expect("position is valid");
    item.status = "converted".into();
    item.expense_id = Some(expense.id);
    item.doc = resolved.unwrap_or(item.doc);
    Ok((item, expense))
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/inbound", get(list).post(upload))
        .route("/api/companies/{cid}/inbound/{id}", get(read))
        .route("/api/companies/{cid}/inbound/{id}/xml", get(download))
        .route("/api/companies/{cid}/inbound/{id}/convert", post(post_convert))
        .route("/api/companies/{cid}/inbound/{id}/dismiss", post(dismiss))
        .route("/api/companies/{cid}/inbound/fetch", get(last_fetch).post(post_fetch))
        .route("/api/companies/{cid}/inbox", get(inbox_status).post(inbox_create).delete(inbox_delete))
}

pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/inbound/{token}", post(receive))
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    crate::supplier_portal::open_uploads(&st, &ctx).await?; // invoices suppliers sent in their portal
    let (all, exp) = with_duplicates(&st, &ctx).await?;
    let us = Us::load(&st, &ctx).await?;
    Ok(Json(all.iter().map(|s| s.summary(s.duplicate(&all, &exp), &us)).collect()))
}

// IBT-113 deducts an earlier payment even when nothing remains due (MoF guidelines §12.2).
fn prepaid(p: &Parsed) -> bool {
    p.kind == "invoice" && p.prepaid > Decimal::ZERO
}

/// The recorded advances of its supplier to choose from.
fn advances(
    out: &mut Value,
    expenses: &[expenses::StoredExpense],
    profiles: &[crate::suppliers::Profile],
    p: Option<&Parsed>,
) {
    if let Some(p) = p.filter(|p| prepaid(p) && out.get("preview").is_some()) {
        let eligible = expenses.iter().filter(|e| {
            e.booked()
                && e.data.category == "supplier_advance"
                && e.data.currency == p.currency
                && e.open_balance() >= p.prepaid
                && e.data.received_from(profiles, (p.supplier.trn.as_deref(), &p.supplier.name)).is_some()
        });
        out["advances"] = Value::Array(
            eligible
                .map(|e| {
                    json!({
                        "id": e.id, "date": e.data.date, "description": e.data.description,
                        "supplier_name": e.data.supplier_name, "balance": e.open_balance()
                    })
                })
                .collect(),
        );
    }
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    axum::extract::Query(choices): axum::extract::Query<ConvertIn>,
) -> AppResult<Json<Value>> {
    let (all, exp) = with_duplicates(&st, &ctx).await?;
    let s = all.iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let us = Us::load(&st, &ctx).await?;
    choices.check()?;
    let mut out = s.preview(s.duplicate(&all, &exp), &us, &choices);
    // What it matches depends on its currency: the one a person said, where it says none itself.
    let read = s.doc.read_in(choices.currency.as_deref()).ok().filter(|_| s.status == "ready");
    let profiles = crate::suppliers::load_all(&st, &ctx).await?;
    advances(&mut out, &exp, &profiles, read.as_ref());
    if s.status == "ready" {
        // The items are the sales area's: a member without it is not shown their names.
        if let Some(p) = s.doc.parsed.as_ref().filter(|_| ctx.reaches(crate::access::Area::Sales, false)) {
            let items = crate::items::load_items(&st, &ctx).await?;
            out["line_items"] = json!(
                line_items(&p.lines, &items)
                    .into_iter()
                    .map(|i| i.map(|i| json!({ "id": i.id, "name": i.data.name })))
                    .collect::<Vec<_>>()
            );
        }
    }
    if let Some(p) = read.as_ref().filter(|p| p.kind == "invoice") {
        let chosen = s.doc.purchase_order_id;
        let (suggestion, choices) = crate::purchasing::match_for(&st, &ctx, &profiles, p, chosen).await?;
        let summary = |po: crate::purchasing::Po| {
            json!({ "id": po.id, "number": po.number, "supplier_name": po.doc.input.supplier.name,
                    "total": po.doc.totals().total, "status": po.status })
        };
        out["purchase_order"] = json!(suggestion.map(summary));
        out["order_choices"] = json!(choices.into_iter().map(summary).collect::<Vec<_>>());
    }
    if let Some(p) = read.as_ref().filter(|p| p.kind == "invoice") {
        // The expected bill of a recurring schedule it most likely is (B090): converting it with `replaces` books it
        // in its place.
        let from = (p.supplier.trn.as_deref(), p.supplier.name.as_str());
        let expected = expenses::expected_for(&st, &ctx, &profiles, from, &p.currency, p.tax_exclusive).await?;
        out["expected_bill"] = json!(expected.map(|(e, sure)| {
            let d = &e.data;
            json!({ "id": e.id, "date": d.date, "description": d.description, "supplier_name": d.supplier_name,
                    "net_amount": d.net_amount, "currency": d.currency, "updated_at": rfc3339(e.updated_at),
                    // Several supplier profiles fit: a person says whether it is this one's.
                    "unsure": !sure,
                    // What converting it with `replaces` takes over (`Kept`), to be looked at first.
                    "kept": Kept::of(d, own_lines(choices.purchase(p).as_lines().len(), p)) })
        }));
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct UploadIn {
    xml: String,
    filename: Option<String>,
    /// The notice of a document the provider did not give, which this is the XML of ([`store_doc`]).
    notice: Option<Uuid>,
}

async fn upload(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<UploadIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    if req.xml.len() > XML_MAX {
        return Err(AppError::field("xml", "too_large"));
    }
    let filename = req.filename.as_deref().map(crate::files::base_name).filter(|f| !f.is_empty());
    let stored = store_doc(&st, &ctx, InboundDoc::new(req.xml, filename), req.notice).await?;
    let (all, exp) = with_duplicates(&st, &ctx).await?;
    let us = Us::load(&st, &ctx).await?;
    let mut out = stored.detail(stored.duplicate(&all, &exp), &us);
    let parsed = stored.doc.parsed.as_ref().filter(|_| stored.status == "ready");
    advances(&mut out, &exp, &crate::suppliers::load_all(&st, &ctx).await?, parsed);
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

async fn download(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let s = load_all(&st, &ctx).await?.into_iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let name = s
        .doc
        .parsed
        .as_ref()
        // The supplier's number, as a header-safe name: printable ASCII only.
        .map_or_else(
            || format!("{id}.xml"),
            |p| {
                let safe = |c: char| c.is_ascii_graphic() && !matches!(c, '"' | '/' | '\\');
                format!("{}.xml", p.number.chars().map(|c| if safe(c) { c } else { '_' }).collect::<String>())
            },
        );
    Ok((
        [
            (header::CONTENT_TYPE, "application/xml".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::CACHE_CONTROL, "private, no-store".into()),
        ],
        s.doc.xml,
    )
        .into_response())
}

async fn post_convert(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(opts): Input<ConvertIn>,
) -> AppResult<Json<Value>> {
    let us = Us::load(&st, &ctx).await?;
    let raised = load_all(&st, &ctx).await?.into_iter().find(|s| s.id == id).and_then(|s| s.doc.parsed);
    if raised.is_some_and(|p| raised_by_buyer(&p, &us)) {
        let (item, sale) = convert_sale(&st, &ctx, id, &opts).await?;
        let invoice = json!({ "id": sale.id, "number": sale.number, "kind": sale.kind });
        return Ok(Json(json!({ "inbound": item.detail(None, &us), "invoice": invoice })));
    }
    let (item, expense) = convert(&st, &ctx, id, opts).await?;
    Ok(Json(json!({ "inbound": item.detail(None, &us), "expense": expenses::to_json_for(&st, &ctx, &expense).await? })))
}

/// The XML of a received document (the e-invoice of a sale a customer raised for us: `einvoices::xml`).
pub async fn received_xml(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    let s = load_all(st, ctx).await?.into_iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
    Ok(s.doc.xml)
}

/// Books a tax invoice (389) or tax credit note (261) a customer raised for us under self-billing as our sale (or the
/// credit note of one): an issued document of our books in its own series (the buyer's number and TRN), with the
/// buyer's lines, discounts and charges, its customer the buyer, its e-invoice the XML received. Its totals must come
/// out of our VAT rules as the buyer stated them, the customer must exist, and the agreement must cover it unless a
/// person confirms with a reason (`BLOCKING`). Never sent: the buyer transmits it (MD 243/2025 Art. 9). One commit for
/// the sale and the converted mark; the number refuses the same document twice.
async fn convert_sale(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    opts: &ConvertIn,
) -> AppResult<(Stored, invoices::Stored)> {
    ctx.require(Role::Accountant)?;
    ctx.need(crate::access::Area::Sales, true)?;
    opts.check()?;
    let (all, expenses_list) = with_duplicates(st, ctx).await?;
    let pos = all.iter().position(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let item = &all[pos];
    if item.status != "ready" {
        return Err(AppError::conflict("not_ready", "Only a readable document that is not booked yet can be booked"));
    }
    let p = &item.doc.read_in(opts.currency.as_deref())?;
    if currency_unsure(p) {
        return Err(AppError::field("currency", "required"));
    }
    let us = Us::load(st, ctx).await?;
    let blocked = blocking(&checks(p, &us));
    let confirm = opts.confirm.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);
    if !blocked.is_empty() && confirm.is_none() {
        return Err(blocking_error(p, &blocked));
    }
    // Earlier stored numbers may have been shortened or suffixed with the group's TRN.
    // The full issuer number on a booked document still identifies that sale.
    let booked = all.iter().any(|s| {
        s.doc.invoice_id.is_some() && s.doc.parsed.as_ref().is_some_and(|q| p.number == q.number && same_inbound(p, q))
    });
    if booked || (!opts.allow_duplicate && item.duplicate(&all, &expenses_list).is_some()) {
        return Err(AppError::conflict("duplicate", "This document looks like one that is already recorded"));
    }
    let customer = us.customer(p).cloned().ok_or_else(|| {
        AppError::conflict("customer_missing", "Identify a single customer with the buyer's TIN or TRN, then book it")
    })?;
    let mut sale = invoices::received_sale(st, ctx, id, p, customer, opts.exchange_rate).await?;
    let mut doc = InboundDoc { parsed: Some(p.clone()), ..item.doc.clone() };
    doc.invoice_id = Some(sale.id);
    doc.confirmed = confirm.clone().filter(|_| !blocked.is_empty());
    let mut tx = ctx.begin(&st.db).await?;
    let stale = invoices::insert_received(st, &mut tx, ctx, &mut sale).await?;
    let done = sqlx::query(
        "UPDATE inbound_invoices SET status = 'converted', data = $3, updated_at = now() \
         WHERE id = $1 AND company_id = $2 AND status = 'ready'",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "inbound_invoices", id, &doc))
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("not_ready", "This document was booked or dismissed meanwhile"));
    }
    let overridden = confirm.map(|_| blocked).filter(|b| !b.is_empty());
    let details = json!({ "inbound_id": id, "invoice_id": sale.id, "overridden": overridden });
    ctx.audit_tx(&mut tx, "inbound.booked_as_sale", details).await?;
    tx.commit().await?;
    invoices::received_booked(st, ctx, &sale, stale).await;
    let mut item = all.into_iter().nth(pos).expect("position is valid");
    item.status = "converted".into();
    item.doc = doc;
    Ok((item, sale))
}

async fn post_fetch(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(fetch(&st, &ctx).await?))
}

async fn dismiss(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    open_pending(&st, &ctx).await?;
    let done = sqlx::query(concat!(
        "UPDATE inbound_invoices i SET status = 'dismissed', updated_at = now() WHERE id = $1 AND company_id = $2 \
         AND (status IN ('ready', 'invalid') OR ",
        freed!(),
        ")",
    ))
    .bind(id)
    .bind(ctx.id)
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "inbound.dismissed", json!({ "inbound_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

// --- The sealed inbox --------------------------------------------------------------------------

async fn inbox_status(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let created: Option<time::OffsetDateTime> =
        sqlx::query_scalar("SELECT created_at FROM inboxes WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    Ok(Json(json!({ "enabled": created.is_some(), "created_at": created.map(rfc3339) })))
}

/// Creates the inbox, or replaces its URL. The key pair is kept, so pending deliveries stay readable.
/// The URL is shown once; only its hash is stored.
async fn inbox_create(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let token = crypto::b64u(&crypto::random_bytes::<32>());
    let hash = crypto::sha256(token.as_bytes()).to_vec();
    let (secret, public) = crypto::keypair();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO inboxes (company_id, public_key, secret_enc, token_hash) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id) DO UPDATE SET token_hash = EXCLUDED.token_hash, created_at = now()",
    )
    .bind(ctx.id)
    .bind(public.to_vec())
    .bind(crypto::encrypt(&ctx.dek, &inbox_aad(ctx.id), secret.as_ref()))
    .bind(hash)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "inbound.inbox_url_created", json!({})).await;
    Ok(Json(json!({ "url": format!("{}/api/inbound/{token}", st.cfg.public_url.trim_end_matches('/')) })))
}

async fn inbox_delete(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    open_pending(&st, &ctx).await?; // nothing sealed may be left without its key
    let mut tx = crate::db::begin(&st.db).await?;
    // Deliveries hold the inbox `FOR KEY SHARE` while they store: once locked here, any that got the key
    // has stored its document, and later ones find no inbox.
    sqlx::query("SELECT 1 FROM inboxes WHERE company_id = $1 FOR UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    let sealed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM inbound_invoices WHERE company_id = $1 AND sealed IS NOT NULL)",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    if sealed {
        return Err(AppError::conflict("conflict", "A document arrived meanwhile, try again"));
    }
    sqlx::query("DELETE FROM inboxes WHERE company_id = $1").bind(ctx.id).execute(&mut *tx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "inbound.inbox_disabled", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Public delivery endpoint: no session, so the document is sealed to the inbox key immediately.
async fn receive(State(st): State<AppState>, Path(token): Path<String>, req: Request) -> AppResult<Response> {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let ip = auth::network(&auth::client_ip(req.headers(), peer, &st.cfg));
    st.guard.hit(&format!("inbox-ip:{ip}"), 120, 3600).await?;
    let row = sqlx::query("SELECT company_id, public_key FROM inboxes WHERE token_hash = $1")
        .bind(crypto::sha256(token.as_bytes()).to_vec())
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let company: Uuid = row.get("company_id");
    st.guard.hit(&format!("inbox:{company}"), 1000, 86_400).await?;
    let bytes = axum::body::to_bytes(req.into_body(), XML_MAX).await.map_err(|_| {
        let msg = format!("The document is larger than {} MB", XML_MAX / (1024 * 1024));
        AppError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", msg)
    })?;
    let xml = std::str::from_utf8(&bytes).map_err(|_| AppError::bad_request("The document is not UTF-8 text"))?;
    // Refuse anything that is not a UBL invoice before storing it; the content stays sealed.
    parse_ubl(xml).map_err(|e| AppError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_document", e))?;
    let public: [u8; 32] =
        row.get::<Vec<u8>, _>("public_key").try_into().map_err(|_| AppError::internal("bad inbox key"))?;
    let id = Uuid::now_v7();
    let mut tx = crate::db::begin(&st.db).await?;
    // The inbox (with this key) must still exist when the document is stored: see `inbox_delete`.
    sqlx::query("SELECT 1 FROM inboxes WHERE company_id = $1 AND public_key = $2 FOR KEY SHARE")
        .bind(company)
        .bind(public.as_slice())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    sqlx::query("INSERT INTO inbound_invoices (id, company_id, source, status, sealed) VALUES ($1, $2, 'inbox', 'received', $3)")
        .bind(id)
        .bind(company)
        .bind(crypto::seal(&public, &sealed_aad(company, id), &bytes)?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id, "status": "received" }))).into_response())
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_inbound_invoices",
        description: "Supplier e-invoices received or uploaded (PINT AE / UBL): number, supplier, total, status, arithmetic checks, duplicates.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || json!({ "type": "object", "properties": { "status": { "type": "string", "enum": ["ready", "invalid", "converted", "dismissed"] } }, "required": [] }),
    },
    Tool {
        name: "import_inbound_invoice",
        description: "Turn a received supplier e-invoice into an expense with the XML attached. It bills the open purchase order the invoice names; when `purchase_order_not_matched` is true, tell the user it was booked without one. VAT treatment and category are suggested unless given. When several documents have the number, `matches` lists them and nothing is booked: ask the user which one and give its id.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "invoice": { "type": "string", "description": "Inbound id or the supplier's invoice number" },
                    "category": { "type": "string", "enum": expenses::CATEGORIES },
                    "treatment": { "type": "string", "enum": expenses::TREATMENTS },
                    "import_value": { "type": "string", "description": "only with treatment import_goods: the goods' value for customs in the document's currency, when not the invoice's own amount" },
                    "customs": { "type": "string", "enum": ["reverse_charge", "suspended"], "description": "only with treatment import_goods: suspended for goods customs still holds (no VAT yet)" },
                    "currency": { "type": "string", "description": "only as the user said it, when the document names no currency or its amounts are in another one (`currency: required`)" }
                },
                "required": ["invoice"]
            })
        },
    },
];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "inbound_invoices.data",
        aad: "inbound_invoices",
        select: "SELECT id, data FROM inbound_invoices WHERE company_id = $1 AND data IS NOT NULL",
        update: "UPDATE inbound_invoices SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "inboxes.secret_enc",
        aad: "inboxes",
        select: "SELECT company_id AS id, secret_enc AS data FROM inboxes WHERE company_id = $1",
        update: "UPDATE inboxes SET secret_enc = $2 WHERE company_id = $1",
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    let tool = TOOLS.iter().find(|t| t.name == name)?;
    if let Err(e) = ctx.require(tool.min_role) {
        return Some(Err(e));
    }
    Some(run_tool(st, ctx, name, input).await)
}

async fn run_tool(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> AppResult<ToolOutput> {
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    match name {
        "list_inbound_invoices" => {
            let (all, exp) = with_duplicates(st, ctx).await?;
            let us = Us::load(st, ctx).await?;
            let want = s("status");
            let list: Vec<Value> = all
                .iter()
                .filter(|x| want.as_deref().is_none_or(|w| x.status == w))
                .take(50)
                .map(|x| x.summary(x.duplicate(&all, &exp), &us))
                .collect();
            Ok((json!({ "inbound_invoices": list }), None))
        }
        "import_inbound_invoice" => {
            let key = s("invoice").unwrap_or_default();
            let all = load_all(st, ctx).await?;
            let found = match named(&all, &key)?.as_slice() {
                [one] => *one,
                several => {
                    let us = Us::load(st, ctx).await?;
                    let matches: Vec<Value> = several.iter().take(20).map(|x| x.summary(None, &us)).collect();
                    let why = "Several received documents have this number: ask the user which one, then give its id";
                    return Ok((json!({ "error": "ambiguous", "message": why, "matches": matches }), None));
                }
            };
            // The order the supplier named is billed with it. A similar amount alone names none.
            let chosen = found.doc.purchase_order_id;
            let read = found.doc.read_in(s("currency").as_deref()).ok();
            let named = read.as_ref().filter(|p| {
                found.status == "ready"
                    && p.kind == "invoice"
                    && (chosen.is_some() || crate::purchasing::order_reference(p).is_some())
            });
            let order = match named {
                Some(p) => {
                    let profiles = crate::suppliers::load_all(st, ctx).await?;
                    crate::purchasing::match_for(st, ctx, &profiles, p, chosen).await?.0
                }
                None => None,
            };
            let unmatched = named.is_some() && order.is_none();
            let opts = ConvertIn {
                category: s("category"),
                treatment: s("treatment"),
                purchase_order_id: order.as_ref().map(|o| o.id),
                import_value: s("import_value")
                    .map(|x| x.parse().map_err(|_| AppError::field("import_value", "invalid")))
                    .transpose()?,
                customs: s("customs"),
                currency: s("currency"),
                ..Default::default()
            };
            let (item, expense) = convert(st, ctx, found.id, opts).await?;
            let summary = import_summary(&expense.data);
            let card = ChatAction {
                tool: name.into(),
                ok: true,
                summary,
                link: Some(format!("/c/{}/expenses?open={}", ctx.id, expense.id)),
            };
            let out = json!({ "inbound": item.summary(None, &Us::default()), "expense_id": expense.id,
                "purchase_order": order.map(|o| o.number), "purchase_order_not_matched": unmatched });
            Ok((out, Some(card)))
        }
        _ => Ok((json!({ "error": "unknown tool" }), None)),
    }
}

/// The received documents a person named by id or by the supplier's number, which is no supplier's alone. One dismissed
/// counts only when it is all there is.
fn named<'a>(all: &'a [Stored], key: &str) -> AppResult<Vec<&'a Stored>> {
    if let Some(x) = all.iter().find(|x| x.id.to_string() == key) {
        return Ok(vec![x]);
    }
    let number = |x: &&Stored| x.doc.parsed.as_ref().is_some_and(|p| v::fold(&p.number) == v::fold(key));
    let found: Vec<&Stored> = all.iter().filter(number).collect();
    let open: Vec<&Stored> = found.iter().copied().filter(|x| x.status != "dismissed").collect();
    match (open.is_empty(), found.is_empty()) {
        (_, true) => Err(AppError::not_found()),
        (true, _) => Ok(found),
        _ => Ok(open),
    }
}

fn import_summary(e: &ExpenseData) -> String {
    format!(
        "Expense from {} invoice {}: AED {}",
        e.supplier_name,
        e.document_number.clone().unwrap_or_default(),
        e.totals().total_aed
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:CustomizationID>urn:peppol:pint:billing-1@ae-1</cbc:CustomizationID>
  <cbc:ID>SUP-001</cbc:ID>
  <cbc:IssueDate>2026-11-20</cbc:IssueDate>
  <cbc:DueDate>2026-12-20</cbc:DueDate>
  <cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode>
  <cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode>
  <cac:AccountingSupplierParty><cac:Party>
    <cbc:EndpointID schemeID="0235">1001112223</cbc:EndpointID>
    <cac:PostalAddress><cac:Country><cbc:IdentificationCode>AE</cbc:IdentificationCode></cac:Country></cac:PostalAddress>
    <cac:PartyTaxScheme><cbc:CompanyID>100111222333003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>
    <cac:PartyLegalEntity><cbc:RegistrationName>Cloud Hosting FZ LLC</cbc:RegistrationName></cac:PartyLegalEntity>
  </cac:Party></cac:AccountingSupplierParty>
  <cac:AccountingCustomerParty><cac:Party><cac:PartyLegalEntity><cbc:RegistrationName>Falcon</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingCustomerParty>
  <cac:TaxTotal><cbc:TaxAmount currencyID="AED">60.00</cbc:TaxAmount>
    <cac:TaxSubtotal><cbc:TaxableAmount currencyID="AED">1200.00</cbc:TaxableAmount><cbc:TaxAmount currencyID="AED">60.00</cbc:TaxAmount>
      <cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:TaxCategory></cac:TaxSubtotal>
  </cac:TaxTotal>
  <cac:LegalMonetaryTotal>
    <cbc:LineExtensionAmount currencyID="AED">1200.00</cbc:LineExtensionAmount>
    <cbc:TaxExclusiveAmount currencyID="AED">1200.00</cbc:TaxExclusiveAmount>
    <cbc:TaxInclusiveAmount currencyID="AED">1260.00</cbc:TaxInclusiveAmount>
    <cbc:PayableAmount currencyID="AED">1260.00</cbc:PayableAmount>
  </cac:LegalMonetaryTotal>
  <cac:InvoiceLine><cbc:ID>1</cbc:ID><cbc:InvoicedQuantity unitCode="MON">12</cbc:InvoicedQuantity>
    <cbc:LineExtensionAmount currencyID="AED">1200.00</cbc:LineExtensionAmount>
    <cac:Item><cbc:Name>Cloud hosting subscription</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item>
    <cac:Price><cbc:PriceAmount currencyID="AED">100.00</cbc:PriceAmount></cac:Price>
  </cac:InvoiceLine>
</Invoice>"#;

    #[test]
    fn delivery_identity_includes_the_sender() {
        let identity = |xml: &str| InboundDoc::new(xml.to_owned(), None).identity();
        let invoice = SAMPLE.replace("<cbc:IssueDate>", "<cbc:UUID>same</cbc:UUID><cbc:IssueDate>");
        assert_eq!(identity(&invoice), identity(&invoice.replace("SUP-001", "OTHER")));
        assert_ne!(identity(&invoice), identity(&invoice.replace("1001112223", "1002223334")));
        assert_ne!(identity(SAMPLE), identity(&SAMPLE.replace("SUP-001", "OTHER")));
    }

    #[test]
    fn parses_and_checks_a_pint_ae_invoice() {
        let p = parse_ubl(SAMPLE).unwrap();
        assert_eq!((p.number.as_str(), p.kind.as_str(), p.issue_date.as_str()), ("SUP-001", "invoice", "2026-11-20"));
        assert_eq!(p.supplier.trn.as_deref(), Some("100111222333003"));
        assert_eq!(
            (p.lines.len(), p.lines[0].quantity, p.lines[0].unit_code.as_deref()),
            (1, Decimal::from(12), Some("MON"))
        );
        assert_eq!(
            (p.tax_exclusive, p.tax, p.payable),
            (Decimal::new(120000, 2), Decimal::new(6000, 2), Decimal::new(126000, 2))
        );
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        assert_eq!((suggest_treatment(&p), suggest_category(&p)), ("standard", "software"));
        assert_eq!(p.preceding, None);
        // A PINT AE invoice (380) that names an earlier one (IBG-03) and deducts nothing on its face: the final invoice
        // of App. 5 §17.1 as much as a further tax invoice for an increase, so a purchase, the reference in its notes.
        let referring = SAMPLE.replacen(
            "<cbc:DocumentCurrencyCode>",
            "<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>SUP-000</cbc:ID></cac:InvoiceDocumentReference></cac:BillingReference><cbc:DocumentCurrencyCode>",
            1,
        );
        let p = parse_ubl(&referring).unwrap();
        assert_eq!((p.preceding.as_deref(), p.type_code.as_deref()), (Some("SUP-000"), Some("380")));
        let e = expense_from(&p, None, None, None, None);
        assert_eq!((e.debit_note, e.original_document.as_deref()), (false, None));
        assert_eq!(e.notes.as_deref(), Some("Imported from supplier e-invoice SUP-001, referring to SUP-000"));
        // A debit note by its type code (383, UBL outside PINT AE) keeps the invoice it adds to.
        let p = parse_ubl(&referring.replace(">380</cbc:InvoiceTypeCode>", ">383</cbc:InvoiceTypeCode>")).unwrap();
        let e = expense_from(&p, None, None, None, None);
        assert_eq!((e.debit_note, e.original_document.as_deref()), (true, Some("SUP-000")));
        // A date of supply before the invoice's is kept: a VAT group membership counts by it.
        let supplied = SAMPLE
            .replace("<cbc:InvoiceTypeCode>", "<cbc:TaxPointDate>2026-11-14</cbc:TaxPointDate><cbc:InvoiceTypeCode>");
        let e = expense_from(&parse_ubl(&supplied).unwrap(), None, None, None, None);
        assert_eq!((e.date.as_str(), e.supply_date.as_deref()), ("2026-11-20", Some("2026-11-14")));
        assert_eq!(expense_from(&parse_ubl(SAMPLE).unwrap(), None, None, None, None).supply_date, None);
    }

    /// A received line is the company's item with its GTIN as barcode, else the one whose SKU is the seller's item id;
    /// a GTIN of another scheme, an unknown code or two candidates match none.
    #[test]
    fn received_lines_find_the_companys_items() {
        let ids = |seller: &str, standard: &str| {
            SAMPLE.replace(
                "<cac:Item><cbc:Name>Cloud hosting subscription</cbc:Name>",
                &format!("<cac:Item><cbc:Name>Cloud hosting subscription</cbc:Name>{seller}{standard}"),
            )
        };
        let gtin = |scheme: &str, v: &str| {
            format!(
                "<cac:StandardItemIdentification><cbc:ID schemeID=\"{scheme}\">{v}</cbc:ID></cac:StandardItemIdentification>"
            )
        };
        let sku =
            |v: &str| format!("<cac:SellersItemIdentification><cbc:ID>{v}</cbc:ID></cac:SellersItemIdentification>");
        let item = |name: &str, sku: Option<&str>, barcode: Option<&str>| crate::items::Item {
            id: Uuid::new_v4(),
            data: crate::items::ItemData {
                name: name.into(),
                sku: sku.map(str::to_string),
                barcode: barcode.map(str::to_string),
                ..Default::default()
            },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let items = [
            item("Hosting", Some("HOST-12"), None),
            item("Hosting EU", None, Some("5901234123457")),
            item("Spare", Some("X"), None),
        ];
        let found = |xml: String, items: &[crate::items::Item]| {
            let p = parse_ubl(&xml).unwrap();
            line_items(&p.lines, items).into_iter().map(|i| i.map(|i| i.data.name.clone())).collect::<Vec<_>>()
        };
        let both = ids(&sku("host-12"), &gtin("0160", "5901234123457"));
        let p = parse_ubl(&both).unwrap();
        assert_eq!(
            (p.lines[0].seller_item_id.as_deref(), p.lines[0].gtin.as_deref()),
            (Some("host-12"), Some("5901234123457"))
        );
        assert_eq!(found(both, &items), [Some("Hosting EU".to_string())], "the GTIN first");
        assert_eq!(found(ids(&sku("host-12"), &gtin("0088", "5901234123457")), &items), [Some("Hosting".to_string())]);
        assert_eq!(found(ids(&sku("HOST-12"), ""), &items), [Some("Hosting".to_string())], "the SKU, case aside");
        assert_eq!(found(ids(&sku("HOST-99"), ""), &items), [None]);
        assert_eq!(found(SAMPLE.to_string(), &items), [None]);
        let twice = [item("A", Some("HOST-12"), None), item("B", Some("host-12"), None)];
        assert_eq!(found(ids(&sku("HOST-12"), ""), &twice), [None], "two candidates: none");
        // An archived item is no candidate: its SKU and barcode reused on a live item find that one.
        let mut reused = [item("Old", Some("HOST-12"), Some("5901234123457")), item("New", Some("HOST-12"), None)];
        reused[0].data.archived = true;
        assert_eq!(found(ids(&sku("HOST-12"), ""), &reused), [Some("New".to_string())]);
        assert_eq!(found(ids("", &gtin("0160", "5901234123457")), &reused), [None]);
    }

    /// A payable the supplier rounded (IBT-114) is what the bill owes: the rounding is a line of its own, out of scope,
    /// whatever treatment the rest is booked in, and the VAT stays the supplier's.
    #[test]
    fn the_payable_rounding_is_owed_with_the_bill() {
        let xml = SAMPLE.replace(
            r#"<cbc:PayableAmount currencyID="AED">1260.00"#,
            r#"<cbc:PayableRoundingAmount currencyID="AED">-0.02</cbc:PayableRoundingAmount><cbc:PayableAmount currencyID="AED">1259.98"#,
        );
        let p = parse_ubl(&xml).unwrap();
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        for treatment in [None, Some("standard".to_string())] {
            let e = expense_from(&p, treatment, None, None, None);
            assert_eq!((e.gross(), e.totals().vat_aed), (dec("1259.98"), dec("60.00")));
            let last = e.lines.last().unwrap();
            assert_eq!(
                (last.net_amount, last.vat_amount, last.treatment.as_str()),
                (dec("-0.02"), Decimal::ZERO, "out_of_scope")
            );
            assert!(reconcile(&p, &e).is_ok());
        }
        assert_eq!(
            expense_from(&parse_ubl(SAMPLE).unwrap(), None, None, None, None).lines.len(),
            0,
            "one line is the header"
        );
        // A ready document stored before the rounding was read is read again from its XML.
        let mut old = json!(InboundDoc::new(xml, None));
        for field in ["rounding", "parser"] {
            old["parsed"].as_object_mut().unwrap().remove(field);
        }
        let doc = serde_json::from_value::<InboundDoc>(old).unwrap().refresh("ready");
        assert_eq!(doc.parsed.unwrap().rounding, dec("-0.02"));
    }

    #[test]
    fn arithmetic_errors_are_flagged() {
        let bad = SAMPLE.replace(
            "<cbc:TaxInclusiveAmount currencyID=\"AED\">1260.00",
            "<cbc:TaxInclusiveAmount currencyID=\"AED\">1290.00",
        );
        let p = parse_ubl(&bad).unwrap();
        assert!(p.checks.contains(&"tax_inclusive".to_string()), "{:?}", p.checks);
    }

    #[test]
    fn extreme_amounts_are_unreadable_not_a_panic() {
        let max = "79228162514264337593543950335";
        let bad = SAMPLE
            .replace(
                "<cbc:TaxableAmount currencyID=\"AED\">1200.00",
                &format!("<cbc:TaxableAmount currencyID=\"AED\">{max}"),
            )
            .replace(
                "<cbc:Percent>5</cbc:Percent><cac:TaxScheme>",
                &format!("<cbc:Percent>{max}</cbc:Percent><cac:TaxScheme>"),
            );
        let p = parse_ubl(&bad).unwrap(); // the rate check multiplied the two
        assert_eq!(p.taxes[0].taxable, Decimal::ZERO);
    }

    #[test]
    fn refuses_non_invoices_and_entities() {
        assert!(parse_ubl("<Order xmlns=\"urn:x\"/>").is_err());
        // Every reason a document is not read has a code the web translates.
        let unread = [
            "<Invoice".to_string(),
            "<Order xmlns=\"urn:x\"/>".into(),
            SAMPLE.replacen("<cbc:ID>", "<cbc:Note>", 1).replacen("</cbc:ID>", "</cbc:Note>", 1),
            SAMPLE.replace("<cbc:IssueDate>", "<cbc:Note>").replace("</cbc:IssueDate>", "</cbc:Note>"),
            SAMPLE.replace("RegistrationName", "CompanyID"),
        ];
        let codes: Vec<_> = unread.iter().map(|x| parse_ubl(x).err().as_deref().and_then(error_code)).collect();
        assert_eq!(
            codes,
            [Some("not_xml"), Some("not_ubl"), Some("no_number"), Some("no_issue_date"), Some("no_supplier")].to_vec()
        );
        assert_eq!(error_code("Not brought in: the provider's copy is larger than 10 MB"), Some("too_large"));
        for (error, code) in [(NO_XML, "no_xml"), (HTTP_ERROR, "http_error"), (LEFT, "left")] {
            assert_eq!(error_code(error), Some(code));
            assert!(InboundDoc { error: Some(error.into()), ..Default::default() }.awaited(), "{code}");
        }
        let xxe = "<?xml version=\"1.0\"?><!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]><Invoice xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:Invoice-2\">&e;</Invoice>";
        assert!(parse_ubl(xxe).is_err(), "DTDs are refused");
    }

    /// A PINT AE invoice of `lines` (net, category, percent): taxes by category, totals added up.
    pub(crate) fn invoice_of(lines: &[(&str, &str, &str)], extra: &str) -> String {
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let mut cats: Vec<(String, String, Decimal)> = Vec::new();
        for (net, cat, pct) in lines {
            match cats.iter_mut().find(|c| c.0 == *cat && c.1 == *pct) {
                Some(c) => c.2 += d(net),
                None => cats.push((cat.to_string(), pct.to_string(), d(net))),
            }
        }
        let tax_of = |cat: &str, pct: &str, net: Decimal| {
            if cat == "S" { round2(net * d(pct) / Decimal::ONE_HUNDRED) } else { round2(Decimal::ZERO) }
        };
        let tax: Decimal = cats.iter().map(|(c, p, n)| tax_of(c, p, *n)).sum();
        let total: Decimal = lines.iter().map(|(n, ..)| d(n)).sum();
        let subtotals: String = cats
            .iter()
            .map(|(c, p, n)| format!(r#"<cac:TaxSubtotal><cbc:TaxableAmount currencyID="AED">{n}</cbc:TaxableAmount><cbc:TaxAmount currencyID="AED">{}</cbc:TaxAmount><cac:TaxCategory><cbc:ID>{c}</cbc:ID><cbc:Percent>{p}</cbc:Percent></cac:TaxCategory></cac:TaxSubtotal>"#, tax_of(c, p, *n)))
            .collect();
        let rows: String = lines
            .iter()
            .enumerate()
            .map(|(i, (n, c, p))| format!(r#"<cac:InvoiceLine><cbc:ID>{i}</cbc:ID><cbc:InvoicedQuantity unitCode="C62">1</cbc:InvoicedQuantity><cbc:LineExtensionAmount currencyID="AED">{n}</cbc:LineExtensionAmount><cac:Item><cbc:Name>Item {i}</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>{c}</cbc:ID><cbc:Percent>{p}</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine>"#))
            .collect();
        format!(
            r#"<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cac="{CAC}" xmlns:cbc="{CBC}">
  <cbc:CustomizationID>urn:peppol:pint:billing-1@ae-1</cbc:CustomizationID><cbc:ID>MIX-1</cbc:ID>
  <cbc:UUID>0b5a3cbd-1f0e-4b7c-9d43-4d1d3a5c2a11</cbc:UUID><cbc:IssueDate>2027-01-20</cbc:IssueDate>
  <cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode><cbc:DocumentCurrencyCode>AED</cbc:DocumentCurrencyCode>
  <cac:AccountingSupplierParty><cac:Party><cac:PartyTaxScheme><cbc:CompanyID>100111222333003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>
    <cac:PartyLegalEntity><cbc:RegistrationName>Gulf Metals LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingSupplierParty>
  <cac:AccountingCustomerParty><cac:Party><cbc:EndpointID schemeID="0235">1007654321</cbc:EndpointID>
    <cac:PartyIdentification><cbc:ID schemeID="0235">1007654321</cbc:ID></cac:PartyIdentification>
    <cac:PartyTaxScheme><cbc:CompanyID>100765432100003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>
    <cac:PartyLegalEntity><cbc:RegistrationName>Oasis Retail LLC</cbc:RegistrationName></cac:PartyLegalEntity></cac:Party></cac:AccountingCustomerParty>
  {extra}<cac:TaxTotal><cbc:TaxAmount currencyID="AED">{tax}</cbc:TaxAmount>{subtotals}</cac:TaxTotal>
  <cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID="AED">{total}</cbc:LineExtensionAmount><cbc:TaxExclusiveAmount currencyID="AED">{total}</cbc:TaxExclusiveAmount>
    <cbc:TaxInclusiveAmount currencyID="AED">{}</cbc:TaxInclusiveAmount><cbc:PayableAmount currencyID="AED">{}</cbc:PayableAmount></cac:LegalMonetaryTotal>
  {rows}
</Invoice>"#,
            total + tax,
            total + tax
        )
    }

    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn cash_rule_uses_the_inbound_supply_day_before_the_invoice() {
        for (day, blocked) in [("2026-12-31", false), ("2027-01-01", true)] {
            let xml = invoice_of(&[("120000", "S", "5")], "").replace(
                "<cbc:InvoiceTypeCode>",
                &format!("<cbc:TaxPointDate>{day}</cbc:TaxPointDate><cbc:InvoiceTypeCode>"),
            );
            let parsed = parse_ubl(&xml).unwrap();
            let mut bill = expense_from(&parsed, None, None, None, None);
            bill.received_on = Some("2027-02-01".into());
            bill.intended_payment_method = Some("cash".into());
            bill.normalize();
            assert_eq!(bill.cash_blocked(), blocked);
            assert_eq!(bill.supply_date.as_deref(), Some(day));
            assert_eq!(bill.tax_point().unwrap().to_string(), "2027-02-01");
        }
    }

    #[test]
    fn mixed_categories_convert_line_by_line() {
        let xml = invoice_of(
            &[("1000.00", "S", "5"), ("500.00", "Z", "0"), ("200.00", "E", "0"), ("2000.00", "AE", "5")],
            "",
        );
        let p = parse_ubl(&xml).unwrap();
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        assert_eq!(
            (p.uuid.as_deref(), p.buyer.tin.as_deref()),
            (Some("0b5a3cbd-1f0e-4b7c-9d43-4d1d3a5c2a11"), Some("1007654321"))
        );
        let e = expense_from(&p, None, None, None, None);
        let parts = e.parts();
        let got: Vec<(&str, Decimal, Decimal)> =
            parts.iter().map(|l| (l.treatment.as_str(), l.net_amount, l.vat_amount)).collect();
        assert_eq!(
            got,
            [
                ("standard", dec("1000.00"), dec("50.00")),
                ("zero", dec("500.00"), dec("0")),
                ("exempt", dec("200.00"), dec("0")),
                // The supplier shows no VAT on a reverse-charge line: the recipient's is 5% of the net.
                ("reverse_charge", dec("2000.00"), dec("100.00")),
            ]
        );
        let t = e.totals();
        assert_eq!(
            (t.net_aed, t.vat_aed, t.total_aed),
            (dec("3700.00"), dec("150.00"), dec("3750.00")),
            "payable as printed"
        );
        assert!(e.validate().is_ok());
        // A reverse-charge invoice of AED 10,000 showing VAT 0, recovered at 60%: 500 due, 300 recovered, 10,000 to pay.
        let rc = parse_ubl(&invoice_of(&[("10000.00", "AE", "5")], "")).unwrap();
        let e = expense_from(&rc, None, None, Some(Decimal::from(60)), None);
        let t = e.totals();
        assert_eq!((e.treatment.as_str(), e.vat_amount), ("reverse_charge", dec("500.00")));
        assert_eq!((t.recoverable_vat_aed, t.total_aed), (dec("300.00"), dec("10000.00")));
        // A reverse-charge line stated at 0% (EN 16931's convention) still carries the UAE's 5%.
        let zero = parse_ubl(&invoice_of(&[("10000.00", "AE", "0")], "")).unwrap();
        assert_eq!(expense_from(&zero, None, None, None, None).vat_amount, dec("500.00"));
        let mut usd = parse_ubl(&invoice_of(&[("100.09", "AE", "5")], "")).unwrap();
        usd.currency = "USD".into();
        let bill = expense_from(&usd, None, None, None, Some(dec("3.6725")));
        assert!(bill.validate().is_ok());
        assert_eq!(bill.totals().vat_aed, dec("18.38"));
        let foreign = parse_ubl(&invoice_of(&[("10000.00", "AE", "20")], "")).unwrap();
        assert_eq!(blocking(&foreign.checks), ["tax_rate"]);
        assert_eq!(expense_from(&foreign, None, None, None, None).vat_amount, dec("500.00"));
        // A treatment chosen for the whole document applies to every line.
        let all = expense_from(&p, Some("standard".into()), Some("rent".into()), None, None);
        assert!(all.parts().iter().all(|l| l.treatment == "standard" && l.category == "rent"));
    }

    /// Every total adds up (1,000 net, 45 of VAT, 1,045 to pay), but the breakdown taxes 900 where the lines tax 100.
    #[test]
    fn swapped_taxable_amounts_block_a_conversion() {
        let swapped = invoice_of(&[("900.00", "S", "5"), ("100.00", "E", "0")], "")
            .replace(">900.00</cbc:LineExtensionAmount>", ">line</cbc:LineExtensionAmount>")
            .replace(">100.00</cbc:LineExtensionAmount>", ">900.00</cbc:LineExtensionAmount>")
            .replace(">line</cbc:LineExtensionAmount>", ">100.00</cbc:LineExtensionAmount>");
        let p = parse_ubl(&swapped).unwrap();
        assert_eq!((p.tax, p.payable), (dec("45.00"), dec("1045.00")));
        assert_eq!(p.checks, ["tax_base"]);
        assert_eq!(blocking(&p.checks), ["tax_base"]);
        let gaps: Vec<_> = tax_base_gaps(&p).into_iter().map(|g| (g.category, g.percent, g.stated, g.lines)).collect();
        assert_eq!(
            gaps,
            [
                ("E".to_string(), Some(dec("0")), dec("100.00"), dec("900.00")),
                ("S".to_string(), Some(dec("5")), dec("900.00"), dec("100.00")),
            ]
        );
        let AppError::Api { message, .. } = blocking_error(&p, &p.checks) else { panic!() };
        assert!(message.contains("900.00 in category S at 5%, the lines and charges come to 100.00"), "{message}");
        // A line without its category and rate could be of either row. Without a breakdown nothing is compared.
        let mut unnamed = p.clone();
        (unnamed.lines[0].tax_category, unnamed.lines[0].tax_percent) = (None, None);
        assert_eq!(tax_base_gaps(&unnamed)[0].category, "?");
        // A breakdown without categories is compared as a whole, and it adds up.
        unnamed.taxes[0].category.clear();
        assert_eq!(tax_base_gaps(&unnamed), []);
        unnamed.taxes.clear();
        assert_eq!(tax_base_gaps(&unnamed), []);
        // A rate stated on one side only does not part a category; reverse charge states none that is charged.
        let mut same = parse_ubl(&invoice_of(&[("100.00", "S", "5"), ("200.00", "AE", "5")], "")).unwrap();
        (same.lines[0].tax_percent, same.lines[1].tax_percent) = (None, Some(dec("0")));
        assert_eq!(tax_base_gaps(&same), []);
        same.lines[0].net = dec("100.02");
        assert_eq!(tax_base_gaps(&same)[0].lines, dec("100.02"));
    }

    /// Office supplies of 100 and a passenger car of 900 (blocked: Executive Regulation Art. 53) at 5% carry 5 and 45 of
    /// VAT, also when the car's line leaves its rate, or its category too, to the breakdown: 5 is recovered.
    #[test]
    fn a_line_without_its_rate_takes_the_only_one_of_the_breakdown() {
        let mut p = parse_ubl(&invoice_of(&[("100.00", "S", "5"), ("900.00", "S", "5")], "")).unwrap();
        (p.lines[0].description, p.lines[1].description) = ("Office supplies".into(), "Passenger vehicle".into());
        let vat = |p: &Parsed| {
            let bill = expense_from(p, None, None, None, None);
            let parts: Vec<_> = bill.parts().iter().map(|l| l.vat_amount).collect();
            (parts, bill.totals().recoverable_vat_aed)
        };
        let right = (vec![dec("5.00"), dec("45.00")], dec("5.00"));
        p.lines[1].tax_percent = None;
        assert_eq!((tax_base_gaps(&p), vat(&p)), (vec![], right.clone()));
        p.lines[1].tax_category = None;
        assert_eq!((tax_base_gaps(&p), vat(&p)), (vec![], right));
        // Two rows of its category: not for the app to choose. A zero rate there takes 900 off the taxed row.
        let mut p =
            parse_ubl(&invoice_of(&[("100.00", "S", "5"), ("900.00", "S", "5"), ("50.00", "S", "0")], "")).unwrap();
        p.lines[1].tax_percent = None;
        let gaps: Vec<_> = tax_base_gaps(&p).into_iter().map(|g| (g.percent, g.stated, g.lines)).collect();
        assert_eq!(gaps, [(None, dec("0"), dec("900.00")), (Some(dec("5")), dec("1000.00"), dec("100.00"))]);
    }

    #[test]
    fn document_allowances_share_the_vat_of_their_category() {
        let discount = r#"<cac:AllowanceCharge><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:AllowanceChargeReason>Discount</cbc:AllowanceChargeReason><cbc:Amount currencyID="AED">200.00</cbc:Amount><cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:TaxCategory></cac:AllowanceCharge>"#;
        // Taxable 1,200 - 200 = 1,000 at 5%: the subtotal says 50, the lines share it.
        let xml = invoice_of(&[("1200.00", "S", "5")], discount)
            .replace(">1200.00</cbc:TaxableAmount><cbc:TaxAmount currencyID=\"AED\">60.00<", ">1000.00</cbc:TaxableAmount><cbc:TaxAmount currencyID=\"AED\">50.00<")
            .replace("<cbc:TaxAmount currencyID=\"AED\">60.00</cbc:TaxAmount><cac:TaxSubtotal>", "<cbc:TaxAmount currencyID=\"AED\">50.00</cbc:TaxAmount><cac:TaxSubtotal>")
            .replace("<cbc:TaxExclusiveAmount currencyID=\"AED\">1200.00", "<cbc:AllowanceTotalAmount currencyID=\"AED\">200.00</cbc:AllowanceTotalAmount><cbc:TaxExclusiveAmount currencyID=\"AED\">1000.00")
            .replace(">1260.00<", ">1050.00<");
        let p = parse_ubl(&xml).unwrap();
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        let parts = expense_from(&p, None, None, None, None).parts();
        let got: Vec<(Decimal, Decimal)> = parts.iter().map(|l| (l.net_amount, l.vat_amount)).collect();
        assert_eq!(got, [(dec("1200.00"), dec("60.00")), (dec("-200.00"), dec("-10.00"))]);
        assert_eq!(parts[1].description, "Discount");
        let mut vehicle = p.clone();
        vehicle.lines[0].description = "Passenger vehicle".into();
        let bill = expense_from(&vehicle, None, None, None, None);
        assert!(bill.validate().is_ok());
        assert_eq!(bill.gross(), dec("1050"));
        assert!(bill.parts().iter().all(|l| l.category == "vehicles" && l.claimable_vat_aed().is_zero()));
        vehicle.lines[0].net = dec("900");
        vehicle.lines.push(ParsedLine {
            net: dec("300"),
            description: "Office supplies".into(),
            ..vehicle.lines[0].clone()
        });
        let mixed = expense_from(&vehicle, None, None, None, None);
        assert_eq!(mixed.totals().recoverable_vat_aed, dec("12.50"));
        assert_eq!(mixed.gross(), dec("1050"));
        let mut old = json!(InboundDoc::new(xml, None));
        for field in ["allowance_charges", "parser"] {
            old["parsed"].as_object_mut().unwrap().remove(field);
        }
        let doc = serde_json::from_value::<InboundDoc>(old).unwrap().refresh("ready");
        let booked = expense_from(doc.parsed.as_ref().unwrap(), None, None, None, None);
        assert_eq!(booked.gross(), dec("1050"));
        let mut wrong = p.clone();
        wrong.allowance_charges.clear();
        assert!(reconcile(&wrong, &expense_from(&wrong, None, None, None, None)).is_err());
    }

    #[test]
    fn large_invoices_keep_blocked_costs_separate() {
        let mut lines = vec![("100.00", "S", "5"); 200];
        lines.push(("100000.00", "S", "5"));
        let mut p = parse_ubl(&invoice_of(&lines, "")).unwrap();
        p.lines[200].description = "Passenger vehicle".into();
        for _ in 0..2 {
            let bill = expense_from(&p, None, None, None, None);
            assert!(bill.validate().is_ok());
            assert_eq!(bill.totals().recoverable_vat_aed, dec("1000"));
            assert_eq!(bill.gross(), dec("126000"));
            assert_eq!(bill.lines.len(), 2);
            p.lines.reverse();
        }
    }

    /// Of a bill with other lines than the invoice only what all its lines agree on is taken over; what the person chose
    /// for the document stands.
    #[test]
    fn an_expected_bill_passes_on_what_fits_the_invoice() {
        let line = |category: &str, account: &str, share: i64| expenses::PurchaseLine {
            description: category.into(),
            category: category.into(),
            account: Some(account.into()),
            net_amount: dec("50"),
            recoverable_percent: share.into(),
            attribution: "residual".into(),
            ..Default::default()
        };
        let old = ExpenseData {
            service_start: Some("2027-01-01".into()),
            service_end: Some("2027-03-31".into()),
            lines: vec![line("rent", "6100", 100), line("utilities", "6100", 40)],
            ..Default::default()
        };
        let invoice = |n: usize| parse_ubl(&invoice_of(&vec![("100.00", "S", "5"); n], "")).unwrap();
        let taken = |p: &Parsed, opts: &ConvertIn| {
            let mut data = opts.purchase(p);
            Kept::of(&old, own_lines(data.as_lines().len(), p)).apply(&mut data, p, opts).unwrap();
            data.validate().unwrap();
            data
        };
        let two = taken(&invoice(2), &ConvertIn::default());
        let of = |d: &ExpenseData| {
            d.as_lines().iter().map(|l| (l.category.clone(), l.recoverable_percent)).collect::<Vec<_>>()
        };
        assert_eq!(of(&two), [("rent".to_string(), dec("100")), ("utilities".to_string(), dec("40"))]);
        let three = taken(&invoice(3), &ConvertIn::default());
        assert!(of(&three).iter().all(|l| *l == ("other".to_string(), dec("100"))), "the bill's lines differ");
        assert!(three.lines.iter().all(|l| l.account.as_deref() == Some("6100") && l.attribution == "residual"));
        assert_eq!(three.service_end.as_deref(), Some("2027-03-31"));
        let chosen = ConvertIn { category: Some("office".into()), ..Default::default() };
        assert!(of(&taken(&invoice(2), &chosen)).iter().all(|l| l.0 == "office"));
        // The rounding of the amount payable is no line of its own to give a tag to.
        let mut rounded = invoice(2);
        rounded.rounding = dec("0.01");
        assert_eq!(of(&taken(&rounded, &ConvertIn::default())).len(), 3);
    }

    #[test]
    fn goods_imported_bear_vat_on_their_value_for_customs() {
        let p = parse_ubl(&invoice_of(&[("7500.00", "O", "0"), ("2500.00", "O", "0")], "")).unwrap();
        let of = |customs: Option<&str>, value: Option<&str>| {
            let opts = ConvertIn {
                treatment: Some("import_goods".into()),
                recoverable_percent: Some(Decimal::from(60)),
                customs: customs.map(str::to_string),
                import_value: value.map(dec),
                ..Default::default()
            };
            opts.check().unwrap();
            let d = opts.purchase(&p);
            assert!(reconcile(&p, &d).is_ok() && d.validate().is_ok());
            let t = d.totals();
            (t.vat_aed, t.recoverable_vat_aed, t.total_aed)
        };
        assert_eq!(of(None, None), (dec("500"), dec("300"), dec("10000")));
        assert_eq!(of(None, Some("12000")), (dec("600"), dec("360"), dec("10000")));
        assert_eq!(of(Some("suspended"), None), (dec("0"), dec("0"), dec("10000")));
        // Goods sent free of charge have a value for customs all the same.
        let mut free = parse_ubl(&invoice_of(&[("100.00", "O", "0")], "")).unwrap();
        (free.lines[0].net, free.tax_exclusive, free.tax_inclusive) = (dec("0"), dec("0"), dec("0"));
        let opts =
            ConvertIn { treatment: Some("import_goods".into()), import_value: Some(dec("400")), ..Default::default() };
        assert_eq!(opts.purchase(&free).totals().vat_aed, dec("20"));
        for wrong in [
            ConvertIn { customs: Some("paid_at_customs".into()), ..opts.clone() },
            ConvertIn { treatment: None, ..opts.clone() },
            ConvertIn { import_value: Some(Decimal::MAX), ..opts.clone() },
        ] {
            assert!(wrong.check().is_err());
        }
    }

    #[test]
    fn a_number_names_a_received_document_only_when_it_is_the_only_one() {
        let stored = |id: u128, number: &str, status: &str| Stored {
            id: Uuid::from_u128(id),
            source: "upload".into(),
            status: status.into(),
            expense_id: None,
            received_at: time::OffsetDateTime::UNIX_EPOCH,
            doc: InboundDoc::new(SAMPLE.replace("SUP-001", number), None),
        };
        let all = [
            stored(1, "47", "ready"),
            stored(2, "47", "ready"),
            stored(3, "A-1", "dismissed"),
            stored(4, "a-1", "ready"),
        ];
        let ids = |key: &str| named(&all, key).map(|v| v.iter().map(|x| x.id.as_u128()).collect::<Vec<_>>()).ok();
        assert_eq!(ids("47"), Some(vec![1, 2]));
        assert_eq!(ids(&all[1].id.to_string()), Some(vec![2]), "an id first");
        assert_eq!(ids("A-1"), Some(vec![4]), "a dismissed one is not meant");
        assert_eq!(ids("48"), None);
    }

    #[test]
    fn unpaid_invoice_keeps_its_terms() {
        let mut p = parse_ubl(&invoice_of(&[("1000.00", "S", "5")], "")).unwrap();
        p.due_date = Some("2027-03-01".into());
        let e = expense_from(&p, None, None, None, None);
        assert_eq!(e.due_date, p.due_date);
        assert_eq!(e.gross(), dec("1050"));
        for odd in ["2000-01-01", "not a date"] {
            p.due_date = Some(odd.into());
            assert_eq!(expense_from(&p, None, None, None, None).due_date, Some(p.issue_date.clone()), "{odd}");
        }
        assert!(expense_from(&p, None, None, None, None).validate().is_ok());
    }

    #[test]
    fn the_buyer_must_be_us_and_envelopes_are_opened() {
        let p = parse_ubl(SAMPLE).unwrap();
        assert!(checks(&p, &Us::default()).is_empty(), "no buyer identifier: nothing to compare");
        let mut other = p.clone();
        other.buyer.trn = Some("100999888700003".into());
        let us = Us { trn: Some("100765432100003".into()), tin: Some("1007654321".into()), ..Default::default() };
        assert_eq!(blocking(&checks(&other, &us)), ["buyer_not_us"]);
        other.buyer.trn = us.trn.clone();
        assert!(checks(&other, &us).is_empty());
        let xml = invoice_of(&[("1000", "S", "5")], "")
            .replace("1007654321</cbc:EndpointID>", "9900000098</cbc:EndpointID>")
            .replace("1007654321</cbc:ID>", "1002222222</cbc:ID>")
            .replace("</cac:PartyIdentification>", "</cac:PartyIdentification><cac:PostalAddress><cac:Country><cbc:IdentificationCode>AE</cbc:IdentificationCode></cac:Country></cac:PostalAddress>");
        for scheme in ["", " schemeID=\"0235\""] {
            let p = parse_ubl(&xml.replace("cbc:ID schemeID=\"0235\"", &format!("cbc:ID{scheme}"))).unwrap();
            assert_eq!(p.buyer.tin.as_deref(), Some("1002222222"));
            assert_eq!(blocking(&checks(&p, &us)), ["buyer_not_us"]);
        }
        // A Peppol delivery as received, in its Standard Business Document.
        let body = SAMPLE.split_once("?>").unwrap().1;
        let sbd = format!(
            r#"<StandardBusinessDocument xmlns="http://www.unece.org/cefact/namespaces/StandardBusinessDocumentHeader"><StandardBusinessDocumentHeader><HeaderVersion>1.0</HeaderVersion></StandardBusinessDocumentHeader>{body}</StandardBusinessDocument>"#
        );
        assert_eq!(parse_ubl(&sbd).unwrap().number, "SUP-001");
        // Generic UBL is read for review; a PINT AE document of another type is blocked.
        let generic = parse_ubl(&SAMPLE.replace("urn:peppol:pint:billing-1@ae-1", "urn:cen.eu:en16931:2017")).unwrap();
        assert_eq!(generic.checks, ["not_pint_ae"]);
        assert!(blocking(&generic.checks).is_empty());
        let odd = parse_ubl(&SAMPLE.replace(">380<", ">386<")).unwrap();
        assert_eq!(blocking(&odd.checks), ["type_unknown"]);
    }

    #[test]
    fn received_credit_after_write_off() {
        use crate::invoices::{InvoiceDoc, Stored, WriteOff, received_input};
        let now = time::OffsetDateTime::now_utc();
        let original = Stored {
            id: Uuid::now_v7(),
            status: "issued".into(),
            kind: "invoice".into(),
            number: None,
            imported: None,
            created_at: now,
            updated_at: now,
            doc: InvoiceDoc {
                write_offs: vec![WriteOff { amount: dec("105"), ..Default::default() }],
                ..Default::default()
            },
        };
        let mut p = parse_ubl(SAMPLE).unwrap();
        p.kind = "credit_note".into();
        assert!(matches!(
            received_input(&p, Uuid::now_v7(), Some(&original), None),
            Err(AppError::Api { code: "written_off", .. })
        ));
    }

    /// A buyer's self-billed domestic reverse charge books with its goods type and GTIN (ibr-166/174-ae); a due date or
    /// date of supply the buyer wrote that is no date is left out rather than refusing the sale.
    #[test]
    fn received_reverse_charge_sale_keeps_goods_type_and_gtin() {
        let xml = SAMPLE
            .replace(">380<", ">389<")
            .replace(
                "<cac:Item><cbc:Name>Cloud hosting subscription</cbc:Name>",
                r#"<cac:Item><cbc:Name>Smartphones</cbc:Name><cac:StandardItemIdentification><cbc:ID schemeID="0160">12345678</cbc:ID></cac:StandardItemIdentification><cac:CommodityClassification><cbc:NatureCode>DL8.48.8.2</cbc:NatureCode><cbc:CommodityCode>G</cbc:CommodityCode></cac:CommodityClassification>"#,
            )
            .replace("<cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory>", "<cbc:ID>AE</cbc:ID><cbc:Percent>0</cbc:Percent></cac:ClassifiedTaxCategory>")
            .replace("2026-12-20", "Net 30")
            .replace("<cbc:InvoiceTypeCode>", "<cbc:TaxPointDate>01/11/2026</cbc:TaxPointDate><cbc:InvoiceTypeCode>");
        let p = parse_ubl(&xml).unwrap();
        let l = &p.lines[0];
        assert_eq!((l.rc_goods_type.as_deref(), l.gtin.as_deref()), (Some("DL8.48.8.2"), Some("12345678")));
        let input = crate::invoices::received_input(&p, Uuid::now_v7(), None, None).unwrap();
        let l = &input.lines[0];
        assert_eq!(
            (l.tax_category.as_str(), l.item_type.as_str(), l.rc_goods_type.as_deref(), l.gtin.as_deref()),
            ("AE", "G", Some("DL8.48.8.2"), Some("12345678"))
        );
        assert_eq!((input.due_date, input.supply_date), (None, None));
    }

    /// A buyer's self-billed document as our sale: each code from whichever item classification has it (0..n), a
    /// seller's code that is no GTIN left off a line that needs none, and a payable the buyer rounded or reduced by what
    /// it paid already refused, as our sale's amount due is its total.
    #[test]
    fn received_sale_reads_every_classification_and_owes_its_total() {
        use crate::invoices::received_input;
        let xml = SAMPLE.replace(">380<", ">389<").replace(
            "<cac:Item><cbc:Name>Cloud hosting subscription</cbc:Name>",
            r#"<cac:Item><cbc:Name>Smartphones</cbc:Name><cac:StandardItemIdentification><cbc:ID>SKU-9001</cbc:ID></cac:StandardItemIdentification><cac:CommodityClassification><cbc:ItemClassificationCode listID="HS">851713</cbc:ItemClassificationCode></cac:CommodityClassification><cac:CommodityClassification><cbc:CommodityCode>G</cbc:CommodityCode></cac:CommodityClassification><cac:CommodityClassification><cbc:NatureCode>DL8.48.8.2</cbc:NatureCode></cac:CommodityClassification>"#,
        );
        let p = parse_ubl(&xml).unwrap();
        let l = &p.lines[0];
        assert_eq!(
            (l.item_type.as_deref(), l.rc_goods_type.as_deref(), l.gtin.as_deref()),
            (Some("G"), Some("DL8.48.8.2"), Some("SKU-9001"))
        );
        let input = received_input(&p, Uuid::now_v7(), None, None).unwrap();
        assert_eq!((input.lines[0].item_type.as_str(), input.lines[0].gtin.as_deref()), ("G", None));
        // A reverse-charge line needs a GTIN: the SKU stays and is refused as one.
        let rc = parse_ubl(&xml.replace(
            "<cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory>",
            "<cbc:ID>AE</cbc:ID><cbc:Percent>5</cbc:Percent></cac:ClassifiedTaxCategory>",
        ))
        .unwrap();
        let Err(AppError::Validation(fields)) = received_input(&rc, Uuid::now_v7(), None, None) else { panic!() };
        assert!(fields.contains(&("lines.0.gtin".into(), "invalid")), "{fields:?}");
        // A ready row read when only the first classification was: read again, once. One read by this parser is not,
        // whatever its lines carry; nor a booked one.
        let mut old = InboundDoc::new(xml.clone(), None);
        old.parsed.as_mut().unwrap().lines[0].item_type = None;
        assert!(!old.stale("ready"));
        assert_eq!(old.clone().refresh("ready").parsed.unwrap().lines[0].item_type, None);
        old.parsed.as_mut().unwrap().parser = 0;
        assert!(old.stale("ready") && !old.stale("converted"));
        let read = old.refresh("ready");
        assert_eq!(read.parsed.as_ref().unwrap().lines[0].item_type.as_deref(), Some("G"));
        assert!(!read.stale("ready"));
        for (tag, amount, payable) in
            [("PayableRoundingAmount", "-0.02", "1259.98"), ("PrepaidAmount", "500.00", "760.00")]
        {
            let stated = xml.replace(
                r#"<cbc:PayableAmount currencyID="AED">1260.00"#,
                &format!(
                    r#"<cbc:{tag} currencyID="AED">{amount}</cbc:{tag}><cbc:PayableAmount currencyID="AED">{payable}"#
                ),
            );
            let p = parse_ubl(&stated).unwrap();
            assert!(p.checks.is_empty(), "{tag}: {:?}", p.checks);
            assert!(
                matches!(
                    received_input(&p, Uuid::now_v7(), None, None),
                    Err(AppError::Api { code: "unsupported", .. })
                ),
                "{tag}"
            );
        }
    }

    #[test]
    fn a_sale_our_customer_raised_needs_that_customers_agreement() {
        let mut p = parse_ubl(&SAMPLE.replace(">380<", ">389<")).unwrap();
        p.buyer.trn = Some("100555666700003".into());
        let customer = |since: Option<&str>| crate::customers::Customer {
            id: Uuid::now_v7(),
            data: crate::customers::CustomerData {
                trn: p.buyer.trn.clone(),
                self_billed_by: since
                    .map(|d| crate::customers::Agreement { agreed_on: d.into(), ..Default::default() }),
                ..Default::default()
            },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let mut us = Us { trn: p.supplier.trn.clone(), customers: vec![customer(None)], ..Default::default() };
        assert!(raised_by_buyer(&p, &us));
        assert_eq!(blocking(&checks(&p, &us)), ["self_billing_agreement_missing"]);
        // Of two records with its TRN (a branch), the one with the agreement; agreed after the document, it does not cover it.
        us.customers.push(customer(Some("2026-01-01")));
        assert!(checks(&p, &us).is_empty());
        us.customers[1].data.self_billed_by =
            Some(crate::customers::Agreement { agreed_on: "2026-11-21".into(), ..Default::default() });
        assert_eq!(blocking(&checks(&p, &us)), ["self_billing_agreement_missing"]);
        // A 380 naming us as its seller is no self-billed document: another company's buyer, as before.
        let ours = parse_ubl(SAMPLE).unwrap();
        assert!(!raised_by_buyer(&ours, &us));
        // A commercial invoice the buyer issued for us: only under the self-billing specification.
        let mut commercial = p.clone();
        commercial.type_code = Some("480".into());
        assert!(!raised_by_buyer(&commercial, &us));
        commercial.profile = Some(crate::pint_ae::SELF_BILLING_CUSTOMIZATION_ID.into());
        assert!(raised_by_buyer(&commercial, &us));
        assert_eq!(blocking(&checks(&commercial, &us)), ["self_billing_agreement_missing"]);
        // In a VAT group, the group's TRN with a sister member's TIN is that member's document, not ours; with ours, or
        // none, it is ours. Our own TRN with another TIN stays ours (a TRN is no other company's).
        let member = crate::vat_group::Member {
            company: Uuid::now_v7(),
            joined: "2026-01-01".into(),
            left: None,
            trn: None,
            fta_set: false,
        };
        let group = Us {
            trn: Some("100765432100003".into()),
            tin: Some("1007654321".into()),
            vat_group: Some(("100999999900003".into(), member)),
            customers: us.customers.clone(),
            ..Default::default()
        };
        let mut sister = p.clone();
        (sister.supplier.trn, sister.supplier.tin) = (Some("100999999900003".into()), Some("1002222222".into()));
        assert!(!raised_by_buyer(&sister, &group));
        assert_eq!(blocking(&checks(&sister, &group)), ["buyer_not_us"]);
        sister.supplier.tin = Some("1007654321".into());
        assert!(raised_by_buyer(&sister, &group));
        sister.supplier.tin = None;
        assert!(raised_by_buyer(&sister, &group));
        (sister.supplier.trn, sister.supplier.tin) = (group.trn.clone(), Some("1002222222".into()));
        assert!(raised_by_buyer(&sister, &group));
        // A member whose profile holds the group's TRN, the other members kept elsewhere: the same.
        let standalone = Us {
            trn: Some("100999999900003".into()),
            tin: Some("1007654321".into()),
            trn_is_group: true,
            customers: us.customers.clone(),
            ..Default::default()
        };
        sister.supplier.trn = standalone.trn.clone();
        assert!(!raised_by_buyer(&sister, &standalone));
        assert_eq!(blocking(&checks(&sister, &standalone)), ["buyer_not_us"]);
        sister.supplier.tin = standalone.tin.clone();
        assert!(raised_by_buyer(&sister, &standalone));
        // Membership is by the date of supply, the invoice issued after leaving (an invoice's only: a credit note's own
        // date counts).
        let left = Us {
            vat_group: Some((
                "100999999900003".into(),
                crate::vat_group::Member { left: Some("2026-11-15".into()), ..group.vat_group.clone().unwrap().1 },
            )),
            ..group
        };
        sister.supplier.tin = None;
        assert!(!raised_by_buyer(&sister, &left), "issued 20 November");
        sister.tax_point = Some("2026-11-12".into());
        assert!(raised_by_buyer(&sister, &left));
        let mut bill = parse_ubl(SAMPLE).unwrap();
        (bill.buyer.trn, bill.tax_point) = (Some("100999999900003".into()), Some("2026-11-12".into()));
        assert!(checks(&bill, &left).is_empty());
        bill.kind = "credit_note".into();
        assert_eq!(blocking(&checks(&bill, &left)), ["buyer_not_us"]);
    }

    /// A hostile document within the size limit: 800 lines of 10^13 at a rate of 10^13% and a calculation rate of
    /// 10^13, or two rates of 10^13% and 5% without their subtotals, once overflowed the purchase lines or their totals
    /// (a panic opening the document). Rates outside 0-100% and exchange rates a purchase cannot take are unreadable.
    #[test]
    fn hostile_rates_are_unreadable_not_a_panic() {
        let big = "10000000000000";
        let doc = |rows: String, rate: &str| {
            format!(
                r#"<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cac="{CAC}" xmlns:cbc="{CBC}"><cbc:ID>H-1</cbc:ID><cbc:IssueDate>2027-01-20</cbc:IssueDate><cbc:DocumentCurrencyCode>USD</cbc:DocumentCurrencyCode><cac:TaxExchangeRate><cbc:CalculationRate>{rate}</cbc:CalculationRate></cac:TaxExchangeRate><cac:AccountingSupplierParty><cac:Party><cac:PartyName><cbc:Name>X</cbc:Name></cac:PartyName></cac:Party></cac:AccountingSupplierParty>{rows}</Invoice>"#
            )
        };
        let line = |cat: &str, pct: &str| {
            format!(
                r#"<cac:InvoiceLine><cbc:ID>1</cbc:ID><cbc:LineExtensionAmount currencyID="USD">{big}</cbc:LineExtensionAmount><cac:Item><cbc:Name>x</cbc:Name><cac:ClassifiedTaxCategory><cbc:ID>{cat}</cbc:ID><cbc:Percent>{pct}</cbc:Percent></cac:ClassifiedTaxCategory></cac:Item></cac:InvoiceLine>"#
            )
        };
        let many = |cat: &str| (0..800).map(|_| line(cat, big)).collect::<String>();
        let mixed = (0..100).map(|i| line("S", if i % 2 == 0 { big } else { "5" })).collect::<String>();
        for xml in [doc(many("AE"), big), doc(many("S"), big), doc(mixed, "3.6725")] {
            let p = parse_ubl(&xml).unwrap();
            assert!(p.lines.iter().all(|l| l.tax_percent.is_none_or(|r| r <= Decimal::ONE_HUNDRED)));
            let e = expense_from(&p, None, None, None, None);
            let _ = (e.parts(), e.totals(), e.validate());
        }
        let p = parse_ubl(&doc(many("S"), big)).unwrap();
        assert_eq!((p.exchange_rate, p.checks.contains(&"exchange_rate_missing".into())), (None, true));
    }

    /// An exchange rate of zero or below reads as none: the review shows it missing before a conversion refuses it.
    #[test]
    fn a_zero_or_negative_exchange_rate_is_missing() {
        let usd = SAMPLE.replace("currencyID=\"AED\"", "currencyID=\"USD\"").replace(">AED<", ">USD<");
        for rate in ["0", "-3.6725"] {
            let xml = usd.replace(
                "<cac:AccountingSupplierParty>",
                &format!("<cac:TaxExchangeRate><cbc:CalculationRate>{rate}</cbc:CalculationRate></cac:TaxExchangeRate><cac:AccountingSupplierParty>"),
            );
            let p = parse_ubl(&xml).unwrap();
            assert_eq!(p.exchange_rate, None, "{rate}");
            assert!(p.checks.contains(&"exchange_rate_missing".to_string()), "{rate}: {:?}", p.checks);
        }
        let ok = usd.replace("<cac:AccountingSupplierParty>", "<cac:TaxExchangeRate><cbc:CalculationRate>3.6725</cbc:CalculationRate></cac:TaxExchangeRate><cac:AccountingSupplierParty>");
        assert_eq!(parse_ubl(&ok).unwrap().exchange_rate, Some(dec("3.6725")));
    }

    /// A supplier's profit margin scheme invoice (category N at 5%, no VAT shown: Executive Regulation Art. 29(7)) is no
    /// rate error; its goods are bought for the scheme, with no input tax, even without its subtotal.
    #[test]
    fn a_margin_scheme_invoice_is_goods_bought_for_the_scheme() {
        let p = parse_ubl(&invoice_of(&[("99000.00", "N", "5")], "")).unwrap();
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        assert_eq!(suggest_treatment(&p), "margin_goods");
        let e = expense_from(&p, None, None, None, None);
        assert_eq!((e.treatment.as_str(), e.net_amount, e.vat_amount), ("margin_goods", dec("99000.00"), dec("0")));
        assert!(e.validate().is_ok());
        // Next to a standard-rated line, without subtotals: the document's VAT is the standard line's only.
        let mixed = invoice_of(&[("1000.00", "S", "5"), ("500.00", "N", "5")], "");
        let start = mixed.find("<cac:TaxSubtotal>").unwrap();
        let end = mixed.rfind("</cac:TaxSubtotal>").unwrap() + "</cac:TaxSubtotal>".len();
        let p = parse_ubl(&(mixed[..start].to_string() + &mixed[end..])).unwrap();
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        let got: Vec<(String, Decimal)> = expense_from(&p, None, None, None, None)
            .parts()
            .iter()
            .map(|l| (l.treatment.clone(), l.vat_amount))
            .collect();
        assert_eq!(got, [("standard".to_string(), dec("50.00")), ("margin_goods".to_string(), dec("0"))]);
    }

    /// A supplier not registered for VAT puts its TIN under the `TIN` tax scheme (IBT-032, as `pint_ae` writes it), and
    /// a buyer may be named so too: a TIN, never a TRN to check.
    #[test]
    fn a_tin_tax_scheme_is_no_trn() {
        let tin = |id: &str| {
            format!(
                "<cac:PartyTaxScheme><cbc:CompanyID>{id}</cbc:CompanyID><cac:TaxScheme><cbc:ID>TIN</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>"
            )
        };
        let xml = SAMPLE
            .replace(
                "<cac:PartyTaxScheme><cbc:CompanyID>100111222333003</cbc:CompanyID><cac:TaxScheme><cbc:ID>VAT</cbc:ID></cac:TaxScheme></cac:PartyTaxScheme>",
                &tin("1001112223"),
            )
            .replace(
                "<cac:AccountingCustomerParty><cac:Party>",
                &format!("<cac:AccountingCustomerParty><cac:Party>{}", tin("1007654321")),
            );
        let p = parse_ubl(&xml).unwrap();
        assert_eq!((p.supplier.trn.as_deref(), p.supplier.tin.as_deref()), (None, Some("1001112223")));
        assert!(!p.checks.contains(&"supplier_trn_invalid".to_string()), "{:?}", p.checks);
        assert_eq!((p.buyer.trn.as_deref(), p.buyer.tin.as_deref()), (None, Some("1007654321")));
        let us = Us { trn: Some("100765432100003".into()), tin: Some("1007654321".into()), ..Default::default() };
        assert!(blocking(&checks(&p, &us)).is_empty(), "{:?}", checks(&p, &us));
    }

    /// 0.30, 0.30, 0.30 and 0.10 at 5%: VAT 0.05; each line's 0.015 rounded up once left -0.01 on the last, which a
    /// purchase refuses (a line's VAT has its net's sign).
    #[test]
    fn rounding_never_turns_a_lines_vat_around() {
        let lines = [("0.30", "S", "5"), ("0.30", "S", "5"), ("0.30", "S", "5"), ("0.10", "S", "5")];
        let p = parse_ubl(&invoice_of(&lines, "")).unwrap();
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        let e = expense_from(&p, None, None, None, None);
        let vat: Vec<Decimal> = e.parts().iter().map(|l| l.vat_amount).collect();
        assert_eq!(vat.iter().copied().sum::<Decimal>(), dec("0.05"));
        assert!(vat.iter().all(|v| !v.is_sign_negative()), "{vat:?}");
        assert!(e.validate().is_ok());
    }

    /// Two customers each raise their own SB-001 for us (self-billing): two documents of two series, not one twice. Two
    /// copies of one invoice stored by one fetch (the same time): the second is the copy.
    #[test]
    fn duplicates_are_of_one_issuer_and_one_delivery() {
        let us = Us { trn: Some("100123456700003".into()), ..Default::default() };
        let stored = |p: Parsed, id: Uuid, second: i64| Stored {
            id,
            source: "asp".into(),
            status: "ready".into(),
            expense_id: None,
            received_at: time::OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(second),
            doc: InboundDoc { parsed: Some(p), ..Default::default() },
        };
        let raised = |buyer: &str| {
            let xml = SAMPLE.replace(">380<", ">389<").replace("100111222333003", "100123456700003");
            let mut p = parse_ubl(&xml.replace("SUP-001", "SB-001")).unwrap();
            p.buyer.trn = Some(buyer.into());
            p
        };
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let all = vec![
            stored(raised("100555666700003"), a, 0),
            stored(raised("100777888900003"), b, 1),
            stored(raised("100555666700003"), c, 2),
        ];
        assert!(raised_by_buyer(all[1].doc.parsed.as_ref().unwrap(), &us));
        assert_eq!(all[1].duplicate(&all, &[]), None, "another customer's series");
        assert_eq!(all[2].duplicate(&all, &[]), Some(Duplicate { kind: "inbound", id: a }), "same customer twice");
        let copy = |id| stored(parse_ubl(SAMPLE).unwrap(), id, 0);
        let all = vec![copy(a), copy(b)];
        assert_eq!(all[1].duplicate(&all, &[]), Some(Duplicate { kind: "inbound", id: a }));
        assert_eq!(all[0].duplicate(&all, &[]), None);
        let mut credit = parse_ubl(SAMPLE).unwrap();
        credit.kind = "credit_note".into();
        credit.uuid = None;
        assert_eq!(stored(credit, c, 2).duplicate(&all, &[]), None, "separate credit numbering");
    }

    #[test]
    fn import_tool_summary_labels_aed_total_as_aed() {
        let e = ExpenseData {
            supplier_name: "Cloud LLC".into(),
            document_number: Some("USD-1".into()),
            currency: "USD".into(),
            exchange_rate: Some(dec("3.6725")),
            net_amount: dec("100.00"),
            vat_amount: dec("0"),
            treatment: "zero".into(),
            ..Default::default()
        };
        assert_eq!(import_summary(&e), "Expense from Cloud LLC invoice USD-1: AED 367.25");
    }

    #[test]
    fn received_vat_is_shared_out_to_the_fils() {
        let line = |description: &str, net: &str| ParsedLine {
            description: description.into(),
            net: dec(net),
            tax_category: Some("S".into()),
            tax_percent: Some(dec("5")),
            ..Default::default()
        };
        let vat = |p: &Parsed| purchase_lines(p, None, None, None).iter().map(|l| l.vat_amount).collect::<Vec<_>>();
        // Lines netting to nothing with VAT stated: all of it on a line of its sign, else on the last line.
        let mut p =
            Parsed { lines: vec![line("Pallets returned", "-100"), line("Pallets", "100")], ..Default::default() };
        p.tax = dec("0.40");
        assert_eq!(vat(&p), [dec("0"), dec("0.40")]);
        p.tax = dec("-0.40");
        assert_eq!(vat(&p), [dec("-0.40"), dec("0")]);
        p.lines = vec![line("Sample", "0"), line("Sample", "0")];
        assert_eq!(vat(&p), [dec("0"), dec("-0.40")]);
        // Amounts whose product overflows a decimal are shared by ratio instead: the total stays exact.
        p.lines = vec![line("Tower", "10000000000000000"), line("Tower", "10000000000000000")];
        p.tax = dec("1000000000000000");
        assert_eq!(vat(&p), [dec("500000000000000"), dec("500000000000000")]);
        // A vehicle cost is a blocked category (`expenses::BLOCKED_CATEGORIES`): nothing of its VAT is recoverable.
        p.lines = vec![line("Fuel for the delivery van", "200")];
        p.tax = dec("10");
        let lines = purchase_lines(&p, None, None, None);
        assert_eq!(
            (lines[0].category.as_str(), lines[0].vat_amount, lines[0].recoverable_percent),
            ("vehicles", dec("10"), Decimal::ZERO)
        );
    }
}
