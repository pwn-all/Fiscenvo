//! UAE e-invoice generation: Peppol PINT AE (UBL 2.1), the current release and the previous one (`VERSIONS`).
//!
//! `check` reports, in form-field terms, everything the official Schematron would reject;
//! `to_xml` renders the issued document. Rule ids (ibr-xxx-ae) refer to the PINT AE Schematron of the current release
//! unless they say "1.0.4".
//!
//! Self-billed invoices and credit notes (`kind: self_billed`, a credit note with a `credit_note` reference) follow
//! PINT AE Self-Billing of the same release (https://docs.peppol.eu/poac/ae/v1.0.5/pint-ae-sb/): the same data model
//! with their own identifiers and type codes, the supplier as seller (AccountingSupplierParty) and the company, which
//! issues it, as buyer.

use rust_decimal::Decimal;

use crate::calc::{self, Totals};
use crate::company::CompanyProfile;
use crate::customers::CustomerData;
use crate::error::{AppError, AppResult};
use crate::invoices::{InvoiceDoc, InvoiceInput, Line};
use crate::validate::Errors;

/// The PINT AE releases e-invoices follow (docs/E-INVOICING.md "PINT AE versions"): the current one, and the previous
/// one as `legacy`, which some service providers and public validators still run. The company chooses
/// (`mandate::Profile::pint_rules`); a document keeps the release it was issued under (`InvoiceDoc::pint_version`). A
/// new release becomes `current` and the old current `legacy`: what reads `legacy(doc)` is the difference between them,
/// and scripts/validate-pint-ae.sh validates the samples of each against its own artefacts.
pub const VERSIONS: [(&str, &str); 2] = [("current", "1.0.5"), ("legacy", "1.0.4")];
/// Documents issued before the release was kept with them were generated under 1.0.5.
const UNSTORED: &str = "1.0.5";

/// The release a company's setting (`current`, `legacy`) stands for today.
pub fn version(rules: &str) -> &'static str {
    VERSIONS.iter().find(|(k, _)| *k == rules).unwrap_or(&VERSIONS[0]).1
}

/// A document issued under the previous release.
fn legacy(doc: &InvoiceDoc) -> bool {
    doc.pint_version.as_deref().unwrap_or(UNSTORED) == VERSIONS[1].1
}

pub const CUSTOMIZATION_ID: &str = "urn:peppol:pint:billing-1@ae-1";
pub const PROFILE_ID: &str = "urn:peppol:bis:billing";
/// PINT AE Self-Billing BIS, section 5.1.1.
pub const SELF_BILLING_CUSTOMIZATION_ID: &str = "urn:peppol:pint:selfbilling-1@ae-1";
pub const SELF_BILLING_PROFILE_ID: &str = "urn:peppol:bis:selfbilling";
/// Peppol EAS code for the UAE Tax Identification Number.
pub const EAS_UAE_TIN: &str = "0235";
/// MoF predefined buyer endpoints (MoF guidelines §10.4, §18.3.3): the document is only reported to the FTA.
pub const ENDPOINT_DEEMED_SUPPLY: &str = "9900000097";
/// A buyer not (yet) on e-invoicing, which gets the PDF tax invoice too (§10.2.2).
pub const ENDPOINT_NOT_ON_PEPPOL: &str = "9900000098";
pub const ENDPOINT_EXPORT: &str = "9900000099";

// Positions in the transaction type flags (BTAE-02, PINT AE BIS 1.5.2 table 1).
pub const FLAG_FREE_ZONE: usize = 0;
pub const FLAG_DEEMED: usize = 1;
pub const FLAG_MARGIN: usize = 2;
pub const FLAG_SUMMARY: usize = 3;
pub const FLAG_CONTINUOUS: usize = 4;
pub const FLAG_AGENT: usize = 5;
pub(crate) const FLAG_ECOMMERCE: usize = 6;
pub const FLAG_EXPORT: usize = 7;
/// Flags a self-billed invoice may carry: summary invoice and continuous supply. The others describe sales we
/// make (free zone, deemed supply, margin scheme, agent billing, e-commerce, exports).
const SELF_BILLING_FLAGS: [usize; 2] = [3, 4];

fn flag(doc: &InvoiceDoc, i: usize) -> bool {
    doc.input.flag(i)
}

/// 380/381 for documents with taxable lines, 480/81 when every line is exempt or out of scope; a self-billed
/// invoice is 389 and a self-billed credit note 261 (UNTDID 1001, PINT AE BIS 1.5.1; Self-Billing rule ibr-cl-01).
pub fn type_code(input: &InvoiceInput) -> &'static str {
    let none = |c: &str| c == "E" || c == "O";
    let out_of_scope =
        input.lines.iter().all(|l| none(&l.tax_category)) && input.adjustments.iter().all(|a| none(&a.tax_category));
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
        && !input.deemed()
}

/// A customer's Peppol participant id (`CustomerData::peppol_endpoint`) as `(scheme, value)`: `scheme:value`, or a
/// bare value under the UAE scheme 0235.
pub fn participant(endpoint: &str) -> (&str, &str) {
    endpoint.split_once(':').unwrap_or((EAS_UAE_TIN, endpoint))
}

pub(crate) fn predefined(endpoint: &str) -> bool {
    matches!(participant(endpoint), (EAS_UAE_TIN, ENDPOINT_DEEMED_SUPPLY | ENDPOINT_EXPORT | ENDPOINT_NOT_ON_PEPPOL))
}

/// A participant id the Schematron takes: ten digits under 0235 (a TIN, or a predefined endpoint), else a scheme of
/// the EAS list (ibr-cl-25) and its value (at most 50 characters), a GLN as its 13 digits with the check digit
/// (ibr-068).
// shortcut: the other schemes' own check digits (ibr-069/070/113-116/120/127) are not checked; the ASP's validation
// reports a mistyped one, add them if buyers of those countries become common.
pub fn participant_ok(endpoint: &str) -> bool {
    let (scheme, value) = participant(endpoint);
    let digits = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    match scheme {
        EAS_UAE_TIN => value.len() == 10 && digits,
        "0088" => value.len() == 13 && digits && gln(value),
        _ => {
            crate::validate::listed(crate::codelists::EAS, scheme)
                && value.len() <= 50
                && !value.is_empty()
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        }
    }
}

/// GS1 check digit (weights 3 and 1 from the right), as the Schematron's `u:gln`.
fn gln(digits: &str) -> bool {
    let d: Vec<u32> = digits.bytes().map(|b| u32::from(b - b'0')).collect();
    let Some((check, body)) = d.split_last() else { return false };
    let sum: u32 = body.iter().rev().enumerate().map(|(i, x)| x * if i % 2 == 0 { 3 } else { 1 }).sum();
    (10 - sum % 10) % 10 == *check
}

// Older contacts used this reporting endpoint in place of a separate onboarding status.
pub(crate) fn legacy_not_onboarded(buyer: &CustomerData) -> bool {
    buyer.einvoicing_status.is_none()
        && buyer.peppol_endpoint.as_deref().map(participant) == Some((EAS_UAE_TIN, ENDPOINT_NOT_ON_PEPPOL))
}

/// Whether the buyer receives e-invoices over Peppol on `date` (`CustomerData::einvoicing_status`): not when outside
/// the UAE framework, nor before the day a buyer not yet onboarded goes live.
pub fn on_peppol(buyer: &CustomerData, date: &str) -> bool {
    match buyer.einvoicing_status.as_deref() {
        Some("not_subject") => false,
        None => !legacy_not_onboarded(buyer),
        Some("not_onboarded") => buyer.einvoicing_from.as_deref().is_some_and(|d| d <= date),
        _ => true,
    }
}

/// The buyer's electronic address (IBT-049) as `(scheme, value)`. A deemed supply always goes to 9900000097 (MoF
/// guidelines §10.4 scenario 2). A buyer on Peppol gets it at its own participant id, else its TIN. Otherwise the
/// document is only reported: an export to 9900000099 (§10.4 scenario 8), anything else to 9900000098 (§10.2.2,
/// §18.2.2, §18.3.3). None: a UAE buyer without a TIN or a known status.
pub fn buyer_endpoint(doc: &InvoiceDoc, buyer: &CustomerData) -> Option<(String, String)> {
    let reported = |v: &str| Some((EAS_UAE_TIN.to_string(), v.to_string()));
    if flag(doc, FLAG_DEEMED) {
        return reported(ENDPOINT_DEEMED_SUPPLY);
    }
    // Preserve the address frozen in old issued documents. New snapshots omit predefined addresses.
    let own = buyer.peppol_endpoint.as_deref();
    if doc.issued_at.is_some()
        && let Some(v) = own.filter(|v| predefined(v))
    {
        return reported(participant(v).1);
    }
    let own = own.filter(|v| !predefined(v)).map(participant);
    if on_peppol(buyer, &doc.input.issue_date) {
        if let Some((scheme, v)) = own.or(buyer.tin.as_deref().map(|t| (EAS_UAE_TIN, t))) {
            return Some((scheme.into(), v.into()));
        }
    }
    let off_peppol = legacy_not_onboarded(buyer)
        || matches!(buyer.einvoicing_status.as_deref(), Some("not_onboarded" | "not_subject"));
    if flag(doc, FLAG_EXPORT) {
        reported(ENDPOINT_EXPORT)
    } else if off_peppol || buyer.address.country != "AE" {
        reported(ENDPOINT_NOT_ON_PEPPOL)
    } else {
        None
    }
}

/// The buyer identifier (IBT-046) and its scheme: the TIN, which every UAE buyer gives (MoF guidelines §18.2.1), else
/// its tax number abroad (§18.2.2), else a person's Emirates ID (the recipient of a deemed supply).
fn buyer_id(b: &CustomerData) -> Option<(&str, Option<&'static str>)> {
    let eid = b.legal_id.as_deref().filter(|_| b.legal_id_type.as_deref() == Some("EID"));
    match (b.tin.as_deref(), b.foreign_tax_id.as_deref()) {
        (Some(tin), _) => Some((tin, Some(EAS_UAE_TIN))),
        (None, Some(abroad)) => Some((abroad, None)),
        (None, None) => eid.map(|id| (id, None)),
    }
}

/// The free-zone beneficiary's identifier (BTAE-01): the one on the document, else the buyer's TRN, TIN or tax number
/// abroad, or a buyer abroad's registration number (MoF guidelines §18.3.4).
pub fn beneficiary_id<'a>(input: &'a InvoiceInput, buyer: &'a CustomerData) -> Option<&'a str> {
    match &input.beneficiary {
        Some(b) => Some(&b.id),
        None => buyer
            .trn
            .as_deref()
            .or(buyer.tin.as_deref())
            .or(buyer.foreign_tax_id.as_deref())
            .or(buyer.legal_id.as_deref().filter(|_| buyer.address.country != "AE")),
    }
}

/// A buyer in the UAE that an e-invoice could not name: no TIN (its endpoint, IBT-049, and identifier, IBT-046), nor on
/// a reported document a TRN or Emirates ID in its place (ibr-135-ae, which excepts exports).
pub(crate) fn buyer_unnamed(doc: &InvoiceDoc) -> bool {
    let Some(buyer) = doc.customer.as_ref().map(|c| &c.data) else { return false };
    if doc.b2c || doc.input.kind == "self_billed" || buyer.address.country != "AE" {
        return false;
    }
    match buyer_endpoint(doc, buyer) {
        None => true,
        Some((scheme, ep)) => {
            scheme == EAS_UAE_TIN
                && !ep.starts_with('1')
                && !flag(doc, FLAG_EXPORT)
                && buyer.trn.is_none()
                && buyer_id(buyer).is_none()
        }
    }
}

/// What a document needs to be an e-invoice. Field names match the client form (`company.*`, `customer.*`, `lines.N.*`).
pub fn check(doc: &InvoiceDoc) -> AppResult<()> {
    check_document(doc, false, true)
}

/// [`check`] before issuing. Until e-invoicing applies to the company (`live`), only what the VAT law asks of the document
/// is needed: Executive Regulation Art. 59(1) names the buyer by its name, address and TRN and the goods by a description,
/// and asks for no TIN, legal registration, HS code, delivery address or IBAN. A self-billed document needs them always:
/// our purchase is booked from its e-invoice.
pub fn check_issue(doc: &InvoiceDoc, live: bool) -> AppResult<()> {
    check_document(doc, false, live)
}

/// Issued before the go-live with less than an e-invoice needs: it has no XML until that is there.
pub(crate) fn incomplete(doc: &InvoiceDoc) -> bool {
    buyer_unnamed(doc) || (doc.before_einvoicing && check(doc).is_err())
}

fn check_document(doc: &InvoiceDoc, for_xml: bool, live: bool) -> AppResult<()> {
    let seller = doc.seller.as_ref().ok_or_else(|| AppError::internal("seller snapshot missing"))?;
    let buyer = &doc.customer.as_ref().ok_or_else(|| AppError::internal("customer snapshot missing"))?.data;
    if doc.input.kind == "self_billed" {
        return check_self_billed(doc, seller, buyer);
    }
    let code = doc.type_code.as_deref().unwrap_or_default();
    let vat_document = code == "380" || code == "381";
    let mut e = Errors::default();
    // A natural person's excluded commercial sale may have no TIN or participant details.
    // Always check VAT. Voluntary transmission checks the complete PINT document.
    let electronic = live
        && !doc.b2c
        && (for_xml || vat_document || !matches!(doc.excluded(), Some("non_taxable_individual" | "board_duties")));
    let legacy = legacy(doc) && electronic;
    if legacy {
        check_legacy(doc, &mut e);
    }

    // The seller's Peppol endpoint (IBT-034) is for e-invoices only.
    if seller.tin.is_none() && electronic {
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
        if electronic && (l.item_type == "G" || l.item_type == "B") && l.hs_code.is_none() {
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
    // A discount or charge in a taxed category needs what a line of it needs: a registered seller; reverse-charge goods
    // (their type, BTAE-09, is on the lines); and on an e-invoice a taxed line (ibr-151-ae: a 380/381 must have one,
    // ibr-122-ae: a 480/81 has only exempt and out-of-scope adjustments), so a taxed supply goes on a line of its own.
    let untaxed = |c: &str| c == "E" || c == "O";
    let all_untaxed = doc.input.lines.iter().all(|l| untaxed(&l.tax_category));
    for (i, a) in doc.input.adjustments.iter().enumerate().filter(|(_, a)| !untaxed(&a.tax_category)) {
        let field = format!("adjustments.{i}.tax_category");
        if !seller.vat_registered {
            e.add(field, "requires_vat_registration");
        } else if (a.tax_category == "AE" && !doc.input.lines.iter().any(|l| l.tax_category == "AE"))
            || (all_untaxed && !doc.b2c && live)
        {
            e.add(field, "invalid");
        }
    }
    if electronic {
        let uae_buyer = buyer.address.country == "AE";
        if buyer_unnamed(doc) {
            e.add("customer.tin", "required");
        }
        match buyer_endpoint(doc, buyer) {
            None => {}
            Some((scheme, ep)) => {
                let uae = scheme == EAS_UAE_TIN;
                if legacy && !legacy_scheme(&scheme) {
                    e.add("customer.peppol_endpoint", "pint_legacy");
                }
                // A buyer reached through a predefined endpoint is still identified, by IBT-046 or IBT-048, except on
                // an export (ibr-135-ae): a legal registration alone does not do. (In the UAE: `buyer_unnamed`.)
                if uae
                    && !uae_buyer
                    && !ep.starts_with('1')
                    && !flag(doc, FLAG_EXPORT)
                    && buyer.trn.is_none()
                    && buyer_id(buyer).is_none()
                {
                    e.add("customer.foreign_tax_id", "required");
                }
                if uae && !ep.starts_with('1') && !ep.starts_with('9') && buyer.legal_id.is_none() {
                    e.add("customer.legal_id", "required"); // ibr-149-ae
                }
                // 1.0.4's ibr-149-ae tested the buyer's TRN instead.
                if legacy && uae && !ep.starts_with('1') && !ep.starts_with('9') && buyer.trn.is_none() {
                    e.add("customer.trn", "required");
                }
                // The registration's UAE type (BTAE-16): for buyers in the UAE, and wherever ibr-180-ae asks for it
                // (0235 endpoints but 9900000098/99, which 1.0.4 did not except); a company number abroad has none (MoF
                // guidelines §18.2.1), so under 1.0.4 the user names the type it comes closest to.
                let reported = [ENDPOINT_NOT_ON_PEPPOL, ENDPOINT_EXPORT].contains(&ep.as_str()) && !legacy;
                if buyer.legal_id.is_some() && buyer.legal_id_type.is_none() && (uae_buyer || (uae && !reported)) {
                    e.add("customer.legal_id_type", "required");
                }
            }
        }
        if !vat_document && buyer.legal_id.is_none() {
            e.add("customer.legal_id", "required"); // ibr-136-ae
        }
        // A summary, deemed or margin-scheme document carries VAT: never all exempt or out of scope (ibr-157-ae).
        if !vat_document && [FLAG_DEEMED, FLAG_MARGIN, FLAG_SUMMARY].into_iter().any(|f| flag(doc, f)) {
            e.add("transaction_flags", "not_for_out_of_scope");
        }
        if buyer.kind != "individual" && buyer.legal_name.is_none() {
            e.add("customer.legal_name", "required");
        }
        if flag(doc, FLAG_FREE_ZONE) && beneficiary_id(&doc.input, buyer).is_none() {
            e.add("beneficiary.id", "required"); // ibr-007-ae
        }
        // Deliver-to (IBG-13): an e-commerce supply names where the goods go (ibr-142-ae), and so does an export
        // unless the buyer's own address is abroad (ibr-152-ae; it then stands for the delivery).
        let delivered = doc.input.delivery.as_ref().is_some_and(|d| d.address.is_some());
        if !delivered && (flag(doc, FLAG_ECOMMERCE) || (flag(doc, FLAG_EXPORT) && uae_buyer)) {
            e.add("delivery.address.street", "required");
        }
        let has_iban = seller.bank.as_ref().is_some_and(|b| b.iban.is_some());
        if doc.input.payment_means == "30" && !has_iban {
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
    if legacy(doc) {
        check_legacy(doc, &mut e);
        if supplier.peppol_endpoint.as_deref().is_some_and(|p| !legacy_scheme(participant(p).0)) {
            e.add("customer.peppol_endpoint", "pint_legacy");
        }
    }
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
    // Within the agreement's days (FTA Requirements Document §3.1: "a period of approval effective until a given date";
    // an agreement with no end keeps working), and a credit note only when it covers credit notes (Art. 60(4)).
    let date = doc.input.issue_date.as_str();
    match supplier.self_billing_agreed.as_deref() {
        None => e.add("customer.self_billing_agreed", "required"),
        Some(d) if d > date => e.add("customer.self_billing_agreed", "out_of_range"),
        Some(_) if supplier.self_billing_until.as_deref().is_some_and(|u| u < date) => {
            e.add("customer.self_billing_until", "out_of_range")
        }
        Some(_) if doc.input.credit() && supplier.self_billing_invoices_only => {
            e.add("customer.self_billing_invoices_only", "not_covered")
        }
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
    let untaxed = |c: &str| c == "E" || c == "O";
    let all_untaxed = doc.input.lines.iter().all(|l| untaxed(&l.tax_category));
    if !matches!(doc.type_code.as_deref(), Some("389" | "261")) {
        e.add("lines", "not_taxable"); // only tax invoices and tax credit notes are self-billed
    }
    // A 389/261 needs a taxed line (ibr-151-ae): a taxed discount or charge on untaxed lines goes on a line of its own.
    for (i, a) in doc.input.adjustments.iter().enumerate().filter(|(_, a)| !untaxed(&a.tax_category)) {
        if a.tax_category == "AE" || all_untaxed {
            e.add(format!("adjustments.{i}.tax_category"), "invalid");
        }
    }
    if doc.input.transaction_flags.bytes().enumerate().any(|(i, b)| b == b'1' && !SELF_BILLING_FLAGS.contains(&i)) {
        e.add("transaction_flags", "not_for_self_billing");
    }
    // A credit transfer names the payee's account (ibr-192-ae): on an invoice the supplier's, from its supplier
    // profile (set on issue); on a credit note ours, the supplier paying the credit back.
    if doc.input.payment_means == "30" {
        let iban = |b: Option<&crate::company::Bank>| b.is_some_and(|b| b.iban.is_some());
        match doc.input.credit() {
            false if !iban(doc.supplier_bank.as_ref()) => e.add("payment_means", "no_supplier_iban"),
            true if !iban(us.bank.as_ref()) => e.add("payment_means", "requires_iban"),
            _ => {}
        }
    }
    for (i, l) in doc.input.lines.iter().enumerate() {
        if (l.item_type == "G" || l.item_type == "B") && l.hs_code.is_none() {
            e.add(format!("lines.{i}.hs_code"), "required");
        }
    }
    e.finish()
}

/// What PINT AE 1.0.4 asks of a document's lines and adjustments beyond the current release.
fn check_legacy(doc: &InvoiceDoc, e: &mut Errors) {
    let totals = doc.totals();
    for (i, (l, t)) in doc.input.lines.iter().zip(&totals.lines).enumerate() {
        // The Service accounting code (BTAE-17) of services (ibr-185-ae) and of goods with services (ibr-186-ae); 1.0.5
        // made it optional, its code list never having been published.
        if (l.item_type == "S" || l.item_type == "B") && l.service_code.is_none() {
            e.add(format!("lines.{i}.service_code"), "required");
        }
        // Its list of reverse-charge goods (ibr-006-ae) predates metal scrap (DL8.48.8.3, Cabinet Decision 153/2025).
        if l.rc_goods_type.as_deref() == Some(crate::invoices::RC_SCRAP) {
            e.add(format!("lines.{i}.rc_goods_type"), "pint_legacy");
        }
        // shortcut: a line written once per batch (`xml_lines`) is checked whole, not per part; check the parts if a
        // fractional batch quantity ever trips ibr-147-ae.
        if !legacy_line_ok(l, t) {
            e.add(format!("lines.{i}.unit_price"), "pint_legacy_rounding");
        }
    }
    // An exempt discount or charge needs its reason code (1.0.4's ibr-168/169-ae tested it instead of the exemption
    // code, which the current release asks for and is written too).
    for (i, a) in doc.input.adjustments.iter().enumerate() {
        if a.tax_category == "E" && a.reason_code.is_none() {
            e.add(format!("adjustments.{i}.reason_code"), "required");
        }
    }
}

/// An electronic address scheme 1.0.4's list (ibr-cl-25) has: 1.0.5 added 9960 (Taiwan).
fn legacy_scheme(scheme: &str) -> bool {
    scheme != "9960"
}

/// PINT AE 1.0.4 checked a line's net (ibr-147-ae) and a percentage discount or charge (ibr-131/146-ae) in binary
/// floating point, as XPath numbers, against the exact result rounded half up: 347.5 × 0.35 = 121.625 is 121.62499…
/// there, so the right 121.63 failed (fixed in 1.0.5, its Change 24). These replay that arithmetic on the amounts as
/// written.
fn xpath(d: Decimal) -> f64 {
    d.to_string().parse().unwrap_or(f64::NAN)
}

/// XPath `round(x * 100) div 100` on a double.
fn xpath_cents(x: f64) -> f64 {
    (x * 100.0 + 0.5).floor() / 100.0
}

/// 1.0.4's ibr-147-ae on a line as `line` writes it: base quantity 1, its discount the only allowance.
fn legacy_line_ok(l: &Line, t: &calc::LineTotals) -> bool {
    xpath_cents(xpath(t.net)) == xpath_cents(xpath(l.quantity) * xpath(l.unit_price) - xpath(t.discount))
}

/// 1.0.4's ibr-131/146-ae: the amount is its base times its percentage, exactly or rounded to the cent.
fn legacy_percent_ok(amount: Decimal, base: Decimal, percent: Decimal) -> bool {
    let exact = xpath(base) * xpath(percent) / 100.0;
    xpath(amount) == exact || xpath(amount) == xpath_cents(exact)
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
    /// IBT-034/049: `(scheme, value)`.
    endpoint: (String, String),
    /// The buyer identifier (IBT-046) and its scheme.
    id: Option<(&'a str, Option<&'static str>)>,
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
        endpoint: (EAS_UAE_TIN.into(), s.tin.clone().unwrap_or_default()),
        id: None,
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

fn contact_party(b: &CustomerData, endpoint: (String, String)) -> Party<'_> {
    Party {
        endpoint,
        id: None,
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
    x.leaf_attr("cbc:EndpointID", &[("schemeID", &p.endpoint.0)], &p.endpoint.1);
    if let Some((id, scheme)) = p.id {
        x.open("cac:PartyIdentification");
        x.leaf_attr("cbc:ID", &scheme.map(|s| ("schemeID", s)).into_iter().collect::<Vec<_>>(), id);
        x.close("cac:PartyIdentification");
    }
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

/// A document-level allowance (IBG-20) or charge (IBG-21) with its VAT category: an exempt one states a rate of 0 there
/// (aligned-ibrp-e-06/07) and its exemption code (ibr-168/169-ae), an out-of-scope one no rate (aligned-ibrp-o-06/07).
/// A reverse-charge one states the rate of its lines (aligned-ibrp-ae-06/07), which 1.0.4 required to be 0. Its
/// percentage and base go only where 1.0.4's arithmetic takes them (`legacy_percent_ok`; both optional).
fn allowance_charge(x: &mut Xml, a: &calc::Adjustment, t: &calc::AdjustmentTotals, cur: &str, legacy: bool) {
    x.open("cac:AllowanceCharge");
    x.leaf("cbc:ChargeIndicator", if a.charge { "true" } else { "false" });
    x.leaf_opt("cbc:AllowanceChargeReasonCode", a.reason_code.as_deref());
    x.leaf_opt("cbc:AllowanceChargeReason", a.reason.as_deref());
    let percent = a.percent.zip(t.base).filter(|(p, base)| !legacy || legacy_percent_ok(t.amount, *base, *p));
    if let Some((p, _)) = percent {
        x.leaf("cbc:MultiplierFactorNumeric", &p.normalize().to_string());
    }
    x.amount("cbc:Amount", cur, t.amount);
    if let Some((_, base)) = percent {
        x.amount("cbc:BaseAmount", cur, base);
    }
    x.open("cac:TaxCategory");
    x.leaf("cbc:ID", &a.tax_category);
    match a.tax_category.as_str() {
        "E" => x.leaf("cbc:Percent", "0"),
        "AE" if legacy => x.leaf("cbc:Percent", "0"),
        c => x.leaf_opt("cbc:Percent", calc::display_rate(c).map(|r| r.to_string()).as_deref()),
    }
    x.leaf_opt("cbc:TaxExemptionReasonCode", a.exemption_code.as_deref());
    x.open("cac:TaxScheme");
    x.leaf("cbc:ID", "VAT");
    x.close("cac:TaxScheme");
    x.close("cac:TaxCategory");
    x.close("cac:AllowanceCharge");
}

/// A file embedded in an e-invoice (IBG-24): its name, type and bytes (`einvoices::xml` reads them).
pub struct Attachment {
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// The lines as the e-invoice writes them, each with its batch number (BTAE-24): a line of one batch (all its units
/// named under one batch or serial number) carries it; with `split` (`CompanyProfile::einvoice_batch_lines`) a line of
/// several is written once per batch, at the same price and discount, when those parts add up to its own net to the
/// cent; otherwise it is written whole, without one.
fn xml_lines<'a>(
    lines: &'a [Line],
    totals: &[calc::LineTotals],
    fx: Decimal,
    split: bool,
) -> Vec<(Line, calc::LineTotals, Option<&'a str>)> {
    let mut out = Vec::with_capacity(lines.len());
    for (l, t) in lines.iter().zip(totals) {
        let mut batches: Vec<(&str, Decimal)> = Vec::new();
        for lot in &l.lots {
            let Some(code) = lot.lot.as_deref() else { continue };
            match batches.iter_mut().find(|(c, _)| *c == code) {
                Some(b) => b.1 += lot.quantity,
                None => batches.push((code, lot.quantity)),
            }
        }
        let whole = batches.iter().map(|b| b.1).sum::<Decimal>() == l.quantity.abs() && l.quantity > Decimal::ZERO;
        match batches.as_slice() {
            [(code, _)] if whole => out.push((l.clone(), t.clone(), Some(*code))),
            [_, _, ..] if whole && split => {
                let parts: Vec<(Line, calc::LineTotals, Option<&str>)> = batches
                    .iter()
                    .map(|(code, q)| {
                        let part = Line { quantity: *q, ..l.clone() };
                        let pt = calc::compute(std::slice::from_ref(&part), &[], fx).lines.remove(0);
                        (part, pt, Some(*code))
                    })
                    .collect();
                if parts.iter().map(|p| p.1.net).sum::<Decimal>() == t.net {
                    out.extend(parts);
                } else {
                    out.push((l.clone(), t.clone(), None));
                }
            }
            _ => out.push((l.clone(), t.clone(), None)),
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn line(
    x: &mut Xml,
    credit: bool,
    i: usize,
    l: &Line,
    t: &calc::LineTotals,
    cur: &str,
    lot: Option<&str>,
    legacy: bool,
) {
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
        let percent = l.discount_percent.unwrap_or_default();
        // Its percentage and base only where 1.0.4's arithmetic takes them (ibr-131-ae, `legacy_percent_ok`).
        let stated = !legacy || legacy_percent_ok(t.discount, t.gross, percent);
        x.open("cac:AllowanceCharge");
        x.leaf("cbc:ChargeIndicator", "false");
        x.leaf("cbc:AllowanceChargeReasonCode", "95");
        x.leaf("cbc:AllowanceChargeReason", "Discount");
        if stated {
            x.leaf("cbc:MultiplierFactorNumeric", &percent.normalize().to_string());
        }
        x.amount("cbc:Amount", cur, t.discount);
        if stated {
            x.amount("cbc:BaseAmount", cur, t.gross);
        }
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
    // The Service accounting code (BTAE-17, scheme SAC: ibr-189-ae), in either release when given.
    if let Some(sac) = &l.service_code {
        x.open("cac:AdditionalItemIdentification");
        x.leaf_attr("cbc:ID", &[("schemeID", "SAC")], sac);
        x.close("cac:AdditionalItemIdentification");
    }
    if let Some(c) = &l.origin_country {
        x.open("cac:OriginCountry");
        x.leaf("cbc:IdentificationCode", c); // IBT-159
        x.close("cac:OriginCountry");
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
    // The batch number (BTAE-24).
    if let Some(lot) = lot {
        x.open("cac:ItemInstance");
        x.open("cac:LotIdentification");
        x.leaf("cbc:LotNumberID", lot);
        x.close("cac:LotIdentification");
        x.close("cac:ItemInstance");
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
    to_xml_with(number, doc, &[])
}

/// `to_xml` with the files it embeds (IBG-24: `InvoiceDoc::embedded`, the invoice's PDF).
pub fn to_xml_with(number: &str, doc: &InvoiceDoc, files: &[Attachment]) -> AppResult<String> {
    // Issued with less than an e-invoice needs.
    if matches!(doc.excluded(), Some("non_taxable_individual" | "board_duties")) || incomplete(doc) {
        check_document(doc, true, true)?;
    }
    let seller = doc.seller.as_ref().ok_or_else(|| AppError::internal("not issued"))?;
    let buyer = &doc.customer.as_ref().ok_or_else(|| AppError::internal("not issued"))?.data;
    let input = &doc.input;
    let credit = input.credit();
    let self_billed = input.kind == "self_billed";
    let cur = input.currency.as_str();
    let totals = doc.totals();
    let legacy = legacy(doc);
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
    // The moment it was issued (IBT-168), only when it falls on its issue date in Gulf time: a document dated another
    // day has no issue time of its own (documents issued before the issue date had to be today kept another date).
    if let Some(gst) = doc
        .issued_at
        .as_deref()
        .and_then(|t| time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
        .map(|at| at.to_offset(time::macros::offset!(+4)))
        .filter(|gst| gst.date().to_string() == input.issue_date)
    {
        x.leaf("cbc:IssueTime", &format!("{:02}:{:02}:{:02}+04:00", gst.hour(), gst.minute(), gst.second()));
    }
    // What is left to pay (IBT-115): the total less what was paid when it was issued (IBT-113, MoF guidelines
    // §12.2(10)); nothing to pay, no due date (ibr-127-ae).
    let prepaid = doc.prepaid.filter(|p| !credit && *p > Decimal::ZERO);
    let payable = totals.tax_inclusive - prepaid.unwrap_or_default();
    // The tax point date must be strictly before the issue date (ibr-141-ae) and is not allowed on credit notes.
    let supplied = input.supply_date.as_deref().or(doc.supply_dropped.as_deref());
    let tax_point = supplied.filter(|d| !credit && *d < input.issue_date.as_str());
    if credit {
        x.leaf("cbc:CreditNoteTypeCode", doc.type_code.as_deref().unwrap_or("381"));
    } else {
        x.leaf_opt("cbc:DueDate", input.due_date.as_deref().filter(|_| payable > Decimal::ZERO));
        x.leaf("cbc:InvoiceTypeCode", doc.type_code.as_deref().unwrap_or("380"));
    }
    // One note (IBT-022 occurs once, ibr-sr-51): the document's, and a final invoice's advances (App. 5 §17.1).
    let advance_note = (!doc.advances.is_empty()).then(|| {
        let list: Vec<String> = doc.advances.iter().map(|a| format!("{} of {}", a.number, a.issue_date)).collect();
        format!("Final invoice for the amount after the advance payments invoiced on {}", list.join(", "))
    });
    let note: Vec<&str> = input.notes.as_deref().into_iter().chain(advance_note.as_deref()).collect();
    x.leaf_opt("cbc:Note", (!note.is_empty()).then(|| note.join("\n")).as_deref());
    if !credit {
        x.leaf_opt("cbc:TaxPointDate", tax_point);
    }
    x.leaf("cbc:DocumentCurrencyCode", cur);
    if cur != "AED" {
        x.leaf("cbc:TaxCurrencyCode", "AED");
    }
    x.leaf_opt("cbc:BuyerReference", input.buyer_reference.as_deref());
    // The period, and how often a continuous supply is billed (IBT-008, the official Continuous supplies sample). 1.0.4
    // bound the frequency to `Description` (BTAE-06) while its rules (ibr-005/160-ae) read `DescriptionCode`: both.
    if let (Some(s), Some(e)) = (&input.period_start, &input.period_end) {
        x.open("cac:InvoicePeriod");
        x.leaf("cbc:StartDate", s);
        x.leaf("cbc:EndDate", e);
        x.leaf_opt("cbc:DescriptionCode", input.billing_frequency.as_deref());
        x.leaf_opt("cbc:Description", input.billing_frequency.as_deref().filter(|_| legacy));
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
    // Preceding invoice references (IBG-03, 0..n): the invoice a credit note corrects (and the others it credits, MoF
    // guidelines §12.2(3)) or a debit note adds to, and the tax invoices of the advances a final invoice deducts
    // (App. 5 §17.1.1: "the final eInvoice shall reference the eInvoice(s) issued for the advance payment").
    let preceding = if credit { input.credit_note.as_ref() } else { input.debit_note.as_ref() };
    let mut refs: Vec<(&str, Option<&str>)> = Vec::new();
    if let Some(cn) = preceding {
        refs.extend(cn.original_number.as_deref().map(|n| (n, cn.original_issue_date.as_deref())));
        refs.extend(cn.references.iter().filter(|_| credit).map(|r| (r.number.as_str(), Some(r.issue_date.as_str()))));
    }
    refs.extend(doc.advances.iter().filter(|_| !credit).map(|a| (a.number.as_str(), Some(a.issue_date.as_str()))));
    for (n, date) in refs {
        x.open("cac:BillingReference");
        x.open("cac:InvoiceDocumentReference");
        x.leaf("cbc:ID", n);
        x.leaf_opt("cbc:IssueDate", date);
        x.close("cac:InvoiceDocumentReference");
        x.close("cac:BillingReference");
    }
    // An export's customs declaration (BTAE-21; MoF guidelines §12.2(11)): on invoices, where UBL puts it here.
    if let Some(c) = input.customs_declaration.as_deref().filter(|_| !credit) {
        x.open("cac:StatementDocumentReference");
        x.leaf("cbc:ID", c);
        x.close("cac:StatementDocumentReference");
    }
    // The contract (IBT-012) and its value (BTAE-05) as the official sample writes it: "AED 1000000".
    if let Some(c) = &input.contract {
        x.open("cac:ContractDocumentReference");
        x.leaf("cbc:ID", &c.reference);
        x.leaf_opt("cbc:DocumentDescription", c.value.map(|v| format!("{cur} {}", v.normalize())).as_deref());
        x.close("cac:ContractDocumentReference");
    }
    if cur != "AED" {
        x.open("cac:AdditionalDocumentReference");
        x.leaf("cbc:ID", "AED");
        x.leaf("cbc:DocumentTypeCode", "aedtotal-incl-vat");
        x.leaf("cbc:DocumentDescription", &totals.tax_inclusive_aed.to_string()); // BTAE-20
        x.close("cac:AdditionalDocumentReference");
    }
    // Supporting documents (IBG-24): each embedded with its type (ibr-cl-24) and name.
    for (k, f) in files.iter().enumerate() {
        use base64::Engine as _;
        x.open("cac:AdditionalDocumentReference");
        x.leaf("cbc:ID", &format!("ATT-{}", k + 1));
        x.leaf("cbc:DocumentDescription", &f.filename);
        x.open("cac:Attachment");
        let data = base64::engine::general_purpose::STANDARD.encode(&f.bytes);
        x.leaf_attr("cbc:EmbeddedDocumentBinaryObject", &[("mimeCode", &f.mime), ("filename", &f.filename)], &data);
        x.close("cac:Attachment");
        x.close("cac:AdditionalDocumentReference");
    }
    if self_billed {
        // The supplier sells, we buy and issue (PINT AE Self-Billing BIS 1.1).
        let endpoint =
            buyer.peppol_endpoint.as_deref().map(participant).or(buyer.tin.as_deref().map(|t| (EAS_UAE_TIN, t)));
        let endpoint = endpoint.map(|(s, v)| (s.to_string(), v.to_string())).unwrap_or_default();
        party(&mut x, "cac:AccountingSupplierParty", &contact_party(buyer, endpoint));
        let us = Party { id: seller.tin.as_deref().map(|t| (t, Some(EAS_UAE_TIN))), ..company_party(seller) };
        party(&mut x, "cac:AccountingCustomerParty", &us);
    } else {
        party(&mut x, "cac:AccountingSupplierParty", &company_party(seller));
        let endpoint = buyer_endpoint(doc, buyer).unwrap_or_default();
        party(&mut x, "cac:AccountingCustomerParty", &Party { id: buyer_id(buyer), ..contact_party(buyer, endpoint) });
    }
    if let Some(id) = beneficiary_id(input, buyer).filter(|_| flag(doc, FLAG_FREE_ZONE)) {
        x.open("cac:BuyerCustomerParty");
        x.open("cac:Party");
        x.open("cac:PartyIdentification");
        x.leaf("cbc:ID", id); // BTAE-01 beneficiary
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
    // Deliver-to (IBG-13): the document's, else on an export the buyer's address abroad (ibr-152-ae).
    let given = input.delivery.as_ref();
    let place = given
        .and_then(|d| d.address.as_ref())
        .or_else(|| (flag(doc, FLAG_EXPORT) && buyer.address.country != "AE").then_some(&buyer.address));
    if place.is_some() || given.is_some_and(|d| d.date.is_some() || d.party_name.is_some()) || input.incoterms.is_some()
    {
        x.open("cac:Delivery");
        x.leaf_opt("cbc:ActualDeliveryDate", given.and_then(|d| d.date.as_deref())); // IBT-072
        if let Some(a) = place {
            x.open("cac:DeliveryLocation");
            address(&mut x, "cac:Address", a);
            x.close("cac:DeliveryLocation");
        }
        if let Some((name, id)) = given.and_then(|d| Some((d.party_name.as_deref()?, d.party_id.as_deref()))) {
            x.open("cac:DeliveryParty");
            if let Some(id) = id {
                x.open("cac:PartyIdentification");
                x.leaf("cbc:ID", id); // "Delivery to Party ID", MoF guidelines §12.2(12)
                x.close("cac:PartyIdentification");
            }
            x.open("cac:PartyName");
            x.leaf("cbc:Name", name); // IBT-070
            x.close("cac:PartyName");
            x.close("cac:DeliveryParty");
        }
        // The Incoterms 2020 rule (BTAE-22), never without its code (ibr-196-ae).
        if let Some(i) = &input.incoterms {
            x.open("cac:DeliveryTerms");
            x.leaf_attr("cbc:ID", &[("schemeID", "Incoterms")], i);
            x.close("cac:DeliveryTerms");
        }
        x.close("cac:Delivery");
    }
    x.open("cac:PaymentMeans");
    if let Some(text) = &doc.payment_means_text {
        x.leaf_attr("cbc:PaymentMeansCode", &[("name", text)], &input.payment_means);
    } else {
        x.leaf("cbc:PaymentMeansCode", &input.payment_means);
    }
    // The account a credit transfer pays: ours, where the buyer pays and where a supplier pays a self-billed credit
    // note back; the supplier's on a self-billed invoice, which we pay. 42 stays for documents issued before the UAE
    // list (their XML does not change).
    let payee = if self_billed && !credit { doc.supplier_bank.as_ref() } else { seller.bank.as_ref() };
    if let Some(bank) = payee.filter(|b| b.iban.is_some() && ["30", "42"].contains(&input.payment_means.as_str())) {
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
    // Upfront retention (B151): the e-invoice carries the whole amount, the terms say what is paid when released.
    let retained = crate::invoices::retention_terms(input, &totals);
    let terms: Vec<&str> = input.terms.as_deref().into_iter().chain(retained.as_deref()).collect();
    if !terms.is_empty() {
        x.open("cac:PaymentTerms");
        x.leaf("cbc:Note", &terms.join("\n"));
        x.close("cac:PaymentTerms");
    }
    // Document-level allowances and charges (IBG-20/21) come before the exchange rate in an invoice and after it in a
    // credit note (UBL 2.1 element order).
    let adjustments = |x: &mut Xml| {
        for (a, t) in input.adjustments.iter().zip(&totals.adjustments) {
            allowance_charge(x, a, t, cur, legacy);
        }
    };
    if !credit {
        adjustments(&mut x);
    }
    if cur != "AED" {
        exchange_rate(&mut x, cur, doc.fx());
    }
    if credit {
        adjustments(&mut x);
    }
    tax_totals(&mut x, &totals, cur);
    x.open("cac:LegalMonetaryTotal");
    x.amount("cbc:LineExtensionAmount", cur, totals.line_total);
    x.amount("cbc:TaxExclusiveAmount", cur, totals.tax_exclusive);
    x.amount("cbc:TaxInclusiveAmount", cur, totals.tax_inclusive);
    if input.adjustments.iter().any(|a| !a.charge) {
        x.amount("cbc:AllowanceTotalAmount", cur, totals.allowance_total); // ibr-co-11
    }
    if input.adjustments.iter().any(|a| a.charge) {
        x.amount("cbc:ChargeTotalAmount", cur, totals.charge_total); // ibr-co-12
    }
    if let Some(p) = prepaid {
        x.amount("cbc:PrepaidAmount", cur, p);
    }
    x.amount("cbc:PayableAmount", cur, payable); // ibr-co-16
    x.close("cac:LegalMonetaryTotal");
    let split = seller.einvoice_batch_lines;
    for (i, (l, t, lot)) in xml_lines(&input.lines, &totals.lines, doc.fx(), split).iter().enumerate() {
        line(&mut x, credit, i, l, t, cur, *lot, legacy);
    }
    x.0 += &format!("</{root}>\n");
    Ok(x.0)
}

#[cfg(test)]
pub mod tests {
    use std::str::FromStr;

    use super::*;
    use crate::calc::Adjustment;
    use crate::company::{Address, Bank};
    use crate::customers::Customer;
    use crate::invoices::{CreditNoteRef, InvoiceInput, InvoiceRef};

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

    /// Sample documents of the current release, used by the unit tests and written to disk by `write_samples` for
    /// Schematron/XSD validation.
    pub fn samples() -> Vec<(&'static str, String)> {
        samples_in(VERSIONS[0].1)
    }

    /// The samples issued under `version`: under the previous release with what it asks for beyond the current one
    /// (`legacy_ready`).
    pub fn samples_in(version: &'static str) -> Vec<(&'static str, String)> {
        // Built on a stack of their own: unoptimised, `build_samples` gives each of its dozens of documents and their
        // temporaries a stack slot (over 1.3 MB) and the iterator below copies the array once per adapter, more than
        // a test thread's 2 MiB. Test code only: no request builds more than a few documents at once.
        std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(move || build_samples(version))
            .unwrap()
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e))
    }

    /// What PINT AE 1.0.4 asks of a sample beyond the current release (`check_legacy`): a service accounting code on
    /// services, a reason code on an exempt discount or charge, a UAE type for a buyer's registration abroad.
    fn legacy_ready(doc: &mut InvoiceDoc) {
        for l in doc.input.lines.iter_mut().filter(|l| l.item_type != "G" && l.service_code.is_none()) {
            l.service_code = Some("998313".into());
        }
        for a in doc.input.adjustments.iter_mut().filter(|a| a.tax_category == "E" && a.reason_code.is_none()) {
            a.reason_code = Some(if a.charge { "ABK" } else { "95" }.into());
        }
        let buyer = &mut doc.customer.as_mut().unwrap().data;
        if buyer.legal_id.is_some() && buyer.legal_id_type.is_none() {
            buyer.legal_id_type = Some("TL".into());
            buyer.legal_id_authority = Some("Commercial registry".into());
        }
    }

    /// `doc` as issued under `version`.
    fn issued_under(mut doc: InvoiceDoc, version: &'static str) -> InvoiceDoc {
        if version != VERSIONS[0].1 {
            legacy_ready(&mut doc);
        }
        doc.pint_version = Some(version.into());
        doc
    }

    fn build_samples(version: &'static str) -> Vec<(&'static str, String)> {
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
            legal_id: Some("1010123456".into()), // a Saudi commercial registration: no UAE type (§18.2.1)
            address: Address {
                street: "King Fahd Road".into(),
                city: "Riyadh".into(),
                region: Some("Riyadh Province".into()),
                country: "SA".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        // Its customs declaration (BTAE-21), Incoterms rule (BTAE-22) and the goods' origin (IBT-159).
        export.input.customs_declaration = Some("101-24681357-26".into());
        export.input.incoterms = Some("FOB".into());
        export.input.lines[0].origin_country = Some("AE".into());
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
        // Paid by credit transfer to the IBAN of the supplier's profile (ibr-192-ae).
        self_billed.supplier_bank = Some(Bank { iban: Some("AE950210000000693123456".into()), ..Default::default() });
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
        // It references the advance's tax invoice (IBG-03) and says so in its note (MoF guidelines App. 5 §17.1).
        deposit_final.advances =
            vec![InvoiceRef { invoice_id: None, number: "INV-00007".into(), issue_date: "2027-01-02".into() }];

        // Discounts and charges on the whole document (IBG-20/21, MoF guidelines §12.2(7), (13)).
        let adjustment =
            |charge: bool, amount: Option<&str>, percent: Option<&str>, cat: &str, reason: &str| Adjustment {
                charge,
                amount: amount.map(d),
                percent: percent.map(d),
                tax_category: cat.into(),
                reason: Some(reason.into()),
                exemption_code: (cat == "E").then(|| "DL8.46.2".into()),
                ..Default::default()
            };
        // 5% off AED 1,000 of standard-rated goods: 950.00 taxed 47.50.
        let mut header_discount =
            base("invoice", "AED", vec![l("Office desks", "G", Some("940330"), "2", "500", None, "S")]);
        header_discount.input.adjustments =
            vec![Adjustment { reason_code: Some("95".into()), ..adjustment(false, None, Some("5"), "S", "Discount") }];
        header_discount.type_code = Some(type_code(&header_discount.input).into());
        // 10% off the standard-rated lines, an AED 10 Tourism Dirham fee out of scope, a 7% municipality fee in S.
        let mut hotel = base(
            "invoice",
            "AED",
            vec![
                l("Room, 2 nights", "S", None, "2", "450", None, "S"),
                l("Breakfast", "S", None, "2", "60", Some("10"), "S"),
            ],
        );
        hotel.input.adjustments = vec![
            adjustment(false, None, Some("10"), "S", "Corporate rate"),
            Adjustment { on_behalf: true, ..adjustment(true, Some("10"), None, "O", "Tourism Dirham") },
            Adjustment {
                reason_code: Some("ABK".into()),
                ..adjustment(true, Some("71.40"), None, "S", "Municipality fee 7%")
            },
        ];
        hotel.type_code = Some(type_code(&hotel.input).into());
        // An exempt allowance with its exemption code (ibr-168-ae), next to exempt lines.
        let mut exempt_allowance =
            base("invoice", "AED", vec![l("Apartment rent, January", "S", None, "1", "6000", None, "E")]);
        exempt_allowance.input.adjustments = vec![adjustment(false, Some("500"), None, "E", "Early payment rebate")];
        exempt_allowance.type_code = Some(type_code(&exempt_allowance.input).into());
        // A credit note in another currency with a discount on the whole document: the allowance after the exchange rate.
        let mut usd_credit =
            base("credit_note", "USD", vec![l("Consulting (credited)", "S", None, "4", "150", None, "S")]);
        usd_credit.input.adjustments = vec![adjustment(false, Some("60"), None, "S", "Discount as invoiced")];
        usd_credit.input.credit_note = Some(CreditNoteRef {
            original_number: Some("INV-00003".into()),
            original_issue_date: Some("2027-01-05".into()),
            reason_code: "DL8.61.1.C".into(),
            ..Default::default()
        });
        usd_credit.type_code = Some(type_code(&usd_credit.input).into());
        // One credit note for two invoices (MoF guidelines §12.2(3)): a BillingReference each.
        let mut multi_credit =
            base("credit_note", "AED", vec![l("Volume rebate, January", "S", None, "1", "300", None, "S")]);
        multi_credit.input.credit_note = Some(CreditNoteRef {
            original_number: Some("INV-00001".into()),
            original_issue_date: Some("2027-01-10".into()),
            reason_code: "DL8.61.1.C".into(),
            references: vec![InvoiceRef {
                invoice_id: None,
                number: "INV-00002".into(),
                issue_date: "2027-01-12".into(),
            }],
            ..Default::default()
        });
        multi_credit.type_code = Some(type_code(&multi_credit.input).into());
        // Batch numbers (BTAE-24): a line of one batch carries it; with one line per batch, a line of two is two.
        let lots = |list: &[(&str, &str)]| -> Vec<crate::items::LotLine> {
            list.iter()
                .map(|(lot, q)| crate::items::LotLine {
                    lot: Some((*lot).into()),
                    quantity: d(q),
                    ..Default::default()
                })
                .collect()
        };
        let mut batch = base(
            "invoice",
            "AED",
            vec![
                Line {
                    lots: lots(&[("B123", "6")]),
                    ..l("Paracetamol 500mg (box)", "G", Some("300490"), "6", "12.50", None, "S")
                },
                Line {
                    lots: lots(&[("C1", "4"), ("C2", "6")]),
                    ..l("Bandages (box)", "G", Some("300590"), "10", "7.25", Some("10"), "S")
                },
            ],
        );
        batch.type_code = Some(type_code(&batch.input).into());
        let mut batch_split = batch.clone();
        batch_split.seller.as_mut().unwrap().einvoice_batch_lines = true;
        // A self-billed invoice with a discount on the whole document (PINT AE Self-Billing has IBG-20 too).
        let mut self_billed_discount = self_billed.clone();
        self_billed_discount.input.adjustments = vec![adjustment(false, Some("600"), None, "S", "Volume rebate")];
        // A sale to a business paid in full at the till: Paid amount (IBT-113) the total, nothing due, no due date.
        let mut prepaid = base("invoice", "AED", vec![l("Printer toner", "G", Some("844399"), "2", "180", None, "S")]);
        prepaid.prepaid = Some(d("378.00"));
        prepaid.type_code = Some(type_code(&prepaid.input).into());

        // The scenarios of MoF guidelines §10.4 and the buyers of §18.2-18.3 (B017-B022).
        let one = |desc: &str, cat: &str| vec![l(desc, "S", None, "1", "1000", None, cat)];
        let typed = |mut d: InvoiceDoc| {
            d.type_code = Some(type_code(&d.input).into());
            d
        };
        let flagged = |flags: &str, lines: Vec<Line>| {
            let mut d = base("invoice", "AED", lines);
            d.input.transaction_flags = flags.into();
            typed(d)
        };
        let with_buyer = |mut d: InvoiceDoc, data: CustomerData| {
            d.customer.as_mut().unwrap().data = data;
            d
        };
        // A buyer abroad: a German company, its VAT number as buyer identifier (IBT-046, §18.2.2).
        let berlin = CustomerData {
            kind: "business".into(),
            name: "Berlin Optik".into(),
            legal_name: Some("Berlin Optik GmbH".into()),
            foreign_tax_id: Some("DE123456789".into()),
            legal_id: Some("HRB 12345".into()),
            address: Address {
                street: "Unter den Linden 1".into(),
                city: "Berlin".into(),
                region: Some("Berlin".into()),
                country: "DE".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        // Where an export to a buyer with a UAE address is delivered (ibr-152-ae).
        let oman = crate::company::Address {
            street: "Sultan Qaboos Street".into(),
            city: "Muscat".into(),
            region: Some("Muscat Governorate".into()),
            country: "OM".into(),
            ..Default::default()
        };
        let delivered = |name: Option<&str>, id: Option<&str>, address: Option<Address>| {
            Some(crate::invoices::Delivery {
                party_name: name.map(Into::into),
                party_id: id.map(Into::into),
                address,
                emirate: None,
                date: Some("2027-01-12".into()),
            })
        };
        // Free zone (flag 1): a buyer that is not VAT registered, identified by its TIN as beneficiary (BTAE-01).
        let free_zone = with_buyer(
            flagged("10000000", one("Warehouse handling (Jebel Ali Free Zone)", "S")),
            CustomerData { trn: None, ..buyer().data },
        );
        // A free-zone supply whose end user is another company than the buyer.
        let mut beneficiary = flagged("10000000", one("Fit-out works for the client's tenant", "S"));
        beneficiary.input.beneficiary =
            Some(crate::invoices::Beneficiary { name: Some("Dune Labs FZ-LLC".into()), id: "100999888700003".into() });
        // An export from a free zone to an overseas beneficiary known by its registration abroad (§18.3.4).
        let fz_export = with_buyer(
            flagged("10000001", vec![l("Spare parts (export)", "G", Some("848180"), "10", "75", None, "Z")]),
            CustomerData { foreign_tax_id: None, ..berlin.clone() },
        );
        // A deemed supply (flag 2): a gift to a business with a TIN goes to 9900000097, nothing to pay (§10.4 s. 2).
        let mut deemed = with_buyer(
            flagged("01000000", vec![l("Gift hampers (at cost)", "G", Some("210690"), "4", "250", None, "S")]),
            CustomerData { trn: None, ..buyer().data },
        );
        (deemed.input.payment_means, deemed.input.due_date, deemed.input.terms) = ("1".into(), None, None);
        // A gift to a person: an employee identified by Emirates ID (IBT-046).
        let mut gift = with_buyer(
            deemed.clone(),
            CustomerData {
                kind: "individual".into(),
                name: "Omar Haddad".into(),
                legal_name: None,
                trn: None,
                tin: None,
                legal_id_type: Some("EID".into()),
                legal_id: Some("784198012345678".into()),
                legal_id_authority: None,
                ..buyer().data
            },
        );
        gift.input.lines = vec![l("Mobile phone (staff gift, at cost)", "G", Some("851713"), "1", "2400", None, "S")];
        // A summary invoice of a month's supplies (flag 4) states its period (ibr-138-ae).
        let mut summary = flagged("00010000", one("Card processing fees, January", "S"));
        (summary.input.period_start, summary.input.period_end) = (Some("2027-01-01".into()), Some("2027-01-31".into()));
        // Continuous supply (flag 5): a monthly retainer.
        let mut continuous = flagged("00001000", one("Advisory retainer, January", "S"));
        // Its period, monthly billing (IBT-008) and contract with its value (IBT-012, BTAE-05), as the official sample.
        (continuous.input.period_start, continuous.input.period_end) =
            (Some("2027-01-01".into()), Some("2027-01-31".into()));
        continuous.input.billing_frequency = Some("MTH".into());
        continuous.input.contract =
            Some(crate::invoices::ContractRef { reference: "ZXC-CS-03".into(), value: Some(d("1000000")) });
        // E-commerce (flag 7): the deliver-to address is required (ibr-142-ae).
        let mut ecommerce = flagged("00000010", vec![l("Office printer", "G", Some("844332"), "1", "1800", None, "S")]);
        ecommerce.input.delivery = delivered(
            Some("Oasis Retail, Al Reem branch"),
            None,
            Some(Address {
                street: "Al Reem Island, Shams Boutik".into(),
                city: "Abu Dhabi".into(),
                emirate: Some("AUH".into()),
                country: "AE".into(),
                ..Default::default()
            }),
        );
        // An export to a buyer with a UAE address, delivered to Oman (ibr-152-ae).
        let mut export_uae =
            flagged("00000001", vec![l("Dates (export)", "G", Some("080410"), "800", "12", None, "Z")]);
        export_uae.input.delivery = delivered(None, None, Some(oman.clone()));
        // A triangular sale: billed to the buyer, delivered to its customer, named by TRN (§12.2(12)).
        let mut triangular =
            base("invoice", "AED", vec![l("Steel beams", "G", Some("721633"), "12", "900", None, "S")]);
        triangular.input.delivery = delivered(
            Some("Gulf Build Contracting LLC"),
            Some("100222333400003"),
            Some(Address {
                street: "Industrial Area 12".into(),
                city: "Sharjah".into(),
                emirate: Some("SHJ".into()),
                country: "AE".into(),
                ..Default::default()
            }),
        );
        triangular = typed(triangular);
        // A UAE buyer with a TRN that is not on e-invoicing yet: 9900000098 with its TIN and TRN (§10.2.2).
        let not_onboarded = with_buyer(
            base("invoice", "AED", one("Consulting", "S")),
            CustomerData {
                einvoicing_status: Some("not_onboarded".into()),
                einvoicing_from: Some("2027-07-01".into()),
                ..buyer().data
            },
        );
        let not_onboarded = typed(not_onboarded);
        // A foreign buyer with its own Peppol participant (German VAT scheme 9930) in a sale that is not an export.
        let foreign_peppol = typed(with_buyer(
            base("invoice", "AED", one("Software licence (used in the UAE)", "S")),
            CustomerData { peppol_endpoint: Some("9930:DE123456789".into()), ..berlin.clone() },
        ));
        // A foreign buyer without one: 9900000098, identified by its VAT number abroad (§18.2.2, §18.3.3).
        let foreign = typed(with_buyer(base("invoice", "AED", one("Trade fair stand in Dubai", "S")), berlin.clone()));
        // A seller not registered for VAT: a commercial invoice (480) with its TIN as tax identifier (IBT-032).
        let mut unregistered = base("invoice", "AED", one("Interior design (no VAT)", "O"));
        let seller_tin = CompanyProfile { vat_registered: false, trn: None, ..seller() };
        unregistered.seller = Some(Box::new(seller_tin));
        unregistered = typed(unregistered);
        // A credit note of an out-of-scope supply (81).
        let mut credit_81 = base("credit_note", "AED", one("Residential lease (refund)", "E"));
        credit_81.input.credit_note = Some(CreditNoteRef {
            original_number: Some("INV-00002".into()),
            original_issue_date: Some("2027-01-03".into()),
            reason_code: "DL8.61.1.C".into(),
            ..Default::default()
        });
        credit_81 = typed(credit_81);
        // A volume discount credit note: no preceding invoice (ibr-055-ae).
        let mut volume = base("credit_note", "AED", one("Volume rebate 2026", "S"));
        volume.input.credit_note = Some(CreditNoteRef { reason_code: "VD".into(), ..Default::default() });
        volume = typed(volume);
        // A government buyer established by Cabinet decision (CD), paying by cheque (20).
        let mut government = with_buyer(
            base("invoice", "AED", one("Translation services", "S")),
            CustomerData {
                kind: "government".into(),
                name: "Dubai Culture".into(),
                legal_name: Some("Dubai Culture and Arts Authority".into()),
                legal_id_type: Some("CD".into()),
                legal_id: Some("CD-2008-21".into()),
                legal_id_authority: None,
                ..buyer().data
            },
        );
        government.input.payment_means = "20".into();
        government = typed(government);

        // A discount on reverse-charge goods (aligned-ibrp-ae-06: its rate is the lines' 5%, 0 under 1.0.4).
        let mut reverse_discount = reverse.clone();
        reverse_discount.input.adjustments =
            vec![Adjustment { reason_code: Some("95".into()), ..adjustment(false, None, Some("2"), "AE", "Volume") }];
        // Half a cent off by 50% of 1.15: 0.575 is 0.57499… in floating point, which 1.0.4 rounded to 0.57 (its
        // ibr-131-ae): under 1.0.4 the discount is written without its percentage.
        let mut half_cent =
            base("invoice", "AED", vec![l("Sample sachet", "G", Some("330499"), "1", "1.15", Some("50"), "S")]);
        half_cent.type_code = Some("380".into());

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
            ("free-zone-invoice", free_zone),
            ("free-zone-beneficiary-invoice", beneficiary),
            ("free-zone-export-invoice", fz_export),
            ("deemed-supply-invoice", deemed),
            ("deemed-supply-individual-invoice", gift),
            ("summary-invoice", summary),
            ("continuous-supply-invoice", continuous),
            ("ecommerce-invoice", ecommerce),
            ("export-uae-buyer-invoice", export_uae),
            ("triangular-invoice", triangular),
            ("buyer-not-onboarded-invoice", not_onboarded),
            ("foreign-peppol-buyer-invoice", foreign_peppol),
            ("foreign-buyer-invoice", foreign),
            ("non-registered-seller-invoice", unregistered),
            ("out-of-scope-credit-note", credit_81),
            ("volume-discount-credit-note", volume),
            ("government-buyer-invoice", government),
            ("reverse-charge-discount-invoice", reverse_discount),
            ("half-cent-discount-invoice", half_cent),
            ("header-discount-invoice", header_discount),
            ("discount-and-charges-invoice", hotel),
            ("exempt-allowance-invoice", exempt_allowance),
            ("foreign-currency-allowance-credit-note", usd_credit),
            ("multi-invoice-credit-note", multi_credit),
            ("batch-invoice", batch),
            ("batch-lines-invoice", batch_split),
            ("prepaid-invoice", prepaid.clone()),
            ("self-billed-discount-invoice", self_billed_discount),
        ]
        .into_iter()
        .chain(retention_samples())
        .map(|(name, doc)| {
            let doc = issued_under(doc, version);
            check(&doc).unwrap_or_else(|e| panic!("{name} fails the {version} pre-issue check: {e:?}"));
            (name, to_xml(&format!("T-{name}"), &doc).unwrap())
        })
        .chain(std::iter::once({
            // Supporting documents embedded (IBG-24): a delivery note as PDF and a signed copy as PNG.
            let files = [
                Attachment {
                    filename: "delivery-note.pdf".into(),
                    mime: "application/pdf".into(),
                    bytes: b"%PDF-1.4\n%sample\n".to_vec(),
                },
                Attachment {
                    filename: "signed.png".into(),
                    mime: "image/png".into(),
                    bytes: crate::pdf::tests_png(2, 2),
                },
            ];
            let prepaid = issued_under(prepaid, version);
            ("attachments-invoice", to_xml_with("T-attachments-invoice", &prepaid, &files).unwrap())
        }))
        .collect()
    }

    /// Progress certificates of a contract (B151): 30% of AED 1,000,000 less the advance recovered, 10% retention
    /// withheld upfront or left off until released, and its release. Apart from `samples` to keep its stack frame small.
    fn retention_samples() -> Vec<(&'static str, InvoiceDoc)> {
        let doc = |lines: Vec<Line>| {
            let mut d = InvoiceDoc {
                input: InvoiceInput {
                    kind: "invoice".into(),
                    issue_date: "2027-01-15".into(),
                    due_date: Some("2027-02-14".into()),
                    currency: "AED".into(),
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
            d.type_code = Some(type_code(&d.input).into());
            d
        };
        let certificate_lines = || {
            vec![
                Line { quantity: d("0.3"), ..l("Fit-out works, villa 12", "S", None, "1", "1000000", None, "S") },
                Line {
                    quantity: d("-1"),
                    deposit_id: Some(uuid::Uuid::nil()),
                    ..l("Less advance payment, tax invoice INV-00007 of 2027-01-02", "S", None, "1", "30000", None, "S")
                },
            ]
        };
        let retention =
            |vat: &str| crate::invoices::Retention { percent: d("10"), vat: vat.into(), ..Default::default() };
        // Upfront: billed and taxed in full, the retention in the payment terms (IBT-020).
        let mut upfront = doc(certificate_lines());
        upfront.input.retention = Some(retention("upfront"));
        // On release: the retention comes off as a negative line, out of the VAT until invoiced (VATGRE1).
        let mut on_release = doc(certificate_lines());
        on_release.input.retention = Some(retention("on_release"));
        crate::invoices::normalize(&mut on_release.input);
        // Its release: a tax invoice of its own, with VAT (Decree-Law Art. 26(1)).
        let line = l("Retention released, tax invoice INV-00012 of 2026-06-15", "S", None, "1", "30000", None, "S");
        let release = doc(vec![Line { retention_of: Some(uuid::Uuid::nil()), ..line }]);
        vec![
            ("retention-upfront-invoice", upfront),
            ("retention-on-release-invoice", on_release),
            ("retention-release-invoice", release),
        ]
    }

    #[test]
    fn a_continuous_supply_states_its_frequency_and_contract() {
        let all = samples();
        let xml = &all.iter().find(|(n, _)| *n == "continuous-supply-invoice").unwrap().1;
        assert!(xml.contains("<cac:InvoicePeriod><cbc:StartDate>2027-01-01</cbc:StartDate><cbc:EndDate>2027-01-31</cbc:EndDate><cbc:DescriptionCode>MTH</cbc:DescriptionCode></cac:InvoicePeriod>"));
        assert!(xml.contains("<cac:ContractDocumentReference><cbc:ID>ZXC-CS-03</cbc:ID><cbc:DocumentDescription>AED 1000000</cbc:DocumentDescription></cac:ContractDocumentReference>"));
    }

    #[test]
    fn retention_is_in_the_terms_upfront_and_a_negative_line_on_release() {
        let all = samples();
        let xml = |name: &str| all.iter().find(|(n, _)| *n == name).unwrap().1.clone();
        let upfront = xml("retention-upfront-invoice");
        assert!(upfront.contains("<cbc:Note>30 days\nRetention 10% (AED 30,000.00) is withheld from this amount"));
        assert!(upfront.contains("<cbc:TaxExclusiveAmount currencyID=\"AED\">270000.00</cbc:TaxExclusiveAmount>"));
        let on_release = xml("retention-on-release-invoice");
        assert!(on_release.contains("<cbc:InvoicedQuantity unitCode=\"C62\">-1</cbc:InvoicedQuantity>"));
        assert!(on_release.contains("Less retention 10% (invoiced when released)"));
        assert!(on_release.contains("<cbc:TaxExclusiveAmount currencyID=\"AED\">240000.00</cbc:TaxExclusiveAmount>"));
        assert!(on_release.contains("<cbc:TaxAmount currencyID=\"AED\">12000.00</cbc:TaxAmount>"));
        assert!(
            !on_release.contains("is withheld from this amount"),
            "on release it is off the invoice, not in its terms"
        );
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
        // BTAE-21 before the AED total's reference, BTAE-22 inside the delivery, IBT-159 before the classification.
        assert!(export.contains(
            "<cac:StatementDocumentReference><cbc:ID>101-24681357-26</cbc:ID></cac:StatementDocumentReference>"
        ));
        assert!(export.contains(
            "<cac:DeliveryTerms><cbc:ID schemeID=\"Incoterms\">FOB</cbc:ID></cac:DeliveryTerms></cac:Delivery>"
        ));
        assert!(export.contains("<cac:OriginCountry><cbc:IdentificationCode>AE</cbc:IdentificationCode></cac:OriginCountry><cac:CommodityClassification>"));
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
        // We pay it by credit transfer: the IBAN of the supplier's profile, never ours (ibr-192-ae).
        assert!(sb.contains("<cac:PayeeFinancialAccount><cbc:ID>AE950210000000693123456</cbc:ID>"));
        assert!(!sb.contains("AE070331234567890123456"));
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

    #[test]
    fn document_allowances_charges_references_batches_and_prepaid() {
        let all = samples();
        let get = |n: &str| all.iter().find(|(name, _)| *name == n).unwrap().1.clone();
        // 5% off AED 1,000: the allowance with its percentage and base, 950.00 taxed 47.50, the totals add up.
        let x = get("header-discount-invoice");
        assert!(x.contains("<cac:AllowanceCharge><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:AllowanceChargeReasonCode>95</cbc:AllowanceChargeReasonCode><cbc:AllowanceChargeReason>Discount</cbc:AllowanceChargeReason><cbc:MultiplierFactorNumeric>5</cbc:MultiplierFactorNumeric><cbc:Amount currencyID=\"AED\">50.00</cbc:Amount><cbc:BaseAmount currencyID=\"AED\">1000.00</cbc:BaseAmount><cac:TaxCategory><cbc:ID>S</cbc:ID><cbc:Percent>5</cbc:Percent>"), "{x}");
        assert!(x.contains("<cac:TaxSubtotal><cbc:TaxableAmount currencyID=\"AED\">950.00</cbc:TaxableAmount><cbc:TaxAmount currencyID=\"AED\">47.50</cbc:TaxAmount>"));
        assert!(x.contains("<cbc:LineExtensionAmount currencyID=\"AED\">1000.00</cbc:LineExtensionAmount><cbc:TaxExclusiveAmount currencyID=\"AED\">950.00</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount currencyID=\"AED\">997.50</cbc:TaxInclusiveAmount><cbc:AllowanceTotalAmount currencyID=\"AED\">50.00</cbc:AllowanceTotalAmount><cbc:PayableAmount currencyID=\"AED\">997.50</cbc:PayableAmount>"), "{x}");
        // Allowances before the tax totals, after the payment terms; the line keeps its own amounts (BTAE-10 1,050).
        assert!(x.find("</cac:PaymentTerms><cac:AllowanceCharge>").is_some() && x.contains(">1050.00</cbc:Amount>"));
        // A charge out of scope has no rate (aligned-ibrp-o-07); the exempt allowance has 0 and its code.
        let hotel = get("discount-and-charges-invoice");
        assert!(hotel.contains("<cbc:ChargeIndicator>true</cbc:ChargeIndicator><cbc:AllowanceChargeReason>Tourism Dirham</cbc:AllowanceChargeReason><cbc:Amount currencyID=\"AED\">10.00</cbc:Amount><cac:TaxCategory><cbc:ID>O</cbc:ID><cac:TaxScheme>"), "{hotel}");
        assert!(hotel.contains("<cbc:AllowanceTotalAmount currencyID=\"AED\">100.80</cbc:AllowanceTotalAmount><cbc:ChargeTotalAmount currencyID=\"AED\">81.40</cbc:ChargeTotalAmount>"), "{hotel}");
        assert!(hotel.contains("<cbc:TaxableAmount currencyID=\"AED\">978.60</cbc:TaxableAmount><cbc:TaxAmount currencyID=\"AED\">48.93</cbc:TaxAmount>"), "{hotel}");
        let e = get("exempt-allowance-invoice");
        assert!(e.contains("<cac:TaxCategory><cbc:ID>E</cbc:ID><cbc:Percent>0</cbc:Percent><cbc:TaxExemptionReasonCode>DL8.46.2</cbc:TaxExemptionReasonCode>"), "{e}");
        // In a credit note the allowance follows the exchange rate (UBL 2.1 order).
        let cn = get("foreign-currency-allowance-credit-note");
        assert!(cn.contains("</cac:TaxExchangeRate><cac:AllowanceCharge>"), "{cn}");
        // One credit note for two invoices: two references.
        let multi = get("multi-invoice-credit-note");
        assert_eq!(multi.matches("<cac:BillingReference>").count(), 2);
        assert!(multi.contains("<cbc:ID>INV-00002</cbc:ID><cbc:IssueDate>2027-01-12</cbc:IssueDate>"));
        // A final invoice references the advance's tax invoice and says so in its one note (ibr-sr-51).
        let fin = get("deposit-final-invoice");
        assert!(fin.contains("<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>INV-00007</cbc:ID><cbc:IssueDate>2027-01-02</cbc:IssueDate>"), "{fin}");
        assert!(fin.contains("<cbc:Note>Thank you for your business\nFinal invoice for the amount after the advance payments invoiced on INV-00007 of 2027-01-02</cbc:Note>"), "{fin}");
        assert_eq!(fin.matches("<cbc:Note>").count(), 2, "the document's note and the payment terms' (IBT-020)");
        // Batch numbers: one batch written, two batches only as two lines whose totals are the line's (10 × 7.25 − 10%).
        let one = get("batch-invoice");
        assert!(one.contains("<cac:ItemInstance><cac:LotIdentification><cbc:LotNumberID>B123</cbc:LotNumberID></cac:LotIdentification></cac:ItemInstance></cac:Item>"));
        assert!(!one.contains("C1") && one.matches("<cac:InvoiceLine>").count() == 2);
        let split = get("batch-lines-invoice");
        assert_eq!(split.matches("<cac:InvoiceLine>").count(), 3);
        assert!(split.contains("<cbc:InvoicedQuantity unitCode=\"H87\">4</cbc:InvoicedQuantity><cbc:LineExtensionAmount currencyID=\"AED\">26.10</cbc:LineExtensionAmount>"), "{split}");
        assert!(split.contains("<cbc:InvoicedQuantity unitCode=\"H87\">6</cbc:InvoicedQuantity><cbc:LineExtensionAmount currencyID=\"AED\">39.15</cbc:LineExtensionAmount>"), "{split}");
        assert!(
            split.contains("<cbc:LineExtensionAmount currencyID=\"AED\">140.25</cbc:LineExtensionAmount>"),
            "75.00 + 65.25 as before"
        );
        // Paid at the till: the paid amount, nothing due and no due date (ibr-127-ae).
        let paid = get("prepaid-invoice");
        assert!(paid.contains("<cbc:PrepaidAmount currencyID=\"AED\">378.00</cbc:PrepaidAmount><cbc:PayableAmount currencyID=\"AED\">0.00</cbc:PayableAmount>"), "{paid}");
        assert!(!paid.contains("DueDate"));
        // Attachments: base64 with their type and name.
        let att = get("attachments-invoice");
        assert!(att.contains("<cac:Attachment><cbc:EmbeddedDocumentBinaryObject mimeCode=\"application/pdf\" filename=\"delivery-note.pdf\">JVBERi0xLjQKJXNhbXBsZQo=</cbc:EmbeddedDocumentBinaryObject>"), "{att}");
    }

    #[test]
    fn issue_time_only_on_the_issue_date_and_split_only_when_exact() {
        let mut doc = InvoiceDoc {
            input: InvoiceInput {
                issue_date: "2027-01-15".into(),
                lines: vec![l("x", "S", None, "1", "100", None, "S")],
                ..Default::default()
            },
            uuid: Some(uuid::Uuid::nil()),
            issued_at: Some("2027-01-15T06:15:00Z".into()),
            seller: Some(Box::new(seller())),
            customer: Some(buyer()),
            ..Default::default()
        };
        assert!(to_xml("T", &doc).unwrap().contains("<cbc:IssueTime>10:15:00+04:00</cbc:IssueTime>"));
        // A copy of an invoice of an earlier VAT return states that one's day of supply; its own comes first.
        doc.supply_dropped = Some("2026-11-30".into());
        assert!(to_xml("T", &doc).unwrap().contains("<cbc:TaxPointDate>2026-11-30</cbc:TaxPointDate>"));
        doc.input.supply_date = Some("2027-01-10".into());
        assert!(to_xml("T", &doc).unwrap().contains("<cbc:TaxPointDate>2027-01-10</cbc:TaxPointDate>"));
        (doc.supply_dropped, doc.input.supply_date) = (None, None);
        // Issued at 22:30 UTC on the 14th: the 15th in Gulf time, its date.
        doc.issued_at = Some("2027-01-14T22:30:00Z".into());
        assert!(to_xml("T", &doc).unwrap().contains("<cbc:IssueTime>02:30:00+04:00</cbc:IssueTime>"));
        // A document dated another day than it was issued carries no issue time.
        doc.issued_at = Some("2027-01-17T08:00:00Z".into());
        assert!(!to_xml("T", &doc).unwrap().contains("IssueTime"));
        // Three units at 33.335 split 1 + 2: 33.34 + 66.67 = 100.01, the line's net to the cent: split.
        let lot = |code: &str, q: &str| crate::items::LotLine {
            lot: Some(code.into()),
            quantity: d(q),
            ..Default::default()
        };
        let tricky =
            Line { lots: vec![lot("A", "1"), lot("B", "2")], ..l("x", "G", Some("300490"), "3", "33.335", None, "S") };
        let t = calc::compute(std::slice::from_ref(&tricky), &[], Decimal::ONE);
        let split = xml_lines(std::slice::from_ref(&tricky), &t.lines, Decimal::ONE, true);
        assert_eq!(split.iter().map(|x| x.1.net).collect::<Vec<_>>(), [d("33.34"), d("66.67")]);
        // 1.5 + 1.5 at 0.335: 0.50 + 0.50 is not the line's 1.01: written whole, without a batch.
        let odd = Line {
            lots: vec![lot("A", "1.5"), lot("B", "1.5")],
            ..l("x", "G", Some("300490"), "3", "0.335", None, "S")
        };
        let t = calc::compute(std::slice::from_ref(&odd), &[], Decimal::ONE);
        let whole = xml_lines(std::slice::from_ref(&odd), &t.lines, Decimal::ONE, true);
        assert_eq!((whole.len(), whole[0].2), (1, None));
        // Part of the units unnamed: no batch either.
        let part = Line { lots: vec![lot("A", "2")], ..l("x", "G", Some("300490"), "3", "1", None, "S") };
        let t = calc::compute(std::slice::from_ref(&part), &[], Decimal::ONE);
        assert_eq!(xml_lines(std::slice::from_ref(&part), &t.lines, Decimal::ONE, true)[0].2, None);
    }

    /// Every combination of the eight transaction type flags (BTAE-02) with each tax category, as an invoice and as a
    /// credit note, to a buyer in the UAE (with a deliver-to address) and to one abroad (without): each one the draft
    /// validation and the pre-issue check accept, as `matrix-<flags>-<category>-<kind>-<buyer>`. The Schematron must
    /// accept them all (scripts/validate-pint-ae.sh): `check` never lets through what it refuses.
    pub fn matrix() -> Vec<(String, String)> {
        matrix_in(VERSIONS[0].1)
    }

    /// `matrix` issued under `version`.
    pub fn matrix_in(version: &'static str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let abroad = CustomerData {
            kind: "business".into(),
            name: "Muscat Traders".into(),
            legal_name: Some("Muscat Traders LLC".into()),
            foreign_tax_id: Some("OM1100123456".into()),
            legal_id: Some("1234567".into()),
            address: Address {
                street: "Way 3015".into(),
                city: "Muscat".into(),
                region: Some("Muscat Governorate".into()),
                country: "OM".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let principal =
            Customer { data: CustomerData { trn: Some("100555666700003".into()), ..buyer().data }, ..buyer() };
        for bits in 0u8..=255 {
            let flags: String = (0..8).map(|i| if bits & (0x80 >> i) != 0 { '1' } else { '0' }).collect();
            for cat in ["S", "Z", "E", "O", "AE"] {
                for (kind, who) in [("invoice", "uae"), ("credit_note", "uae"), ("invoice", "abroad")] {
                    let line = Line {
                        rc_goods_type: Some("DL8.48.8.2".into()),
                        gtin: Some("04012345123456".into()),
                        purchase_price: Some(d("700")),
                        ..l("Goods", "G", Some("851713"), "2", "500", Some("10"), cat)
                    };
                    let mut input = InvoiceInput {
                        kind: kind.into(),
                        customer_id: Some(uuid::Uuid::nil()),
                        issue_date: "2027-01-15".into(),
                        due_date: Some("2027-02-14".into()),
                        transaction_flags: flags.clone(),
                        period_start: Some("2027-01-01".into()),
                        period_end: Some("2027-01-31".into()),
                        principal_id: Some(uuid::Uuid::nil()),
                        margin_confirmed: true,
                        lines: vec![line],
                        credit_note: (kind == "credit_note").then(|| CreditNoteRef {
                            original_number: Some("INV-00001".into()),
                            original_issue_date: Some("2027-01-10".into()),
                            reason_code: "DL8.61.1.C".into(),
                            ..Default::default()
                        }),
                        delivery: (who == "uae").then(|| crate::invoices::Delivery {
                            party_name: Some("Site office".into()),
                            address: Some(buyer().data.address),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    // Choosing a principal sets flag 6; only the flags of this combination stay.
                    input.principal_id = input.flag(FLAG_AGENT).then_some(uuid::Uuid::nil());
                    crate::invoices::normalize(&mut input);
                    // The margin scheme puts every line in N: one variant is enough.
                    if input.transaction_flags != flags || (input.margin() && cat != "S") {
                        continue;
                    }
                    if crate::invoices::validate(&input).is_err() {
                        continue;
                    }
                    let customer =
                        Customer { data: if who == "uae" { buyer().data } else { abroad.clone() }, ..buyer() };
                    let doc = InvoiceDoc {
                        type_code: Some(type_code(&input).into()),
                        uuid: Some(uuid::Uuid::from_u128(u128::from(bits) + 1)),
                        issued_at: Some("2027-01-15T08:30:00Z".into()),
                        seller: Some(Box::new(seller())),
                        customer: Some(customer),
                        principal: input.agent().then(|| Box::new(principal.clone())),
                        deemed: input.deemed(),
                        input,
                        ..Default::default()
                    };
                    let doc = issued_under(doc, version);
                    if check(&doc).is_ok() {
                        let name = format!("matrix-{flags}-{cat}-{kind}-{who}");
                        out.push((name.clone(), to_xml(&format!("T-{bits}"), &doc).unwrap()));
                    }
                }
            }
        }
        out
    }

    /// `PINT_AE_OUT=dir cargo test write_samples` dumps the samples and the matrix of each release, into
    /// `dir/<version>`, for scripts/validate-pint-ae.sh.
    #[test]
    fn write_samples() {
        if let Ok(dir) = std::env::var("PINT_AE_OUT") {
            for (_, version) in VERSIONS {
                let dir = format!("{dir}/{version}");
                std::fs::create_dir_all(&dir).unwrap();
                let named = samples_in(version).into_iter().map(|(n, x)| (n.to_string(), x));
                for (name, xml) in named.chain(matrix_in(version)) {
                    std::fs::write(format!("{dir}/{name}.xml"), xml).unwrap();
                }
            }
        }
    }

    #[test]
    fn matrix_covers_every_flag_and_category() {
        let m = matrix();
        for i in 0..8 {
            assert!(m.iter().any(|(n, _)| n.as_bytes()[7 + i] == b'1'), "flag {}", i + 1);
        }
        for cat in ["-S-", "-Z-", "-E-", "-O-", "-AE-"] {
            assert!(m.iter().any(|(n, _)| n.contains(cat)), "{cat}");
        }
        // What the check refuses is never written: no summary, deemed or margin flag on an out-of-scope document.
        for (name, xml) in &m {
            let out_of_scope =
                xml.contains(">480</cbc:InvoiceTypeCode>") || xml.contains(">81</cbc:CreditNoteTypeCode>");
            assert!(!(out_of_scope && [8, 9, 10].iter().any(|&p| name.as_bytes()[p] == b'1')), "{name}");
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
        // An agreement that ended, or that covers invoices only, authorises nothing after its end or no credit note
        // (FTA Requirements Document §3.1; Executive Regulation Art. 60(4)); an open-ended one keeps working.
        sbc.seller.as_mut().unwrap().bank = seller().bank;
        let data = &mut sbc.customer.as_mut().unwrap().data;
        (data.self_billing_agreed, data.self_billing_until) = (Some("2026-01-01".into()), Some("2027-01-14".into()));
        assert_eq!(fields(&sbc), ["customer.self_billing_until=out_of_range"]);
        sbc.customer.as_mut().unwrap().data.self_billing_until = Some("2027-01-15".into());
        assert!(fields(&sbc).is_empty(), "its last day is still within");
        sbc.customer.as_mut().unwrap().data.self_billing_invoices_only = true;
        assert_eq!(fields(&sbc), ["customer.self_billing_invoices_only=not_covered"]);
        let mut only = sb.clone();
        only.customer.as_mut().unwrap().data.self_billing_invoices_only = true;
        assert!(fields(&only).is_empty(), "an invoice it covers");
        sb.customer.as_mut().unwrap().data.trn = None;
        sb.type_code = Some("480".into());
        assert_eq!(fields(&sb), ["customer.trn=required", "lines=not_taxable"]);
        // A taxed charge on exempt rent alone would be a 380 without a taxed line (ibr-151-ae) or a 480 with a taxed
        // charge (ibr-122-ae): refused, the charge goes on a line. Next to a taxed line, or exempt, it is fine; a seller
        // not registered for VAT charges none.
        let fee = |cat: &str| Adjustment {
            charge: true,
            amount: Some(d("100")),
            reason: Some("Admin fee".into()),
            tax_category: cat.into(),
            ..Default::default()
        };
        let mut rent = InvoiceDoc {
            input: InvoiceInput {
                lines: vec![l("Apartment rent", "S", None, "1", "6000", None, "E")],
                adjustments: vec![fee("S")],
                ..Default::default()
            },
            ..base.clone()
        };
        rent.type_code = Some(type_code(&rent.input).into());
        assert_eq!(fields(&rent), ["adjustments.0.tax_category=invalid"]);
        rent.b2c = true;
        assert!(fields(&rent).is_empty(), "a consumer's simplified tax invoice is no e-invoice");
        rent.b2c = false;
        rent.input.lines.push(l("Cleaning", "S", None, "1", "200", None, "S"));
        assert!(fields(&rent).is_empty());
        rent.seller.as_mut().unwrap().vat_registered = false;
        rent.input.lines.pop();
        rent.input.adjustments.push(fee("O"));
        assert_eq!(fields(&rent), ["adjustments.0.tax_category=requires_vat_registration"]);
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
        person.foreign_tax_id = Some("TIN12345".into());
        assert!(consumer(&input, &person));
        assert!(!consumer(&input, &CustomerData { kind: "business".into(), ..person.clone() }));
        person.foreign_tax_id = None;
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

    /// Fields and codes `check` reports, as `field=code`.
    fn refused(doc: &InvoiceDoc) -> Vec<String> {
        match check(doc) {
            Ok(()) => Vec::new(),
            Err(AppError::Validation(f)) => f.into_iter().map(|(f, c)| format!("{f}={c}")).collect(),
            Err(e) => panic!("{e:?}"),
        }
    }

    /// A UAE business without a TIN: refused by an e-invoice, and before the company's go-live only where the reverse
    /// charge needs its TRN (Executive Regulation Art. 59(1)(l), 59(5)).
    #[test]
    fn a_buyer_without_a_tin_before_and_after_the_go_live() {
        let s = |c: &str| vec![l("x", "S", None, "1", "100", None, c)];
        let bakery = CustomerData { tin: None, trn: None, ..buyer().data };
        let issue = |doc: &InvoiceDoc, live: bool| match check_issue(doc, live) {
            Ok(()) => Vec::new(),
            Err(AppError::Validation(f)) => f.into_iter().map(|(f, c)| format!("{f}={c}")).collect(),
            Err(e) => panic!("{e:?}"),
        };
        let off_peppol = CustomerData { einvoicing_status: Some("not_onboarded".into()), ..bakery.clone() };
        for (who, flags) in [(&bakery, "00000000"), (&off_peppol, "00000000"), (&bakery, "10000000")] {
            let doc = doc_for(who.clone(), flags, s("S"));
            assert!(issue(&doc, false).is_empty(), "{:?}", issue(&doc, false));
            assert!(issue(&doc, true).contains(&"customer.tin=required".to_string()));
            assert!(to_xml("T-1", &doc).is_err(), "never an e-invoice without it");
        }
        let registrant = CustomerData { trn: Some("100765432100003".into()), ..bakery.clone() };
        // Art. 59(1) names a Registrant by its TRN: its TIN is the e-invoice's.
        let named = doc_for(registrant, "00000000", s("S"));
        assert!(issue(&named, false).is_empty());
        assert_eq!(issue(&named, true), ["customer.tin=required"]);
        assert_eq!(issue(&doc_for(bakery, "00000000", s("AE")), false)[..1], ["customer.trn=required"]);
    }

    /// What only an e-invoice asks for is not asked before the go-live, and keeps the document without XML; what the VAT
    /// law asks for always is.
    #[test]
    fn before_the_go_live_only_the_vat_law_is_asked() {
        let issue = |doc: &InvoiceDoc, live: bool| match check_issue(doc, live) {
            Ok(()) => Vec::new(),
            Err(AppError::Validation(f)) => f.into_iter().map(|(f, c)| format!("{f}={c}")).collect(),
            Err(e) => panic!("{e:?}"),
        };
        let lamp = || vec![l("Lamp", "G", None, "1", "100", None, "S")];
        // Goods without an HS code: Art. 59(1)(g) asks for "a description of the Goods".
        let goods = doc_for(buyer().data, "00000000", lamp());
        assert_eq!(issue(&goods, true), ["lines.0.hs_code=required"]);
        assert!(issue(&goods, false).is_empty());
        // Once issued it says it was before the go-live: no XML until it has the code.
        let mut issued = InvoiceDoc { before_einvoicing: true, uuid: Some(uuid::Uuid::nil()), ..goods.clone() };
        assert!(incomplete(&issued) && to_xml("T-1", &issued).is_err());
        issued.input.lines[0].hs_code = Some("940511".into());
        assert!(!incomplete(&issued) && to_xml("T-1", &issued).is_ok());
        // A document issued before that was recorded keeps its XML.
        assert!(!incomplete(&goods));
        // Both TINs, the delivery address of an online sale and the IBAN are the e-invoice's.
        let unregistered = CustomerData { trn: None, tin: None, ..buyer().data };
        let mut shop = doc_for(unregistered, "00000010", vec![l("x", "S", None, "1", "100", None, "S")]);
        shop.input.payment_means = "30".into();
        let us = shop.seller.as_mut().unwrap();
        (us.tin, us.bank) = (None, None);
        assert_eq!(
            issue(&shop, true),
            [
                "company.tin=required",
                "customer.tin=required",
                "delivery.address.street=required",
                "payment_means=requires_iban"
            ]
        );
        assert!(issue(&shop, false).is_empty());
        // The seller's TRN is the VAT law's (Art. 59(1)(b)).
        shop.seller.as_mut().unwrap().trn = None;
        assert_eq!(issue(&shop, false), ["company.trn=required"]);
    }

    fn doc_for(buyer: CustomerData, flags: &str, lines: Vec<Line>) -> InvoiceDoc {
        let input = InvoiceInput {
            transaction_flags: flags.into(),
            issue_date: "2027-01-15".into(),
            lines,
            ..Default::default()
        };
        InvoiceDoc {
            type_code: Some(type_code(&input).into()),
            input,
            seller: Some(Box::new(seller())),
            customer: Some(Customer { data: buyer, ..super::tests::buyer() }),
            ..Default::default()
        }
    }

    fn endpoint(doc: &InvoiceDoc) -> String {
        buyer_endpoint(doc, &doc.customer.as_ref().unwrap().data).map(|(s, v)| format!("{s}:{v}")).unwrap_or_default()
    }

    #[test]
    fn buyers_not_on_peppol_and_abroad() {
        let s = || vec![l("x", "S", None, "1", "100", None, "S")];
        let mut uae = doc_for(buyer().data, "00000000", s());
        assert_eq!(endpoint(&uae), "0235:1007654321", "a buyer with a TIN is on Peppol unless told otherwise");
        // Not live yet: reported to 9900000098 until the day it goes live, from then on its TIN.
        let data = &mut uae.customer.as_mut().unwrap().data;
        data.einvoicing_status = Some("not_onboarded".into());
        data.einvoicing_from = Some("2027-01-16".into());
        assert_eq!(endpoint(&uae), "0235:9900000098");
        uae.input.issue_date = "2027-01-16".into();
        assert_eq!(endpoint(&uae), "0235:1007654321", "live from its go-live day");
        uae.customer.as_mut().unwrap().data.einvoicing_from = None;
        assert_eq!(endpoint(&uae), "0235:9900000098", "no go-live date: not live");
        // Identified by TIN (IBT-046, scheme 0235) and TRN (IBT-048); a legal registration alone does not do
        // (ibr-135-ae), the buyer's TIN is asked for.
        let xml = to_xml("T-1", &InvoiceDoc { uuid: Some(uuid::Uuid::nil()), ..uae.clone() }).unwrap();
        assert!(xml.contains("<cbc:EndpointID schemeID=\"0235\">9900000098</cbc:EndpointID><cac:PartyIdentification><cbc:ID schemeID=\"0235\">1007654321</cbc:ID>"), "{xml}");
        assert!(refused(&uae).is_empty(), "{:?}", refused(&uae));
        let data = &mut uae.customer.as_mut().unwrap().data;
        (data.trn, data.tin) = (None, None);
        assert_eq!(refused(&uae), ["customer.tin=required"]);
        // Outside the UAE framework, or abroad with a VAT number of its own country: 9900000098 too.
        let abroad = CustomerData {
            foreign_tax_id: Some("DE123456789".into()),
            trn: None,
            tin: None,
            legal_id_type: None,
            legal_id: Some("HRB 12345".into()),
            legal_id_authority: None,
            address: Address {
                street: "Unter den Linden 1".into(),
                city: "Berlin".into(),
                region: Some("Berlin".into()),
                country: "DE".into(),
                ..Default::default()
            },
            ..buyer().data
        };
        let mut foreign = doc_for(abroad.clone(), "00000000", s());
        assert_eq!(endpoint(&foreign), "0235:9900000098");
        assert!(refused(&foreign).is_empty(), "a company number abroad needs no UAE type: {:?}", refused(&foreign));
        foreign.customer.as_mut().unwrap().data.foreign_tax_id = None;
        assert_eq!(refused(&foreign), ["customer.foreign_tax_id=required"]);
        // Its own Peppol participant wins, in any scheme; an export without one goes to 9900000099.
        foreign.customer.as_mut().unwrap().data.peppol_endpoint = Some("9930:DE123456789".into());
        assert_eq!(endpoint(&foreign), "9930:DE123456789");
        assert!(refused(&foreign).is_empty(), "{:?}", refused(&foreign));
        let export = doc_for(abroad.clone(), "00000001", vec![l("x", "G", Some("080410"), "1", "100", None, "Z")]);
        assert_eq!(endpoint(&export), "0235:9900000099");
        assert!(refused(&export).is_empty(), "{:?}", refused(&export));
        // A UAE buyer still gives its registration's type (BTAE-16), even when reported only.
        let mut no_type = doc_for(CustomerData { legal_id_type: None, ..buyer().data }, "00000000", s());
        assert_eq!(refused(&no_type), ["customer.legal_id_type=required"]);
        no_type.customer.as_mut().unwrap().data.einvoicing_status = Some("not_subject".into());
        assert_eq!(endpoint(&no_type), "0235:9900000098");
        assert_eq!(refused(&no_type), ["customer.legal_id_type=required"]);
        let mut offline = doc_for(
            CustomerData { peppol_endpoint: Some("9900000098".into()), einvoicing_status: None, ..buyer().data },
            "00000000",
            s(),
        );
        assert_eq!(endpoint(&offline), "0235:9900000098");
        let contact = &mut offline.customer.as_mut().unwrap().data;
        contact.normalize();
        assert_eq!(contact.einvoicing_status.as_deref(), Some("not_onboarded"));
        assert!(contact.peppol_endpoint.is_none());
        assert_eq!(endpoint(&offline), "0235:9900000098");
        // An individual known only by an Emirates ID: that address says it is a business buyer, before and after the
        // contact is saved, and with the status recorded too.
        for status in [None, Some("not_onboarded".to_string())] {
            let person = CustomerData {
                kind: "individual".into(),
                peppol_endpoint: Some("9900000098".into()),
                einvoicing_status: status,
                trn: None,
                tin: None,
                legal_id_type: Some("EID".into()),
                legal_id: Some("784198012345678".into()),
                ..buyer().data
            };
            let mut trader = doc_for(person, "00000000", s());
            for _ in 0..2 {
                assert!(!consumer(&trader.input, &trader.customer.as_ref().unwrap().data));
                assert_eq!(endpoint(&trader), "0235:9900000098");
                assert!(refused(&trader).is_empty(), "{:?}", refused(&trader));
                trader.customer.as_mut().unwrap().data.normalize();
            }
        }
        let mut legacy = doc_for(
            CustomerData {
                peppol_endpoint: Some("9900000099".into()),
                einvoicing_status: Some("on_peppol".into()),
                ..buyer().data
            },
            "00000000",
            s(),
        );
        assert_eq!(endpoint(&legacy), "0235:1007654321");
        legacy.issued_at = Some("2026-07-01T10:00:00Z".into());
        assert_eq!(endpoint(&legacy), "0235:9900000099", "frozen legacy snapshot");
        legacy.customer.as_mut().unwrap().data.normalize();
        assert_eq!(endpoint(&legacy), "0235:1007654321");
    }

    #[test]
    fn participant_ids() {
        assert_eq!(participant("1007654321"), ("0235", "1007654321"));
        assert_eq!(participant("0088:5790000435951"), ("0088", "5790000435951"));
        assert!(participant_ok("1007654321") && participant_ok("9900000098"));
        assert!(!participant_ok("100765432") && !participant_ok("0235:12345678901"));
        assert!(participant_ok("0088:5790000435951"), "a valid GLN");
        assert!(!participant_ok("0088:5790000435952"), "GLN check digit");
        assert!(!participant_ok(&format!("0088:{}5790000435951", "0".repeat(60))), "a GLN has 13 digits");
        assert!(participant_ok("9930:DE123456789") && participant_ok("0204:04011000-12345-03"));
        assert!(!participant_ok("0236:123") && !participant_ok("9930:") && !participant_ok("9930:DE 1"));
    }

    #[test]
    fn deliver_to_beneficiary_and_deemed_supplies() {
        let goods = || vec![l("Printer", "G", Some("844332"), "1", "1800", None, "S")];
        // E-commerce: refused without a deliver-to address (ibr-142-ae).
        let mut shop = doc_for(buyer().data, "00000010", goods());
        assert_eq!(refused(&shop), ["delivery.address.street=required"]);
        shop.input.delivery =
            Some(crate::invoices::Delivery { address: Some(buyer().data.address), ..Default::default() });
        assert!(refused(&shop).is_empty());
        // An export to a buyer with a UAE address needs one too; to a buyer abroad its own address stands for it.
        let mut export = doc_for(buyer().data, "00000001", goods());
        assert_eq!(refused(&export), ["delivery.address.street=required"]);
        let oman = Address {
            street: "Way 1".into(),
            city: "Muscat".into(),
            region: Some("Muscat".into()),
            country: "OM".into(),
            ..Default::default()
        };
        export.input.delivery = Some(crate::invoices::Delivery {
            address: Some(oman),
            date: Some("2027-01-14".into()),
            ..Default::default()
        });
        assert!(refused(&export).is_empty());
        let xml = to_xml("T-2", &InvoiceDoc { uuid: Some(uuid::Uuid::nil()), ..export }).unwrap();
        assert!(xml.contains("<cac:Delivery><cbc:ActualDeliveryDate>2027-01-14</cbc:ActualDeliveryDate><cac:DeliveryLocation><cac:Address><cbc:StreetName>Way 1</cbc:StreetName><cbc:CityName>Muscat</cbc:CityName><cbc:CountrySubentity>Muscat</cbc:CountrySubentity><cac:Country><cbc:IdentificationCode>OM</cbc:IdentificationCode>"), "{xml}");
        // Free zone: the beneficiary is the buyer by its TRN, else its TIN (BTAE-01); without any identifier, refused.
        let mut fz = doc_for(CustomerData { trn: None, ..buyer().data }, "10000000", goods());
        assert!(refused(&fz).is_empty());
        let xml = to_xml("T-3", &InvoiceDoc { uuid: Some(uuid::Uuid::nil()), ..fz.clone() }).unwrap();
        assert!(
            xml.contains("<cac:BuyerCustomerParty><cac:Party><cac:PartyIdentification><cbc:ID>1007654321</cbc:ID>")
        );
        fz.input.beneficiary = Some(crate::invoices::Beneficiary { name: None, id: "100999888700003".into() });
        let xml = to_xml("T-3", &InvoiceDoc { uuid: Some(uuid::Uuid::nil()), ..fz.clone() }).unwrap();
        assert!(
            xml.contains(
                "<cac:BuyerCustomerParty><cac:Party><cac:PartyIdentification><cbc:ID>100999888700003</cbc:ID>"
            )
        );
        fz.input.beneficiary = None;
        let data = &mut fz.customer.as_mut().unwrap().data;
        (data.tin, data.legal_id) = (None, None);
        assert!(refused(&fz).contains(&"beneficiary.id=required".to_string()), "{:?}", refused(&fz));
        // Deemed supply: 9900000097 even for a buyer with a TIN or its own endpoint (§10.4 scenario 2); identified by
        // TRN, TIN or Emirates ID, never by a trade licence alone (ibr-135-ae).
        let mut gift =
            doc_for(CustomerData { peppol_endpoint: Some("1007654321".into()), ..buyer().data }, "01000000", goods());
        assert_eq!(endpoint(&gift), "0235:9900000097");
        let data = &mut gift.customer.as_mut().unwrap().data;
        (data.trn, data.tin, data.peppol_endpoint) = (None, None, None);
        assert_eq!(refused(&gift), ["customer.tin=required"]);
        let data = &mut gift.customer.as_mut().unwrap().data;
        (data.kind, data.legal_id_type, data.legal_id, data.legal_id_authority) =
            ("individual".into(), Some("EID".into()), Some("784198012345678".into()), None);
        assert!(refused(&gift).is_empty(), "{:?}", refused(&gift));
        // ibr-157-ae: summary, deemed and margin flags are not for a wholly exempt or out-of-scope document.
        let exempt = || vec![l("Lease", "S", None, "1", "100", None, "E")];
        for flags in ["00010000", "01000000"] {
            let d = doc_for(buyer().data, flags, exempt());
            assert_eq!(d.type_code.as_deref(), Some("480"));
            assert!(refused(&d).contains(&"transaction_flags=not_for_out_of_scope".to_string()), "{flags}");
        }
        assert!(refused(&doc_for(buyer().data, "00001000", exempt())).is_empty(), "continuous supply is fine");
    }

    #[test]
    fn self_billed_credit_transfer_needs_the_supplier_iban() {
        let mut sb = InvoiceDoc {
            input: InvoiceInput {
                kind: "self_billed".into(),
                issue_date: "2027-01-15".into(),
                lines: vec![l("Copper", "S", None, "1", "100", None, "S")],
                ..Default::default()
            },
            seller: Some(Box::new(seller())),
            customer: Some(Customer {
                data: CustomerData { self_billing_agreed: Some("2026-12-01".into()), ..buyer().data },
                ..buyer()
            }),
            type_code: Some("389".into()),
            ..Default::default()
        };
        assert_eq!(refused(&sb), ["payment_means=no_supplier_iban"]);
        sb.supplier_bank = Some(Bank { iban: Some("AE950210000000693123456".into()), ..Default::default() });
        assert!(refused(&sb).is_empty());
        sb.input.payment_means = "20".into();
        sb.supplier_bank = None;
        assert!(refused(&sb).is_empty(), "a cheque names no account");
    }

    /// A credit transfer names the payee's account on a credit note as on an invoice (ibr-192-ae): ours.
    #[test]
    fn a_credit_note_paid_by_credit_transfer_needs_our_iban() {
        let mut cn = doc_for(buyer().data, "00000000", vec![l("x", "S", None, "1", "100", None, "S")]);
        cn.input.kind = "credit_note".into();
        cn.type_code = Some(type_code(&cn.input).into());
        assert_eq!((cn.type_code.as_deref(), cn.input.payment_means.as_str()), (Some("381"), "30"));
        assert!(refused(&cn).is_empty(), "{:?}", refused(&cn));
        cn.seller.as_mut().unwrap().bank = None;
        assert_eq!(refused(&cn), ["payment_means=requires_iban"]);
        cn.input.payment_means = "10".into();
        assert!(refused(&cn).is_empty(), "cash names no account");
    }

    /// A self-billed tax invoice has a taxed line (ibr-151-ae): exempt lines with a taxed charge are refused as on a
    /// sale (the charge goes on a line); flags other than a summary invoice or a continuous supply are for sales.
    #[test]
    fn a_self_billed_invoice_needs_a_taxed_line() {
        let fee = Adjustment {
            charge: true,
            amount: Some(d("100")),
            reason: Some("Admin fee".into()),
            tax_category: "S".into(),
            ..Default::default()
        };
        let mut sb = InvoiceDoc {
            input: InvoiceInput {
                kind: "self_billed".into(),
                issue_date: "2027-01-15".into(),
                payment_means: "10".into(),
                lines: vec![l("Apartment rent", "S", None, "1", "6000", None, "E")],
                adjustments: vec![fee],
                ..Default::default()
            },
            seller: Some(Box::new(seller())),
            customer: Some(Customer {
                data: CustomerData { self_billing_agreed: Some("2026-12-01".into()), ..buyer().data },
                ..buyer()
            }),
            ..Default::default()
        };
        sb.type_code = Some(type_code(&sb.input).into());
        assert_eq!(sb.type_code.as_deref(), Some("389"));
        assert_eq!(refused(&sb), ["adjustments.0.tax_category=invalid"]);
        sb.input.lines.push(l("Cleaning", "S", None, "1", "200", None, "S"));
        assert!(refused(&sb).is_empty(), "{:?}", refused(&sb));
        sb.input.transaction_flags = "00100000".into();
        assert_eq!(refused(&sb), ["transaction_flags=not_for_self_billing"]);
    }

    /// A GTIN goes out under scheme 0160 on any line (`StandardItemIdentification`): 8 to 14 digits wherever it is
    /// given; only a reverse-charge line must have one (ibr-166/174-ae).
    #[test]
    fn a_gtin_is_checked_on_every_line() {
        let mut input =
            doc_for(buyer().data, "00000000", vec![l("x", "G", Some("847130"), "1", "100", None, "S")]).input;
        let gtin = |input: &InvoiceInput| match crate::invoices::validate(input) {
            Ok(()) => None,
            Err(AppError::Validation(f)) => f.into_iter().find(|(f, _)| f == "lines.0.gtin").map(|(_, c)| c),
            Err(e) => panic!("{e:?}"),
        };
        assert_eq!(gtin(&input), None);
        input.lines[0].gtin = Some("INVALID".into());
        assert_eq!(gtin(&input), Some("invalid"));
        input.lines[0].gtin = Some("04012345123456".into());
        assert_eq!(gtin(&input), None);
    }

    /// The same document under each release (`VERSIONS`): what PINT AE 1.0.4 asks beyond 1.0.5, and what each writes.
    fn under(mut doc: InvoiceDoc, version: &str) -> InvoiceDoc {
        doc.pint_version = Some(version.into());
        doc
    }

    #[test]
    fn the_release_comes_from_the_setting_and_stays_with_the_document() {
        assert_eq!((version("current"), version("legacy"), version("other")), ("1.0.5", "1.0.4", "1.0.5"));
        let doc = doc_for(buyer().data, "00000000", vec![l("x", "S", None, "1", "100", None, "S")]);
        assert!(!legacy(&doc), "issued before the release was kept: 1.0.5");
        assert!(legacy(&under(doc.clone(), "1.0.4")) && !legacy(&under(doc, "1.0.5")));
    }

    /// 1.0.4 ibr-185/186-ae: services and goods with services carry a Service accounting code (BTAE-17); 1.0.5 does not
    /// ask for it. Written in either release when given, under scheme SAC (ibr-189-ae).
    #[test]
    fn legacy_services_need_a_service_accounting_code() {
        let lines = vec![
            l("Installation", "S", None, "1", "100", None, "S"),
            l("Machine with set-up", "B", Some("847989"), "1", "900", None, "S"),
            l("Spare part", "G", Some("847990"), "1", "50", None, "S"),
        ];
        let doc = doc_for(buyer().data, "00000000", lines);
        assert!(refused(&under(doc.clone(), "1.0.5")).is_empty());
        assert_eq!(
            refused(&under(doc.clone(), "1.0.4")),
            ["lines.0.service_code=required", "lines.1.service_code=required"]
        );
        let mut coded = doc;
        coded.input.lines[0].service_code = Some("998313".into());
        coded.input.lines[1].service_code = Some("998719".into());
        for v in ["1.0.5", "1.0.4"] {
            let d = under(coded.clone(), v);
            assert!(refused(&d).is_empty(), "{v}: {:?}", refused(&d));
            let xml = to_xml("T-1", &d).unwrap();
            assert!(xml.contains(
                "<cbc:Name>Installation</cbc:Name><cac:AdditionalItemIdentification><cbc:ID schemeID=\"SAC\">998313</cbc:ID>"
            ));
            assert_eq!(xml.matches("AdditionalItemIdentification>").count(), 4, "{v}: two lines, open and close");
        }
        // A consumer's simplified tax invoice is no e-invoice.
        let mut b2c = under(doc_for(buyer().data, "00000000", vec![l("x", "S", None, "1", "1", None, "S")]), "1.0.4");
        b2c.b2c = true;
        assert!(refused(&b2c).is_empty());
    }

    /// 1.0.4 ibr-180-ae: a legal registration under a 0235 endpoint has its UAE type (BTAE-16) even at 9900000098 and
    /// 9900000099, which 1.0.5 excepts (MoF guidelines §18.2: required only for UAE-registered buyers).
    #[test]
    fn legacy_buyers_abroad_need_a_registration_type() {
        let abroad = CustomerData {
            kind: "business".into(),
            name: "Muscat Traders".into(),
            legal_name: Some("Muscat Traders LLC".into()),
            foreign_tax_id: Some("OM1100123456".into()),
            legal_id: Some("1234567".into()),
            address: Address {
                street: "Way 3015".into(),
                city: "Muscat".into(),
                country: "OM".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        for flags in ["00000000", "00000001"] {
            let doc = doc_for(abroad.clone(), flags, vec![l("x", "G", Some("080410"), "1", "100", None, "Z")]);
            assert!(endpoint(&doc).starts_with("0235:99000000"));
            assert!(refused(&under(doc.clone(), "1.0.5")).is_empty(), "{flags}");
            assert_eq!(refused(&under(doc.clone(), "1.0.4")), ["customer.legal_id_type=required"], "{flags}");
            let mut typed = under(doc, "1.0.4");
            let data = &mut typed.customer.as_mut().unwrap().data;
            (data.legal_id_type, data.legal_id_authority) = (Some("TL".into()), Some("Ministry of Commerce".into()));
            assert!(refused(&typed).is_empty());
            assert!(to_xml("T-1", &typed).unwrap().contains(
                "<cbc:CompanyID schemeAgencyID=\"TL\" schemeAgencyName=\"Ministry of Commerce\">1234567</cbc:CompanyID>"
            ));
        }
    }

    /// 1.0.4 ibr-168/169-ae tested an exempt discount's or charge's reason code where 1.0.5 tests its exemption code:
    /// under 1.0.4 it needs both, and both are written in either release.
    #[test]
    fn legacy_exempt_adjustments_need_a_reason_code() {
        let mut doc = doc_for(buyer().data, "00000000", vec![l("Rent", "S", None, "1", "6000", None, "E")]);
        doc.input.lines[0].service_code = Some("997212".into());
        doc.input.adjustments = vec![crate::calc::Adjustment {
            amount: Some(d("500")),
            tax_category: "E".into(),
            reason: Some("Early payment".into()),
            exemption_code: Some("DL8.46.2".into()),
            ..Default::default()
        }];
        assert!(refused(&under(doc.clone(), "1.0.5")).is_empty());
        assert_eq!(refused(&under(doc.clone(), "1.0.4")), ["adjustments.0.reason_code=required"]);
        doc.input.adjustments[0].reason_code = Some("95".into());
        let xml = to_xml("T-1", &under(doc, "1.0.4")).unwrap();
        assert!(xml.contains("<cbc:AllowanceChargeReasonCode>95</cbc:AllowanceChargeReasonCode>"));
        assert!(xml.contains("<cbc:TaxExemptionReasonCode>DL8.46.2</cbc:TaxExemptionReasonCode>"));
    }

    /// aligned-ibrp-ae-06/07: a reverse-charge discount or charge states the rate, 5; 1.0.4 asked for 0. The breakdown
    /// (aligned-ibrp-ae-08) takes no rate into account, so nothing else changes.
    #[test]
    fn reverse_charge_adjustment_rate_by_release() {
        let mut doc = doc_for(
            buyer().data,
            "00000000",
            vec![Line {
                rc_goods_type: Some("DL8.48.8.2".into()),
                gtin: Some("04012345123456".into()),
                ..l("Phones", "G", Some("851713"), "10", "1000", None, "AE")
            }],
        );
        doc.input.adjustments = vec![crate::calc::Adjustment {
            percent: Some(d("2")),
            tax_category: "AE".into(),
            reason: Some("Volume".into()),
            ..Default::default()
        }];
        let rate = |v: &str| {
            let xml = to_xml("T-1", &under(doc.clone(), v)).unwrap();
            let charge =
                xml.split("<cac:AllowanceCharge>").nth(1).unwrap().split("</cac:AllowanceCharge>").next().unwrap();
            charge.split("<cbc:Percent>").nth(1).unwrap().split('<').next().unwrap().to_string()
        };
        assert_eq!((rate("1.0.5").as_str(), rate("1.0.4").as_str()), ("5", "0"));
    }

    /// 1.0.4's list of reverse-charge goods (ibr-006-ae) has no metal scrap (DL8.48.8.3, 1.0.5 Change 7), and its
    /// list of electronic address schemes (ibr-cl-25) no Taiwan UBN (9960).
    #[test]
    fn legacy_code_lists() {
        let mut scrap = doc_for(
            buyer().data,
            "00000000",
            vec![Line {
                rc_goods_type: Some(crate::invoices::RC_SCRAP.into()),
                ..l("Copper scrap", "G", Some("740400"), "1", "100", None, "AE")
            }],
        );
        scrap.input.lines[0].gtin = Some("04012345123456".into());
        assert!(refused(&under(scrap.clone(), "1.0.5")).is_empty(), "{:?}", refused(&under(scrap.clone(), "1.0.5")));
        assert_eq!(refused(&under(scrap, "1.0.4")), ["lines.0.rc_goods_type=pint_legacy"]);

        let taiwan = CustomerData {
            peppol_endpoint: Some("9960:12345678".into()),
            address: Address { country: "TW".into(), ..buyer().data.address },
            ..buyer().data
        };
        let doc = doc_for(taiwan, "00000000", vec![l("x", "G", Some("847130"), "1", "100", None, "Z")]);
        assert_eq!(endpoint(&doc), "9960:12345678");
        assert!(refused(&under(doc.clone(), "1.0.5")).is_empty(), "{:?}", refused(&under(doc.clone(), "1.0.5")));
        assert_eq!(refused(&under(doc, "1.0.4")), ["customer.peppol_endpoint=pint_legacy"]);
    }

    /// ibr-149-ae: a buyer at a 0235 endpoint that is neither a TIN (1…) nor predefined (9…) gives its legal
    /// registration; 1.0.4 tested its TRN instead.
    #[test]
    fn legacy_odd_endpoint_needs_the_trn() {
        let data = CustomerData { trn: None, peppol_endpoint: Some("2000000001".into()), ..buyer().data };
        let doc = doc_for(data, "00000000", vec![l("x", "G", Some("847130"), "1", "100", None, "Z")]);
        assert_eq!(endpoint(&doc), "0235:2000000001");
        assert!(refused(&under(doc.clone(), "1.0.5")).is_empty());
        assert_eq!(refused(&under(doc, "1.0.4")), ["customer.trn=required"]);
    }

    /// 1.0.4 computed line nets (ibr-147-ae) and percentage discounts (ibr-131-ae) in floating point (1.0.5 Change 24):
    /// a line it would refuse is refused before issue, a discount it would refuse is written without its percentage.
    #[test]
    fn legacy_floating_point_rounding() {
        // 347.5 × 0.35 = 121.625: 121.63, which 1.0.4 computed as 121.62.
        let line =
            doc_for(buyer().data, "00000000", vec![l("Cable (m)", "G", Some("854449"), "347.5", "0.35", None, "S")]);
        assert!(refused(&under(line.clone(), "1.0.5")).is_empty());
        assert_eq!(refused(&under(line, "1.0.4")), ["lines.0.unit_price=pint_legacy_rounding"]);
        assert!(legacy_line_ok(
            &l("x", "G", None, "3", "0.125", None, "S"),
            &calc::compute(&[l("x", "G", None, "3", "0.125", None, "S")], &[], Decimal::ONE).lines[0]
        ));
        // 50% of 1.15 = 0.575: 0.58, which 1.0.4 computed as 0.57.
        let half =
            doc_for(buyer().data, "00000000", vec![l("Sachet", "G", Some("330499"), "1", "1.15", Some("50"), "S")]);
        for (v, stated) in [("1.0.5", true), ("1.0.4", false)] {
            let doc = under(half.clone(), v);
            assert!(refused(&doc).is_empty(), "{v}");
            let xml = to_xml("T-1", &doc).unwrap();
            assert!(xml.contains("<cbc:Amount currencyID=\"AED\">0.58</cbc:Amount>"));
            assert_eq!(xml.contains("<cbc:MultiplierFactorNumeric>50</cbc:MultiplierFactorNumeric>"), stated, "{v}");
            assert_eq!(xml.contains("Discount</cbc:AllowanceChargeReason><cbc:Amount"), !stated, "{v}: no base either");
        }
        // 10% of 1000: both releases agree, so the percentage stays.
        let ten = under(
            doc_for(buyer().data, "00000000", vec![l("x", "G", Some("847130"), "1", "1000", Some("10"), "S")]),
            "1.0.4",
        );
        assert!(to_xml("T-1", &ten).unwrap().contains("<cbc:MultiplierFactorNumeric>10</cbc:MultiplierFactorNumeric>"));
        assert!(legacy_percent_ok(d("100"), d("1000"), d("10")) && !legacy_percent_ok(d("0.58"), d("1.15"), d("50")));
    }

    /// The frequency of billing: IBT-008 (`DescriptionCode`) in 1.0.5; 1.0.4 bound it to BTAE-06 (`Description`) but
    /// validated `DescriptionCode` (ibr-005/160-ae), so a legacy document carries both.
    #[test]
    fn billing_frequency_by_release() {
        let mut doc =
            doc_for(buyer().data, "00001000", vec![l("Water supply", "G", Some("220190"), "1", "100", None, "S")]);
        (doc.input.period_start, doc.input.period_end) = (Some("2027-01-01".into()), Some("2027-01-31".into()));
        doc.input.billing_frequency = Some("MTH".into());
        let period = |v: &str| {
            let xml = to_xml("T-1", &under(doc.clone(), v)).unwrap();
            xml.split("<cac:InvoicePeriod>").nth(1).unwrap().split("</cac:InvoicePeriod>").next().unwrap().to_string()
        };
        assert!(period("1.0.5").ends_with("<cbc:DescriptionCode>MTH</cbc:DescriptionCode>"));
        assert!(
            period("1.0.4")
                .ends_with("<cbc:DescriptionCode>MTH</cbc:DescriptionCode><cbc:Description>MTH</cbc:Description>")
        );
    }

    /// Every sample is issued under both releases (`samples_in` panics on one its release's check refuses), under 1.0.4
    /// with what it asks for beyond 1.0.5.
    #[test]
    fn samples_are_issued_under_both_releases() {
        let (current, legacy) = (samples_in("1.0.5"), samples_in("1.0.4"));
        assert_eq!(current.len(), legacy.len());
        let frequency = "<cbc:Description>MTH</cbc:Description></cac:InvoicePeriod>";
        let continuous = |all: &[(&str, String)]| {
            all.iter().any(|(n, x)| *n == "continuous-supply-invoice" && x.contains(frequency))
        };
        assert!(continuous(&legacy) && !continuous(&current));
    }
}
