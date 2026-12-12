//! UAE e-invoice generation: Peppol PINT AE 1.0.5 (UBL 2.1).
//!
//! `check` reports, in form-field terms, everything the official Schematron would reject;
//! `to_xml` renders the issued document. Rule ids (ibr-xxx-ae) refer to the PINT AE Schematron.
//!
//! Self-billed invoices and credit notes (`kind: self_billed`, a credit note with a `credit_note` reference) follow
//! PINT AE Self-Billing 1.0.5 (https://docs.peppol.eu/poac/ae/v1.0.5/pint-ae-sb/): the same data model with their
//! own identifiers and type codes, the supplier as seller (AccountingSupplierParty) and the company, which issues
//! it, as buyer.

use rust_decimal::Decimal;

use crate::calc::{self, Totals};
use crate::company::CompanyProfile;
use crate::customers::CustomerData;
use crate::error::{AppError, AppResult};
use crate::invoices::{InvoiceDoc, InvoiceInput, Line};
use crate::validate::Errors;

pub const CUSTOMIZATION_ID: &str = "urn:peppol:pint:billing-1@ae-1";
pub const PROFILE_ID: &str = "urn:peppol:bis:billing";
/// PINT AE Self-Billing BIS, section 5.1.1.
pub const SELF_BILLING_CUSTOMIZATION_ID: &str = "urn:peppol:pint:selfbilling-1@ae-1";
pub const SELF_BILLING_PROFILE_ID: &str = "urn:peppol:bis:selfbilling";
/// Peppol EAS code for the UAE Tax Identification Number.
pub const EAS_UAE_TIN: &str = "0235";
/// MoF predefined buyer endpoints (document is only reported to the FTA).
pub const ENDPOINT_DEEMED_SUPPLY: &str = "9900000097";
pub const ENDPOINT_EXPORT: &str = "9900000099";

// Positions in the transaction type flags (BTAE-02, PINT AE BIS 1.5.2 table 1).
const FLAG_FREE_ZONE: usize = 0;
const FLAG_DEEMED: usize = 1;
pub const FLAG_MARGIN: usize = 2;
pub const FLAG_AGENT: usize = 5;
const FLAG_EXPORT: usize = 7;
/// Flags a self-billed invoice may carry: summary invoice and continuous supply. The others describe sales we
/// make (free zone, deemed supply, margin scheme, agent billing, e-commerce, exports).
const SELF_BILLING_FLAGS: [usize; 2] = [3, 4];

fn flag(doc: &InvoiceDoc, i: usize) -> bool {
    doc.input.flag(i)
}

/// 380/381 for documents with taxable lines, 480/81 when every line is exempt or out of scope; a self-billed
/// invoice is 389 and a self-billed credit note 261 (UNTDID 1001, PINT AE BIS 1.5.1; Self-Billing rule ibr-cl-01).
pub fn type_code(input: &InvoiceInput) -> &'static str {
    let out_of_scope = input.lines.iter().all(|l| l.tax_category == "E" || l.tax_category == "O");
    match (input.kind == "self_billed", input.credit(), out_of_scope) {
        (true, true, false) => "261",
        (true, false, false) => "389",
        (_, true, false) => "381",
        (_, true, true) => "81",
        (_, false, false) => "380",
        (_, false, true) => "480",
    }
}

/// The words a margin-scheme tax invoice must carry instead of the VAT amount: that the tax was charged with
/// reference to the profit margin (Executive Regulation, Cabinet Decision 52/2017 as amended, Art. 29(7)).
pub const MARGIN_STATEMENT: (&str, &str) = (
    "Profit margin scheme: VAT is charged on the profit margin (Article 29 of the Executive Regulation of Federal Decree-Law No. 8 of 2017); no VAT amount is shown.",
    "نظام هامش الربح: احتُسبت الضريبة على أساس هامش الربح (المادة 29 من اللائحة التنفيذية للمرسوم بقانون اتحادي رقم 8 لسنة 2017)، ولا يظهر مبلغ الضريبة.",
);

/// The words a self-billed tax invoice must display (Executive Regulation Art. 59(9)(d)).
pub const SELF_BILLED_TITLE: (&str, &str) = ("Tax Invoice raised by buyer", "فاتورة ضريبية صادرة عن المشتري");
/// The words a self-billed tax credit note must display (Executive Regulation Art. 60(4)(d)).
pub const SELF_BILLED_CREDIT_TITLE: (&str, &str) =
    ("Tax Credit Note created by buyer", "إشعار دائن ضريبي صادر عن المشتري");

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
    input.kind != "self_billed"
        && buyer.kind == "individual"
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
    if doc.input.kind == "self_billed" {
        return check_self_billed(doc, seller, buyer);
    }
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
        // The margin is the selling price less the purchase price (Executive Regulation Art. 29(4)): without
        // the purchase price there is no margin to tax, so the scheme cannot be used.
        if l.tax_category == calc::MARGIN && l.purchase_price.is_none() {
            e.add(format!("lines.{i}.purchase_price"), "required");
        }
    }
    // Whether the goods qualify (Art. 29(1)-(3): second-hand goods, antiques or collectors' items that were
    // subject to VAT before, bought from a non-registrant, from a seller who used the scheme, or without
    // recovering their input tax, and no tax invoice showing VAT issued for the sale) is a fact only the user
    // knows: issuing needs their confirmation.
    if doc.input.margin() && !doc.input.margin_confirmed {
        e.add("margin_confirmed", "required");
    }
    // Disclosed agent billing: the principal's TRN is the Principal ID (BTAE-14, a TRN: ibr-132-ae, ibr-137-ae)
    // and differs from ours (ibr-176-ae). We issue the document as if we made the supply (Art. 59(11)).
    if doc.input.agent() {
        match doc.principal.as_ref().map(|p| &p.data.trn) {
            None => e.add("principal_id", "required"),
            Some(None) => e.add("principal.trn", "required"),
            Some(Some(t)) if Some(t) == seller.trn.as_ref() || Some(t) == seller.tin.as_ref() => {
                e.add("principal_id", "invalid")
            }
            Some(Some(_)) => {}
        }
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

/// A self-billed invoice: we, the recipient, raise the supplier's tax invoice. Executive Regulation Art. 59(9)
/// treats it as the supplier's own when (a) the recipient is a Registrant, (b) both agreed in writing that the
/// supplier will not issue tax invoices for these supplies, (c) it has every particular of Art. 59(1), (d) it
/// says "Tax Invoice raised by buyer". The supplier must be a Registrant too ("Registrant Supplier"; the MoF
/// guidelines, section 10.3: no self-billing of commercial invoices). Here `buyer` is the supplier (the
/// document's contact) and `seller` is us. A self-billed tax credit note has the same conditions (Art. 60(4)):
/// the recorded agreement must cover credit notes too.
fn check_self_billed(doc: &InvoiceDoc, us: &CompanyProfile, supplier: &CustomerData) -> AppResult<()> {
    let mut e = Errors::default();
    if !us.vat_registered || us.trn.is_none() {
        e.add("company.trn", "required");
    }
    if us.tin.is_none() {
        e.add("company.tin", "required"); // our Peppol endpoint (IBT-049)
    }
    if supplier.trn.is_none() {
        e.add("customer.trn", "required"); // seller VAT identifier, ibr-134-ae
    }
    if supplier.peppol_endpoint.is_none() && supplier.tin.is_none() {
        e.add("customer.tin", "required"); // seller endpoint, IBT-034
    }
    match supplier.self_billing_agreed.as_deref() {
        None => e.add("customer.self_billing_agreed", "required"),
        Some(d) if d > doc.input.issue_date.as_str() => e.add("customer.self_billing_agreed", "out_of_range"),
        Some(_) => {}
    }
    if supplier.legal_id.is_none() {
        e.add("customer.legal_id", "required"); // ibr-150-ae
    } else if supplier.legal_id_type.is_none() {
        e.add("customer.legal_id_type", "required"); // ibr-181-ae
    }
    if supplier.legal_name.is_none() {
        e.add("customer.legal_name", "required");
    }
    if !matches!(doc.type_code.as_deref(), Some("389" | "261")) {
        e.add("lines", "not_taxable"); // only tax invoices and tax credit notes are self-billed
    }
    if doc.input.transaction_flags.bytes().enumerate().any(|(i, b)| b == b'1' && !SELF_BILLING_FLAGS.contains(&i)) {
        e.add("transaction_flags", "not_for_self_billing");
    }
    // A credit transfer names the payee's account (ibr-192-ae): on an invoice the supplier's, which the app does not
    // keep; on a credit note ours, the supplier paying the credit back.
    if doc.input.payment_means == "30" {
        match doc.input.credit() {
            false => e.add("payment_means", "requires_supplier_iban"),
            true if !us.bank.as_ref().is_some_and(|b| b.iban.is_some()) => e.add("payment_means", "requires_iban"),
            true => {}
        }
    }
    for (i, l) in doc.input.lines.iter().enumerate() {
        if (l.item_type == "G" || l.item_type == "B") && l.hs_code.is_none() {
            e.add(format!("lines.{i}.hs_code"), "required");
        }
    }
    e.finish()
}

// ---------------------------------------------------------------------------
// XML rendering
// ---------------------------------------------------------------------------

pub(crate) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters and the two noncharacters are not allowed in XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            '\u{fffe}' | '\u{ffff}' => {}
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

/// One party as PINT AE renders it, from our profile or from a contact: the same element order serves the
/// seller (AccountingSupplierParty) and the buyer (AccountingCustomerParty), whichever side we are on.
struct Party<'a> {
    endpoint: String,
    trade_name: Option<&'a str>,
    address: &'a crate::company::Address,
    /// The TRN under the `VAT` scheme, or (a seller not registered for VAT) the TIN as IBT-032.
    tax: Option<(&'a str, &'static str)>,
    legal_name: &'a str,
    legal_id: Option<&'a str>,
    legal_id_type: Option<&'a str>,
    authority: Option<&'a str>,
    passport: Option<&'a str>,
    phone: Option<&'a str>,
    email: Option<&'a str>,
}

fn company_party(s: &CompanyProfile) -> Party<'_> {
    Party {
        endpoint: s.tin.clone().unwrap_or_default(),
        trade_name: s.trade_name.as_deref(),
        address: &s.address,
        tax: match (&s.trn, s.vat_registered) {
            (Some(trn), true) => Some((trn, "VAT")),
            _ => Some((s.tin.as_deref().unwrap_or_default(), "TIN")), // IBT-032 when not VAT registered
        },
        legal_name: &s.legal_name,
        legal_id: Some(&s.legal_id),
        legal_id_type: Some(&s.legal_id_type),
        authority: s.legal_id_authority.as_deref(),
        passport: s.passport_country.as_deref(),
        phone: s.phone.as_deref(),
        email: s.email.as_deref(),
    }
}

fn contact_party(b: &CustomerData, endpoint: String) -> Party<'_> {
    Party {
        endpoint,
        trade_name: Some(&b.name),
        address: &b.address,
        tax: b.trn.as_deref().map(|t| (t, "VAT")),
        legal_name: b.legal_name(),
        legal_id: b.legal_id.as_deref(),
        legal_id_type: b.legal_id_type.as_deref(),
        authority: b.legal_id_authority.as_deref(),
        passport: b.passport_country.as_deref(),
        phone: b.phone.as_deref(),
        email: b.email.as_deref(),
    }
}

fn party(x: &mut Xml, tag: &str, p: &Party) {
    x.open(tag);
    x.open("cac:Party");
    x.leaf_attr("cbc:EndpointID", &[("schemeID", EAS_UAE_TIN)], &p.endpoint);
    if let Some(t) = p.trade_name {
        x.open("cac:PartyName");
        x.leaf("cbc:Name", t);
        x.close("cac:PartyName");
    }
    address(x, "cac:PostalAddress", p.address);
    if let Some((id, scheme)) = p.tax {
        tax_scheme(x, id, scheme);
    }
    legal_entity(x, p.legal_name, p.legal_id, p.legal_id_type, p.authority, p.passport);
    contact(x, p.phone, p.email);
    x.close("cac:Party");
    x.close(tag);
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
    // IBG-32 item attributes (0..n): the item's custom fields marked "print", frozen on issue
    // (docs/CUSTOMIZATION.md). Document-level custom fields have no PINT AE element and never appear.
    for a in &l.attributes {
        x.open("cac:AdditionalItemProperty");
        x.leaf("cbc:Name", &a.name);
        x.leaf("cbc:Value", &a.value);
        x.close("cac:AdditionalItemProperty");
    }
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
    let credit = input.credit();
    let self_billed = input.kind == "self_billed";
    let cur = input.currency.as_str();
    let totals = doc.totals();
    let (root, ns) = if credit { ("CreditNote", "CreditNote-2") } else { ("Invoice", "Invoice-2") };

    let mut x = Xml(String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
    x.0 += &format!(
        "<{root} xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:{ns}\" \
         xmlns:cac=\"urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2\" \
         xmlns:cbc=\"urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2\">"
    );
    if self_billed {
        x.leaf("cbc:CustomizationID", SELF_BILLING_CUSTOMIZATION_ID);
        x.leaf("cbc:ProfileID", SELF_BILLING_PROFILE_ID);
    } else {
        x.leaf("cbc:CustomizationID", CUSTOMIZATION_ID);
        x.leaf("cbc:ProfileID", PROFILE_ID);
    }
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
    if self_billed {
        // The supplier sells, we buy and issue (PINT AE Self-Billing BIS 1.1).
        let endpoint = buyer.peppol_endpoint.clone().or_else(|| buyer.tin.clone()).unwrap_or_default();
        party(&mut x, "cac:AccountingSupplierParty", &contact_party(buyer, endpoint));
        party(&mut x, "cac:AccountingCustomerParty", &company_party(seller));
    } else {
        party(&mut x, "cac:AccountingSupplierParty", &company_party(seller));
        party(
            &mut x,
            "cac:AccountingCustomerParty",
            &contact_party(buyer, buyer_endpoint(doc, buyer).unwrap_or_default()),
        );
    }
    if flag(doc, FLAG_FREE_ZONE) {
        x.open("cac:BuyerCustomerParty");
        x.open("cac:Party");
        x.open("cac:PartyIdentification");
        x.leaf("cbc:ID", buyer.trn.as_deref().unwrap_or_default()); // BTAE-01 beneficiary
        x.close("cac:PartyIdentification");
        x.close("cac:Party");
        x.close("cac:BuyerCustomerParty");
    }
    // Disclosed agent billing: the principal's TRN as Principal ID (BTAE-14, ibr-137-ae).
    if let Some(trn) = doc.principal.as_ref().and_then(|p| p.data.trn.as_deref()).filter(|_| flag(doc, FLAG_AGENT)) {
        x.open("cac:SellerSupplierParty");
        x.open("cac:Party");
        x.open("cac:PartyIdentification");
        x.leaf("cbc:ID", trn);
        x.close("cac:PartyIdentification");
        x.close("cac:Party");
        x.close("cac:SellerSupplierParty");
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
    // Our account is where the buyer pays; on a self-billed invoice we are the one who pays, on a self-billed credit
    // note the one paid back.
    if let Some(bank) = seller.bank.as_ref().filter(|b| {
        (!self_billed || credit) && b.iban.is_some() && ["30", "42"].contains(&input.payment_means.as_str())
    }) {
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
            seller: Some(Box::new(seller())),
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
        standard.type_code = Some(type_code(&standard.input).into());
        // An item's custom fields marked "print" travel as item attributes (IBG-32, docs/CUSTOMIZATION.md).
        standard.input.lines[0].attributes = vec![crate::invoices::Attribute {
            name: "Colour".into(),
            name_ar: Some("اللون".into()),
            value: "Space grey & <silver>".into(),
        }];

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
        debit.type_code = Some(type_code(&debit.input).into());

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
        exempt_only.type_code = Some(type_code(&exempt_only.input).into());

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

        // A used car and a watch under the profit margin scheme: every line N, no VAT on the document.
        let used = |desc: &str, hs: &str, price: &str, bought: &str| Line {
            purchase_price: Some(d(bought)),
            ..l(desc, "G", Some(hs), "1", price, None, "N")
        };
        let mut margin = base(
            "invoice",
            "AED",
            vec![
                used("Used Nissan Patrol 2019", "870323", "95000", "80000"),
                used("Pre-owned watch", "910211", "4000", "4500"),
            ],
        );
        margin.input.transaction_flags = "00100000".into();
        margin.input.margin_confirmed = true;
        margin.type_code = Some(type_code(&margin.input).into());

        // Billed as a disclosed agent for a principal (BTAE-14 is its TRN).
        let mut agent = base("invoice", "AED", vec![l("Motor insurance premium", "S", None, "1", "3200", None, "S")]);
        agent.input.transaction_flags = "00000100".into();
        agent.principal = Some(Box::new(Customer {
            data: CustomerData {
                name: "Gulf Insurance".into(),
                legal_name: Some("Gulf Insurance PJSC".into()),
                trn: Some("100555666700003".into()),
                ..buyer().data
            },
            ..buyer()
        }));
        agent.type_code = Some("380".into());

        // Self-billed: we buy, the supplier (the contact) is the seller.
        let mut self_billed =
            base("self_billed", "AED", vec![l("Scrap copper collection (March)", "S", None, "1", "12000", None, "S")]);
        self_billed.input.kind = "self_billed".into();
        self_billed.input.due_date = Some("2027-02-14".into());
        self_billed.input.payment_means = "42".into();
        self_billed.customer.as_mut().unwrap().data.self_billing_agreed = Some("2026-12-01".into());
        self_billed.type_code = Some(type_code(&self_billed.input).into());

        // A self-billed credit note for it (Executive Regulation Art. 60(4)): 261, the same parties, and the
        // supplier paying the credit back to our account.
        let mut self_billed_credit = self_billed.clone();
        self_billed_credit.input.lines[0].quantity = d("0.25");
        (self_billed_credit.input.payment_means, self_billed_credit.input.due_date) = ("30".into(), None);
        self_billed_credit.input.credit_note = Some(CreditNoteRef {
            original_number: Some("SB-00001".into()),
            original_issue_date: Some("2027-01-15".into()),
            reason_code: "DL8.61.1.C".into(),
            reason: Some("Copper weighed again: 3 t less".into()),
            ..Default::default()
        });
        self_billed_credit.type_code = Some(type_code(&self_billed_credit.input).into());

        // A final invoice deducting a deposit (orders.rs): the advance comes off as a negative line in its category.
        let mut deposit_final = base(
            "invoice",
            "AED",
            vec![
                l("Office chairs (delivered)", "G", Some("940130"), "10", "800", None, "S"),
                Line {
                    quantity: d("-1"),
                    ..l("Less advance payment, tax invoice INV-00007 of 2027-01-02", "S", None, "1", "2000", None, "S")
                },
            ],
        );
        deposit_final.type_code = Some(type_code(&deposit_final.input).into());

        [
            ("standard-invoice", standard),
            ("deposit-final-invoice", deposit_final),
            ("foreign-currency-invoice", usd),
            ("credit-note", credit),
            ("debit-note", debit),
            ("reverse-charge-invoice", reverse),
            ("out-of-scope-invoice", exempt_only),
            ("export-invoice", export),
            ("margin-scheme-invoice", margin),
            ("disclosed-agent-invoice", agent),
            ("self-billed-invoice", self_billed),
            ("self-billed-credit-note", self_billed_credit),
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
            assert!(xml.contains(CUSTOMIZATION_ID) || xml.contains(SELF_BILLING_CUSTOMIZATION_ID), "{name}");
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
        // Margin scheme: flag 3, category N at 5% with no VAT anywhere on the document (ibr-108/116-ae).
        let margin = &all.iter().find(|(n, _)| *n == "margin-scheme-invoice").unwrap().1;
        assert!(margin.contains("<cbc:ProfileExecutionID>00100000</cbc:ProfileExecutionID>"));
        assert!(margin.contains("<cac:TaxSubtotal><cbc:TaxableAmount currencyID=\"AED\">99000.00</cbc:TaxableAmount><cbc:TaxAmount currencyID=\"AED\">0.00</cbc:TaxAmount><cac:TaxCategory><cbc:ID>N</cbc:ID><cbc:Percent>5</cbc:Percent>"));
        assert!(!margin.contains("<cbc:ID>S</cbc:ID>"));
        assert!(margin.contains("<cbc:TaxInclusiveAmount currencyID=\"AED\">99000.00</cbc:TaxInclusiveAmount>"));
        // Disclosed agent: flag 6, we are the seller, the principal's TRN in SellerSupplierParty after the buyer.
        let agent = &all.iter().find(|(n, _)| *n == "disclosed-agent-invoice").unwrap().1;
        assert!(agent.contains("<cbc:ProfileExecutionID>00000100</cbc:ProfileExecutionID>"));
        assert!(agent.contains("</cac:AccountingCustomerParty><cac:SellerSupplierParty><cac:Party><cac:PartyIdentification><cbc:ID>100555666700003</cbc:ID>"));
        assert!(agent.contains(
            "<cac:AccountingSupplierParty><cac:Party><cbc:EndpointID schemeID=\"0235\">1001234567</cbc:EndpointID>"
        ));
        // Self-billed: its own specification, 389, the supplier as seller and us as buyer; no IBAN of ours.
        let sb = &all.iter().find(|(n, _)| *n == "self-billed-invoice").unwrap().1;
        assert!(sb.contains("<cbc:CustomizationID>urn:peppol:pint:selfbilling-1@ae-1</cbc:CustomizationID><cbc:ProfileID>urn:peppol:bis:selfbilling</cbc:ProfileID>"));
        assert!(sb.contains("<cbc:InvoiceTypeCode>389</cbc:InvoiceTypeCode>"));
        assert!(sb.contains(
            "<cac:AccountingSupplierParty><cac:Party><cbc:EndpointID schemeID=\"0235\">1007654321</cbc:EndpointID>"
        ));
        assert!(sb.contains(
            "<cac:AccountingCustomerParty><cac:Party><cbc:EndpointID schemeID=\"0235\">1001234567</cbc:EndpointID>"
        ));
        assert!(!sb.contains("PayeeFinancialAccount"));
        // A self-billed credit note: the same specification, a CreditNote 261 that names the self-billed invoice.
        let sbc = &all.iter().find(|(n, _)| *n == "self-billed-credit-note").unwrap().1;
        assert!(sbc.contains("<CreditNote ") && sbc.contains("<cbc:CreditNoteTypeCode>261</cbc:CreditNoteTypeCode>"));
        assert!(sbc.contains("<cbc:CustomizationID>urn:peppol:pint:selfbilling-1@ae-1</cbc:CustomizationID>"));
        assert!(sbc.contains("<cac:InvoiceDocumentReference><cbc:ID>SB-00001</cbc:ID>"));
        assert!(sbc.contains(
            "<cac:AccountingSupplierParty><cac:Party><cbc:EndpointID schemeID=\"0235\">1007654321</cbc:EndpointID>"
        ));
        assert!(sbc.contains("<cac:PayeeFinancialAccount><cbc:ID>AE070331234567890123456</cbc:ID>"));
        assert!(!sbc.contains("DueDate") && !sbc.contains("TaxPointDate"));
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
        let code = |kind: &str, credit: bool, l: &Line| {
            let credit_note = credit.then(CreditNoteRef::default);
            type_code(&InvoiceInput { kind: kind.into(), credit_note, lines: vec![l.clone()], ..Default::default() })
        };
        let both = InvoiceInput { lines: vec![s.clone(), e.clone()], ..Default::default() };
        assert_eq!(type_code(&both), "380");
        assert_eq!(code("invoice", false, &e), "480");
        assert_eq!(code("invoice", true, &s), "380", "a credit-note reference on an invoice is ignored");
        assert_eq!(code("credit_note", true, &e), "81");
        assert_eq!(code("credit_note", true, &s), "381");
        assert_eq!(code("self_billed", false, &s), "389");
        assert_eq!(code("self_billed", false, &e), "480");
        assert_eq!(code("self_billed", true, &s), "261");
        assert_eq!(code("self_billed", true, &e), "81");
    }

    #[test]
    fn margin_agent_and_self_billing_refusals() {
        let fields = |doc: &InvoiceDoc| -> Vec<String> {
            match check(doc) {
                Ok(()) => Vec::new(),
                Err(AppError::Validation(f)) => f.into_iter().map(|(f, c)| format!("{f}={c}")).collect(),
                Err(e) => panic!("{e:?}"),
            }
        };
        let base = InvoiceDoc {
            seller: Some(Box::new(seller())),
            customer: Some(buyer()),
            type_code: Some("380".into()),
            ..Default::default()
        };
        // Margin scheme without a purchase price or without the user's confirmation of the conditions.
        let mut m = InvoiceDoc {
            input: InvoiceInput {
                transaction_flags: "00100000".into(),
                lines: vec![l("Used car", "G", Some("870323"), "1", "50000", None, "N")],
                ..Default::default()
            },
            ..base.clone()
        };
        assert_eq!(fields(&m), ["lines.0.purchase_price=required", "margin_confirmed=required"]);
        m.input.lines[0].purchase_price = Some(d("40000"));
        m.input.margin_confirmed = true;
        assert!(fields(&m).is_empty());
        // Agent billing needs a principal with a TRN that is not ours.
        let mut a = InvoiceDoc {
            input: InvoiceInput {
                transaction_flags: "00000100".into(),
                lines: vec![l("Premium", "S", None, "1", "100", None, "S")],
                ..Default::default()
            },
            ..base.clone()
        };
        assert_eq!(fields(&a), ["principal_id=required"]);
        a.principal = Some(Box::new(Customer { data: CustomerData { trn: seller().trn, ..buyer().data }, ..buyer() }));
        assert_eq!(fields(&a), ["principal_id=invalid"]);
        a.principal = Some(Box::new(buyer()));
        assert!(fields(&a).is_empty());
        // Self-billing without an agreement on file, or with one dated after the invoice.
        let mut sb = InvoiceDoc {
            input: InvoiceInput {
                kind: "self_billed".into(),
                issue_date: "2027-01-15".into(),
                payment_means: "42".into(),
                lines: vec![l("Copper", "S", None, "1", "100", None, "S")],
                ..Default::default()
            },
            type_code: Some("389".into()),
            ..base.clone()
        };
        assert_eq!(fields(&sb), ["customer.self_billing_agreed=required"]);
        sb.customer.as_mut().unwrap().data.self_billing_agreed = Some("2027-02-01".into());
        assert_eq!(fields(&sb), ["customer.self_billing_agreed=out_of_range"]);
        sb.customer.as_mut().unwrap().data.self_billing_agreed = Some("2027-01-15".into());
        assert!(fields(&sb).is_empty());
        // Only a VAT-registered supplier, and only tax invoices (Art. 59(9); MoF guidelines 10.3).
        // A self-billed credit note: the same agreement; a credit transfer pays the credit back to our account.
        let mut sbc = sb.clone();
        sbc.input.credit_note = Some(CreditNoteRef { reason_code: "DL8.61.1.C".into(), ..Default::default() });
        (sbc.type_code, sbc.input.payment_means) = (Some("261".into()), "30".into());
        assert!(fields(&sbc).is_empty());
        sbc.seller.as_mut().unwrap().bank = None;
        sbc.customer.as_mut().unwrap().data.self_billing_agreed = Some("2027-02-01".into());
        assert_eq!(fields(&sbc), ["customer.self_billing_agreed=out_of_range", "payment_means=requires_iban"]);
        sb.customer.as_mut().unwrap().data.trn = None;
        sb.type_code = Some("480".into());
        assert_eq!(fields(&sb), ["customer.trn=required", "lines=not_taxable"]);
    }

    #[test]
    fn check_reports_missing_buyer_identity() {
        let mut doc = InvoiceDoc {
            input: InvoiceInput { lines: vec![l("x", "S", None, "1", "1", None, "AE")], ..Default::default() },
            seller: Some(Box::new(CompanyProfile { bank: None, ..seller() })),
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
            seller: Some(Box::new(CompanyProfile { bank: None, tin: None, ..seller() })),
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
