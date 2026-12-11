//! UAE e-invoice generation: Peppol PINT AE 1.0.5 (UBL 2.1).
//!
//! `check` reports, in form-field terms, everything the official Schematron would reject;
//! `to_xml` renders the issued document. Rule ids (ibr-xxx-ae) refer to the PINT AE Schematron.

use rust_decimal::Decimal;

use crate::calc::{self, Totals};
use crate::company::CompanyProfile;
use crate::customers::CustomerData;
use crate::error::{AppError, AppResult};
use crate::invoices::{InvoiceDoc, InvoiceInput, Line};
use crate::validate::Errors;

pub const CUSTOMIZATION_ID: &str = "urn:peppol:pint:billing-1@ae-1";
pub const PROFILE_ID: &str = "urn:peppol:bis:billing";
/// Peppol EAS code for the UAE Tax Identification Number.
pub const EAS_UAE_TIN: &str = "0235";
/// MoF predefined buyer endpoints (document is only reported to the FTA).
pub const ENDPOINT_DEEMED_SUPPLY: &str = "9900000097";
pub const ENDPOINT_EXPORT: &str = "9900000099";

const FLAG_FREE_ZONE: usize = 0;
const FLAG_DEEMED: usize = 1;
const FLAG_MARGIN: usize = 2;
const FLAG_AGENT: usize = 5;
const FLAG_EXPORT: usize = 7;

fn flag(doc: &InvoiceDoc, i: usize) -> bool {
    doc.input.transaction_flags.as_bytes().get(i) == Some(&b'1')
}

/// 380/381 for documents with taxable lines, 480/81 when every line is exempt or out of scope.
pub fn type_code(kind: &str, lines: &[Line]) -> &'static str {
    let out_of_scope = lines.iter().all(|l| l.tax_category == "E" || l.tax_category == "O");
    match (kind, out_of_scope) {
        ("credit_note", false) => "381",
        ("credit_note", true) => "81",
        (_, false) => "380",
        (_, true) => "480",
    }
}

/// The statement a tax invoice must carry when the recipient accounts for the tax (Executive Regulation,
/// Cabinet Decision 52/2017, Art. 59(1)(l)): "a statement that the Recipient is required to account for Tax,
/// and a reference to the relevant provision of the Decree-Law". The provision is the clause of Decree-Law
/// Art. 48 the goods type (BTAE-09) comes from: `DL8.48.3.x` oil, gas and hydrocarbons (Art. 48(3)),
/// `DL8.48.8.x` goods a Cabinet decision names under Art. 48(8). English and Arabic.
pub fn reverse_charge_statement(rc_goods_type: Option<&str>) -> (&'static str, &'static str) {
    if rc_goods_type.is_some_and(|c| c.starts_with("DL8.48.3.")) {
        (
            "Reverse charge: the recipient is required to account for the VAT on this supply (Article 48(3) of Federal Decree-Law No. 8 of 2017).",
            "احتساب عكسي: يلتزم المستلم باحتساب الضريبة على هذا التوريد (البند 3 من المادة 48 من المرسوم بقانون اتحادي رقم 8 لسنة 2017).",
        )
    } else {
        (
            "Reverse charge: the recipient is required to account for the VAT on this supply (Article 48(8) of Federal Decree-Law No. 8 of 2017).",
            "احتساب عكسي: يلتزم المستلم باحتساب الضريبة على هذا التوريد (البند 8 من المادة 48 من المرسوم بقانون اتحادي رقم 8 لسنة 2017).",
        )
    }
}

/// The statements a document needs: one per clause among its reverse-charge (`AE`) lines.
pub fn reverse_charge_statements(lines: &[Line]) -> Vec<(&'static str, &'static str)> {
    let mut out: Vec<_> = lines
        .iter()
        .filter(|l| l.tax_category == "AE")
        .map(|l| reverse_charge_statement(l.rc_goods_type.as_deref()))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A sale to a consumer (B2C): an individual buyer without a TRN, TIN or Peppol endpoint, and not a
/// deemed supply. E-invoicing covers B2B and B2G only (MD 243/2025, docs/E-INVOICING.md), so the
/// document skips the PINT AE buyer rules and is never sent to the ASP. It is still a numbered tax
/// invoice in the VAT return (Federal Decree-Law 8/2017 Art. 65(1)) and, the recipient not being a
/// Registrant, a simplified one (Executive Regulation, Cabinet Decision 52/2017, Art. 59(2) and
/// 59(5)(a); Art. 59(16) rules simplified invoices out only for e-invoices).
pub fn consumer(input: &InvoiceInput, buyer: &CustomerData) -> bool {
    buyer.kind == "individual"
        && buyer.trn.is_none()
        && buyer.tin.is_none()
        && buyer.peppol_endpoint.is_none()
        && input.transaction_flags.as_bytes().get(FLAG_DEEMED) != Some(&b'1')
}

/// Buyer Peppol endpoint (TIN, or a predefined endpoint for deemed supplies and exports).
pub fn buyer_endpoint(doc: &InvoiceDoc, buyer: &CustomerData) -> Option<String> {
    buyer.peppol_endpoint.clone().or_else(|| buyer.tin.clone()).or_else(|| {
        if flag(doc, FLAG_DEEMED) {
            Some(ENDPOINT_DEEMED_SUPPLY.into())
        } else if flag(doc, FLAG_EXPORT) {
            Some(ENDPOINT_EXPORT.into())
        } else {
            None
        }
    })
}

/// Pre-issue compliance check. Field names match the client form (`company.*`, `customer.*`, `lines.N.*`).
pub fn check(doc: &InvoiceDoc) -> AppResult<()> {
    let seller = doc.seller.as_ref().ok_or_else(|| AppError::internal("seller snapshot missing"))?;
    let buyer = &doc.customer.as_ref().ok_or_else(|| AppError::internal("customer snapshot missing"))?.data;
    let code = doc.type_code.as_deref().unwrap_or_default();
    let vat_document = code == "380" || code == "381";
    let mut e = Errors::default();

    // The seller's Peppol endpoint (IBT-034) is for e-invoices only.
    if seller.tin.is_none() && !doc.b2c {
        e.add("company.tin", "required");
    }
    if vat_document && seller.trn.is_none() {
        e.add("company.trn", "required");
    }
    for (i, l) in doc.input.lines.iter().enumerate() {
        if !seller.vat_registered && l.tax_category != "E" && l.tax_category != "O" {
            e.add(format!("lines.{i}.tax_category"), "requires_vat_registration");
        }
        // Goods carry a customs tariff (HS) code on an e-invoice (ibr-184/186-ae); a consumer's simplified tax
        // invoice is not an e-invoice (Executive Regulation Art. 59(2) asks only for a description).
        if !doc.b2c && (l.item_type == "G" || l.item_type == "B") && l.hs_code.is_none() {
            e.add(format!("lines.{i}.hs_code"), "required");
        }
    }
    if flag(doc, FLAG_MARGIN) || flag(doc, FLAG_AGENT) {
        e.add("transaction_flags", "unsupported"); // margin scheme / disclosed agent need extra parties
    }

    // The reverse charge needs the buyer's TRN on any tax invoice (no simplified one: Art. 59(5)).
    if doc.input.lines.iter().any(|l| l.tax_category == "AE") && buyer.trn.is_none() {
        e.add("customer.trn", "required"); // ibr-103-ae
    }
    // A consumer's document is not an e-invoice: none of the PINT AE buyer and payment rules apply.
    if !doc.b2c {
        match buyer_endpoint(doc, buyer) {
            None => e.add("customer.tin", "required"),
            Some(ep) => {
                let predefined = ep.starts_with("99");
                // Buyers on a predefined endpoint must still be identifiable (ibr-135-ae), except exports.
                if predefined && !flag(doc, FLAG_EXPORT) && buyer.trn.is_none() && buyer.legal_id.is_none() {
                    e.add("customer.trn", "required");
                }
                if !ep.starts_with('1') && !ep.starts_with('9') && buyer.legal_id.is_none() {
                    e.add("customer.legal_id", "required"); // ibr-149-ae
                }
            }
        }
        if buyer.legal_id.is_some() && buyer.legal_id_type.is_none() {
            e.add("customer.legal_id_type", "required"); // ibr-180-ae
        }
        if !vat_document && buyer.legal_id.is_none() {
            e.add("customer.legal_id", "required"); // ibr-136-ae
        }
        if buyer.kind != "individual" && buyer.legal_name.is_none() {
            e.add("customer.legal_name", "required");
        }
        if flag(doc, FLAG_FREE_ZONE) && buyer.trn.is_none() {
            e.add("customer.trn", "required"); // beneficiary id, ibr-007-ae
        }
        let has_iban = seller.bank.as_ref().is_some_and(|b| b.iban.is_some());
        if doc.input.kind == "invoice" && doc.input.payment_means == "30" && !has_iban {
            e.add("payment_means", "requires_iban"); // ibr-192-ae
        }
    }
    e.finish()
}

// ---------------------------------------------------------------------------
// XML rendering
// ---------------------------------------------------------------------------

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters are not allowed in XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// Minimal streaming writer: every element is opened and closed explicitly, so order is visible.
struct Xml(String);

impl Xml {
    fn open(&mut self, tag: &str) {
        self.0 += &format!("<{tag}>");
    }
    fn close(&mut self, tag: &str) {
        self.0 += &format!("</{tag}>");
    }
    fn leaf(&mut self, tag: &str, text: &str) {
        self.0 += &format!("<{tag}>{}</{tag}>", esc(text));
    }
    fn leaf_opt(&mut self, tag: &str, text: Option<&str>) {
        if let Some(t) = text {
            self.leaf(tag, t);
        }
    }
    fn leaf_attr(&mut self, tag: &str, attrs: &[(&str, &str)], text: &str) {
        let a: String = attrs.iter().map(|(k, v)| format!(" {k}=\"{}\"", esc(v))).collect();
        self.0 += &format!("<{tag}{a}>{}</{tag}>", esc(text));
    }
    fn amount(&mut self, tag: &str, currency: &str, value: Decimal) {
        self.leaf_attr(tag, &[("currencyID", currency)], &value.to_string());
    }
}

fn address(x: &mut Xml, tag: &str, a: &crate::company::Address) {
    x.open(tag);
    x.leaf("cbc:StreetName", &a.street);
    x.leaf_opt("cbc:AdditionalStreetName", a.additional.as_deref());
    x.leaf("cbc:CityName", &a.city);
    x.leaf_opt("cbc:PostalZone", a.postal_code.as_deref().or(a.po_box.as_deref()));
    x.leaf_opt("cbc:CountrySubentity", a.subdivision());
    if let Some(b) = &a.building {
        x.open("cac:AddressLine");
        x.leaf("cbc:Line", b);
        x.close("cac:AddressLine");
    }
    x.open("cac:Country");
    x.leaf("cbc:IdentificationCode", &a.country);
    x.close("cac:Country");
    x.close(tag);
}

fn tax_scheme(x: &mut Xml, company_id: &str, scheme: &str) {
    x.open("cac:PartyTaxScheme");
    x.leaf("cbc:CompanyID", company_id);
    x.open("cac:TaxScheme");
    x.leaf("cbc:ID", scheme);
    x.close("cac:TaxScheme");
    x.close("cac:PartyTaxScheme");
}

/// `PartyLegalEntity/CompanyID` with the UAE registration type (BTAE-15/16) and authority or passport country.
fn legal_entity(
    x: &mut Xml,
    name: &str,
    id: Option<&str>,
    id_type: Option<&str>,
    authority: Option<&str>,
    passport: Option<&str>,
) {
    x.open("cac:PartyLegalEntity");
    x.leaf("cbc:RegistrationName", name);
    if let Some(id) = id {
        let mut attrs: Vec<(&str, &str)> = Vec::new();
        if let Some(t) = id_type {
            attrs.push(("schemeAgencyID", t));
            match t {
                "TL" => attrs.extend(authority.map(|a| ("schemeAgencyName", a))),
                "PAS" => attrs.extend(passport.map(|c| ("schemeAgencyName", c))),
                _ => {}
            }
        }
        x.leaf_attr("cbc:CompanyID", &attrs, id);
    }
    x.close("cac:PartyLegalEntity");
}

fn contact(x: &mut Xml, phone: Option<&str>, email: Option<&str>) {
    if phone.is_some() || email.is_some() {
        x.open("cac:Contact");
        x.leaf_opt("cbc:Telephone", phone);
        x.leaf_opt("cbc:ElectronicMail", email);
        x.close("cac:Contact");
    }
}

fn seller_party(x: &mut Xml, s: &CompanyProfile) {
    x.open("cac:AccountingSupplierParty");
    x.open("cac:Party");
    x.leaf_attr("cbc:EndpointID", &[("schemeID", EAS_UAE_TIN)], s.tin.as_deref().unwrap_or_default());
    if let Some(t) = &s.trade_name {
        x.open("cac:PartyName");
        x.leaf("cbc:Name", t);
        x.close("cac:PartyName");
    }
    address(x, "cac:PostalAddress", &s.address);
    match (&s.trn, s.vat_registered) {
        (Some(trn), true) => tax_scheme(x, trn, "VAT"),
        _ => tax_scheme(x, s.tin.as_deref().unwrap_or_default(), "TIN"), // IBT-032 when not VAT registered
    }
    legal_entity(
        x,
        &s.legal_name,
        Some(&s.legal_id),
        Some(&s.legal_id_type),
        s.legal_id_authority.as_deref(),
        s.passport_country.as_deref(),
    );
    contact(x, s.phone.as_deref(), s.email.as_deref());
    x.close("cac:Party");
    x.close("cac:AccountingSupplierParty");
}

fn buyer_party(x: &mut Xml, doc: &InvoiceDoc, b: &CustomerData) {
    x.open("cac:AccountingCustomerParty");
    x.open("cac:Party");
    x.leaf_attr("cbc:EndpointID", &[("schemeID", EAS_UAE_TIN)], &buyer_endpoint(doc, b).unwrap_or_default());
    x.open("cac:PartyName");
    x.leaf("cbc:Name", &b.name);
    x.close("cac:PartyName");
    address(x, "cac:PostalAddress", &b.address);
    if let Some(trn) = &b.trn {
        tax_scheme(x, trn, "VAT");
    }
    legal_entity(
        x,
        b.legal_name(),
        b.legal_id.as_deref(),
        b.legal_id_type.as_deref(),
        b.legal_id_authority.as_deref(),
        b.passport_country.as_deref(),
    );
    contact(x, b.phone.as_deref(), b.email.as_deref());
    x.close("cac:Party");
    x.close("cac:AccountingCustomerParty");
}

fn tax_category(x: &mut Xml, tag: &str, category: &str, exemption: Option<&str>, reason: Option<&str>) {
    x.open(tag);
    x.leaf("cbc:ID", category);
    if let Some(rate) = calc::display_rate(category) {
        x.leaf("cbc:Percent", &rate.to_string());
    }
    if let Some(code) = exemption {
        x.leaf("cbc:TaxExemptionReasonCode", code);
    }
    x.leaf_opt("cbc:TaxExemptionReason", reason);
    x.open("cac:TaxScheme");
    x.leaf("cbc:ID", "VAT");
    x.close("cac:TaxScheme");
    x.close(tag);
}

fn line(x: &mut Xml, credit: bool, i: usize, l: &Line, t: &calc::LineTotals, cur: &str) {
    let (tag, qty_tag) = if credit {
        ("cac:CreditNoteLine", "cbc:CreditedQuantity")
    } else {
        ("cac:InvoiceLine", "cbc:InvoicedQuantity")
    };
    x.open(tag);
    x.leaf("cbc:ID", &(i + 1).to_string());
    x.leaf_attr(qty_tag, &[("unitCode", &l.unit_code)], &l.quantity.normalize().to_string());
    x.amount("cbc:LineExtensionAmount", cur, t.net);
    if !t.discount.is_zero() {
        x.open("cac:AllowanceCharge");
        x.leaf("cbc:ChargeIndicator", "false");
        x.leaf("cbc:AllowanceChargeReasonCode", "95");
        x.leaf("cbc:AllowanceChargeReason", "Discount");
        x.leaf("cbc:MultiplierFactorNumeric", &l.discount_percent.unwrap_or_default().normalize().to_string());
        x.amount("cbc:Amount", cur, t.discount);
        x.amount("cbc:BaseAmount", cur, t.gross);
        x.close("cac:AllowanceCharge");
    }
    x.open("cac:Item");
    x.leaf("cbc:Description", &l.description);
    let name: String = l.name.clone().unwrap_or_else(|| l.description.chars().take(100).collect());
    x.leaf("cbc:Name", &name);
    if let Some(gtin) = &l.gtin {
        x.open("cac:StandardItemIdentification");
        x.leaf_attr("cbc:ID", &[("schemeID", "0160")], gtin);
        x.close("cac:StandardItemIdentification");
    }
    x.open("cac:CommodityClassification");
    x.leaf_opt("cbc:NatureCode", l.rc_goods_type.as_deref());
    x.leaf("cbc:CommodityCode", &l.item_type);
    if let Some(hs) = &l.hs_code {
        x.leaf_attr("cbc:ItemClassificationCode", &[("listID", "HS")], hs);
    }
    x.close("cac:CommodityClassification");
    // IBT-185, "why no VAT is being charged": on a reverse-charge line, the Art. 59(1)(l) statement.
    let reason = (l.tax_category == "AE").then(|| reverse_charge_statement(l.rc_goods_type.as_deref()).0);
    tax_category(x, "cac:ClassifiedTaxCategory", &l.tax_category, l.exemption_code.as_deref(), reason);
    x.close("cac:Item");
    x.open("cac:Price");
    x.amount("cbc:PriceAmount", cur, l.unit_price.normalize());
    x.leaf_attr("cbc:BaseQuantity", &[("unitCode", &l.unit_code)], "1");
    // Gross price is mandatory in PINT AE (ibr-126-ae); discounts are expressed at line level instead.
    x.open("cac:AllowanceCharge");
    x.leaf("cbc:ChargeIndicator", "false");
    x.amount("cbc:Amount", cur, Decimal::ZERO);
    x.amount("cbc:BaseAmount", cur, l.unit_price.normalize());
    x.close("cac:AllowanceCharge");
    x.close("cac:Price");
    x.open("cac:ItemPriceExtension");
    x.amount("cbc:Amount", "AED", t.net_aed + t.tax_aed); // BTAE-10
    if l.tax_category != "E" {
        x.open("cac:TaxTotal");
        x.amount("cbc:TaxAmount", "AED", t.tax_aed); // BTAE-08
        x.close("cac:TaxTotal");
    }
    x.close("cac:ItemPriceExtension");
    x.close(tag);
}

fn tax_totals(x: &mut Xml, totals: &Totals, cur: &str) {
    x.open("cac:TaxTotal");
    x.amount("cbc:TaxAmount", cur, totals.tax_total);
    for b in &totals.breakdown {
        x.open("cac:TaxSubtotal");
        x.amount("cbc:TaxableAmount", cur, b.taxable);
        x.amount("cbc:TaxAmount", cur, b.tax);
        tax_category(x, "cac:TaxCategory", &b.category, None, None);
        x.close("cac:TaxSubtotal");
    }
    x.close("cac:TaxTotal");
    if cur != "AED" {
        x.open("cac:TaxTotal");
        x.amount("cbc:TaxAmount", "AED", totals.tax_total_aed); // IBT-111
        x.close("cac:TaxTotal");
    }
}

fn exchange_rate(x: &mut Xml, cur: &str, rate: Decimal) {
    x.open("cac:TaxExchangeRate");
    x.leaf("cbc:SourceCurrencyCode", cur);
    x.leaf("cbc:TargetCurrencyCode", "AED");
    x.leaf("cbc:CalculationRate", &rate.normalize().to_string());
    x.close("cac:TaxExchangeRate");
}

/// Renders an issued document as PINT AE UBL 2.1 XML.
pub fn to_xml(number: &str, doc: &InvoiceDoc) -> AppResult<String> {
    let seller = doc.seller.as_ref().ok_or_else(|| AppError::internal("not issued"))?;
    let buyer = &doc.customer.as_ref().ok_or_else(|| AppError::internal("not issued"))?.data;
    let input = &doc.input;
    let credit = input.kind == "credit_note";
    let cur = input.currency.as_str();
    let totals = doc.totals();
    let (root, ns) = if credit { ("CreditNote", "CreditNote-2") } else { ("Invoice", "Invoice-2") };

    let mut x = Xml(String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
    x.0 += &format!(
        "<{root} xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:{ns}\" \
         xmlns:cac=\"urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2\" \
         xmlns:cbc=\"urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2\">"
    );
    x.leaf("cbc:CustomizationID", CUSTOMIZATION_ID);
    x.leaf("cbc:ProfileID", PROFILE_ID);
    x.leaf("cbc:ProfileExecutionID", &input.transaction_flags); // BTAE-02
    x.leaf("cbc:ID", number);
    x.leaf("cbc:UUID", &doc.uuid.map(|u| u.to_string()).unwrap_or_default()); // BTAE-07
    x.leaf("cbc:IssueDate", &input.issue_date);
    if let Some(at) = doc
        .issued_at
        .as_deref()
        .and_then(|t| time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
    {
        let gst = at.to_offset(time::macros::offset!(+4));
        x.leaf("cbc:IssueTime", &format!("{:02}:{:02}:{:02}+04:00", gst.hour(), gst.minute(), gst.second()));
    }
    // The tax point date must be strictly before the issue date (ibr-141-ae) and is not allowed on credit notes.
    let tax_point = input.supply_date.as_deref().filter(|d| !credit && *d < input.issue_date.as_str());
    if credit {
        x.leaf("cbc:CreditNoteTypeCode", doc.type_code.as_deref().unwrap_or("381"));
    } else {
        x.leaf_opt("cbc:DueDate", input.due_date.as_deref());
        x.leaf("cbc:InvoiceTypeCode", doc.type_code.as_deref().unwrap_or("380"));
    }
    x.leaf_opt("cbc:Note", input.notes.as_deref());
    if !credit {
        x.leaf_opt("cbc:TaxPointDate", tax_point);
    }
    x.leaf("cbc:DocumentCurrencyCode", cur);
    if cur != "AED" {
        x.leaf("cbc:TaxCurrencyCode", "AED");
    }
    x.leaf_opt("cbc:BuyerReference", input.buyer_reference.as_deref());
    if let (Some(s), Some(e)) = (&input.period_start, &input.period_end) {
        x.open("cac:InvoicePeriod");
        x.leaf("cbc:StartDate", s);
        x.leaf("cbc:EndDate", e);
        x.close("cac:InvoicePeriod");
    }
    if let (true, Some(cn)) = (credit, &input.credit_note) {
        x.open("cac:DiscrepancyResponse");
        x.leaf("cbc:ResponseCode", &cn.reason_code); // BTAE-03
        x.leaf_opt("cbc:Description", cn.reason.as_deref());
        x.close("cac:DiscrepancyResponse");
    }
    if let Some(po) = &input.purchase_order {
        x.open("cac:OrderReference");
        x.leaf("cbc:ID", po);
        x.close("cac:OrderReference");
    }
    // Preceding invoice reference (IBG-03): the invoice a credit note corrects or a debit note adds to.
    let preceding = if credit { input.credit_note.as_ref() } else { input.debit_note.as_ref() };
    if let Some(cn) = preceding {
        if let Some(n) = &cn.original_number {
            x.open("cac:BillingReference");
            x.open("cac:InvoiceDocumentReference");
            x.leaf("cbc:ID", n);
            x.leaf_opt("cbc:IssueDate", cn.original_issue_date.as_deref());
            x.close("cac:InvoiceDocumentReference");
            x.close("cac:BillingReference");
        }
    }
    if cur != "AED" {
        x.open("cac:AdditionalDocumentReference");
        x.leaf("cbc:ID", "AED");
        x.leaf("cbc:DocumentTypeCode", "aedtotal-incl-vat");
        x.leaf("cbc:DocumentDescription", &totals.tax_inclusive_aed.to_string()); // BTAE-20
        x.close("cac:AdditionalDocumentReference");
    }
    seller_party(&mut x, seller);
    buyer_party(&mut x, doc, buyer);
    if flag(doc, FLAG_FREE_ZONE) {
        x.open("cac:BuyerCustomerParty");
        x.open("cac:Party");
        x.open("cac:PartyIdentification");
        x.leaf("cbc:ID", buyer.trn.as_deref().unwrap_or_default()); // BTAE-01 beneficiary
        x.close("cac:PartyIdentification");
        x.close("cac:Party");
        x.close("cac:BuyerCustomerParty");
    }
    // Exports leaving the UAE must state where the goods are delivered (ibr-152-ae).
    if flag(doc, FLAG_EXPORT) && buyer.address.country != "AE" {
        x.open("cac:Delivery");
        x.open("cac:DeliveryLocation");
        address(&mut x, "cac:Address", &buyer.address);
        x.close("cac:DeliveryLocation");
        x.close("cac:Delivery");
    }
    x.open("cac:PaymentMeans");
    x.leaf("cbc:PaymentMeansCode", &input.payment_means);
    if let Some(bank) =
        seller.bank.as_ref().filter(|b| b.iban.is_some() && ["30", "42"].contains(&input.payment_means.as_str()))
    {
        x.open("cac:PayeeFinancialAccount");
        x.leaf("cbc:ID", bank.iban.as_deref().unwrap_or_default());
        x.leaf_opt("cbc:Name", bank.account_name.as_deref());
        if let Some(swift) = &bank.swift {
            x.open("cac:FinancialInstitutionBranch");
            x.leaf("cbc:ID", swift);
            x.close("cac:FinancialInstitutionBranch");
        }
        x.close("cac:PayeeFinancialAccount");
    }
    x.close("cac:PaymentMeans");
    if let Some(terms) = &input.terms {
        x.open("cac:PaymentTerms");
        x.leaf("cbc:Note", terms);
        x.close("cac:PaymentTerms");
    }
    // UBL places the exchange rate before tax totals in invoices, and before allowances in credit notes.
    if cur != "AED" {
        exchange_rate(&mut x, cur, doc.fx());
    }
    tax_totals(&mut x, &totals, cur);
    x.open("cac:LegalMonetaryTotal");
    x.amount("cbc:LineExtensionAmount", cur, totals.line_total);
    x.amount("cbc:TaxExclusiveAmount", cur, totals.tax_exclusive);
    x.amount("cbc:TaxInclusiveAmount", cur, totals.tax_inclusive);
    x.amount("cbc:PayableAmount", cur, totals.tax_inclusive);
    x.close("cac:LegalMonetaryTotal");
    for (i, (l, t)) in input.lines.iter().zip(&totals.lines).enumerate() {
        line(&mut x, credit, i, l, t, cur);
    }
    x.0 += &format!("</{root}>\n");
    Ok(x.0)
}

#[cfg(test)]
pub mod tests {
    use std::str::FromStr;

    use super::*;
    use crate::company::{Address, Bank};
    use crate::customers::Customer;
    use crate::invoices::{CreditNoteRef, InvoiceInput};

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    pub fn seller() -> CompanyProfile {
        CompanyProfile {
            legal_name: "Falcon Trading L.L.C".into(),
            trade_name: Some("Falcon & Sons".into()),
            legal_form: "llc".into(),
            legal_id: "1234567".into(),
            legal_id_authority: Some("Dubai Department of Economy and Tourism".into()),
            vat_registered: true,
            trn: Some("100123456700003".into()),
            tin: Some("1001234567".into()),
            address: Address {
                street: "Sheikh Zayed Road".into(),
                building: Some("Tower 1, Office 1203".into()),
                city: "Dubai".into(),
                emirate: Some("DXB".into()),
                country: "AE".into(),
                ..Default::default()
            },
            phone: Some("+97143001234".into()),
            email: Some("billing@falcon.ae".into()),
            bank: Some(Bank {
                iban: Some("AE070331234567890123456".into()),
                account_name: Some("Falcon Trading".into()),
                swift: Some("EBILAEAD".into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    pub fn buyer() -> Customer {
        Customer {
            id: uuid::Uuid::nil(),
            created_at: String::new(),
            updated_at: String::new(),
            data: CustomerData {
                kind: "business".into(),
                name: "Oasis Retail".into(),
                legal_name: Some("Oasis Retail LLC".into()),
                trn: Some("100765432100003".into()),
                tin: Some("1007654321".into()),
                legal_id_type: Some("TL".into()),
                legal_id: Some("CN-998877".into()),
                legal_id_authority: Some("Abu Dhabi DED".into()),
                address: Address {
                    street: "Khalifa Street".into(),
                    city: "Abu Dhabi".into(),
                    emirate: Some("AUH".into()),
                    country: "AE".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
        }
    }

    fn l(desc: &str, item: &str, hs: Option<&str>, qty: &str, price: &str, disc: Option<&str>, cat: &str) -> Line {
        Line {
            description: desc.into(),
            item_type: item.into(),
            hs_code: hs.map(Into::into),
            quantity: d(qty),
            unit_code: "H87".into(),
            unit_price: d(price),
            discount_percent: disc.map(d),
            tax_category: cat.into(),
            exemption_code: (cat == "E").then(|| "DL8.46.2".into()),
            ..Default::default()
        }
    }

    /// Sample documents used by the unit tests and by `tests/pint_ae_samples.rs`
    /// (which writes them to disk for Schematron/XSD validation).
    pub fn samples() -> Vec<(&'static str, String)> {
        let base = |kind: &str, currency: &str, lines: Vec<Line>| InvoiceDoc {
            input: InvoiceInput {
                kind: kind.into(),
                issue_date: "2027-01-15".into(),
                due_date: (kind == "invoice").then(|| "2027-02-14".into()),
                supply_date: Some("2027-01-10".into()),
                currency: currency.into(),
                exchange_rate: (currency != "AED").then(|| d("3.6725")),
                purchase_order: Some("PO-77 <urgent> & co".into()),
                notes: Some("Thank you for your business".into()),
                terms: Some("30 days".into()),
                lines,
                ..Default::default()
            },
            uuid: Some(uuid::Uuid::from_u128(0x4b6000ca_0128_4bdc_99a6_406f2909247f)),
            issued_at: Some("2027-01-15T08:30:00Z".into()),
            seller: Some(seller()),
            customer: Some(buyer()),
            ..Default::default()
        };
        let mut standard = base(
            "invoice",
            "AED",
            vec![
                l("Laptop 14\"", "G", Some("847130"), "2", "4999.995", Some("10"), "S"),
                l("Installation service", "S", None, "3.5", "250", None, "S"),
                l("Export packaging", "G", Some("481910"), "1", "120", None, "Z"),
                l("Staff apartment rent", "S", None, "1", "6000", None, "E"),
            ],
        );
        standard.type_code = Some(type_code("invoice", &standard.input.lines).into());

        let mut usd = base("invoice", "USD", vec![l("Consulting", "S", None, "10", "150", None, "S")]);
        usd.type_code = Some("380".into());

        let mut credit = base(
            "credit_note",
            "AED",
            vec![l("Laptop 14\" (returned)", "G", Some("847130"), "1", "4999.995", None, "S")],
        );
        credit.input.credit_note = Some(CreditNoteRef {
            original_number: Some("INV-00001".into()),
            original_issue_date: Some("2027-01-15".into()),
            reason_code: "DL8.61.1.D".into(),
            reason: Some("Goods returned".into()),
            ..Default::default()
        });
        credit.type_code = Some("381".into());

        let mut debit =
            base("invoice", "AED", vec![l("Installation service (extra hours)", "S", None, "2", "250", None, "S")]);
        debit.input.debit_note = Some(CreditNoteRef {
            original_number: Some("INV-00001".into()),
            original_issue_date: Some("2027-01-15".into()),
            reason_code: "DL8.61.1.C".into(),
            ..Default::default()
        });
        debit.type_code = Some(type_code("invoice", &debit.input.lines).into());

        let mut reverse = base(
            "invoice",
            "AED",
            vec![Line {
                rc_goods_type: Some("DL8.48.8.2".into()),
                gtin: Some("04012345123456".into()),
                ..l("Smartphones (bulk)", "G", Some("851713"), "100", "1500", None, "AE")
            }],
        );
        reverse.type_code = Some("380".into());

        let mut exempt_only = base("invoice", "AED", vec![l("Residential lease", "S", None, "1", "60000", None, "E")]);
        exempt_only.type_code = Some(type_code("invoice", &exempt_only.input.lines).into());

        let mut export =
            base("invoice", "AED", vec![l("Dates (export)", "G", Some("080410"), "500", "12.5", None, "Z")]);
        export.input.transaction_flags = "00000001".into();
        export.customer.as_mut().unwrap().data = CustomerData {
            kind: "business".into(),
            name: "Riyadh Foods".into(),
            legal_name: Some("Riyadh Foods Co.".into()),
            address: Address {
                street: "King Fahd Road".into(),
                city: "Riyadh".into(),
                region: Some("Riyadh Province".into()),
                country: "SA".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        export.type_code = Some("380".into());

        [
            ("standard-invoice", standard),
            ("foreign-currency-invoice", usd),
            ("credit-note", credit),
            ("debit-note", debit),
            ("reverse-charge-invoice", reverse),
            ("out-of-scope-invoice", exempt_only),
            ("export-invoice", export),
        ]
        .into_iter()
        .map(|(name, doc)| {
            check(&doc).unwrap_or_else(|e| panic!("{name} fails pre-issue check: {e:?}"));
            (name, to_xml(&format!("T-{name}"), &doc).unwrap())
        })
        .collect()
    }

    #[test]
    fn renders_well_formed_documents() {
        for (name, xml) in samples() {
            assert!(xml.contains(CUSTOMIZATION_ID), "{name}");
            assert!(xml.contains("<cbc:EndpointID schemeID=\"0235\">1001234567</cbc:EndpointID>"), "{name}");
            assert!(!xml.contains("<urgent>"), "{name}: text must be escaped");
        }
        let all = samples();
        let usd = &all.iter().find(|(n, _)| *n == "foreign-currency-invoice").unwrap().1;
        assert!(usd.contains("<cbc:TaxCurrencyCode>AED</cbc:TaxCurrencyCode>"));
        assert!(usd.contains("<cbc:TaxAmount currencyID=\"AED\">275.44</cbc:TaxAmount>")); // 75 × 3.6725
        let cn = &all.iter().find(|(n, _)| *n == "credit-note").unwrap().1;
        assert!(cn.starts_with("<?xml") && cn.contains("<CreditNote ") && cn.contains("DL8.61.1.D"));
        assert!(!cn.contains("TaxPointDate"));
        // A debit note is a tax invoice (380) that names the invoice it adds to.
        let dn = &all.iter().find(|(n, _)| *n == "debit-note").unwrap().1;
        assert!(dn.contains("<Invoice ") && dn.contains("<cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode>"));
        assert!(dn.contains(
            "<cac:InvoiceDocumentReference><cbc:ID>INV-00001</cbc:ID><cbc:IssueDate>2027-01-15</cbc:IssueDate>"
        ));
        let rc = &all.iter().find(|(n, _)| *n == "reverse-charge-invoice").unwrap().1;
        assert!(rc.contains("<cbc:TaxExemptionReason>Reverse charge: the recipient is required to account for the VAT on this supply (Article 48(8) of Federal Decree-Law No. 8 of 2017).</cbc:TaxExemptionReason>"));
        let export = &all.iter().find(|(n, _)| *n == "export-invoice").unwrap().1;
        assert!(export.contains(">9900000099</cbc:EndpointID>"));
    }

    /// `PINT_AE_OUT=dir cargo test write_samples` dumps the samples for scripts/validate-pint-ae.sh.
    #[test]
    fn write_samples() {
        if let Ok(dir) = std::env::var("PINT_AE_OUT") {
            std::fs::create_dir_all(&dir).unwrap();
            for (name, xml) in samples() {
                std::fs::write(format!("{dir}/{name}.xml"), xml).unwrap();
            }
        }
    }

    #[test]
    fn reverse_charge_statement_names_the_clause() {
        let rc =
            |code: &str| Line { rc_goods_type: Some(code.into()), ..l("x", "G", Some("851713"), "1", "1", None, "AE") };
        let s = l("x", "S", None, "1", "1", None, "S");
        assert!(reverse_charge_statements(std::slice::from_ref(&s)).is_empty());
        let one = reverse_charge_statements(&[rc("DL8.48.8.2"), rc("DL8.48.8.1"), s.clone()]);
        assert_eq!(one.len(), 1, "one statement per clause");
        assert!(one[0].0.contains("Article 48(8)") && one[0].1.contains("البند 8 من المادة 48"));
        let both = reverse_charge_statements(&[rc("DL8.48.3.1"), rc("DL8.48.8.3")]);
        assert_eq!(both.len(), 2);
        assert!(both.iter().any(|(en, _)| en.contains("Article 48(3)")));
    }

    #[test]
    fn type_codes() {
        let s = l("x", "S", None, "1", "1", None, "S");
        let e = l("x", "S", None, "1", "1", None, "E");
        assert_eq!(type_code("invoice", &[s.clone(), e.clone()]), "380");
        assert_eq!(type_code("invoice", std::slice::from_ref(&e)), "480");
        assert_eq!(type_code("credit_note", &[e]), "81");
        assert_eq!(type_code("credit_note", &[s]), "381");
    }

    #[test]
    fn check_reports_missing_buyer_identity() {
        let mut doc = InvoiceDoc {
            input: InvoiceInput { lines: vec![l("x", "S", None, "1", "1", None, "AE")], ..Default::default() },
            seller: Some(CompanyProfile { bank: None, ..seller() }),
            customer: Some(buyer()),
            type_code: Some("380".into()),
            ..Default::default()
        };
        doc.customer.as_mut().unwrap().data.trn = None;
        doc.customer.as_mut().unwrap().data.tin = None;
        let AppError::Validation(fields) = check(&doc).unwrap_err() else { panic!() };
        let fields: Vec<String> = fields.into_iter().map(|(f, c)| format!("{f}={c}")).collect();
        assert!(fields.contains(&"customer.tin=required".into()), "{fields:?}");
        assert!(fields.contains(&"customer.trn=required".into()), "{fields:?}");
        assert!(fields.contains(&"payment_means=requires_iban".into()), "{fields:?}");
    }

    #[test]
    fn consumers_get_no_einvoice_rules_but_keep_the_vat_ones() {
        let mut person = buyer().data;
        person.kind = "individual".into();
        let input = InvoiceInput::default();
        assert!(!consumer(&input, &person), "a TRN makes it a business sale");
        (person.trn, person.tin, person.legal_id) = (None, None, None);
        assert!(consumer(&input, &person));
        assert!(!consumer(&InvoiceInput { transaction_flags: "01000000".into(), ..Default::default() }, &person));
        assert!(!consumer(&input, &CustomerData { peppol_endpoint: Some("1234567890".into()), ..person.clone() }));
        assert!(!consumer(&input, &CustomerData { kind: "business".into(), ..person.clone() }));

        let mut doc = InvoiceDoc {
            input: InvoiceInput { lines: vec![l("x", "S", None, "1", "1", None, "S")], ..Default::default() },
            seller: Some(CompanyProfile { bank: None, tin: None, ..seller() }),
            customer: Some(Customer { data: person, ..buyer() }),
            type_code: Some("380".into()),
            b2c: true,
            ..Default::default()
        };
        check(&doc).unwrap();
        // Still a tax invoice: the seller's TRN, and never under the reverse charge.
        doc.seller.as_mut().unwrap().trn = None;
        doc.input.lines[0].tax_category = "AE".into();
        let AppError::Validation(fields) = check(&doc).unwrap_err() else { panic!() };
        let fields: Vec<String> = fields.into_iter().map(|(f, c)| format!("{f}={c}")).collect();
        assert_eq!(fields, ["company.trn=required", "customer.trn=required"]);
    }
}
